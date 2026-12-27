use crate::{Message, locale::Language, paths, send, text_input};
use arcsafe_core::manager::{self, Catalogue, Kind, Sort};
use eframe::egui;
use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::{Arc, mpsc},
    thread,
};
use zeroize::{Zeroize, Zeroizing};

pub enum Outcome {
    Loaded(Catalogue),
    Opened(String, bool),
    Edited(PathBuf, usize),
    Unpacked(PathBuf, manager::UnpackReport),
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Action {
    #[default]
    Browse,
    Extract,
    Edit,
}

#[derive(Default)]
pub struct Panel {
    archive: String,
    password: Zeroizing<String>,
    catalogue: Option<Arc<Catalogue>>,
    selection: Option<usize>,
    viewed: Option<(String, bool)>,
    query: String,
    sort: Sort,
    descending: bool,
    visible: Vec<usize>,
    action: Action,
    extract_to: String,
    nested: bool,
    skip_links: bool,
    edit_to: String,
    add: Vec<PathBuf>,
    add_path: String,
    remove: BTreeSet<String>,
    error: Option<String>,
    receipt: Option<Outcome>,
}

impl Panel {
    pub fn set_archive(&mut self, path: PathBuf) {
        self.archive = path.display().to_string();
        self.clear_password();
        self.clear_catalogue();
    }

    pub fn clear_password(&mut self) {
        self.password.zeroize();
    }

    fn clear_catalogue(&mut self) {
        self.catalogue = None;
        self.selection = None;
        self.viewed = None;
        self.error = None;
        self.receipt = None;
        self.visible.clear();
        self.add.clear();
        self.remove.clear();
    }

    pub fn finish(&mut self, result: Result<Outcome, String>) {
        match result {
            Ok(Outcome::Loaded(catalogue)) => {
                self.catalogue = Some(Arc::new(catalogue));
                self.filter();
            }
            Ok(Outcome::Opened(content, truncated)) => self.viewed = Some((content, truncated)),
            Ok(receipt) => self.receipt = Some(receipt),
            Err(error) => self.error = Some(error),
        }
    }

