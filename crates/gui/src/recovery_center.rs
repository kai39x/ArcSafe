use crate::{
    App, Message,
    locale::Language,
    paths::{self, Picker},
    send,
};
use arcsafe_core::{RecoveryDiagnosis, RecoveryFileState, RecoveryScan};
use eframe::egui;
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::Arc,
};
use zeroize::{Zeroize, Zeroizing};

#[derive(Default)]
pub struct Center {
    pub diagnosis: Option<Arc<RecoveryDiagnosis>>,
    pub feedback: Option<Result<String, String>>,
    folder: String,
    discovered: Vec<PathBuf>,
    skipped: usize,
    report: String,
    backup: String,
    restored: String,
    only_problems: bool,
}

impl Center {
    pub fn clear_review(&mut self) {
        self.diagnosis = None;
        self.feedback = None;
        self.report.clear();
        self.backup.clear();
        self.restored.clear();
    }

    pub fn blocked(&self) -> bool {
        self.diagnosis.as_ref().is_some_and(|report| {
            report.journal_error.is_some()
                || report.operation.as_ref().is_some_and(|operation| {
                    !operation.issues.is_empty()
                        || operation
                            .files
                            .iter()
                            .any(|file| file.state == RecoveryFileState::Required)
                })
        })
    }

    pub fn set_scan(&mut self, result: Result<RecoveryScan, String>) {
        match result {
            Ok(scan) => {
                self.discovered = scan.journals;
                self.skipped = scan.skipped;
                self.feedback = None;
            }
            Err(error) => self.feedback = Some(Err(error)),
        }
    }
}

