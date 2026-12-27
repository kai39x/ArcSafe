use crate::{Message, locale::Language, paths, send, text_input};
use arcsafe_core::pack_max;
use eframe::egui;
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};

enum Action {
    Start(pack_max::Request),
    Resume(PathBuf),
    Status(PathBuf),
    Restore { job: PathBuf, output: PathBuf },
}

pub enum Outcome {
    Checkpoint(pack_max::Status),
    Restored(usize),
}

pub struct Panel {
    job: String,
    restore: String,
    confirmed: bool,
    level: u8,
    batch_mib: u32,
    pause: Option<Arc<AtomicBool>>,
    result: Option<Result<Outcome, String>>,
}

impl Default for Panel {
    fn default() -> Self {
        Self {
            job: String::new(),
            restore: String::new(),
            confirmed: false,
            level: 5,
            batch_mib: 256,
            pause: None,
            result: None,
        }
    }
}

impl Panel {
    pub fn clear_confirmation(&mut self) {
        self.confirmed = false;
    }

    pub fn finish(&mut self, result: Result<Outcome, String>) {
        self.pause = None;
        self.result = Some(result);
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        frame: &eframe::Frame,
        lang: Language,
        sources: &[PathBuf],
        messages: &mut Option<mpsc::Receiver<Message>>,
    ) {
        let enabled = pack_max::deletion_enabled();
        if enabled {
            ui.label(lang.text(
                "Select regular files from one folder on fixed local Windows NTFS.",
                "اختر ملفات عادية من مجلد واحد على وحدة تخزين محلية ثابتة بنظام NTFS.",
            ));
            ui.label(lang.text(
                "Max-Space permanently deletes verified originals. Keep the job folder and every batch archive.",
                "يحذف Max-Space الملفات الأصلية نهائيًا بعد التحقق منها. احتفظ بمجلد المهمة وأرشيفات جميع الدفعات.",
            ));
        } else {
            ui.label(lang.text(
                "Deleting originals is unavailable in this build. Existing jobs can be checked or restored on Windows NTFS.",
                "لا تدعم هذه النسخة حذف الملفات الأصلية. يمكنك فحص المهام الموجودة أو استعادتها على وحدة تخزين بنظام NTFS في ويندوز.",
            ));
        }
        ui.add_enabled_ui(messages.is_none(), |ui| {
            ui.label(lang.text("Job folder path", "مسار مجلد المهمة"));
            if text_input::field(ui, &mut self.job, "").changed() {
                self.clear_confirmation();
                self.result = None;
            }
            let has_job = !self.job.trim().is_empty();
            if enabled {
                ui.add(
                    egui::Slider::new(&mut self.level, 1..=9)
                        .text(lang.text("Compression level", "مستوى الضغط")),
                );
                ui.horizontal(|ui| {
                    ui.label(lang.text("Batch target (MiB)", "حجم الدفعة المستهدف (MiB)"));
                    ui.add(egui::DragValue::new(&mut self.batch_mib).range(1..=1_048_576));
                });
                ui.checkbox(
                    &mut self.confirmed,
                    lang.text(
                        "I authorize permanent deletion for this run",
                        "أوافق على حذف الملفات الأصلية المؤهلة نهائيًا خلال هذه العملية",
                    ),
                );
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(
                            has_job && self.confirmed && !sources.is_empty(),
                            crate::appearance::permanent(
                                lang.text("Start compression", "ابدأ الضغط"),
                            ),
                        )
                        .clicked()
                    {
                        let request = pack_max::Request {
                            sources: sources.to_vec(),
                            job: PathBuf::from(self.job.trim()),
                            level: self.level,
                            batch_bytes: u64::from(self.batch_mib) << 20,
                        };
                        self.run(ui.ctx(), messages, Action::Start(request));
                    }
                    if ui
                        .add_enabled(
                            has_job && self.confirmed,
                            crate::appearance::permanent(lang.text("Resume", "استأنف")),
                        )
                        .clicked()
                    {
                        self.run(
                            ui.ctx(),
                            messages,
                            Action::Resume(PathBuf::from(self.job.trim())),
                        );
                    }
                });
            }
            if ui
                .add_enabled(
                    has_job,
                    egui::Button::new(lang.text("Check job", "افحص المهمة")),
                )
                .clicked()
            {
                self.run(
                    ui.ctx(),
                    messages,
                    Action::Status(PathBuf::from(self.job.trim())),
                );
            }
            paths::field(
                ui,
                frame,
                lang,
                lang.text("New restore folder", "مجلد الاستعادة الجديد"),
                &mut self.restore,
                paths::Picker::Output,
            );
            if ui
                .add_enabled(
                    has_job && !self.restore.trim().is_empty(),
                    egui::Button::new(lang.text(
                        "Restore verified files",
                        "استعادة الملفات التي اجتازت التحقق",
                    )),
                )
                .clicked()
            {
                let action = Action::Restore {
                    job: PathBuf::from(self.job.trim()),
                    output: PathBuf::from(self.restore.trim()),
                };
                self.run(ui.ctx(), messages, action);
            }
        });
        if let Some(pause) = &self.pause {
            ui.spinner();
            if ui
                .add_enabled(
                    !pause.load(Ordering::Relaxed),
                    egui::Button::new(
                        lang.text("Pause at next checkpoint", "أوقف عند نقطة الحفظ التالية"),
                    ),
                )
                .clicked()
            {
                pause.store(true, Ordering::Relaxed);
            }
        }
        if let Some(result) = &self.result {
            match result {
                Ok(Outcome::Checkpoint(status)) => {
                    ui.label(format!(
                        "{} {}/{}",
                        lang.text("Batches finished", "الدفعات المنتهية"),
                        status.completed_batches,
                        status.total_batches
                    ));
                    ui.label(format!(
                        "{} {}",
                        lang.text("Archived files", "الملفات المؤرشفة"),
                        status.archived_files
                    ));
                    ui.label(format!(
                        "{} {}",
                        lang.text(
                            "Batches that kept the original files",
                            "الدفعات التي احتفظت بالملفات الأصلية"
                        ),
                        status.skipped_batches
                    ));
                }
                Ok(Outcome::Restored(count)) => {
                    ui.label(format!(
                        "{} {count}",
                        lang.text("Restored files", "الملفات المستعادة")
                    ));
                }
                Err(error) => {
                    crate::locale::error(
                        ui,
                        lang,
                        "The compression or recovery operation failed",
                        "تعذرت متابعة الضغط أو الاستعادة",
                        error,
                    );
                }
            }
        }
    }

    fn run(
        &mut self,
        ctx: &egui::Context,
        messages: &mut Option<mpsc::Receiver<Message>>,
        action: Action,
    ) {
        let (sender, receiver) = mpsc::channel();
        *messages = Some(receiver);
        let ctx = ctx.clone();
        let stop = Arc::new(AtomicBool::new(false));
        if matches!(action, Action::Start(_) | Action::Resume(_)) {
            self.pause = Some(Arc::clone(&stop));
        }
        self.clear_confirmation();
        self.result = None;
        thread::spawn(move || {
            let observe = |_| !stop.load(Ordering::Relaxed);
            let result = match action {
                Action::Start(request) => {
                    pack_max::start(&request, true, observe).map(Outcome::Checkpoint)
                }
                Action::Resume(job) => {
                    pack_max::resume(&job, true, observe).map(Outcome::Checkpoint)
                }
                Action::Status(job) => pack_max::status(&job).map(Outcome::Checkpoint),
                Action::Restore { job, output } => {
                    pack_max::restore(&job, &output).map(Outcome::Restored)
                }
            }
            .map_err(|error| format!("{error:#}"));
            send(&sender, &ctx, Message::MaxPacked(result));
        });
    }
}
