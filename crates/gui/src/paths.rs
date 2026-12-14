use crate::locale::Language;
use std::path::Path;

#[derive(Clone, Copy)]
pub enum Picker {
    Archive,
    Output,
    ExistingOutput,
    OpenJournal,
    SaveJournal,
}

pub fn field(
    ui: &mut eframe::egui::Ui,
    frame: &eframe::Frame,
    language: Language,
    label: impl Into<eframe::egui::WidgetText>,
    value: &mut String,
    picker: Picker,
) -> bool {
    ui.label(label);
    #[cfg(windows)]
    {
        let (changed, browse) = ui
            .horizontal(|ui| {
                ui.with_layout(
                    eframe::egui::Layout::right_to_left(eframe::egui::Align::Center),
                    |ui| {
                        let browse = ui.button(language.text("Browse…", "استعراض…")).clicked();
                        let changed = crate::text_input::field(ui, value, "").changed();
                        (changed, browse)
                    },
                )
                .inner
            })
            .inner;
        if browse
            && let Some(path) = pick(frame, language, value, picker)
            && let Some(path) = path.to_str()
            && path != value
        {
            *value = path.to_owned();
            return true;
        }
        changed
    }
    #[cfg(not(windows))]
    {
        let _ = (frame, language, picker);
        crate::text_input::field(ui, value, "").changed()
    }
}

#[cfg(windows)]
fn pick(
    frame: &eframe::Frame,
    language: Language,
    value: &str,
    picker: Picker,
) -> Option<std::path::PathBuf> {
    let existing = Path::new(value.trim());
    let (en, ar) = match picker {
        Picker::Archive => ("Choose an archive", "اختر الأرشيف"),
        Picker::Output => (
            "Choose a parent folder for extraction",
            "اختر المجلد الذي سيحتوي مجلد الإخراج",
        ),
        Picker::ExistingOutput => ("Choose an output folder", "اختر مجلد الإخراج"),
        Picker::OpenJournal => ("Open an ArcSafe journal", "افتح سجل الاستئناف"),
        Picker::SaveJournal => (
            "Choose a new journal path",
            "اختر مسارا جديدا لسجل الاستئناف",
        ),
    };
    // Windows shapes native dialog text. Pass it the logical Arabic string.
    let mut dialog = rfd::FileDialog::new()
        .set_parent(frame)
        .set_title(if language.arabic() { ar } else { en });
    if matches!(picker, Picker::ExistingOutput) && existing.is_dir() {
        dialog = dialog.set_directory(existing);
    } else if let Some(parent) = existing.parent().filter(|p| p.is_dir()) {
        dialog = dialog.set_directory(parent);
    }
    match picker {
        Picker::Archive => dialog.pick_file(),
        Picker::ExistingOutput => dialog.pick_folder(),
        Picker::Output => {
            // The engine requires a new output directory. The picker selects
            // its existing parent and keeps the proposed leaf name.
            let leaf = existing.file_name().unwrap_or_else(|| "unpacked".as_ref());
            dialog.pick_folder().map(|parent| parent.join(leaf))
        }
        Picker::OpenJournal => dialog
            .add_filter("ArcSafe journal", &["arcsafe-journal", "journal"])
            .add_filter("All files", &["*"])
            .pick_file(),
        Picker::SaveJournal => dialog
            .set_file_name(
                existing
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("extraction.arcsafe-journal"),
            )
            .save_file(),
    }
}

#[cfg(windows)]
pub fn pick_output(
    frame: &eframe::Frame,
    language: Language,
    value: &str,
) -> Option<std::path::PathBuf> {
    pick(frame, language, value, Picker::Output)
}

pub fn open_output(path: &Path) -> anyhow::Result<()> {
    anyhow::ensure!(path.is_dir(), "{}", path.display());
    open::that_detached(display_path(path))?;
    Ok(())
}

pub fn display_path(path: &Path) -> &Path {
    #[cfg(windows)]
    return dunce::simplified(path);
    #[cfg(not(windows))]
    path
}
