#![deny(unsafe_code)]
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod appearance;
mod archive_tree;
#[cfg(windows)]
mod drag;
mod explorer;
mod locale;
mod paths;
mod recent;
mod settings;
mod space;
mod text_input;

use arcsafe_core::{
    Event, ExistingFiles, ExtractionOptions, IntegrityReport, JournalStatus, MaxSpaceReport, Mode,
    Preflight, Refusal, RefusalKind, Request, SOLE_COPY_WARNING, SPLIT_DELETE_WARNING,
};
use eframe::egui;
use locale::Language;
use paths::Picker;
use settings::{Collision, Settings, Theme};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, Instant},
};
use zeroize::{Zeroize, Zeroizing};

const STOPPED_MESSAGE: &str = "Stopped safely. Use Resume to continue.";

fn main() -> eframe::Result {
    #[cfg(windows)]
    {
        let mut args = std::env::args_os().skip(1);
        if let (Some(action), None) = (args.next(), args.next()) {
            let registration: Option<fn(&Path) -> anyhow::Result<()>> = match action.to_str() {
                Some("--register-installed-explorer") => Some(explorer::register_installed),
                Some("--unregister-installed-explorer") => Some(explorer::unregister_installed),
                _ => None,
            };
            if let Some(apply) = registration {
                let result = recent::state_dir()
                    .ok_or_else(|| anyhow::anyhow!("Missing per-user settings directory"))
                    .and_then(|dir| apply(&dir));
                if let Err(error) = result {
                    eprintln!("Could not update the installed Explorer menu: {error:#}");
                    std::process::exit(1);
                }
                return Ok(());
            }
        }
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([970.0, 660.0])
            .with_min_inner_size([540.0, 480.0])
            .with_icon(appearance::icon()),
        ..Default::default()
    };
    eframe::run_native(
        "ArcSafe",
        options,
        Box::new(|cc| {
            let recent_dir = recent::state_dir();
            let (settings, settings_error) = match recent_dir.as_deref().map(Settings::load) {
                Some(Ok(settings)) => (settings, None),
                Some(Err(error)) => (Settings::default(), Some(format!("{error:#}"))),
                None => (Settings::default(), None),
            };
            let mut app = App {
                logo: Some(appearance::setup(&cc.egui_ctx, settings.theme)),
                recent_dir,
                language: settings.language,
                mode: settings.default_mode,
                settings,
                draft_settings: settings,
                settings_error,
                ..App::default()
            };
            match explorer::parse(std::env::args_os().skip(1)) {
                Ok(launch) => app.explorer_launch = launch,
                Err(message) => app.status = message.into(),
            }
            app.load_recent(&cc.egui_ctx);
            Ok(Box::new(app))
        }),
    )
}

enum Message {
    Verified(IntegrityReport),
    CredentialResult(Result<(), String>),
    Previewed(Result<Box<archive_tree::Tree>, String>),
    #[cfg(windows)]
    DragPrepared(Result<drag::Prepared, String>),
    Planned(Result<Box<Preflight>, String>),
    FoundJournal(Result<JournalStatus, String>, bool),
    LoadedRecent(Result<Vec<recent::Operation>, String>),
    UpdatedRecent(Result<Vec<recent::Operation>, String>),
    Progress(Event),
    Stopped(Result<PathBuf, JobFailure>),
}

struct JobFailure {
    detail: String,
    kind: Option<RefusalKind>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum View {
    #[default]
    Extract,
    Resume,
    Integrity,
    Settings,
}

#[derive(Default)]
struct App {
    language: Language,
    settings: Settings,
    draft_settings: Settings,
    settings_error: Option<String>,
    view: View,
    logo: Option<egui::TextureHandle>,
    archive: String,
    rar_parts: Vec<PathBuf>,
    rar_split: bool,
    encrypted_zip: bool,
    compressed_sparse: bool,
    output: String,
    journal: String,
    recent_dir: Option<PathBuf>,
    recent: Vec<recent::Operation>,
    recent_error: Option<String>,
    password: zeroize::Zeroizing<String>,
    remember_password: bool,
    credential_feedback: Option<String>,
    verify_archive: String,
    verify_rar_parts: Vec<PathBuf>,
    verify_password: zeroize::Zeroizing<String>,
    verify_remember_password: bool,
    integrity: Option<IntegrityReport>,
    mode: Mode,
    tree: Option<Box<archive_tree::Tree>>,
    #[cfg(windows)]
    prepared_drag: Option<drag::Prepared>,
    preflight: Option<Box<Preflight>>,
    recovery: Option<JournalStatus>,
    checked: bool,
    verify_first: bool,
    source_checksum: String,
    messages: Option<Receiver<Message>>,
    control: Option<Arc<AtomicU8>>,
    status: String,
    completed_output: Option<PathBuf>,
    open_output_error: Option<String>,
    log: VecDeque<String>,
    current: String,
    files: (usize, usize),
    bytes: (u64, u64),
    space_report: Option<MaxSpaceReport>,
    max_space_failure: Option<JobFailure>,
    speed: f64,
    last_progress: Option<Instant>,
    explorer_launch: Option<explorer::Launch>,
    #[cfg(windows)]
    explorer_picker_at: Option<Instant>,
    auto_extract: bool,
    #[cfg(windows)]
    explorer_status: Option<explorer::Status>,
    #[cfg(windows)]
    explorer_error: Option<String>,
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.receive(ctx);
        #[cfg(windows)]
        if self.explorer_picker_at.is_some_and(|at| {
            let remaining = at.saturating_duration_since(Instant::now());
            ctx.request_repaint_after(remaining);
            remaining.is_zero()
        }) {
            self.explorer_picker_at = None;
            if let Some(output) = paths::pick_output(frame, self.language, &self.output) {
                self.output = output.display().to_string();
                self.preflight(ctx, false);
            }
        }
        if self.messages.is_none()
            && let Some(launch) = self.explorer_launch.take()
        {
            self.archive = launch.archive.display().to_string();
            self.rar_parts.clear();
            self.rar_split = false;
            self.encrypted_zip = false;
            self.compressed_sparse = false;
            self.password.zeroize();
            self.remember_password = false;
            self.credential_feedback = None;
            self.output = default_output(&launch.archive);
            self.mode = launch.action.mode(self.settings.default_mode);
            #[cfg(windows)]
            if launch.action == explorer::Action::Folder {
                // The native picker needs a visible owner window.
                let delay = Duration::from_millis(150);
                self.explorer_picker_at = Some(Instant::now() + delay);
                ctx.request_repaint_after(delay);
            } else {
                self.start_explorer_review(ctx, launch.action);
            }
            #[cfg(not(windows))]
            self.start_explorer_review(ctx, launch.action);
        }
        let busy = self.messages.is_some();
        if !busy {
            let dropped = ctx.input(|input| {
                input
                    .raw
                    .dropped_files
                    .first()
                    .and_then(|file| file.path.clone())
            });
            #[cfg(windows)]
            let dropped = dropped.filter(|path| {
                if self
                    .prepared_drag
                    .as_ref()
                    .is_some_and(|drag| drag.contains(path))
                {
                    self.status = "Drop the selection into an Explorer folder.".into();
                    false
                } else {
                    true
                }
            });
            if let Some(path) = dropped {
                if self.view == View::Integrity {
                    self.verify_archive = path.display().to_string();
                    self.verify_rar_parts.clear();
                    self.verify_password.zeroize();
                    self.verify_remember_password = false;
                } else {
                    self.view = View::Extract;
                    self.archive = path.display().to_string();
                    self.rar_parts.clear();
                    self.rar_split = false;
                    self.encrypted_zip = false;
                    self.compressed_sparse = false;
                    self.password.zeroize();
                    self.remember_password = false;
                    self.credential_feedback = None;
                    self.tree = None;
                    self.output = default_output(&path);
                    self.journal.clear();
                }
                self.status.clear();
                self.reset_progress();
                self.reset_report();
            }
        }
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(ctx.style().visuals.panel_fill)
                    .inner_margin(18),
            )
            .show(ctx, |ui| {
                self.header(ui, busy);
                egui::ScrollArea::vertical().show(ui, |ui| {
                    if self.view == View::Settings {
                        self.preferences(ui);
                        #[cfg(windows)]
                        self.explorer_settings(ui);
                        return;
                    }
                    let rtl = self.language.arabic();
                    if ui.available_width() >= 700.0 {
                        ui.columns(2, |columns| {
                            let (setup, review) = if rtl { (1, 0) } else { (0, 1) };
                            self.setup(&mut columns[setup], ctx, frame, busy);
                            self.review(&mut columns[review], ctx, busy);
                            self.recent_list(&mut columns[review], ctx, busy);
                        });
                    } else {
                        self.recent_list(ui, ctx, busy);
                        self.setup(ui, ctx, frame, busy);
                        self.review(ui, ctx, busy);
                    }
                });
            });
    }
}

impl App {
    fn start_explorer_review(&mut self, ctx: &egui::Context, action: explorer::Action) {
        let here = matches!(
            action,
            explorer::Action::Here | explorer::Action::HereKeepArchive
        );
        if here && let Some(parent) = Path::new(&self.archive).parent() {
            self.output = parent.display().to_string();
        }
        self.auto_extract = matches!(
            action,
            explorer::Action::HereKeepArchive | explorer::Action::Safe
        );
        self.preflight(ctx, here);
    }