    fn filter(&mut self) {
        if let Some(catalogue) = &self.catalogue {
            self.visible = catalogue.search(&self.query, self.sort, self.descending);
        }
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        frame: &eframe::Frame,
        lang: Language,
        messages: &mut Option<mpsc::Receiver<Message>>,
    ) {
        ui.add_enabled_ui(messages.is_none(), |ui| {
            if paths::field(
                ui,
                frame,
                lang,
                lang.text("Archive", "الأرشيف"),
                &mut self.archive,
                paths::Picker::Archive,
            ) {
                self.clear_password();
                self.clear_catalogue();
            }
            ui.label(lang.text("Password (optional)", "كلمة المرور (اختيارية)"));
            if ui
                .add(egui::TextEdit::singleline(&mut *self.password).password(true))
                .changed()
            {
                self.clear_catalogue();
            }
            if ui
                .add_enabled(
                    !self.archive.trim().is_empty(),
                    crate::appearance::primary(lang.text("Open archive", "افتح الأرشيف")),
                )
                .clicked()
            {
                self.clear_catalogue();
                let archive = PathBuf::from(self.archive.trim());
                let password = self.password.clone();
                self.run(ui.ctx(), messages, move || {
                    manager::catalogue(&archive, secret(&password)).map(Outcome::Loaded)
                });
            }
            if let Some(catalogue) = self.catalogue.clone() {
                ui.horizontal_wrapped(|ui| {
                    ui.selectable_value(
                        &mut self.action,
                        Action::Browse,
                        lang.text("Contents", "المحتويات"),
                    );
                    ui.selectable_value(
                        &mut self.action,
                        Action::Extract,
                        lang.text("Extract", "الاستخراج"),
                    );
                    ui.selectable_value(
                        &mut self.action,
                        Action::Edit,
                        lang.text("Edit ZIP copy", "تعديل نسخة ZIP"),
                    );
                });
                match self.action {
                    Action::Browse => self.browse(ui, lang, messages, &catalogue),
                    Action::Extract => self.extract(ui, frame, lang, messages, &catalogue),
                    Action::Edit => self.edit(ui, frame, lang, messages, &catalogue),
                }
            }
        });
        if messages.is_some() {
            ui.spinner();
        }
        if let Some(error) = &self.error {
            crate::locale::error(
                ui,
                lang,
                "Archive operation failed",
                "تعذرت متابعة عملية الأرشيف",
                error,
            );
        }
        if let Some(receipt) = &self.receipt {
            match receipt {
                Outcome::Edited(path, count) => {
                    ui.label(
                        lang.text("Verified ZIP copy created", "أُنشئت نسخة ZIP واجتازت التحقق"),
                    );
                    ui.label(format!("{} ({count})", paths::display_path(path).display()));
                }
                Outcome::Unpacked(path, report) => {
                    ui.label(format!(
                        "{} {}",
                        lang.text("Files extracted", "الملفات المستخرجة"),
                        report.files
                    ));
                    ui.label(format!(
                        "{} {}",
                        lang.text("Nested archives expanded", "الأرشيفات المتداخلة المستخرجة"),
                        report.nested_archives
                    ));
                    ui.label(paths::display_path(path).display().to_string());
                    if report.hard_links_copied != 0 {
                        ui.label(format!(
                            "{} {}",
                            lang.text(
                                "Hard links copied as files",
                                "الروابط الصلبة التي نُسخت على هيئة ملفات"
                            ),
                            report.hard_links_copied
                        ));
                    }
                    if !report.skipped_links.is_empty() {
                        ui.label(lang.text("Skipped links", "الروابط التي جرى تجاوزها"));
                        for link in &report.skipped_links {
                            ui.label(link);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn browse(
        &mut self,
        ui: &mut egui::Ui,
        lang: Language,
        messages: &mut Option<mpsc::Receiver<Message>>,
        catalogue: &Arc<Catalogue>,
    ) {
        self.members(ui, lang, catalogue);
        if let Some(index) = self.selection {
            let member = &catalogue.members[index];
            ui.label(&member.name);
            if let Some(mode) = member.mode {
                ui.label(format!(
                    "{} {mode:o}",
                    lang.text("Unix mode", "صلاحيات Unix")
                ));
            }
            if let Some(comment) = &member.comment {
                ui.label(comment);
            }
            let can_open = matches!(member.kind, Kind::File | Kind::Symlink | Kind::HardLink);
            if ui
                .add_enabled(
                    can_open,
                    egui::Button::new(lang.text("Open preview", "افتح المعاينة")),
                )
                .clicked()
            {
                self.viewed = None;
                let catalogue = Arc::clone(catalogue);
                let password = self.password.clone();
                self.run(ui.ctx(), messages, move || {
                    let bytes = manager::preview(&catalogue, index, secret(&password))?;
                    let (content, truncated) = manager::preview_content(&bytes);
                    Ok(Outcome::Opened(content, truncated))
                });
            }
        }
        if let Some((content, truncated)) = &mut self.viewed {
            if *truncated {
                ui.label(lang.text(
                    "First 4 KiB shown as hex",
                    "يُعرض أول \u{200e}4 KiB بالتنسيق السداسي العشري",
                ));
            }
            egui::ScrollArea::both()
                .id_salt("manager-preview")
                .max_height(260.0)
                .show(ui, |ui| {
                    ui.add(
                        egui::TextEdit::multiline(content)
                            .font(egui::TextStyle::Monospace)
                            .interactive(false),
                    );
                });
        }
    }

    fn members(&mut self, ui: &mut egui::Ui, lang: Language, catalogue: &Catalogue) {
        let mut changed = text_input::field(
            ui,
            &mut self.query,
            lang.text("Search archive contents", "البحث في محتويات الأرشيف"),
        )
        .changed();
        ui.horizontal_wrapped(|ui| {
            for (sort, label) in [
                (Sort::Name, lang.text("Name", "الاسم")),
                (Sort::Size, lang.text("Size", "الحجم")),
                (Sort::Date, lang.text("Date", "التاريخ")),
            ] {
                changed |= ui.selectable_value(&mut self.sort, sort, label).changed();
            }
            changed |= ui
                .checkbox(&mut self.descending, lang.text("Descending", "تنازلي"))
                .changed();
        });
        if changed {
            self.filter();
        }
        egui::ScrollArea::vertical()
            .id_salt("manager-members")
            .max_height(245.0)
            .show_rows(ui, 24.0, self.visible.len(), |ui, rows| {
                for row in rows {
                    let index = self.visible[row];
                    let member = &catalogue.members[index];
                    let date = member
                        .modified_unix
                        .and_then(manager::display_date)
                        .unwrap_or_default();
                    let label = format!(
                        "{}  ·  {}  ·  {}  {}",
                        member.name,
                        kind(member.kind, lang),
                        member.size,
                        date
                    );
                    if ui
                        .selectable_label(self.selection == Some(index), label)
                        .clicked()
                    {
                        self.selection = Some(index);
                        self.viewed = None;
                    }
                }
            });
    }

    fn extract(
        &mut self,
        ui: &mut egui::Ui,
        frame: &eframe::Frame,
        lang: Language,
        messages: &mut Option<mpsc::Receiver<Message>>,
        catalogue: &Arc<Catalogue>,
    ) {
        if !catalogue.unpack_supported() {
            ui.label(lang.text(
                "Metadata-aware extraction supports standalone ZIP and plain TAR.",
                "يدعم هذا الاستخراج ZIP المستقل وTAR العادي.",
            ));
            return;
        }
        paths::field(
            ui,
            frame,
            lang,
            lang.text("New output folder", "مجلد الإخراج الجديد"),
            &mut self.extract_to,
            paths::Picker::Output,
        );
        ui.checkbox(
            &mut self.nested,
            lang.text(
                "Expand nested ZIP and TAR automatically",
                "استخراج محتويات أرشيفات ZIP وTAR المتداخلة تلقائيًا",
            ),
        );
        ui.checkbox(
            &mut self.skip_links,
            lang.text(
                "Skip links that cannot be copied safely",
                "تجاوز الروابط التي يتعذّر نسخها بأمان",
            ),
        );
        if ui
            .add_enabled(
                !self.extract_to.trim().is_empty(),
                egui::Button::new(lang.text("Extract to new folder", "استخرج إلى مجلد جديد")),
            )
            .clicked()
        {
            let output = PathBuf::from(self.extract_to.trim());
            let password = self.password.clone();
            let catalogue = Arc::clone(catalogue);
            let (nested, skip) = (self.nested, self.skip_links);
            self.run(ui.ctx(), messages, move || {
                let report = manager::unpack(&catalogue, &output, secret(&password), nested, skip)?;
                Ok(Outcome::Unpacked(output, report))
            });
        }
    }

    fn edit(
        &mut self,
        ui: &mut egui::Ui,
        frame: &eframe::Frame,
        lang: Language,
        messages: &mut Option<mpsc::Receiver<Message>>,
        catalogue: &Arc<Catalogue>,
    ) {
        if !catalogue.edit_supported() {
            ui.label(lang.text(
                "Editing supports standalone unencrypted ZIP and ZIP64.",
                "يدعم التعديل أرشيفات ZIP وZIP64 غير المشفرة وغير المقسمة.",
            ));
            return;
        }
        self.members(ui, lang, catalogue);
        if let Some(index) = self.selection {
            let name = &catalogue.members[index].name;
            let mut remove = self.remove.contains(name);
            if ui
                .checkbox(
                    &mut remove,
                    lang.text(
                        "Remove selected entry from the copy",
                        "حذف العنصر المحدد من النسخة",
                    ),
                )
                .changed()
            {
                if remove {
                    self.remove.insert(name.clone());
                } else {
                    self.remove.remove(name);
                }
            }
        }
        for name in &self.remove {
            ui.label(format!("− {name}"));
        }
        #[cfg(windows)]
        if ui
            .button(lang.text("Select files to add…", "اختر ملفات للإضافة…"))
            .clicked()
            && let Some(files) = rfd::FileDialog::new()
                .set_parent(frame)
                .set_title(lang.logical("Select files to add", "اختيار الملفات المراد إضافتها"))
                .pick_files()
        {
            self.add.extend(files);
        }
        let add = ui
            .horizontal(|ui| {
                ui.with_layout(lang.opposite_row(), |ui| {
                    let add = ui
                        .add_enabled(
                            !self.add_path.trim().is_empty(),
                            egui::Button::new(lang.text("Add path", "أضف المسار")),
                        )
                        .clicked();
                    text_input::field(
                        ui,
                        &mut self.add_path,
                        lang.text("File to add", "ملف للإضافة"),
                    );
                    add
                })
                .inner
            })
            .inner;
        if add {
            self.add.push(PathBuf::from(self.add_path.trim()));
            self.add_path.clear();
        }
        for path in &self.add {
            ui.label(format!("+ {}", path.display()));
        }
        if ui
            .button(lang.text("Clear edits", "امسح التعديلات"))
            .clicked()
        {
            self.remove.clear();
            self.add.clear();
        }
        paths::field(
            ui,
            frame,
            lang,
            lang.text("New ZIP copy", "نسخة ZIP الجديدة"),
            &mut self.edit_to,
            paths::Picker::SaveArchive,
        );
        let ready =
            !self.edit_to.trim().is_empty() && (!self.add.is_empty() || !self.remove.is_empty());
        if ui
            .add_enabled(
                ready,
                egui::Button::new(lang.text("Save verified copy", "حفظ النسخة بعد التحقق")),
            )
            .clicked()
        {
            let request = manager::EditRequest {
                output: PathBuf::from(self.edit_to.trim()),
                add: self.add.clone(),
                remove: self.remove.iter().cloned().collect(),
            };
            let catalogue = Arc::clone(catalogue);
            self.run(ui.ctx(), messages, move || {
                let count = manager::edit_zip(&catalogue, &request)?;
                Ok(Outcome::Edited(request.output, count))
            });
        }
    }

    fn run(
        &mut self,
        ctx: &egui::Context,
        messages: &mut Option<mpsc::Receiver<Message>>,
        work: impl FnOnce() -> anyhow::Result<Outcome> + Send + 'static,
    ) {
        self.error = None;
        self.receipt = None;
        let (sender, receiver) = mpsc::channel();
        let ctx = ctx.clone();
        *messages = Some(receiver);
        thread::spawn(move || {
            send(
                &sender,
                &ctx,
                Message::Managed(work().map_err(|error| format!("{error:#}"))),
            )
        });
    }
}

fn secret(password: &str) -> Option<&[u8]> {
    (!password.is_empty()).then_some(password.as_bytes())
}

fn kind(kind: Kind, lang: Language) -> std::borrow::Cow<'static, str> {
    match kind {
        Kind::File => lang.text("File", "ملف"),
        Kind::Directory => lang.text("Folder", "مجلد"),
        Kind::Symlink => lang.text("Symbolic link", "رابط رمزي"),
        Kind::HardLink => lang.text("Hard link", "رابط صلب"),
        Kind::Special => lang.text("Special entry", "عنصر خاص"),
    }
}
