use crate::{Message, locale::Language, paths, send, text_input};
use arcsafe_core::{PackFormat, PackProgress, PackReport, PackRequest};
use eframe::egui;
use std::{path::PathBuf, sync::mpsc, thread};
use zeroize::{Zeroize, Zeroizing};

pub struct Panel {
    pub max_space: crate::pack_max::Panel,
    max_selected: bool,
    sources: Vec<PathBuf>,
    source: String,
    output: String,
    format: PackFormat,
    level: u8,
    encrypt: bool,
    password: Zeroizing<String>,
    confirmation: Zeroizing<String>,
    split: bool,
    part_mib: u32,
    pub progress: Option<PackProgress>,
    pub result: Option<Result<PackReport, String>>,
}

impl Default for Panel {
    fn default() -> Self {
        Self {
            max_space: crate::pack_max::Panel::default(),
            max_selected: false,
            sources: Vec::new(),
            source: String::new(),
            output: String::new(),
            format: PackFormat::Zip,
            level: 5,
            encrypt: false,
            password: Zeroizing::default(),
            confirmation: Zeroizing::default(),
            split: false,
            part_mib: 100,
            progress: None,
            result: None,
        }
    }
}

impl Panel {
    pub fn max_space_selected(&self) -> bool {
        self.max_selected
    }

    pub fn add(&mut self, sources: impl IntoIterator<Item = PathBuf>) {
        for path in sources {
            if self.sources.contains(&path) {
                continue;
            }
            if self.output.is_empty()
                && let Some(name) = path.file_name().and_then(|name| name.to_str())
            {
                let name = format!("{name}.{}", self.format.extension());
                self.output = path.with_file_name(name).display().to_string();
            }
            self.sources.push(path);
            self.max_space.clear_confirmation();
            self.result = None;
        }
    }