    fn header(&mut self, ui: &mut egui::Ui, busy: bool) {
        let lang = self.language;
        ui.horizontal(|ui| {
            if let Some(logo) = &self.logo {
                ui.image((logo.id(), egui::vec2(34.0, 34.0)));
            }
            ui.heading(egui::RichText::new("ArcSafe").strong().size(23.0));
            ui.weak(concat!("v", env!("CARGO_PKG_VERSION")));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .button(if lang.arabic() {
                        "English".into()
                    } else {
                        Language::Arabic.text("", "العربية")
                    })
                    .clicked()
                {
                    let language = if lang.arabic() {
                        Language::English
                    } else {
                        Language::Arabic
                    };
                    if !self.save_settings(
                        ui.ctx(),
                        Settings {
                            language,
                            ..self.settings
                        },
                    ) {
                        self.language = language;
                    }
                    self.draft_settings.language = language;
                }
            });
        });
        ui.separator();
        ui.add_enabled_ui(!busy, |ui| {
            ui.horizontal(|ui| {
                for (view, label) in [
                    (View::Extract, lang.text("Extract", "الاستخراج")),
                    (View::Resume, lang.text("Resume", "الاستئناف")),
                    (View::Integrity, lang.text("Integrity", "سلامة الأرشيف")),
                    (View::Settings, lang.text("Settings", "الإعدادات")),
                ] {
                    if ui.selectable_label(self.view == view, label).clicked() && self.view != view
                    {
                        self.view = view;
                        if view == View::Integrity && self.verify_archive.is_empty() {
                            self.verify_archive.clone_from(&self.archive);
                            self.verify_rar_parts.clone_from(&self.rar_parts);
                        }
                        self.password.zeroize();
                        self.remember_password = false;
                        self.credential_feedback = None;
                        self.verify_password.zeroize();
                        self.verify_remember_password = false;
                        self.status.clear();
                        self.reset_progress();
                        self.reset_report();
                        #[cfg(windows)]
                        if view == View::Settings {
                            self.refresh_explorer();
                        }
                    }
                }
            });
        });
    }

    fn save_settings(&mut self, ctx: &egui::Context, settings: Settings) -> bool {
        let result = self
            .recent_dir
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("Local application settings directory is unavailable"))
            .and_then(|dir| settings.save(dir));
        self.settings_error = result.err().map(|error| format!("{error:#}"));
        if self.settings_error.is_some() {
            return false;
        }
        if settings.options(false) != self.settings.options(false)
            || settings.collision != self.settings.collision
        {
            self.preflight = None;
            self.prepared_plan_changed();
        }
        self.settings = settings;
        self.language = settings.language;
        appearance::apply_theme(ctx, settings.theme);
        true
    }

    fn prepared_plan_changed(&mut self) {
        self.checked = false;
        #[cfg(windows)]
        {
            self.prepared_drag = None;
        }
    }

    fn preferences(&mut self, ui: &mut egui::Ui) {
        let lang = self.language;
        appearance::panel(ui).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            heading(ui, lang, "Preferences", "التفضيلات");
            let draft = &mut self.draft_settings;
            ui.horizontal(|ui| {
                ui.label(lang.text("Language", "اللغة"));
                ui.radio_value(&mut draft.language, Language::English, "English");
                ui.radio_value(
                    &mut draft.language,
                    Language::Arabic,
                    Language::Arabic.text("", "العربية"),
                );
            });
            ui.horizontal(|ui| {
                ui.label(lang.text("Appearance", "المظهر"));
                ui.radio_value(
                    &mut draft.theme,
                    Theme::Obsidian,
                    lang.text("Obsidian", "أوبسيديان"),
                );
                ui.radio_value(&mut draft.theme, Theme::Light, lang.text("Light", "فاتح"));
            });
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                ui.label(lang.text("Default extraction mode", "وضع الاستخراج الافتراضي"));
                ui.radio_value(&mut draft.default_mode, Mode::Safe, "Safe");
                ui.radio_value(&mut draft.default_mode, Mode::MaxSpace, "Max-Space");
            });
            ui.weak(lang.text(
                "Max-Space always asks before changing the archive.",
                "يتطلب Max-Space تأكيدك قبل تعديل الأرشيف في كل مرة.",
            ));
            ui.horizontal_wrapped(|ui| {
                ui.label(lang.text("Keep free space", "اترك مساحة حرة"));
                ui.add(
                    egui::DragValue::new(&mut draft.reserve_mib)
                        .range(0..=ExtractionOptions::MAX_RESERVE_MIB)
                        .suffix(" MiB"),
                );
            });
            ui.weak(lang.text(
                "Applies to the output and journal volumes. The output also has an 8 MiB margin.",
                "ينطبق على وحدتَي الإخراج والسجل، مع هامش إضافي 8 MiB على وحدة الإخراج.",
            ));
            ui.label(lang.text(
                "If output paths already exist",
                "عند وجود ملفات أو مجلد إخراج",
            ));
            ui.horizontal_wrapped(|ui| {
                ui.radio_value(
                    &mut draft.collision,
                    Collision::Stop,
                    lang.text("Stop", "توقّف"),
                );
                ui.radio_value(
                    &mut draft.collision,
                    Collision::NewFolder,
                    lang.text("Use a new folder", "استخدم مجلدًا جديدًا"),
                );
                ui.radio_value(&mut draft.collision, Collision::Replace, lang.text("Replace", "استبدال"));
                ui.radio_value(&mut draft.collision, Collision::Skip, lang.text("Skip", "تخطي"));
                ui.radio_value(&mut draft.collision, Collision::KeepBoth, lang.text("Keep both", "الاحتفاظ بالاثنين"));
            });
            ui.weak(lang.text(
                "Replace, Skip and Keep both apply to Safe. Keep both adds a number, as in name (2).ext.",
                "يُطبّق الاستبدال والتخطي والاحتفاظ بالاثنين في Safe. يُضاف رقم للاسم عند الاحتفاظ بالاثنين، مثل name (2).ext.",
            ));
            ui.checkbox(
                &mut draft.close_progress,
                lang.text(
                    "Close progress details when extraction succeeds",
                    "أغلق تفاصيل التقدم عند نجاح الاستخراج",
                ),
            );
            ui.checkbox(&mut draft.adaptive_space, lang.text("Adaptive Max-Space strategy (experimental)", "اختيار آلية Max-Space تلقائيًا (تجريبي)"));
            ui.checkbox(&mut draft.wait_for_space, lang.text("Wait and resume when disk space becomes available", "انتظر واستأنف عند توفر مساحة القرص"));
            ui.horizontal_wrapped(|ui| {
                ui.label(lang.text(
                    "7z decoder threads in Safe mode",
                    "خيوط فك ضغط 7z في وضع Safe",
                ));
                ui.add(
                    egui::DragValue::new(&mut draft.decoder_threads)
                        .range(1..=ExtractionOptions::MAX_DECODER_THREADS),
                );
            });
            ui.horizontal_wrapped(|ui| {
                ui.label(lang.text("Parallel decode workers", "عمّال فك الضغط المتوازي"));
                ui.add(
                    egui::DragValue::new(&mut draft.workers)
                        .range(1..=ExtractionOptions::MAX_WORKERS),
                );
            });
            if let Some(error) = &self.settings_error {
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    lang.text(
                        "Could not read or save local preferences.",
                        "تعذرت قراءة التفضيلات المحلية أو حفظها.",
                    ),
                );
                ui.label(locale::diagnostic(error));
            }
            if ui
                .add(appearance::primary(
                    lang.text("Save settings", "احفظ الإعدادات"),
                ))
                .clicked()
                && self.save_settings(ui.ctx(), self.draft_settings)
            {
                self.status = "Settings saved".into();
            }
            if self.status == "Settings saved" && self.settings == self.draft_settings {
                ui.colored_label(
                    ui.visuals().hyperlink_color,
                    lang.text("Settings saved", "حُفظت الإعدادات"),
                );
            }
        });
    }

    #[cfg(windows)]
    fn refresh_explorer(&mut self) {
        let registration = self
            .recent_dir
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("Local application settings directory is unavailable"))
            .and_then(explorer::status);
        match registration {
            Ok(status) => {
                self.explorer_status = Some(status);
                self.explorer_error = None;
            }
            Err(error) => {
                self.explorer_status = None;
                self.explorer_error = Some(format!("{error:#}"));
            }
        }
    }

    #[cfg(windows)]
    fn explorer_settings(&mut self, ui: &mut egui::Ui) {
        use explorer::Status;
        let lang = self.language;
        appearance::panel(ui).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            heading(ui, lang, "Windows Explorer", "مستكشف ملفات ويندوز");
            match self.explorer_status {
                Some(Status::Enabled) => ui.label(lang.text(
                    "Commands enabled for this user",
                    "الأوامر مفعّلة لهذا المستخدم",
                )),
                Some(Status::Disabled) => {
                    ui.label(lang.text("Commands disabled", "الأوامر غير مفعّلة"))
                }
                Some(Status::NeedsRepair) => ui.label(lang.text(
                    "Commands need to be registered again",
                    "تحتاج الأوامر إلى إعادة التسجيل",
                )),
                None => ui.label(lang.text(
                    "Could not read Explorer registration",
                    "تعذرت قراءة تسجيل أوامر المستكشف",
                )),
            };
            if let Some(error) = &self.explorer_error {
                ui.colored_label(egui::Color32::LIGHT_RED, error);
            }
            ui.horizontal_wrapped(|ui| {
                let enable = ui
                    .add_enabled(
                        self.explorer_status != Some(Status::Enabled),
                        egui::Button::new(
                            lang.text("Enable Explorer commands", "فعّل أوامر المستكشف"),
                        ),
                    )
                    .clicked();
                let remove = ui
                    .add_enabled(
                        self.explorer_status != Some(Status::Disabled),
                        egui::Button::new(
                            lang.text("Remove Explorer commands", "أزل أوامر المستكشف"),
                        ),
                    )
                    .clicked();
                if enable || remove {
                    let result = self
                        .recent_dir
                        .as_deref()
                        .ok_or_else(|| {
                            anyhow::anyhow!("Local application settings directory is unavailable")
                        })
                        .and_then(|dir| explorer::set_enabled(enable, dir));
                    self.refresh_explorer();
                    if let Err(error) = result {
                        self.explorer_error = Some(format!("{error:#}"));
                    }
                }
            });
        });
    }

    fn setup(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, frame: &eframe::Frame, busy: bool) {
        if self.view == View::Integrity {
            self.integrity_setup(ui, ctx, frame, busy);
            return;
        }
        let lang = self.language;
        appearance::panel(ui).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            heading(ui, lang, "Setup", "الإعداد");
            ui.add_enabled_ui(!busy, |ui| {
                let mut changed = false;
                if self.view == View::Extract {
                    changed = paths::field(
                        ui,
                        frame,
                        lang,
                        lang.text("Archive", "الأرشيف"),
                        &mut self.archive,
                        Picker::Archive,
                    );
                    if changed {
                        self.tree = None;
                        self.rar_parts.clear();
                        self.rar_split = false;
                        self.encrypted_zip = false;
                        self.compressed_sparse = false;
                        self.password.zeroize();
                        self.remember_password = false;
                        self.credential_feedback = None;
                    }
                    let rar = paths::is_rar(&self.archive);
                    #[cfg(windows)]
                    if rar && paths::rar_parts(ui, frame, lang, &mut self.rar_parts) {
                        self.tree = None;
                        self.password.zeroize();
                        self.remember_password = false;
                        self.credential_feedback = None;
                        changed = true;
                    }
                    if changed && self.output.is_empty() {
                        self.output = default_output(Path::new(&self.archive));
                    }
                    let reuse = self.mode == Mode::Safe
                        && self.settings.collision.existing_files() != ExistingFiles::Refuse;
                    changed |= paths::field(
                        ui,
                        frame,
                        lang,
                        lang.text("Output", "مجلد الإخراج"),
                        &mut self.output,
                        if reuse {
                            Picker::ExistingOutput
                        } else {
                            Picker::Output
                        },
                    );
                    #[cfg(windows)]
                    ui.label(
                        egui::RichText::new(if reuse {
                            lang.text(
                                "Browse selects an existing output folder.",
                                "استعرض لاختيار مجلد إخراج موجود.",
                            )
                        } else {
                            lang.text(
                                "Browse selects the parent of the new output folder.",
                                "اختر المجلد الأب لمجلد الإخراج الجديد.",
                            )
                        })
                        .weak()
                        .small(),
                    );
                    ui.horizontal(|ui| {
                        changed |= ui.radio_value(&mut self.mode, Mode::Safe, "Safe").changed();
                        changed |= ui
                            .radio_value(&mut self.mode, Mode::MaxSpace, "Max-Space")
                            .changed();
                    });
                    let help = if self.mode == Mode::Safe {
                        lang.text("Keeps the original archive", "يحتفظ بالأرشيف الأصلي")
                    } else {
                        lang.text(
                            "Releases original archive data to reclaim space",
                            "يحرر بيانات الأرشيف الأصلي لاستعادة المساحة",
                        )
                    };
                    ui.label(egui::RichText::new(help).weak().small());
                    if self.mode == Mode::MaxSpace {
                        let archive_name = self.archive.to_ascii_lowercase();
                        if cfg!(windows)
                            && (archive_name.ends_with(".zip") || archive_name.contains(".zip."))
                        {
                            changed |= ui
                                .checkbox(
                                    &mut self.encrypted_zip,
                                    lang.text(
                                        "Authenticated ZIP AES (experimental)",
                                        "مصادقة ZIP AES (تجريبي)",
                                    ),
                                )
                                .changed();
                        }
                        if rar && cfg!(windows) {
                            changed |= ui
                                .checkbox(
                                    &mut self.rar_split,
                                    lang.text("Experimental split RAR", "دعم RAR المقسم (تجريبي)"),
                                )
                                .changed();
                        }
                        if cfg!(windows)
                            && [
                                ".gz", ".tgz", ".bz2", ".tbz2", ".xz", ".txz", ".zst", ".tzst",
                            ]
                            .iter()
                            .any(|suffix| archive_name.ends_with(suffix))
                        {
                            changed |= ui
                                .checkbox(
                                    &mut self.compressed_sparse,
                                    lang.text(
                                        "Compressed file / TAR hole punching (experimental)",
                                        "تحرير مساحة الملف المضغوط أو TAR (تجريبي)",
                                    ),
                                )
                                .changed();
                        }
                        changed |= ui
                            .checkbox(
                                &mut self.verify_first,
                                lang.text(
                                    "Verify all checksums before cutting",
                                    "تحقّق من جميع البصمات قبل القص",
                                ),
                            )
                            .changed();
                    }
                    let archive_path = PathBuf::from(self.archive.trim());
                    if password_controls(
                        ui,
                        lang,
                        &mut self.password,
                        &mut self.remember_password,
                        (&archive_path, &self.rar_parts, false),
                        &mut self.credential_feedback,
                    ) {
                        self.tree = None;
                        changed = true;
                    }
                    changed |= paths::field(
                        ui,
                        frame,
                        lang,
                        lang.text(
                            "SHA-256 or checksum file (optional)",
                            "بصمة SHA-256 أو ملف البصمات (اختياري)",
                        ),
                        &mut self.source_checksum,
                        Picker::Checksum,
                    );
                }
                let journal_changed = paths::field(
                    ui,
                    frame,
                    lang,
                    if self.view == View::Resume {
                        lang.text("Journal", "سجل الاستئناف")
                    } else {
                        lang.text("Journal (optional)", "سجل الاستئناف اختياري")
                    },
                    &mut self.journal,
                    if self.view == View::Resume {
                        Picker::OpenJournal
                    } else {
                        Picker::SaveJournal
                    },
                );
                if journal_changed && self.view == View::Resume {
                    self.password.zeroize();
                    self.remember_password = false;
                    self.credential_feedback = None;
                }
                changed |= journal_changed;
                if changed {
                    self.reset_report();
                    self.reset_progress();
                    self.status.clear();
                }
                if self.view == View::Resume {
                    if ui
                        .add_enabled(
                            !self.journal.trim().is_empty(),
                            egui::Button::new(lang.text("Open journal", "افتح السجل")),
                        )
                        .clicked()
                    {
                        self.lookup(ctx, None);
                    }
                } else {
                    let has_archive = !self.archive.trim().is_empty();
                    if self.mode == Mode::Safe
                        && ui
                            .add_enabled(
                                has_archive,
                                egui::Button::new(lang.text("Preview contents", "عاين المحتويات")),
                            )
                            .clicked()
                    {
                        self.preview(ctx);
                    }
                    let has_selection = self.mode != Mode::Safe
                        || self
                            .tree
                            .as_ref()
                            .is_none_or(|tree| !tree.is_empty_selection());
                    if ui
                        .add_enabled(
                            has_archive && !self.output.trim().is_empty() && has_selection,
                            egui::Button::new(
                                lang.text("Check archive and disk space", "افحص الأرشيف والمساحة"),
                            ),
                        )
                        .clicked()
                    {
                        self.preflight(ctx, false);
                    }
                    if ui
                        .add_enabled(
                            has_archive
                                && self.rar_parts.is_empty()
                                && self
                                    .tree
                                    .as_ref()
                                    .is_none_or(|tree| !tree.is_empty_selection()),
                            egui::Button::new(
                                lang.text(
                                    "Extract here (keep archive)",
                                    "استخرج هنا مع حفظ الأرشيف",
                                ),
                            ),
                        )
                        .clicked()
                    {
                        self.mode = Mode::Safe;
                        self.auto_extract = true;
                        self.preflight(ctx, true);
                    }
                }
            });
        });
    }

    fn recent_list(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, busy: bool) {
        if self.view == View::Integrity || (self.recent.is_empty() && self.recent_error.is_none()) {
            return;
        }
        let lang = self.language;
        let mut selected = None;
        appearance::panel(ui).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            heading(
                ui,
                lang,
                "Recent unfinished extractions",
                "عمليات الاستخراج المتوقفة",
            );
            if let Some(error) = &self.recent_error {
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    lang.text(
                        "Recent history is unavailable",
                        "تعذر الوصول للعمليات الأخيرة",
                    ),
                );
                ui.label(error);
            }
            egui::ScrollArea::vertical()
                .id_salt("recent_extractions")
                .max_height(220.0)
                .show(ui, |ui| {
                    for operation in &self.recent {
                        ui.push_id(&operation.journal, |ui| {
                            ui.label(
                                egui::RichText::new(locale::file_name(&operation.archive)).strong(),
                            )
                            .on_hover_text(operation.archive.display().to_string());
                            ui.label(
                                egui::RichText::new(locale::file_name(&operation.output)).small(),
                            )
                            .on_hover_text(operation.output.display().to_string());
                            ui.horizontal(|ui| {
                                if ui
                                    .add_enabled(
                                        !busy,
                                        egui::Button::new(lang.text("Resume", "استئناف")),
                                    )
                                    .clicked()
                                {
                                    selected = Some(operation.clone());
                                }
                                ui.label(operation.mode.to_string());
                            });
                            ui.separator();
                        });
                    }
                });
        });
        if let Some(operation) = selected {
            self.view = View::Resume;
            self.password.zeroize();
            self.remember_password = false;
            self.journal = operation.journal.display().to_string();
            self.lookup(ctx, Some(operation));
        }
    }

    fn review(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, busy: bool) {
        if self.view == View::Integrity {
            self.integrity_review(ui, busy);
            return;
        }
        let lang = self.language;
        appearance::banner(ui).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                if let Some(logo) = &self.logo {
                    ui.image((logo.id(), egui::vec2(66.0, 66.0)));
                }
                ui.vertical(|ui| {
                    if self.view == View::Resume {
                        heading(ui, lang, "Resume extraction", "استئناف الاستخراج");
                        ui.label(lang.text("Verify a saved checkpoint.", "تحقق من نقطة الحفظ."));
                    } else {
                        heading(ui, lang, "Extract an archive", "استخراج أرشيف");
                        ui.label(lang.text(
                            "Drop an archive here or enter its path.",
                            "أفلت الأرشيف هنا أو أدخل مساره.",
                        ));
                    }
                });
            });
        });
        if self.view == View::Extract
            && self.mode == Mode::Safe
            && self.control.is_none()
            && let Some(tree) = &mut self.tree
        {
            let changed = appearance::panel(ui)
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    heading(ui, lang, "Archive contents", "محتويات الأرشيف");
                    ui.add_enabled_ui(!busy, |ui| tree.ui(ui, lang)).inner
                })
                .inner;
            if changed {
                let had_report = self.preflight.is_some();
                self.reset_report();
                self.reset_progress();
                self.status = if had_report {
                    "Selection changed. Check archive and disk space again.".into()
                } else {
                    String::new()
                };
            }
            #[cfg(windows)]
            self.drag_controls(ui, ctx, busy);
        }
        appearance::panel(ui).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            if self.view == View::Resume {
                // Recovery information takes the place of the preflight in this panel.
                if let Some(record) = &self.recovery {
                    ui.label(
                        egui::RichText::new(lang.text("Journal checkpoint", "نقطة الاستئناف"))
                            .strong(),
                    );
                    metric(
                        ui,
                        lang.text("Recorded entries", "الملفات المسجلة"),
                        format!("{} / {} · {}", record.completed, record.total, record.mode),
                    );
                    if self.space_report.is_none()
                        && let Some(report) = record.max_space_report()
                    {
                        space::report(ui, lang, report.estimate, Some(report));
                    }
                    ui.label(
                        egui::RichText::new(record.archive.display().to_string())
                            .small()
                            .monospace(),
                    );
                    ui.label(
                        egui::RichText::new(record.output.display().to_string())
                            .small()
                            .monospace(),
                    );
                    if record.done {
                        ui.colored_label(
                            ui.visuals().hyperlink_color,
                            lang.text("Extraction complete", "اكتمل الاستخراج"),
                        );
                    } else {
                        ui.label(lang.text(
                            "Keep the archive, output and journal in place.",
                            "أبق الأرشيف ومجلد الإخراج والسجل في أماكنها.",
                        ));
                    }
                } else if !busy && self.status.is_empty() {
                    ui.label(lang.text(
                        "Open a journal to inspect the saved checkpoint.",
                        "افتح سجل العملية لعرض نقطة الحفظ.",
                    ));
                }
            } else if let Some(report) = &self.preflight {
                report_ui(ui, lang, report);
            } else if !busy && self.status.is_empty() && self.max_space_failure.is_none() {
                ui.label(lang.text(
                    "Review archive details and available space before extraction.",
                    "راجع الأرشيف والمساحة المتاحة قبل الاستخراج.",
                ));
            }
            if busy && self.control.is_none() {
                ui.spinner();
            }
            if !busy {
                self.confirmation(ui, ctx);
            }
            self.progress(ui);
        });
    }

    fn request(&self) -> Request {
        Request {
            archive: self.archive.trim().into(),
            output: self.output.trim().into(),
            journal: (!self.journal.trim().is_empty()).then(|| self.journal.trim().into()),
            mode: self.mode,
        }
    }

    fn reset_report(&mut self) {
        self.integrity = None;
        self.preflight = None;
        self.recovery = None;
        self.prepared_plan_changed();
    }

    fn reset_progress(&mut self) {
        self.completed_output = None;
        self.open_output_error = None;
        self.files = (0, 0);
        self.bytes = (0, 0);
        self.space_report = None;
        self.max_space_failure = None;
        self.speed = 0.0;
        self.last_progress = None;
        self.current.clear();
        self.log.clear();
    }

    fn preflight(&mut self, ctx: &egui::Context, here: bool) {
        let selection = if self.mode == Mode::Safe {
            self.tree.as_ref().and_then(|tree| tree.selection())
        } else {
            None
        };
        self.reset_report();
        self.reset_progress();
        self.status = "Reading archive metadata and checking free space…".into();
        let job = self.request();
        let settings = self.settings;
        let verify_first = self.verify_first;
        let rar_split = self.rar_split;
        let encrypted_zip = self.encrypted_zip;
        let compressed_sparse = self.compressed_sparse;
        let rar_parts = self.rar_parts.clone();
        let checksum = self.source_checksum();
        let password = Zeroizing::new(self.password.as_bytes().to_vec());
        self.spawn(ctx, move |sender, ctx| {
            let secret = (!password.is_empty()).then_some(password.as_slice());
            let review = |job: &Request, here| {
                let mut options = settings.options(here);
                options.adaptive &= job.mode == Mode::MaxSpace;
                if job.mode == Mode::MaxSpace {
                    options.existing_files = ExistingFiles::Refuse;
                    options.verify_first = verify_first;
                    options.rar_split = rar_split;
                    options.encrypted_zip = encrypted_zip;
                    options.hole_punch = compressed_sparse;
                    if encrypted_zip || compressed_sparse {
                        options.adaptive = false;
                    }
                }
                match &selection {
                    Some((preview, ordinals)) => arcsafe_core::plan_selected_with_credentials(
                        job,
                        Arc::clone(preview),
                        ordinals.clone(),
                        options,
                        checksum.as_ref(),
                        &rar_parts,
                        secret,
                    ),
                    None => arcsafe_core::plan_with_credentials(
                        job,
                        options,
                        checksum.as_ref(),
                        &rar_parts,
                        secret,
                    ),
                }
            };
            let result = review_output(job, here, settings.collision, review);
            send(
                &sender,
                &ctx,
                Message::Planned(result.map(Box::new).map_err(|e| format!("{e:#}"))),
            );
        });
    }

    fn preview(&mut self, ctx: &egui::Context) {
        self.tree = None;
        self.reset_report();
        self.reset_progress();
        self.status = "Reading archive contents…".into();
        let archive = PathBuf::from(self.archive.trim());
        let rar_parts = self.rar_parts.clone();
        let password = Zeroizing::new(self.password.as_bytes().to_vec());
        self.spawn(ctx, move |sender, ctx| {
            let result = arcsafe_core::preview_with_credentials(
                &archive,
                &rar_parts,
                (!password.is_empty()).then_some(password.as_slice()),
            )
            .map(archive_tree::Tree::new)
            .map(Box::new)
            .map_err(|e| format!("{e:#}"));
            send(&sender, &ctx, Message::Previewed(result));
        });
    }

    fn source_checksum(&self) -> Option<arcsafe_core::SourceChecksum> {
        let checksum = self.source_checksum.trim();
        if checksum.is_empty() {
            None
        } else if checksum.len() == 64 && checksum.bytes().all(|b| b.is_ascii_hexdigit()) {
            Some(arcsafe_core::SourceChecksum::Sha256(checksum.to_owned()))
        } else {
            Some(arcsafe_core::SourceChecksum::File(PathBuf::from(checksum)))
        }
    }

    #[cfg(windows)]
    fn drag_controls(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, busy: bool) {
        let Some(tree) = &self.tree else { return };
        let lang = self.language;
        if !self.rar_parts.is_empty() {
            ui.weak(lang.text(
                "Use Extract for explicitly located RAR volumes.",
                "استخدم الاستخراج للأجزاء المحددة يدويًا.",
            ));
            return;
        }
        if let Some(prepared) = &self.prepared_drag {
            let response = ui
                .add_enabled(
                    !busy,
                    egui::Button::new(lang.text("Drag to Explorer", "اسحب إلى مستكشف ويندوز"))
                        .sense(egui::Sense::drag()),
                )
                .on_hover_cursor(egui::CursorIcon::Grab);
            if response.drag_started() {
                match prepared.drag() {
                    Ok(true) => self.status = "Selection copied.".into(),
                    Ok(false) => {}
                    Err(error) => self.status = format!("{error:#}"),
                }
            }
            return;
        }
        if ui
            .add_enabled(
                !busy && tree.has_selected_entries(),
                egui::Button::new(lang.text("Prepare selection to drag", "جهّز المحدد للسحب")),
            )
            .clicked()
            && let Some((preview, ordinals)) = tree.selection()
        {
            let archive = PathBuf::from(self.archive.trim());
            let mut options = self.settings.options(false);
            options.adaptive = false;
            let checksum = self.source_checksum();
            let password = Zeroizing::new(self.password.as_bytes().to_vec());
            self.status = "Preparing selection to drag…".into();
            self.spawn(ctx, move |sender, ctx| {
                let secret = (!password.is_empty()).then_some(password.as_slice());
                let result = drag::Prepared::extract(
                    archive,
                    preview,
                    ordinals,
                    secret,
                    options,
                    checksum.as_ref(),
                )
                .map_err(|error| format!("{error:#}"));
                send(&sender, &ctx, Message::DragPrepared(result));
            });
        }
    }

    fn integrity_setup(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        frame: &eframe::Frame,
        busy: bool,
    ) {
        let lang = self.language;
        appearance::panel(ui).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            heading(ui, lang, "Check archive integrity", "فحص سلامة الأرشيف");
            ui.add_enabled_ui(!busy, |ui| {
                if paths::field(
                    ui,
                    frame,
                    lang,
                    lang.text("Archive", "الأرشيف"),
                    &mut self.verify_archive,
                    Picker::Archive,
                ) {
                    self.integrity = None;
                    self.verify_rar_parts.clear();
                    self.verify_password.zeroize();
                    self.verify_remember_password = false;
                    self.status.clear();
                }
                #[cfg(windows)]
                if paths::is_rar(&self.verify_archive)
                    && paths::rar_parts(ui, frame, lang, &mut self.verify_rar_parts)
                {
                    self.integrity = None;
                    self.verify_password.zeroize();
                    self.verify_remember_password = false;
                    self.credential_feedback = None;
                }
                let archive_path = PathBuf::from(self.verify_archive.trim());
                if password_controls(
                    ui,
                    lang,
                    &mut self.verify_password,
                    &mut self.verify_remember_password,
                    (&archive_path, &self.verify_rar_parts, false),
                    &mut self.credential_feedback,
                ) {
                    self.integrity = None;
                }
                if ui
                    .add_enabled(
                        !self.verify_archive.trim().is_empty(),
                        appearance::primary(lang.text("Check integrity", "افحص السلامة")),
                    )
                    .clicked()
                {
                    let archive = PathBuf::from(self.verify_archive.trim());
                    let rar_parts = self.verify_rar_parts.clone();
                    let password = Zeroizing::new(self.verify_password.as_bytes().to_vec());
                    self.verify_password.zeroize();
                    let remember = std::mem::take(&mut self.verify_remember_password);
                    self.integrity = None;
                    self.status = "Checking archive integrity…".into();
                    self.spawn(ctx, move |sender, ctx| {
                        let secret = (!password.is_empty()).then_some(password.as_slice());
                        let report = arcsafe_core::check_integrity_with_rar_parts(
                            &archive, secret, &rar_parts,
                        );
                        if remember
                            && matches!(report, IntegrityReport::Healthy { .. })
                            && let Some(secret) = secret
                        {
                            send(
                                &sender,
                                &ctx,
                                Message::CredentialResult(
                                    arcsafe_core::save_password(&archive, &rar_parts, secret)
                                        .map_err(|e| format!("{e:#}")),
                                ),
                            );
                        }
                        send(&sender, &ctx, Message::Verified(report));
                    });
                }
            });
        });
    }

    fn integrity_review(&self, ui: &mut egui::Ui, busy: bool) {
        let lang = self.language;
        appearance::panel(ui).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            match &self.integrity {
                Some(IntegrityReport::Healthy { entries }) => {
                    ui.colored_label(
                        ui.visuals().hyperlink_color,
                        egui::RichText::new(lang.text("Healthy", "سليم"))
                            .strong()
                            .size(21.0),
                    );
                    metric(
                        ui,
                        lang.text("Verified entries", "الإدخالات التي تم التحقق منها"),
                        entries,
                    );
                }
                Some(IntegrityReport::Corrupt { reason }) => {
                    ui.colored_label(
                        ui.visuals().error_fg_color,
                        egui::RichText::new(lang.text("Corrupt", "تالف"))
                            .strong()
                            .size(21.0),
                    );
                    ui.label(locale::diagnostic(reason));
                }
                Some(IntegrityReport::Unverified { reason }) => {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        egui::RichText::new(lang.text("Could not verify", "تعذر التحقق"))
                            .strong()
                            .size(21.0),
                    );
                    ui.label(lang.status(reason));
                }
                None if busy && !self.status.is_empty() => {
                    ui.spinner();
                    ui.label(lang.status(&self.status));
                }
                None => {
                    ui.label(lang.text(
                        "Checks archive data in read-only mode.",
                        "يفحص بيانات الأرشيف في وضع القراءة فقط.",
                    ));
                }
            }
        });
    }

    fn load_recent(&mut self, ctx: &egui::Context) {
        let Some(dir) = self.recent_dir.clone() else {
            self.recent_error = Some("The local application data directory is unavailable.".into());
            return;
        };
        self.spawn(ctx, move |sender, ctx| {
            let result = recent::load(&dir).map_err(|e| format!("{e:#}"));
            send(&sender, &ctx, Message::LoadedRecent(result));
        });
    }

    fn lookup(&mut self, ctx: &egui::Context, recent: Option<recent::Operation>) {
        self.reset_report();
        self.reset_progress();
        self.status = "Checking journal…".into();
        let journal = recent.as_ref().map_or_else(
            || PathBuf::from(self.journal.trim()),
            |operation| operation.journal.clone(),
        );
        self.spawn(ctx, move |sender, ctx| {
            let result = arcsafe_core::journal_status(&journal).and_then(|status| {
                if let Some(operation) = &recent {
                    anyhow::ensure!(
                        operation.matches(&status),
                        "The journal does not match this recent extraction"
                    );
                    if status.mode == Mode::MaxSpace {
                        arcsafe_core::verified_checkpoint(&status.journal)?;
                    }
                }
                Ok(status)
            });
            send(
                &sender,
                &ctx,
                Message::FoundJournal(result.map_err(|e| format!("{e:#}")), recent.is_some()),
            );
        });
    }

    fn spawn(
        &mut self,
        ctx: &egui::Context,
        work: impl FnOnce(Sender<Message>, egui::Context) + Send + 'static,
    ) {
        let (sender, receiver) = mpsc::channel();
        let ctx = ctx.clone();
        self.messages = Some(receiver);
        thread::spawn(move || work(sender, ctx));
    }

    fn confirmation(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let lang = self.language;
        let can_start = self
            .preflight
            .as_ref()
            .is_some_and(|report| report.can_start());
        let can_resume = self.recovery.as_ref().is_some_and(|status| !status.done);
        if !can_start && !can_resume {
            return;
        }
        let mode = self
            .recovery
            .as_ref()
            .map_or(self.mode, |status| status.mode);
        let replaces_files = self
            .recovery
            .as_ref()
            .is_some_and(|status| status.replaces_files)
            || self
                .preflight
                .as_ref()
                .is_some_and(|report| report.replaces_files());
        if let Some(status) = &self.recovery
            && (status.encrypted || mode == Mode::Safe)
        {
            password_controls(
                ui,
                lang,
                &mut self.password,
                &mut self.remember_password,
                (&status.journal, &[], true),
                &mut self.credential_feedback,
            );
        }
        if mode == Mode::Safe {
            if replaces_files {
                ui.checkbox(
                    &mut self.checked,
                    lang.text(
                        "I confirm replacement of the existing files identified by the check",
                        "أؤكد استبدال الملفات الموجودة التي حددها الفحص",
                    ),
                );
            }
        } else {
            ui.colored_label(ui.visuals().warn_fg_color, lang.text(SOLE_COPY_WARNING, "سيحرر البرنامج بيانات الأرشيف الأصلي نهائيا.\nلا يمكن استرجاع الأرشيف إن كان نسختك الوحيدة."));
            if self
                .recovery
                .as_ref()
                .is_some_and(|status| status.deletes_consumed_parts)
            {
                ui.colored_label(ui.visuals().warn_fg_color, split_delete_warning(lang));
            }
            ui.checkbox(
                &mut self.checked,
                lang.text(
                    "I confirm permanent release of original archive data",
                    "أؤكد تحرير بيانات الأرشيف الأصلي نهائيًا",
                ),
            );
        }
        let confirmed = (mode == Mode::Safe && !replaces_files) || self.checked;
        let extract_label = if self
            .preflight
            .as_ref()
            .is_some_and(|report| report.is_selective())
        {
            lang.text("Extract selected", "استخرج المحدد")
        } else {
            lang.text("Extract", "استخراج")
        };
        ui.horizontal(|ui| {
            if can_start
                && ui
                    .add_enabled(confirmed, appearance::primary(extract_label))
                    .clicked()
            {
                self.start(ctx, false);
            }
            if can_resume
                && ui
                    .add_enabled(
                        confirmed,
                        appearance::primary(lang.text("Resume extraction", "استأنف الاستخراج")),
                    )
                    .clicked()
            {
                self.start(ctx, true);
            }
            if let Some(status) = self.recovery.as_ref().filter(|status| !status.done)
                && ui
                    .button(lang.text("Clean partial payload", "نظف الملفات المؤقتة"))
                    .clicked()
            {
                self.status = "Checking the checkpoint and cleaning staging…".into();
                let journal = status.journal.clone();
                self.spawn(ctx, move |sender, ctx| {
                    let result = arcsafe_core::clean(&journal)
                        .and_then(|_| arcsafe_core::journal_status(&journal));
                    send(
                        &sender,
                        &ctx,
                        Message::FoundJournal(result.map_err(|e| format!("{e:#}")), false),
                    );
                });
            }
        });
    }

    fn start(&mut self, ctx: &egui::Context, resume: bool) {
        let resume_status = resume.then(|| self.recovery.clone()).flatten();
        let operation = if let Some(status) = &resume_status {
            Some(recent::Operation {
                journal: status.journal.clone(),
                archive: status.archive.clone(),
                output: status.output.clone(),
                mode: status.mode,
            })
        } else {
            self.preflight.as_ref().map(|report| recent::Operation {
                journal: report.journal.clone(),
                archive: report.archive.clone(),
                output: report.output.clone(),
                mode: report.mode,
            })
        };
        let Some(mut operation) = operation else {
            return;
        };
        let recent_dir = self.recent_dir.clone();
        let reviewed = self.preflight.take();
        let confirmed = self.checked;
        self.checked = false;
        let password = Zeroizing::new(self.password.as_bytes().to_vec());
        self.password.zeroize();
        let remember = std::mem::take(&mut self.remember_password);
        let control = Arc::new(AtomicU8::new(0));
        self.control = Some(Arc::clone(&control));
        self.reset_progress();
        self.space_report = if let Some(status) = &resume_status {
            status.max_space_report()
        } else {
            reviewed
                .as_ref()
                .filter(|report| report.mode == Mode::MaxSpace)
                .map(|report| MaxSpaceReport {
                    estimate: Some(report.space_estimate()),
                    logical_released_bytes: 0,
                    allocated_released_bytes: None,
                })
        };
        self.status = "Validating the source and journal…".into();
        self.spawn(ctx, move |sender, ctx| {
            let mut buffered = 0u64;
            let mut last = Instant::now();
            let mut journal_opened = false;
            let mut history_update = Ok(());
            let observe = |event| {
                if let Event::Journal(path) = &event {
                    operation.journal.clone_from(path);
                    journal_opened = true;
                    if let Some(dir) = &recent_dir {
                        history_update = recent::remember(dir, &operation);
                    }
                }
                if matches!(event, Event::Finished) {
                    send(&sender, &ctx, Message::Progress(event));
                    return Ok(());
                }
                if let Event::Written(n) = event {
                    buffered += n;
                }
                if buffered != 0
                    && (!matches!(event, Event::Written(_))
                        || last.elapsed() > Duration::from_millis(100))
                {
                    send(
                        &sender,
                        &ctx,
                        Message::Progress(Event::Written(std::mem::take(&mut buffered))),
                    );
                    last = Instant::now();
                }
                if !matches!(event, Event::Written(_)) {
                    send(&sender, &ctx, Message::Progress(event));
                }
                loop {
                    match control.load(Ordering::Relaxed) {
                        1 => thread::sleep(Duration::from_millis(50)),
                        2 => anyhow::bail!(STOPPED_MESSAGE),
                        _ => return Ok(()),
                    }
                }
            };
            let secret = (!password.is_empty()).then_some(password.as_slice());
            let result = if let Some(status) = &resume_status {
                arcsafe_core::resume_checked(&status.journal, status, confirmed, secret, observe)
            } else if let Some(reviewed) = reviewed {
                let job = Request {
                    archive: reviewed.archive.clone(),
                    output: reviewed.output.clone(),
                    journal: Some(reviewed.journal.clone()),
                    mode: reviewed.mode,
                };
                arcsafe_core::extract_checked(&job, &reviewed, confirmed, secret, observe)
            } else {
                Err(anyhow::anyhow!("Run preflight before extracting"))
            };
            if result.is_ok()
                && remember
                && let Some(secret) = secret
            {
                let saved = arcsafe_core::save_journal_password(&operation.journal, secret);
                send(
                    &sender,
                    &ctx,
                    Message::CredentialResult(saved.map_err(|e| format!("{e:#}"))),
                );
            }
            if let Some(dir) = &recent_dir
                && (journal_opened || (resume_status.is_some() && result.is_ok()))
            {
                let history = history_update
                    .and_then(|()| {
                        if result.is_ok() {
                            recent::forget(dir, &operation)?;
                        }
                        recent::load(dir)
                    })
                    .map_err(|e| format!("{e:#}"));
                send(&sender, &ctx, Message::UpdatedRecent(history));
            }
            send(
                &sender,
                &ctx,
                Message::Stopped(result.map(|()| operation.output).map_err(|e| {
                    let detail = if e.chain().any(|cause| cause.to_string() == STOPPED_MESSAGE) {
                        STOPPED_MESSAGE.into()
                    } else {
                        format!("{e:#}")
                    };
                    JobFailure {
                        detail,
                        kind: e.downcast_ref::<Refusal>().map(|refusal| refusal.kind),
                    }
                })),
            );
        });
    }

    fn receive(&mut self, ctx: &egui::Context) {
        if let Some(receiver) = &self.messages {
            let mut messages = Vec::new();
            loop {
                match receiver.try_recv() {
                    Ok(message) => messages.push(message),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        if !messages.iter().any(|m| {
                            !matches!(
                                m,
                                Message::Progress(_)
                                    | Message::UpdatedRecent(_)
                                    | Message::CredentialResult(_)
                            )
                        }) {
                            messages.push(Message::Stopped(Err(JobFailure {
                                detail: "The worker exited. Check the journal before continuing."
                                    .into(),
                                kind: None,
                            })));
                        }
                        break;
                    }
                }
            }
            for message in messages {
                match message {
                    Message::CredentialResult(result) => {
                        let lang = self.language;
                        self.credential_feedback = Some(match result {
                            Ok(()) => lang
                                .text(
                                    "Password saved in Windows Credential Manager",
                                    "تم حفظ كلمة المرور في مخزن بيانات اعتماد ويندوز",
                                )
                                .to_string(),
                            Err(error) => error,
                        });
                    }
                    Message::Verified(report) => {
                        self.messages = None;
                        self.status.clear();
                        self.integrity = Some(report);
                    }
                    Message::Previewed(result) => {
                        self.messages = None;
                        self.status.clear();
                        match result {
                            Ok(tree) => self.tree = Some(tree),
                            Err(error) => self.status = error,
                        }
                    }
                    #[cfg(windows)]
                    Message::DragPrepared(result) => {
                        self.messages = None;
                        match result {
                            Ok(prepared) => {
                                self.prepared_drag = Some(prepared);
                                self.status.clear();
                            }
                            Err(error) => self.status = error,
                        }
                    }
                    Message::Planned(result) => {
                        self.messages = None;
                        self.status.clear();
                        let auto_extract = std::mem::take(&mut self.auto_extract);
                        match result {
                            Ok(report) => {
                                let start = auto_extract
                                    && report.mode == Mode::Safe
                                    && report.can_start()
                                    && !report.replaces_files()
                                    && report.inspection.encrypted != Some(true);
                                if report.journal.exists() {
                                    self.journal =
                                        paths::display_path(&report.journal).display().to_string();
                                }
                                self.preflight = Some(report);
                                if start {
                                    self.start(ctx, false);
                                }
                            }
                            Err(detail) if self.mode == Mode::MaxSpace => {
                                self.max_space_failure = Some(JobFailure { detail, kind: None });
                            }
                            Err(e) => self.status = e,
                        }
                    }
                    Message::FoundJournal(result, from_recent) => {
                        self.messages = None;
                        self.recovery = None;
                        self.status.clear();
                        match result {
                            Ok(status) => {
                                if status.done {
                                    self.recent.retain(|op| {
                                        op.journal != status.journal || !op.matches(&status)
                                    });
                                }
                                let quick_resume = from_recent
                                    && status.mode == Mode::Safe
                                    && !status.done
                                    && !status.replaces_files
                                    && !status.encrypted;
                                self.recovery = Some(status);
                                if quick_resume {
                                    self.start(ctx, true);
                                }
                            }
                            Err(e) => self.status = e,
                        }
                    }
                    Message::LoadedRecent(result) => {
                        self.messages = None;
                        self.set_recent(result);
                    }
                    Message::UpdatedRecent(result) => self.set_recent(result),
                    Message::Progress(event) => match event {
                        Event::Verifying => self.status = "Verifying archive checksums…".into(),
                        Event::Verified => {
                            self.status = "Validating the source and journal…".into()
                        }
                        Event::WaitingForSpace { .. } => {
                            self.status = "Waiting for disk space…".into()
                        }
                        Event::AdaptiveBatch { .. } => self.status = "Extracting…".into(),
                        Event::SpaceAvailable => {
                            self.status = "Validating the source and journal…".into()
                        }
                        Event::Journal(path) => {
                            self.journal = paths::display_path(&path).display().to_string();
                            self.status = "Extracting…".into();
                        }
                        Event::File {
                            path,
                            bytes,
                            index,
                            total,
                        } => {
                            self.current = path;
                            self.files = (index - 1, total);
                            self.bytes = (0, bytes);
                            self.last_progress = Some(Instant::now());
                        }
                        Event::Written(n) => {
                            self.bytes.0 += n;
                            if let Some(previous) = self.last_progress.replace(Instant::now()) {
                                let latest = n as f64 / previous.elapsed().as_secs_f64().max(0.001);
                                self.speed = if self.speed == 0.0 {
                                    latest
                                } else {
                                    self.speed * 0.7 + latest * 0.3
                                };
                            }
                        }
                        Event::Published(name) => {
                            if self.log.len() >= 200 {
                                self.log.pop_front();
                            }
                            self.log.push_back(name);
                            self.files.0 = (self.files.0 + 1).min(self.files.1);
                        }
                        Event::SpaceReport(report) => self.space_report = Some(report),
                        Event::Released {
                            total, allocated, ..
                        } => {
                            if let Some(report) = &mut self.space_report {
                                report.logical_released_bytes = total;
                                report.allocated_released_bytes = allocated;
                            }
                        }
                        Event::Finished | Event::DecodingBatch(_) => {}
                    },
                    Message::Stopped(result) => {
                        self.messages = None;
                        self.control = None;
                        self.status = match result {
                            Ok(output) => {
                                self.reset_report();
                                self.completed_output = Some(output);
                                "Extraction complete".into()
                            }
                            Err(error)
                                if self.space_report.is_some()
                                    && error.detail != STOPPED_MESSAGE =>
                            {
                                self.max_space_failure = Some(error);
                                String::new()
                            }
                            Err(error) => error.detail,
                        };
                    }
                }
            }
        }
    }

    fn set_recent(&mut self, result: Result<Vec<recent::Operation>, String>) {
        match result {
            Ok(operations) => {
                self.recent = operations;
                self.recent_error = None;
            }
            Err(error) => self.recent_error = Some(error),
        }
    }

    fn progress(&mut self, ui: &mut egui::Ui) {
        let lang = self.language;
        if !self.status.is_empty() {
            ui.label(lang.status(&self.status));
        }
        if let Some(error) = &self.max_space_failure {
            space::refusal(ui, lang, error.kind, &error.detail);
        }
        if let Some(report) = self.space_report {
            ui.separator();
            space::report(ui, lang, report.estimate, Some(report));
        }
        if let Some(folder) = &self.completed_output {
            ui.label(locale::diagnostic(
                &paths::display_path(folder).to_string_lossy(),
            ));
            if ui
                .button(lang.text("Open output folder", "افتح مجلد الإخراج"))
                .clicked()
            {
                self.open_output_error = paths::open_output(folder).err().map(|e| format!("{e:#}"));
            }
        }
        if let Some(error) = &self.open_output_error {
            ui.colored_label(
                ui.visuals().error_fg_color,
                lang.text("Could not open the output folder", "تعذر فتح مجلد الإخراج"),
            );
            ui.label(error);
        }
        if let Some(control) = &self.control {
            ui.horizontal(|ui| {
                let state = control.load(Ordering::Relaxed);
                if ui
                    .add_enabled(
                        state != 2,
                        egui::Button::new(if state == 1 {
                            lang.text("Continue", "متابعة")
                        } else {
                            lang.text("Pause", "إيقاف مؤقت")
                        }),
                    )
                    .clicked()
                {
                    control.store(u8::from(state == 0), Ordering::Relaxed);
                }
                if ui
                    .add_enabled(
                        state != 2,
                        egui::Button::new(lang.text("Cancel safely", "إلغاء بأمان")),
                    )
                    .clicked()
                {
                    control.store(2, Ordering::Relaxed);
                    self.status = "Stopping at the next checkpoint…".into();
                }
            });
        }
        if self.completed_output.is_some() && self.settings.close_progress {
            return;
        }
        if self.files.1 != 0 {
            ui.separator();
            ui.add(
                egui::ProgressBar::new(self.files.0 as f32 / self.files.1 as f32)
                    .text(format!("{} / {}", self.files.0, self.files.1)),
            );
            ui.horizontal_wrapped(|ui| {
                ui.label(locale::diagnostic(&self.current));
                ui.label(format!(
                    "{} / {}  ·  {}/s",
                    bytes(self.bytes.0),
                    bytes(self.bytes.1),
                    bytes(self.speed as u64)
                ));
            });
        }
        if !self.log.is_empty() {
            ui.collapsing(lang.text("Activity log", "سجل النشاط"), |ui| {
                egui::ScrollArea::vertical()
                    .max_height(190.0)
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        for line in &self.log {
                            metric(
                                ui,
                                lang.text("Verified and published", "تم التحقق والنشر"),
                                locale::diagnostic(line),
                            );
                        }
                    });
            });
        }
    }
}

