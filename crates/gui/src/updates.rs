use crate::locale::Language;
use eframe::egui;
use std::{os::windows::process::CommandExt, process::Command, sync::mpsc};

const CHECK: &str = r#"
$ErrorActionPreference = 'Stop'
$r = Invoke-RestMethod -Uri 'https://api.github.com/repos/kai39x/ArcSafe/releases/latest' -UserAgent 'ArcSafe-Update' -TimeoutSec 20
if ($r.draft -or $r.prerelease -or $r.tag_name -cnotmatch '^v[0-9]+\.[0-9]+\.[0-9]+$') { exit 1 }
$r.tag_name
"#;

fn version(tag: &str) -> Option<[u32; 3]> {
    let mut fields = tag.strip_prefix('v')?.split('.');
    let mut numbers = [0; 3];
    for number in &mut numbers {
        let field = fields.next()?;
        if !field.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *number = field.parse().ok()?;
    }
    fields.next().is_none().then_some(numbers)
}

fn powershell(script: &str) -> Option<Command> {
    let system = std::path::PathBuf::from(std::env::var_os("SystemRoot")?);
    if !system.is_absolute() {
        return None;
    }
    let mut command = Command::new(system.join(r"System32\WindowsPowerShell\v1.0\powershell.exe"));
    command
        .creation_flags(0x08000000)
        .args(["-NoProfile", "-NonInteractive", "-Command", script]);
    Some(command)
}

#[derive(Default)]
pub struct Updater {
    pending: Option<mpsc::Receiver<Option<String>>>,
    available: Option<String>,
    failed: bool,
}

impl Updater {
    pub fn check(&mut self, ctx: &egui::Context) {
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let tag = powershell(CHECK)
                .and_then(|mut command| command.output().ok())
                .filter(|output| output.status.success())
                .and_then(|output| String::from_utf8(output.stdout).ok())
                .map(|s| s.trim().to_owned());
            let _ = tx.send(tag);
            ctx.request_repaint();
        });
    }

    pub fn show(&mut self, ui: &mut egui::Ui, lang: Language, idle: bool) {
        if let Some(rx) = &self.pending
            && let Ok(result) = rx.try_recv()
        {
            self.pending = None;
            self.failed = result.as_deref().and_then(version).is_none();
            self.available = result
                .filter(|tag| version(tag) > version(concat!("v", env!("CARGO_PKG_VERSION"))));
        }
        if self.failed {
            ui.horizontal_wrapped(|ui| {
                ui.label(lang.text("Could not check for updates", "تعذر البحث عن تحديثات"));
                if ui.button(lang.text("Dismiss", "إغلاق")).clicked() {
                    self.failed = false;
                }
            });
        }
        if let Some(tag) = &self.available {
            ui.horizontal_wrapped(|ui| {
                ui.label(format!("ArcSafe {tag}"));
                ui.hyperlink_to(
                    lang.text("Release notes", "تفاصيل الإصدار"),
                    format!("https://github.com/kai39x/ArcSafe/releases/tag/{tag}"),
                );
                if ui
                    .add_enabled(
                        idle,
                        egui::Button::new(lang.text(
                            "Download and launch MSI installer",
                            "تنزيل مثبت MSI وتشغيله",
                        )),
                    )
                    .clicked()
                {
                    // The release tag has passed the three-integer parser. Reuse the
                    // installer's digest validation and show the Windows setup wizard.
                    let script = format!(
                        "& {{\n{}\n}} -Interactive -Version '{}'",
                        include_str!("../../../install.ps1"),
                        tag
                    );
                    let ctx = ui.ctx().clone();
                    let (tx, rx) = mpsc::channel();
                    self.pending = Some(rx);
                    std::thread::spawn(move || {
                        let ok = powershell(&script)
                            .and_then(|mut command| command.status().ok())
                            .is_some_and(|s| s.success());
                        let _ =
                            tx.send(ok.then(|| concat!("v", env!("CARGO_PKG_VERSION")).to_owned()));
                        ctx.request_repaint();
                    });
                }
            });
            if self.pending.is_some() {
                self.available = None;
            }
        } else if self.pending.is_some() {
            ui.spinner();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepts_only_numeric_release_tags() {
        assert!(version("v1.10.0") > version("v1.9.9"));
        for invalid in ["1.2.3", "v1.0.0-rc", "v2.0.0'", "v1.0", "v1.0.0.0"] {
            assert_eq!(version(invalid), None);
        }
    }
}