    pub fn clear_password(&mut self) {
        self.password.zeroize();
        self.confirmation.zeroize();
        self.max_space.clear_confirmation();
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        frame: &eframe::Frame,
        lang: Language,
        busy: bool,
        messages: &mut Option<mpsc::Receiver<Message>>,
    ) {
        let before = self.max_selected;
        ui.add_enabled_ui(!busy, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.selectable_value(&mut self.max_selected, false, "Safe");
                ui.selectable_value(&mut self.max_selected, true, "Max-Space");
            });
        });
        if before != self.max_selected {
            self.clear_password();
        }
        if self.max_selected {
            if !busy && arcsafe_core::pack_max::deletion_enabled() {
                self.select_sources(ui, frame, lang);
            }
            self.max_space
                .show(ui, frame, lang, &self.sources, messages);
            return;
        }
        ui.label(lang.text(
            "Create an archive from files and folders. The originals are kept.",
            "أنشئ أرشيفًا من ملفات ومجلدات. تبقى النسخ الأصلية محفوظة.",
        ));
        ui.add_enabled_ui(!busy, |ui| {
            self.select_sources(ui, frame, lang);
            let previous = self.format;
            ui.horizontal_wrapped(|ui| {
                ui.label(lang.text("Format", "الصيغة"));
                ui.radio_value(&mut self.format, PackFormat::Zip, "ZIP");
                ui.radio_value(&mut self.format, PackFormat::SevenZip, "7z");
            });
            if self.format != previous && !self.output.is_empty() {
                let mut output = PathBuf::from(self.output.trim());
                output.set_extension(self.format.extension());
                self.output = output.display().to_string();
            }
            paths::field(
                ui,
                frame,
                lang,
                lang.text("Archive path", "مسار الأرشيف"),
                &mut self.output,
                paths::Picker::SaveArchive,
            );
            if let Some(ext) = std::path::Path::new(self.output.trim())
                .extension()
                .and_then(|ext| ext.to_str())
            {
                if ext.eq_ignore_ascii_case("zip") {
                    self.format = PackFormat::Zip;
                } else if ext.eq_ignore_ascii_case("7z") {
                    self.format = PackFormat::SevenZip;
                }
            }
            ui.add(
                egui::Slider::new(&mut self.level, 0..=9)
                    .text(lang.text("Compression level", "مستوى الضغط")),
            );
            ui.weak(lang.text(
                "0 stores files. 9 applies the highest compression level.",
                "المستوى 0 يخزن الملفات دون ضغط، والمستوى 9 يطبق أعلى مستوى ضغط.",
            ));
            let title = match (self.encrypt, self.split) {
                (true, true) => lang.text("AES-256 · Numbered parts", "تشفير AES-256 وأجزاء مرقّمة"),
                (true, false) => lang.text("AES-256 enabled", "تشفير AES-256 مفعّل"),
                (false, true) => {
                    lang.text("Numbered parts enabled", "تقسيم الأرشيف إلى أجزاء مرقمة")
                }
                _ => lang.text(
                    "Advanced options · Encryption and splitting",
                    "خيارات متقدمة · التشفير والتقسيم",
                ),
            };
            crate::appearance::disclosure(ui, lang, "pack_options", title, false, |ui| {
                if ui
                    .checkbox(
                        &mut self.encrypt,
                        lang.text("Encrypt with AES-256", "تشفير باستخدام AES-256"),
                    )
                    .changed()
                    && !self.encrypt
                {
                    self.clear_password();
                }

                if self.encrypt {
                    ui.label(lang.text("Password", "كلمة المرور"));
                    ui.add(egui::TextEdit::singleline(&mut *self.password).password(true));
                    ui.label(lang.text("Confirm password", "تأكيد كلمة المرور"));
                    ui.add(egui::TextEdit::singleline(&mut *self.confirmation).password(true));

                    if self.format == PackFormat::Zip {
                        ui.weak(lang.text(
                            "ZIP filenames remain visible.",
                            "تبقى أسماء الملفات ظاهرة في ZIP.",
                        ));
                    }
                }
                ui.checkbox(
                    &mut self.split,
                    lang.text("Create numbered parts", "إنشاء أجزاء مرقّمة"),
                );
                if self.split {
                    ui.horizontal(|ui| {
                        ui.label(lang.text("Maximum part size (MiB)", "الحجم الأقصى للجزء (MiB)"));
                        ui.add(egui::DragValue::new(&mut self.part_mib).range(1..=1_048_576));
                    });
                    ui.weak(lang.text(
                        "Parts are saved together in a new .parts folder.",
                        "تُحفظ الأجزاء معًا في مجلد جديد ينتهي بـ .parts.",
                    ));
                }
            });
            let valid_password = !self.encrypt
                || (!self.password.is_empty() && *self.password == *self.confirmation);
            if !valid_password {
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    lang.text(
                        "Enter matching passwords in encryption options.",
                        "أدخل كلمة المرور نفسها في حقلي التشفير.",
                    ),
                );
            }
            let ready =
                !self.sources.is_empty() && !self.output.trim().is_empty() && valid_password;
            if ui
                .add_enabled(
                    ready,
                    crate::appearance::primary(lang.text("Create archive", "إنشاء الأرشيف")),
                )
                .clicked()
            {
                self.start(ui.ctx(), messages);
            }
        });
        if let Some(progress) = &self.progress {
            ui.horizontal(|ui| {
                ui.spinner();
                match progress {
                    PackProgress::Compressing { completed, total } => {
                        let label = lang.text("Compressing", "جارٍ الضغط");
                        if *total == 0 {
                            ui.label(lang.text("Reading source files", "جارٍ فحص الملفات المصدرية"));
                        } else {
                            ui.label(format!("{label} {completed}/{total}"));
                        }
                    }
                    PackProgress::Splitting => {
                        ui.label(lang.text("Writing parts", "جارٍ كتابة الأجزاء"));
                    }
                    PackProgress::Verifying => {
                        ui.label(lang.text("Verifying archive", "جارٍ التحقق من الأرشيف"));
                    }
                }
            });
        }
        if let Some(result) = &mut self.result {
            match result {
                Ok(report) => {
                    ui.label(lang.text(
                        "Archive created and verified.",
                        "أُنشئ الأرشيف وتحقّق ArcSafe من محتواه.",
                    ));
                    ui.label(
                        paths::display_path(&report.first_volume)
                            .display()
                            .to_string(),
                    );
                    if ui
                        .button(lang.text("Open output folder", "افتح مجلد الإخراج"))
                        .clicked()
                        && let Some(parent) = report.first_volume.parent()
                        && let Err(error) = paths::open_output(parent)
                    {
                        crate::locale::error(
                            ui,
                            lang,
                            "Could not open the output folder",
                            "تعذر فتح مجلد الإخراج",
                            &format!("{error:#}"),
                        );
                    }
                }
                Err(error) => {
                    crate::locale::error(
                        ui,
                        lang,
                        "Could not create the archive",
                        "تعذر إنشاء الأرشيف",
                        error,
                    );
                }
            }
        }
    }

    fn select_sources(&mut self, ui: &mut egui::Ui, frame: &eframe::Frame, lang: Language) {
        ui.label(lang.text("Source files and folders", "الملفات والمجلدات الأصلية"));
        #[cfg(windows)]
        ui.horizontal_wrapped(|ui| {
            if ui.button(lang.text("Add files…", "أضف ملفات…")).clicked()
                && let Some(files) = rfd::FileDialog::new()
                    .set_parent(frame)
                    .set_title(lang.logical("Add files", "إضافة ملفات"))
                    .pick_files()
            {
                self.add(files);
            }
            if !self.max_selected
                && ui.button(lang.text("Add folder…", "أضف مجلدًا…")).clicked()
                && let Some(folder) = rfd::FileDialog::new()
                    .set_parent(frame)
                    .set_title(lang.logical("Add a folder", "إضافة مجلد"))
                    .pick_folder()
            {
                self.add([folder]);
            }
        });
        #[cfg(not(windows))]
        let _ = frame;
        let add = ui
            .horizontal(|ui| {
                ui.with_layout(lang.opposite_row(), |ui| {
                    let add = ui
                        .add_enabled(
                            !self.source.trim().is_empty(),
                            egui::Button::new(lang.text("Add path", "أضف المسار")),
                        )
                        .clicked();
                    text_input::field(
                        ui,
                        &mut self.source,
                        lang.text("Source path", "مسار المصدر"),
                    );
                    add
                })
                .inner
            })
            .inner;
        if add {
            let path = PathBuf::from(self.source.trim());
            self.source.clear();
            self.add([path]);
        }
        egui::ScrollArea::vertical()
            .id_salt("pack-sources")
            .max_height(135.0)
            .show(ui, |ui| {
                let mut remove = None;
                for (index, path) in self.sources.iter().enumerate() {
                    ui.push_id(index, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            if ui.small_button(lang.text("Remove", "أزل")).clicked() {
                                remove = Some(index);
                            }
                            ui.label(path.display().to_string());
                        });
                    });
                }
                if let Some(index) = remove {
                    self.sources.remove(index);
                    self.max_space.clear_confirmation();
                }
            });
    }

    fn start(&mut self, ctx: &egui::Context, messages: &mut Option<mpsc::Receiver<Message>>) {
        let request = PackRequest {
            sources: self.sources.clone(),
            output: PathBuf::from(self.output.trim()),
            format: self.format,
            level: self.level,
            part_bytes: self.split.then(|| u64::from(self.part_mib) << 20),
        };
        let password = self.encrypt.then(|| std::mem::take(&mut self.password));
        self.clear_password();
        self.result = None;
        self.progress = Some(PackProgress::Compressing {
            completed: 0,
            total: 0,
        });
        let (sender, receiver) = mpsc::channel();
        *messages = Some(receiver);
        let ctx = ctx.clone();
        thread::spawn(move || {
            let result = arcsafe_core::pack(
                &request,
                password.as_ref().map(|value| value.as_bytes()),
                |progress| {
                    if let PackProgress::Compressing { completed, total } = progress
                        && completed != total
                        && completed % 32 != 0
                    {
                        return;
                    }
                    send(&sender, &ctx, Message::PackProgress(progress));
                },
            )
            .map_err(|error| format!("{error:#}"));
            send(&sender, &ctx, Message::Packed(result));
        });
    }
}