fn send(sender: &Sender<Message>, ctx: &egui::Context, message: Message) {
    if sender.send(message).is_ok() {
        ctx.request_repaint();
    }
}
fn default_output(path: &Path) -> String {
    let Some(name) = path.file_name() else {
        return String::new();
    };
    let mut name = name.to_os_string();
    name.push(".extracted");
    path.with_file_name(name).display().to_string()
}

fn review_output(
    mut request: Request,
    here: bool,
    collision: Collision,
    review: impl Fn(&Request, bool) -> anyhow::Result<Preflight>,
) -> anyhow::Result<Preflight> {
    let report = review(&request, here)?;
    let conflict = report.refusal_kind == Some(RefusalKind::OutputExists)
        || (here
            && report.refusal_kind == Some(RefusalKind::JournalExists)
            && arcsafe_core::journal_status(&report.journal).is_ok_and(|status| status.done));
    if collision != Collision::NewFolder || !conflict {
        return Ok(report);
    }
    let base = if here {
        request.journal = None;
        PathBuf::from(default_output(&report.archive))
    } else {
        report.output
    };
    let name = base
        .file_name()
        .ok_or_else(|| anyhow::anyhow!("Missing output name"))?;
    for number in if here { 1..=1000 } else { 2..=1000 } {
        let mut leaf = name.to_os_string();
        if number > 1 {
            leaf.push(format!(" ({number})"));
        }
        request.output = base.with_file_name(leaf);
        let journal_is_available =
            request.journal.is_some() || path_available(&arcsafe_core::journal_path(&request)?)?;
        if path_available(&request.output)? && journal_is_available {
            return review(&request, false);
        }
    }
    anyhow::bail!("No new output folder name is available")
}