impl App {
    pub(crate) fn recovery_tools(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        frame: &eframe::Frame,
        busy: bool,
    ) {
        let lang = self.language;
        let mut selected = None;
        let mut scan = None;
        crate::appearance::panel(ui).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.add_enabled_ui(!busy, |ui| {
                ui.collapsing(
                    lang.text("Find unfinished jobs", "ابحث عن العمليات غير المكتملة"),
                    |ui| {
                        paths::field(
                            ui,
                            frame,
                            lang,
                            lang.text("Folder", "المجلد"),
                            &mut self.recovery_center.folder,
                            Picker::ExistingOutput,
                        );
                        if ui
                            .add_enabled(
                                !self.recovery_center.folder.trim().is_empty(),
                                egui::Button::new(lang.text("Scan folder", "افحص المجلد")),
                            )
                            .clicked()
                        {
                            scan = Some(PathBuf::from(self.recovery_center.folder.trim()));
                        }
                        let mut paths: BTreeSet<_> =
                            self.recovery_center.discovered.iter().cloned().collect();
                        #[cfg(windows)]
                        paths.extend(self.queue.unfinished_journals());
                        paths.retain(|path| {
                            !self
                                .recent
                                .iter()
                                .any(|operation| &operation.journal == path)
                        });
                        if self.recovery_center.skipped > 0 {
                            ui.label(format!(
                                "{} {}",
                                lang.text("Paths skipped", "مسارات تعذّر فحصها"),
                                self.recovery_center.skipped
                            ));
                        }
                        let paths: Vec<_> = paths.into_iter().collect();
                        let row = ui.text_style_height(&egui::TextStyle::Button);
                        egui::ScrollArea::vertical()
                            .id_salt("found_journals")
                            .max_height(126.0)
                            .show_rows(ui, row, paths.len(), |ui, range| {
                                for index in range {
                                    let path = &paths[index];
                                    if ui
                                        .link(crate::locale::file_name(path))
                                        .on_hover_text(path.display().to_string())
                                        .clicked()
                                    {
                                        selected = Some(path.clone());
                                    }
                                }
                            });
                    },
                );
            });
            if let Some(feedback) = &self.recovery_center.feedback {
                match feedback {
                    Ok(detail) => {
                        ui.label(detail);
                    }
                    Err(error) => {
                        crate::locale::error(
                            ui,
                            lang,
                            "Could not complete the recovery operation",
                            "تعذر إكمال عملية الاستعادة",
                            error,
                        );
                    }
                }
            }
        });
        if let Some(root) = scan {
            self.spawn(ctx, move |sender, ctx| {
                send(
                    &sender,
                    &ctx,
                    Message::RecoveryScan(
                        arcsafe_core::scan_recovery_journals(&root)
                            .map_err(|error| format!("{error:#}")),
                    ),
                )
            });
            return;
        }
        if let Some(path) = selected {
            self.journal = paths::display_path(&path).display().to_string();
            self.password.zeroize();
            self.remember_password = false;
            self.credential_feedback = None;
            self.lookup(ctx, None);
            return;
        }
        let Some(diagnosis) = self.recovery_center.diagnosis.clone() else {
            return;
        };
        let mut action = None;
        crate::appearance::panel(ui).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            crate::heading(ui, lang, "Recovery diagnostics", "تشخيص مشكلات الاستعادة");
            let center = &mut self.recovery_center;
            center.suggest_destinations(&diagnosis.journal);
            if let Some(error) = &diagnosis.journal_error {
                crate::locale::error(
                    ui,
                    lang,
                    "Could not read or verify the journal",
                    "تعذرت قراءة السجل أو التحقق منه",
                    error,
                );
            }
            if let Some(operation) = &diagnosis.operation {
                show_operation(ui, lang, operation, &mut center.only_problems);
            }
            ui.add_enabled_ui(!busy, |ui| {
                ui.collapsing(
                    lang.text("Diagnostic report", "التقرير التشخيصي"),
                    |ui| {
                        paths::field(
                            ui,
                            frame,
                            lang,
                            lang.text("JSON file", "ملف JSON"),
                            &mut center.report,
                            Picker::SaveArchive,
                        );
                        if ui
                            .add_enabled(
                                !center.report.trim().is_empty(),
                                egui::Button::new(lang.text("Export report", "صدّر التقرير")),
                            )
                            .clicked()
                        {
                            action = Some(Action::Export(PathBuf::from(center.report.trim())));
                        }
                    },
                );
                if diagnosis.incomplete_tail_bytes != 0 {
                    ui.collapsing(
                        format!(
                            "{} · {} B",
                            lang.text("Incomplete end of journal", "نهاية سجل الاستئناف غير مكتملة"),
                            diagnosis.incomplete_tail_bytes
                        ),
                        |ui| {
                            paths::field(
                                ui,
                                frame,
                                lang,
                                lang.text("New backup file", "مسار النسخة الاحتياطية الجديدة"),
                                &mut center.backup,
                                Picker::SaveArchive,
                            );
                            if ui
                                .add_enabled(
                                    !center.backup.trim().is_empty(),
                                    egui::Button::new(lang.text(
                                        "Back up and repair",
                                        "حفظ نسخة احتياطية وإصلاح السجل",
                                    )),
                                )
                                .clicked()
                            {
                                action = Some(Action::Repair(PathBuf::from(center.backup.trim())));
                            }
                        },
                    );
                }
                if let Some(operation) = diagnosis
                    .operation
                    .as_ref()
                    .filter(|op| op.restore_available)
                {
                    ui.collapsing(
                        lang.text("Restore remaining archive", "استعد ما بقي من الأرشيف"),
                        |ui| {
                            if operation.encrypted {
                                ui.label(lang.text("Archive password", "كلمة مرور الأرشيف"));
                                ui.add(
                                    egui::TextEdit::singleline(&mut *self.password).password(true),
                                );
                            }
                            paths::field(
                                ui,
                                frame,
                                lang,
                                lang.text("New archive", "أرشيف جديد"),
                                &mut center.restored,
                                Picker::SaveArchive,
                            );
                            if ui
                                .add_enabled(
                                    !center.restored.trim().is_empty()
                                        && (!operation.encrypted || !self.password.is_empty()),
                                    egui::Button::new(lang.text("Restore archive", "استعد الأرشيف")),
                                )
                                .clicked()
                            {
                                action =
                                    Some(Action::Restore(PathBuf::from(center.restored.trim())));
                            }
                        },
                    );
                }
            });
        });
        if let Some(action) = action {
            let password = Zeroizing::new(self.password.as_bytes().to_vec());
            self.recovery_center.feedback = None;
            self.spawn(ctx, move |sender, ctx| {
                let result = match action {
                    Action::Export(path) => {
                        arcsafe_core::export_recovery(&diagnosis, &path).map(|()| {
                            format!(
                                "{} {}",
                                lang.text("Report saved", "حُفظ التقرير"),
                                path.display()
                            )
                        })
                    }
                    Action::Restore(path) => arcsafe_core::restore_with_password(
                        &diagnosis.journal,
                        &path,
                        (!password.is_empty()).then_some(password.as_slice()),
                    )
                    .map(|members| {
                        format!(
                            "{} {members} · {}",
                            lang.text("Items restored", "العناصر المستعادة"),
                            path.display()
                        )
                    }),
                    Action::Repair(backup) => {
                        arcsafe_core::repair_recovery_journal(&diagnosis, &backup).map(|removed| {
                            send(
                                &sender,
                                &ctx,
                                Message::RecoveryDiagnosis(Arc::new(
                                    arcsafe_core::diagnose_recovery(&diagnosis.journal),
                                )),
                            );
                            format!(
                                "{} {removed} B · {}",
                                lang.text(
                                    "Journal repaired. Backup",
                                    "أُصلح السجل. النسخة الاحتياطية"
                                ),
                                backup.display()
                            )
                        })
                    }
                };
                send(
                    &sender,
                    &ctx,
                    Message::RecoveryAction(result.map_err(|error| format!("{error:#}"))),
                );
            });
        }
    }
}

