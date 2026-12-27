use crate::locale::Language;
use std::path::Path;

#[derive(Clone, Copy)]
pub enum Picker {
    Archive,
    Output,
    ExistingOutput,
    OpenJournal,
    Checksum,
    SaveJournal,
    SaveArchive,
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
    input(ui, frame, language, value, picker)
}

pub fn input(
    ui: &mut eframe::egui::Ui,
    frame: &eframe::Frame,
    language: Language,
    value: &mut String,
    picker: Picker,
) -> bool {
    #[cfg(windows)]
    {
        let (changed, browse) = browse_row(ui, language, value);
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
pub fn browse_row(
    ui: &mut eframe::egui::Ui,
    language: Language,
    value: &mut String,
) -> (bool, bool) {
    ui.horizontal(|ui| {
        ui.with_layout(language.opposite_row(), |ui| {
            let browse = ui.button(language.text("Browse…", "استعراض…")).clicked();
            let changed = crate::text_input::field(ui, value, "").changed();
            (changed, browse)
        })
        .inner
    })
    .inner
}

#[cfg(windows)]
pub fn pick_archives(
    frame: &eframe::Frame,
    language: Language,
    current: &Path,
) -> Option<Vec<std::path::PathBuf>> {
    let mut dialog = rfd::FileDialog::new()
        .set_parent(frame)
        .set_title(language.logical("Choose one or more archives", "اختر أرشيفًا واحدًا أو أكثر"));
    if let Some(parent) = current.parent().filter(|p| p.is_dir()) {
        dialog = dialog.set_directory(parent);
    }
    dialog.pick_files()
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
        Picker::SaveArchive => ("Choose a new archive path", "اختر مسار الأرشيف الجديد"),
        Picker::Checksum => ("Choose a checksum file", "اختر ملف البصمات"),
        Picker::Output => (
            "Choose where to create the output folder",
            "اختر مكان إنشاء مجلد الإخراج",
        ),
        Picker::ExistingOutput => ("Choose an output folder", "اختر مجلد الإخراج"),
        Picker::OpenJournal => ("Open an ArcSafe journal", "افتح سجل الاستئناف"),
        Picker::SaveJournal => (
            "Choose a new journal path",
            "اختر مسارًا جديدًا لسجل الاستئناف",
        ),
    };
    // Windows shapes native dialog text. Pass it the logical Arabic string.
    let mut dialog = rfd::FileDialog::new()
        .set_parent(frame)
        .set_title(language.logical(en, ar));
    if matches!(picker, Picker::ExistingOutput) && existing.is_dir() {
        dialog = dialog.set_directory(existing);
    } else if let Some(parent) = existing.parent().filter(|p| p.is_dir()) {
        dialog = dialog.set_directory(parent);
    }
    match picker {
        Picker::Archive => dialog.pick_file(),
        Picker::Checksum => dialog
            .add_filter(
                language.logical("Checksum files", "ملفات بصمات التحقق"),
                &["sfv", "sha256", "txt"],
            )
            .add_filter(language.logical("All files", "جميع الملفات"), &["*"])
            .pick_file(),
        Picker::ExistingOutput => dialog.pick_folder(),
        Picker::Output => {
            // The engine requires a new output directory. The picker selects
            // its existing parent and keeps the proposed leaf name.
            let leaf = existing.file_name().unwrap_or_else(|| "unpacked".as_ref());
            dialog.pick_folder().map(|parent| parent.join(leaf))
        }
        Picker::OpenJournal => dialog
            .add_filter(
                language.logical("ArcSafe journal", "سجل استئناف ArcSafe"),
                &["arcsafe-journal", "journal"],
            )
            .add_filter(language.logical("All files", "جميع الملفات"), &["*"])
            .pick_file(),
        Picker::SaveJournal => dialog
            .set_file_name(
                existing
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("extraction.arcsafe-journal"),
            )
            .save_file(),
        Picker::SaveArchive => dialog
            .set_file_name(
                existing
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("archive.zip"),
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

pub fn is_rar(value: &str) -> bool {
    let name = value.to_ascii_lowercase();
    name.ends_with(".rar")
        || name.rsplit_once('.').is_some_and(|(_, suffix)| {
            suffix.len() == 3
                && suffix.starts_with('r')
                && suffix.as_bytes()[1..].iter().all(u8::is_ascii_digit)
        })
}

#[cfg(windows)]
pub fn rar_parts(
    ui: &mut eframe::egui::Ui,
    frame: &eframe::Frame,
    lang: Language,
    parts: &mut Vec<std::path::PathBuf>,
) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        if ui
            .button(lang.text("Add RAR volumes", "أضف أجزاء RAR"))
            .clicked()
            && let Some(selected) = rfd::FileDialog::new()
                .set_parent(frame)
                .set_title(lang.logical("Add RAR parts", "إضافة أجزاء RAR"))
                .pick_files()
        {
            for part in selected {
                if !parts.contains(&part) {
                    parts.push(part);
                    changed = true;
                }
            }
        }
        if !parts.is_empty() && ui.button(lang.text("Clear parts", "امسح الأجزاء")).clicked()
        {
            parts.clear();
            changed = true;
        }
    });
    for part in parts {
        ui.weak(part.display().to_string());
    }
    ui.weak(lang.text(
        "For volumes in different folders, add every other part.",
        "إذا كانت الأجزاء موزعة على عدة مجلدات، فأضف الأجزاء المتبقية يدويًا.",
    ));
    changed
}