fn path_available(path: &Path) -> std::io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error),
    }
}

fn heading(ui: &mut egui::Ui, lang: Language, en: &str, ar: &str) {
    let align = if lang.arabic() {
        egui::Align::Max
    } else {
        egui::Align::Min
    };
    ui.with_layout(egui::Layout::top_down(align), |ui| {
        ui.label(egui::RichText::new(lang.text(en, ar)).strong().size(21.0));
    });
}

fn metric(ui: &mut egui::Ui, label: impl Into<egui::WidgetText>, value: impl std::fmt::Display) {
    ui.horizontal_wrapped(|ui| {
        ui.label(label.into());
        ui.label(egui::RichText::new(value.to_string()).monospace().strong());
    });
}
fn bytes(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    if bytes < 1024 * 1024 {
        return format!("{:.1} KiB", bytes as f64 / 1024.0);
    }
    if bytes < 1024 * 1024 * 1024 {
        return format!("{:.1} MiB", bytes as f64 / 1024.0 / 1024.0);
    }
    format!("{:.2} GiB", bytes as f64 / 1024.0 / 1024.0 / 1024.0)
}
fn report_ui(ui: &mut egui::Ui, lang: Language, report: &Preflight) {
    if report.checked_source_count() > 0 {
        ui.label(lang.text("Source checksums verified", "تم التحقق من بصمات المصدر"));
    }
    ui.separator();
    ui.label(egui::RichText::new(lang.text("Preflight", "نتيجة الفحص")).strong());
    metric(
        ui,
        lang.text("Destination", "الوجهة"),
        locale::diagnostic(&paths::display_path(&report.output).to_string_lossy()),
    );
    if let Some(count) = report.inspection.volume_count {
        metric(ui, lang.text("Archive parts", "أجزاء الأرشيف"), count);
    }
    metric(
        ui,
        if report.is_selective() {
            lang.text("Selected entries", "الإدخالات المحددة")
        } else {
            lang.text("Entries", "الملفات")
        },
        format!(
            "{} · {} · {}",
            report.inspection.format,
            report.mode,
            report.entry_count()
        ),
    );
    metric(
        ui,
        lang.text("Archive", "حجم الأرشيف"),
        bytes(report.original_bytes),
    );
    metric(
        ui,
        lang.text("Output", "حجم الإخراج"),
        bytes(report.output_bytes),
    );
    metric(
        ui,
        lang.text("Source filesystem", "نظام ملفات المصدر"),
        &report.source_filesystem.name,
    );
    metric(
        ui,
        lang.text("Output filesystem", "نظام ملفات الإخراج"),
        &report.output_filesystem.name,
    );
    if let Some(limit) = report.output_filesystem.max_file_bytes {
        metric(
            ui,
            lang.text("Maximum file size", "الحد الأقصى لحجم الملف"),
            bytes(limit),
        );
    }
    if report.mode == Mode::MaxSpace {
        let release = if report.source_filesystem.hole_punching {
            lang.text("Truncation and hole punching", "القص والتحرير الداخلي")
        } else if report.source_filesystem.truncation {
            lang.text("Truncation", "القص")
        } else {
            lang.text("Safe only", "Safe فقط")
        };
        metric(
            ui,
            lang.text("Qualified release methods", "طرق التحرير المؤهلة"),
            release,
        );
    }
    if report.keep_free_bytes() != 0 {
        metric(
            ui,
            lang.text("Keep free", "المساحة الحرة المحجوزة"),
            bytes(report.keep_free_bytes()),
        );
    }
    if report.skipped_count() != 0 {
        metric(
            ui,
            lang.text("Existing files to skip", "ملفات موجودة ستُتخطى"),
            report.skipped_count(),
        );
    }
    if report.replaces_files() {
        metric(
            ui,
            lang.text("Existing files to replace", "ملفات موجودة ستُستبدل"),
            report.replacement_count(),
        );
    }
    if report.mode == Mode::MaxSpace {
        if let Some(reason) = &report.refusal {
            space::refusal(ui, lang, report.refusal_kind, reason);
        }
        ui.separator();
        space::report(ui, lang, Some(report.space_estimate()), None);
    } else {
        metric(
            ui,
            lang.text("Free on volume", "المساحة المتاحة"),
            bytes(report.free_bytes),
        );
        if let Some(peak) = report.peak_extra_bytes {
            metric(
                ui,
                lang.text("Peak extra space", "المساحة الإضافية المطلوبة"),
                bytes(peak),
            );
        }
    }
    for warning in &report.warnings {
        let text = if warning == SOLE_COPY_WARNING {
            lang.text(warning, "سيحرر البرنامج بيانات الأرشيف الأصلي نهائيا.")
        } else if warning == SPLIT_DELETE_WARNING {
            split_delete_warning(lang)
        } else if warning
            == "The estimate gives no credit for released blocks on this filesystem or allocation layout."
        {
            lang.text(warning, "حُسبت المساحة المطلوبة دون خصم مساحة من قص الأرشيف.")
        } else {
            std::borrow::Cow::Borrowed(warning.as_str())
        };
        ui.colored_label(ui.visuals().warn_fg_color, text);
    }
    if let Some(reason) = &report.refusal {
        if report.mode == Mode::Safe {
            ui.colored_label(
                ui.visuals().error_fg_color,
                lang.text("Preflight refused", "لم يجتز الأرشيف الفحص"),
            );
            let label = match report.refusal_kind {
                Some(RefusalKind::OutputExists) => Some(lang.text(
                    "An output path is already in use.",
                    "أحد مسارات الإخراج مستخدم بالفعل.",
                )),
                Some(RefusalKind::JournalExists) => Some(lang.text(
                    "There is already a journal for this operation. Open it from Resume.",
                    "يوجد سجل لهذه العملية. افتحه من تبويب الاستئناف.",
                )),
                Some(RefusalKind::FileSizeLimit) => Some(lang.text(
                    "A file exceeds the filesystem's maximum file size.",
                    "يتجاوز أحد الملفات الحد الأقصى للحجم في نظام الملفات.",
                )),
                Some(RefusalKind::OutputSpace { .. } | RefusalKind::JournalSpace { .. }) => {
                    space::refusal(ui, lang, report.refusal_kind, reason);
                    if report.can_start() {
                        ui.label(lang.text(
                            "Extraction will wait until space is available.",
                            "سينتظر الاستخراج حتى تتوفر مساحة كافية.",
                        ));
                    }
                    None
                }
                _ => None,
            };
            if let Some(label) = label {
                ui.label(label);
            }
            if !matches!(
                report.refusal_kind,
                Some(RefusalKind::OutputSpace { .. } | RefusalKind::JournalSpace { .. })
            ) {
                ui.label(locale::diagnostic(reason));
            }
        } else if report.inspection.safe_refusal.is_none()
            && !matches!(
                report.refusal_kind,
                Some(RefusalKind::OutputSpace { .. } | RefusalKind::JournalSpace { .. })
            )
        {
            ui.label(lang.text(
                "Choose Safe and check again.",
                "اختر الوضع الآمن وأعد الفحص.",
            ));
        }
    } else {
        let status = if report.mode == Mode::MaxSpace {
            lang.text(
                "Accepted: verified cut layout and supported filesystem.",
                "جاهز للقص بعد التحقق من الأرشيف ونظام الملفات.",
            )
        } else {
            lang.text(
                "Accepted: read-only source.",
                "جاهز. سيبقى المصدر للقراءة فقط.",
            )
        };
        ui.colored_label(ui.visuals().hyperlink_color, status);
    }
}

