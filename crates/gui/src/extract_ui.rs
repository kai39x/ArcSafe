use crate::{
    App, Collision, ExistingFiles, ExtractionMode, Language, Mode, Picker, appearance, bytes,
    default_output, locale, password_controls, paths, sidebar,
};
use eframe::egui::{self, Align, Align2, FontId, Layout, RichText, Ui, vec2};
use std::path::Path;
use zeroize::Zeroize;

impl Collision {
    fn label(self, lang: Language) -> std::borrow::Cow<'static, str> {
        match self {
            Self::Stop => lang.text("Stop on conflict", "توقف عند التعارض"),
            Self::NewFolder => lang.text("Use a new folder", "استخدم مجلدًا جديدًا"),
            Self::Replace => lang.text("Replace after confirmation", "استبدل بعد التأكيد"),
            Self::Skip => lang.text("Skip existing files", "تخطّ الملفات الموجودة"),
            Self::KeepBoth => lang.text("Keep both", "احتفظ بالنسختين"),
        }
    }
}

fn mode_card(ui: &mut Ui, lang: Language, mode: ExtractionMode, selected: bool) -> bool {
    let (name, glyph, description) = match mode {
        ExtractionMode::Safe => (
            "Safe",
            '\u{ea18}',
            lang.text(
                "Keep the original and select files.",
                "يحفظ الأصل ويتيح تحديد الملفات.",
            ),
        ),
        ExtractionMode::MaxSpace => (
            "Max-Space",
            '\u{e740}',
            if cfg!(windows) {
                lang.text(
                    "Free disk space and delete the archive with your approval.",
                    "يحرر مساحة القرص ويحذف الأرشيف بموافقتك.",
                )
            } else {
                lang.text(
                    "Release source space with approval.",
                    "يزيل بيانات من الأرشيف لتحرير المساحة بموافقتك.",
                )
            },
        ),
        ExtractionMode::Smart => (
            "Smart",
            '\u{e945}',
            lang.text(
                "Recommend a mode based on space.",
                "يقترح الوضع بحسب المساحة.",
            ),
        ),
        ExtractionMode::Game => unreachable!(),
    };
    let width = ui.available_width();
    let hint = ui.painter().layout(
        description.into_owned(),
        FontId::proportional(13.0),
        ui.visuals().weak_text_color(),
        width - 28.0,
    );
    let (rect, response) = ui.allocate_exact_size(
        vec2(width, 55.0 + hint.size().y.max(22.0)),
        egui::Sense::click(),
    );
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::RadioButton,
            ui.is_enabled(),
            selected,
            name,
        )
    });
    let style = ui.style().interact_selectable(&response, selected);
    let accent = ui.visuals().hyperlink_color;
    let fill = if selected {
        ui.visuals().selection.bg_fill
    } else if response.hovered() {
        style.weak_bg_fill
    } else {
        ui.visuals().window_fill
    };
    let border = if selected || response.has_focus() {
        accent
    } else {
        ui.visuals().widgets.inactive.bg_stroke.color
    };
    let painter = ui.painter();
    painter.rect(
        rect,
        12,
        fill,
        (if response.has_focus() { 2.0 } else { 1.0 }, border),
        egui::StrokeKind::Inside,
    );
    let x = |inset| {
        if lang.arabic() {
            rect.right() - inset
        } else {
            rect.left() + inset
        }
    };
    let y = rect.top() + 23.0;
    let radio = egui::pos2(x(width - 22.0), y);
    painter.circle_stroke(
        radio,
        6.5,
        (
            1.5,
            if selected {
                accent
            } else {
                ui.visuals().weak_text_color()
            },
        ),
    );
    if selected {
        painter.circle_filled(radio, 3.5, accent);
    }
    let mut offset = 14.0;
    if let Some(font) = sidebar::symbol_font(ui) {
        painter.text(
            egui::pos2(x(23.0), y),
            Align2::CENTER_CENTER,
            glyph,
            font,
            accent,
        );
        offset = 43.0;
    }
    painter.text(
        egui::pos2(x(offset), y),
        Align2([lang.align(), Align::Center]),
        name,
        FontId::proportional(16.0),
        ui.visuals().strong_text_color(),
    );
    let left = if lang.arabic() {
        rect.right() - 14.0 - hint.size().x
    } else {
        rect.left() + 14.0
    };
    painter.galley(
        egui::pos2(left, rect.top() + 42.0),
        hint,
        ui.visuals().weak_text_color(),
    );
    response.clicked()
}