impl Center {
    fn suggest_destinations(&mut self, journal: &Path) {
        if self.report.is_empty() && self.backup.is_empty() && self.restored.is_empty() {
            let path = paths::display_path(journal).display();
            self.report = format!("{path}.diagnostic.json");
            self.backup = format!("{path}.bak");
            self.restored = format!("{path}.retained.zip");
        }
    }
}

enum Action {
    Export(PathBuf),
    Repair(PathBuf),
    Restore(PathBuf),
}

fn show_operation(
    ui: &mut egui::Ui,
    lang: Language,
    operation: &arcsafe_core::RecoveryOperation,
    only_problems: &mut bool,
) {
    if operation.mode == arcsafe_core::Mode::MaxSpace {
        crate::metric(
            ui,
            lang.text("Original archive size", "الحجم الأصلي للأرشيف"),
            crate::bytes(operation.original_bytes),
        );
        crate::metric(
            ui,
            lang.text("Recorded archive length", "حجم الأرشيف المسجل"),
            crate::bytes(operation.recorded_length),
        );
        if let Some(frontier) = operation.verified_frontier {
            crate::metric(
                ui,
                lang.text(
                    "Verified end of retained archive data",
                    "نهاية بيانات الأرشيف المتبقية التي اجتازت التحقق",
                ),
                crate::bytes(frontier),
            );
        }
    }
    for issue in &operation.issues {
        ui.colored_label(
            ui.visuals().error_fg_color,
            crate::locale::diagnostic(issue),
        );
    }
    let verified = operation
        .files
        .iter()
        .filter(|file| file.state == RecoveryFileState::Verified)
        .count();
    let required = operation
        .files
        .iter()
        .filter(|file| file.state == RecoveryFileState::Required)
        .count();
    let remaining = operation.files.len() - verified - required;
    crate::metric(
        ui,
        lang.text(
            "Verified · Required · Remaining",
            "اجتازت التحقق · مطلوبة للاستئناف · متبقية",
        ),
        format!("{verified} · {required} · {remaining}"),
    );
    ui.collapsing(
        lang.text("Paths needed for resume", "المسارات اللازمة للاستئناف"),
        |ui| {
            for path in operation
                .source_required
                .iter()
                .chain(operation.stage_required.iter())
            {
                ui.label(paths::display_path(path).display().to_string());
            }
        },
    );
    ui.collapsing(
        lang.text("File verification", "التحقق من الملفات"),
        |ui| {
            ui.checkbox(
                only_problems,
                lang.text("Show required files only", "اعرض الملفات المطلوبة فقط"),
            );
            let list: Vec<_> = operation
                .files
                .iter()
                .filter(|file| !*only_problems || file.state == RecoveryFileState::Required)
                .collect();
            let row = ui.text_style_height(&egui::TextStyle::Body);
            egui::ScrollArea::vertical()
                .id_salt("recovery_files")
                .max_height(165.0)
                .show_rows(ui, row, list.len(), |ui, range| {
                    for index in range {
                        let file = list[index];
                        let status = match file.state {
                            RecoveryFileState::Verified => lang.text("Verified", "متحقق منه"),
                            RecoveryFileState::Required => lang.text("Required", "مطلوب"),
                            RecoveryFileState::Pending => {
                                lang.text("Pending checkpoint", "بانتظار نقطة الحفظ")
                            }
                            RecoveryFileState::Remaining => lang.text("Remaining", "متبقٍ"),
                        };
                        let detail = file
                            .problem
                            .as_deref()
                            .map(str::to_owned)
                            .or_else(|| file.output.as_ref().map(|path| path.display().to_string()))
                            .unwrap_or_default();
                        ui.label(format!(
                            "{status} · {}",
                            crate::locale::diagnostic(&file.member)
                        ))
                        .on_hover_text(detail);
                    }
                });
        },
    );
}