fn split_delete_warning(lang: Language) -> std::borrow::Cow<'static, str> {
    lang.text(
        SPLIT_DELETE_WARNING,
        "يحذف Max-Space الأجزاء المستهلكة بعد تسجيل القص. يحتفظ بالجزء الأول ويقصّه.",
    )
}

fn password_controls(
    ui: &mut egui::Ui,
    lang: Language,
    password: &mut Zeroizing<String>,
    remember: &mut bool,
    location: (&Path, &[PathBuf], bool),
    feedback: &mut Option<String>,
) -> bool {
    ui.label(lang.text("Archive password (optional)", "كلمة مرور الأرشيف (اختيارية)"));
    let changed = ui
        .add(
            egui::TextEdit::singleline(&mut **password)
                .password(true)
                .desired_width(f32::INFINITY),
        )
        .changed();
    #[cfg(windows)]
    {
        let mut loaded = false;
        let (path, parts, journal) = location;
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    !path.as_os_str().is_empty(),
                    egui::Button::new(
                        lang.text("Use saved password", "استخدم كلمة المرور المحفوظة"),
                    ),
                )
                .clicked()
            {
                let result = if journal {
                    arcsafe_core::load_journal_password(path)
                } else {
                    arcsafe_core::load_password(path, parts)
                };
                *feedback = Some(match result {
                    Ok(Some(bytes)) => {
                        let bytes = Zeroizing::new(bytes);
                        match std::str::from_utf8(&bytes) {
                            Ok(text) => {
                                password.zeroize();
                                password.push_str(text);
                                loaded = true;
                                lang.text("Saved password loaded", "تم تحميل كلمة المرور المحفوظة")
                                    .to_string()
                            }
                            Err(_) => lang
                                .text(
                                    "Saved password is not UTF-8",
                                    "كلمة المرور المحفوظة ليست UTF-8",
                                )
                                .to_string(),
                        }
                    }
                    Ok(None) => lang
                        .text(
                            "No saved password for this archive",
                            "لا توجد كلمة مرور محفوظة لهذا الأرشيف",
                        )
                        .to_string(),
                    Err(error) => format!("{error:#}"),
                });
            }
            if ui
                .add_enabled(
                    !path.as_os_str().is_empty(),
                    egui::Button::new(
                        lang.text("Forget saved password", "احذف كلمة المرور المحفوظة"),
                    ),
                )
                .clicked()
            {
                let result = if journal {
                    arcsafe_core::forget_journal_password(path)
                } else {
                    arcsafe_core::forget_password(path, parts)
                };
                *feedback = Some(match result {
                    Ok(()) => lang
                        .text("Saved password removed", "تم حذف كلمة المرور المحفوظة")
                        .to_string(),
                    Err(error) => format!("{error:#}"),
                });
                *remember = false;
            }
        });
        if !password.is_empty() {
            ui.checkbox(
                remember,
                lang.text("Save password after success", "احفظ كلمة المرور بعد النجاح"),
            );
        } else {
            *remember = false;
        }
        if let Some(message) = feedback {
            ui.weak(message.as_str());
        }
        changed || loaded
    }
    #[cfg(not(windows))]
    {
        let _ = (remember, location, feedback);
        changed
    }
}