impl App {
    pub fn new_extraction(&mut self) {
        self.archive.clear();
        self.output.clear();
        self.source_checksum.clear();
        self.journal.clear();
        self.mode = self.settings.default_mode;
        self.collision = self.settings.collision;
        self.verify_first = false;
        self.clear_source();
        self.reset_report();
        self.reset_progress();
        self.status.clear();
    }

    pub(super) fn clear_source(&mut self) {
        #[cfg(windows)]
        {
            self.batch = None;
            self.series = None;
            self.volumes = None;
        }
        self.tree = None;
        self.rar_parts.clear();
        self.rar_split = false;
        self.encrypted_zip = false;
        self.compressed_sparse = false;
        self.password.zeroize();
        self.remember_password = false;
        self.credential_feedback = None;
    }

    fn source_banner(&mut self, ui: &mut Ui, frame: &eframe::Frame, editable: bool) -> bool {
        let lang = self.language;
        let mut changed = false;
        appearance::banner(ui).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                let size = if ui.available_width() < 550.0 {
                    52.0
                } else {
                    92.0
                };
                if let Some(logo) = &self.logo {
                    ui.image((logo.id(), vec2(size, size)));
                }
                ui.with_layout(Layout::top_down(lang.align()), |ui| {
                    ui.spacing_mut().item_spacing.y = 5.0;
                    ui.weak(lang.text("Source archive", "الأرشيف الأصلي"));
                    let path = Path::new(self.archive.trim());
                    let name = if self.archive.trim().is_empty() {
                        lang.text(
                            "Drop one or more archives here",
                            "اسحب أرشيفًا واحدًا أو أكثر إلى هنا",
                        )
                    } else {
                        locale::file_name(path)
                    };
                    ui.add(egui::Label::new(RichText::new(name).strong().size(20.0)).truncate())
                        .on_hover_text(&self.archive);
                    if editable {
                        let suggested =
                            self.output.is_empty() || self.output == default_output(path);
                        #[cfg(windows)]
                        {
                            let (typed, browse) = paths::browse_row(ui, lang, &mut self.archive);
                            if browse
                                && let Some(files) = paths::pick_archives(
                                    frame,
                                    lang,
                                    Path::new(self.archive.trim()),
                                )
                            {
                                self.select_archives(files, true);
                                return;
                            }
                            changed = typed;
                        }
                        #[cfg(not(windows))]
                        {
                            changed =
                                paths::input(ui, frame, lang, &mut self.archive, Picker::Archive);
                        }
                        if changed {
                            self.clear_source();
                            if suggested {
                                self.output = default_output(Path::new(self.archive.trim()));
                            }
                            #[cfg(windows)]
                            if Path::new(self.archive.trim()).is_file() {
                                self.detect_volumes(suggested);
                            }
                        }
                    } else {
                        ui.label(locale::diagnostic(&self.archive));
                        if let Some(report) = &self.preflight {
                            ui.weak(format!(
                                "{}   ·   {}   ·   {}",
                                report.inspection.format,
                                bytes(report.original_bytes),
                                if report.mode == Mode::Safe {
                                    "Safe"
                                } else {
                                    "Max-Space"
                                }
                            ));
                        }
                    }
                });
            });
        });
        changed
    }

    pub(crate) fn modes(&mut self, ui: &mut Ui) -> bool {
        let lang = self.language;
        ui.strong(lang.text("Extraction mode", "وضع الاستخراج"));
        let before = self.mode;
        let options = [
            ExtractionMode::Safe,
            ExtractionMode::MaxSpace,
            ExtractionMode::Smart,
        ];
        if ui.available_width() >= 680.0 {
            ui.columns(3, |cols| {
                for (i, mode) in options.into_iter().enumerate() {
                    let index = if lang.arabic() { 2 - i } else { i };
                    if mode_card(&mut cols[index], lang, mode, before == mode) {
                        self.mode = mode;
                    }
                }
            });
        } else {
            for mode in options {
                if mode_card(ui, lang, mode, before == mode) {
                    self.mode = mode;
                }
            }
        }
        if self.mode == ExtractionMode::Game {
            ui.weak(lang.text("Game mode prioritizes freeing disk space and checks the extracted game files. Removing archive data requires your confirmation.", "يعطي وضع الألعاب الأولوية لتحرير مساحة القرص ويتحقق من ملفات اللعبة المستخرجة. تتطلب إزالة بيانات الأرشيف موافقتك."));
        }
        before != self.mode
    }

    fn destination(&mut self, ui: &mut Ui, frame: &eframe::Frame) -> bool {
        let lang = self.language;
        let mut changed = false;
        appearance::panel(ui).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 8.0;
            ui.strong(lang.text("Output folder", "مجلد الإخراج"));
            let safe = matches!(self.mode, ExtractionMode::Safe | ExtractionMode::Smart);
            let reuse = safe && self.collision.existing_files() != ExistingFiles::Refuse;
            changed = paths::input(
                ui,
                frame,
                lang,
                &mut self.output,
                if reuse {
                    Picker::ExistingOutput
                } else {
                    Picker::Output
                },
            );
            if safe {
                ui.horizontal_wrapped(|ui| {
                    ui.label(lang.text("File conflicts", "عند تعارض الملفات"));
                    egui::ComboBox::from_id_salt("collision")
                        .selected_text(self.collision.label(lang))
                        .show_ui(ui, |ui| {
                            for policy in [
                                Collision::Stop,
                                Collision::NewFolder,
                                Collision::Replace,
                                Collision::Skip,
                                Collision::KeepBoth,
                            ] {
                                changed |= ui
                                    .selectable_value(
                                        &mut self.collision,
                                        policy,
                                        policy.label(lang),
                                    )
                                    .changed();
                            }
                        });
                });
            }
            #[cfg(windows)]
            ui.weak(if reuse {
                lang.text(
                    "Choose an existing output folder.",
                    "اختر مجلد إخراج موجودًا.",
                )
            } else {
                lang.text(
                    "Choose where to create the new output folder.",
                    "اختر مكان إنشاء مجلد الإخراج الجديد.",
                )
            });
        });
        changed
    }

    pub fn journal_setup(
        &mut self,
        ui: &mut Ui,
        ctx: &egui::Context,
        frame: &eframe::Frame,
        busy: bool,
    ) {
        let lang = self.language;
        appearance::panel(ui).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.add_enabled_ui(!busy, |ui| {
                if paths::field(
                    ui,
                    frame,
                    lang,
                    lang.text("Journal", "سجل الاستئناف"),
                    &mut self.journal,
                    Picker::OpenJournal,
                ) {
                    self.password.zeroize();
                    self.remember_password = false;
                    self.credential_feedback = None;
                    self.reset_report();
                    self.reset_progress();
                    self.status.clear();
                }
                if ui
                    .add_enabled(
                        !self.journal.trim().is_empty(),
                        appearance::primary(lang.text("Open journal", "افتح السجل")),
                    )
                    .clicked()
                {
                    self.lookup(ctx, None);
                }
            });
        });
    }

    pub fn extract_setup(
        &mut self,
        ui: &mut Ui,
        ctx: &egui::Context,
        frame: &eframe::Frame,
        busy: bool,
    ) {
        let lang = self.language;
        let editing =
            self.control.is_none() && self.preflight.is_none() && self.completed_output.is_none();
        ui.add_enabled_ui(!busy, |ui| {
            #[cfg(windows)]
            if self.batch.is_some() {
                self.batch_setup(ui, frame);
                return;
            }
            #[cfg(windows)]
            self.series_header(ui);
            let mut changed = self.source_banner(ui, frame, editing);
            #[cfg(windows)]
            if self.batch.is_some() {
                ui.ctx().request_repaint();
                return;
            }
            #[cfg(windows)]
            if let Some(parts) = &self.volumes {
                parts.show(ui, lang);
            } else if editing && !self.archive.trim().is_empty() && self.series.is_none() {
                ui.weak(lang.text(
                    "Browse or drop more files to add archives.",
                    "لإضافة ملفات أخرى، اضغط على «استعراض» أو اسحبها إلى هنا.",
                ));
            }
            if !editing {
                if self.preflight.is_some()
                    && ui
                        .button(lang.text("Edit options", "تعديل الخيارات"))
                        .clicked()
                {
                    self.reset_report();
                }
                return;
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
            changed |= self.destination(ui, frame);
            changed |= self.modes(ui);
            if self.mode == ExtractionMode::MaxSpace {
                appearance::disclosure(
                    ui,
                    lang,
                    "max_space_options",
                    lang.text("Advanced settings", "الإعدادات المتقدمة"),
                    false,
                    |ui| {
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
                                        "Free space within a compressed file or TAR archive (experimental)",
                                        "تحرير مساحة داخل ملف مضغوط أو أرشيف TAR (تجريبي)",
                                    ),
                                )
                                .changed();
                        }
                        changed |= ui
                            .checkbox(
                                &mut self.verify_first,
                                lang.text(
                                    "Verify all checksums before cutting",
                                    "التحقق من جميع البصمات قبل تقليص الأرشيف",
                                ),
                            )
                            .changed();
                    },
                );
            }

            let title = if self.password.is_empty()
                && self.source_checksum.is_empty()
                && self.journal.is_empty()
            {
                lang.text(
                    "Password, source checksum and journal",
                    "كلمة المرور وبصمة المصدر وسجل الاستئناف",
                )
            } else {
                lang.text(
                    "Password, checksum and journal · configured",
                    "كلمة المرور وبصمة التحقق وسجل الاستئناف (إعدادات مخصصة)",
                )
            };
            appearance::disclosure(ui, lang, "archive_options", title, false, |ui| {
                if password_controls(
                    ui,
                    lang,
                    &mut self.password,
                    &mut self.remember_password,
                    (Path::new(self.archive.trim()), &self.rar_parts, false),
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
                changed |= paths::field(
                    ui,
                    frame,
                    lang,
                    lang.text("Journal (optional)", "سجل الاستئناف (اختياري)"),
                    &mut self.journal,
                    Picker::SaveJournal,
                );
            });
            if changed {
                self.reset_report();
                self.reset_progress();
                self.status.clear();
            }
            let has_archive = !self.archive.trim().is_empty();
            let has_selection = self
                .tree
                .as_ref()
                .is_none_or(|tree| !tree.is_empty_selection());
            let ready = has_archive
                && !self.output.trim().is_empty()
                && (self.mode == ExtractionMode::MaxSpace || has_selection);
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(
                        ready,
                        appearance::primary(
                            lang.text("Check archive and disk space", "افحص الأرشيف والمساحة"),
                        ),
                    )
                    .clicked()
                {
                    self.preflight(ctx, false);
                }
                if self.mode != ExtractionMode::MaxSpace
                    && ui
                        .add_enabled(
                            has_archive,
                            egui::Button::new(lang.text("Preview contents", "معاينة المحتويات")),
                        )
                        .clicked()
                {
                    self.preview(ctx);
                }
                if self.mode == ExtractionMode::Safe
                    && ui
                        .add_enabled(
                            has_archive && self.rar_parts.is_empty() && has_selection,
                            egui::Button::new(
                                lang.text(
                                    "Extract here (keep archive)",
                                    "استخراج هنا مع الاحتفاظ بالأرشيف",
                                ),
                            ),
                        )
                        .clicked()
                {
                    self.mode = ExtractionMode::Safe;
                    self.auto_extract = true;
                    self.preflight(ctx, true);
                }
            });
        });
    }
}
