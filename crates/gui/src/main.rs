#![forbid(unsafe_code)]
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod appearance;
mod locale;

use arcsafe_core::{Event, JournalStatus, Mode, Preflight, Request, SOLE_COPY_WARNING};
use eframe::egui;
use locale::Language;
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

fn main() -> eframe::Result {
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
            Ok(Box::new(App {
                logo: Some(appearance::setup(&cc.egui_ctx)),
                ..App::default()
            }))
        }),
    )
}

enum Message {
    Planned(Result<Box<Preflight>, String>),
    FoundJournal(Result<JournalStatus, String>),
    Progress(Event),
    Stopped(Result<(), String>),
}

#[derive(Default)]
struct App {
    language: Language,
    resume_view: bool,
    logo: Option<egui::TextureHandle>,
    archive: String,
    output: String,
    journal: String,
    password: String,
    mode: Mode,
    preflight: Option<Box<Preflight>>,
    recovery: Option<JournalStatus>,
    checked: bool,
    messages: Option<Receiver<Message>>,
    control: Option<Arc<AtomicU8>>,
    status: String,
    log: VecDeque<String>,
    current: String,
    files: (usize, usize),
    bytes: (u64, u64),
    released: u64,
    allocated_release: Option<u64>,
    speed: f64,
    last_progress: Option<Instant>,
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.receive();
        let busy = self.messages.is_some();
        if !busy {
            let dropped = ctx.input(|input| {
                input
                    .raw
                    .dropped_files
                    .first()
                    .and_then(|file| file.path.clone())
            });
            if let Some(path) = dropped {
                self.resume_view = false;
                self.archive = path.display().to_string();
                self.output = default_output(&path);
                self.journal.clear();
                self.status.clear();
                self.reset_progress();
                self.reset_report();
            }
        }
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(egui::Color32::BLACK)
                    .inner_margin(18),
            )
            .show(ctx, |ui| {
                self.header(ui, busy);
                egui::ScrollArea::vertical().show(ui, |ui| {
                    let rtl = self.language.arabic();
                    if ui.available_width() >= 700.0 {
                        ui.columns(2, |columns| {
                            let (setup, review) = if rtl { (1, 0) } else { (0, 1) };
                            self.setup(&mut columns[setup], ctx, busy);
                            self.review(&mut columns[review], ctx, busy);
                        });
                    } else {
                        self.setup(ui, ctx, busy);
                        self.review(ui, ctx, busy);
                    }
                });
            });
    }
}

impl App {
    fn header(&mut self, ui: &mut egui::Ui, busy: bool) {
        let lang = self.language;
        ui.horizontal(|ui| {
            if let Some(logo) = &self.logo {
                ui.image((logo.id(), egui::vec2(34.0, 34.0)));
            }
            ui.heading(egui::RichText::new("ArcSafe").strong().size(23.0));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .button(if lang.arabic() {
                        "English".into()
                    } else {
                        Language::Arabic.text("", "العربية")
                    })
                    .clicked()
                {
                    self.language = if lang.arabic() {
                        Language::English
                    } else {
                        Language::Arabic
                    };
                }
            });
        });
        ui.separator();
        ui.add_enabled_ui(!busy, |ui| {
            ui.horizontal(|ui| {
                if ui
                    .selectable_label(!self.resume_view, lang.text("Extract", "الاستخراج"))
                    .clicked()
                    && self.resume_view
                {
                    self.resume_view = false;
                    self.status.clear();
                    self.reset_progress();
                    self.reset_report();
                }
                if ui
                    .selectable_label(self.resume_view, lang.text("Resume", "الاستئناف"))
                    .clicked()
                    && !self.resume_view
                {
                    self.resume_view = true;
                    self.status.clear();
                    self.reset_progress();
                    self.reset_report();
                }
            });
        });
    }

    fn setup(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, busy: bool) {
        let lang = self.language;
        appearance::panel().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            heading(ui, lang, "Setup", "الإعداد");
            ui.add_enabled_ui(!busy, |ui| {
                let mut changed = false;
                if !self.resume_view {
                    changed = field(ui, lang.text("Archive", "الأرشيف"), &mut self.archive);
                    if changed && self.output.is_empty() {
                        self.output = default_output(Path::new(&self.archive));
                    }
                    changed |= field(ui, lang.text("Output", "مجلد الإخراج"), &mut self.output);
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
                            "Cuts the original to reclaim space",
                            "يقص الأرشيف الأصلي لتحرير المساحة",
                        )
                    };
                    ui.label(egui::RichText::new(help).weak().small());
                }
                changed |= field(
                    ui,
                    if self.resume_view {
                        lang.text("Journal", "سجل الاستئناف")
                    } else {
                        lang.text("Journal (optional)", "سجل الاستئناف اختياري")
                    },
                    &mut self.journal,
                );
                if changed {
                    self.reset_report();
                }
                if self.resume_view {
                    if ui
                        .add_enabled(
                            !self.journal.trim().is_empty(),
                            egui::Button::new(lang.text("Open journal", "افتح السجل")),
                        )
                        .clicked()
                    {
                        self.lookup(ctx);
                    }
                } else if ui
                    .add_enabled(
                        !self.archive.trim().is_empty() && !self.output.trim().is_empty(),
                        egui::Button::new(
                            lang.text("Check archive and disk space", "افحص الأرشيف والمساحة"),
                        ),
                    )
                    .clicked()
                {
                    self.preflight(ctx);
                }
            });
        });
    }

    fn review(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, busy: bool) {
        let lang = self.language;
        appearance::banner().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                if let Some(logo) = &self.logo {
                    ui.image((logo.id(), egui::vec2(66.0, 66.0)));
                }
                ui.vertical(|ui| {
                    if self.resume_view {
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
        appearance::panel().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            if self.resume_view {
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
                    metric(
                        ui,
                        lang.text("Logical release", "التحرير المنطقي"),
                        bytes(record.recorded_released_bytes),
                    );
                    if let Some(n) = record.recorded_allocated_release {
                        metric(
                            ui,
                            lang.text(
                                "Archive allocation released",
                                "المساحة المحررة من تخصيص الأرشيف",
                            ),
                            bytes(n),
                        );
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
                            appearance::ACCENT,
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
            } else if !busy && self.status.is_empty() {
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
        self.preflight = None;
        self.recovery = None;
        self.checked = false;
    }

    fn reset_progress(&mut self) {
        self.files = (0, 0);
        self.bytes = (0, 0);
        self.released = 0;
        self.allocated_release = None;
        self.speed = 0.0;
        self.last_progress = None;
        self.current.clear();
        self.log.clear();
    }

    fn preflight(&mut self, ctx: &egui::Context) {
        self.reset_report();
        self.reset_progress();
        self.status = "Reading archive metadata and checking free space…".into();
        let job = self.request();
        self.spawn(ctx, move |sender, ctx| {
            send(
                &sender,
                &ctx,
                Message::Planned(
                    arcsafe_core::plan(&job)
                        .map(Box::new)
                        .map_err(|e| format!("{e:#}")),
                ),
            );
        });
    }

    fn lookup(&mut self, ctx: &egui::Context) {
        self.reset_report();
        self.reset_progress();
        self.status = "Checking journal…".into();
        let journal = PathBuf::from(self.journal.trim());
        self.spawn(ctx, move |sender, ctx| {
            send(
                &sender,
                &ctx,
                Message::FoundJournal(
                    arcsafe_core::journal_status(&journal).map_err(|e| format!("{e:#}")),
                ),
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
            .is_some_and(|report| report.refusal.is_none());
        let can_resume = self.recovery.as_ref().is_some_and(|status| !status.done);
        if !can_start && !can_resume {
            return;
        }
        let mode = self
            .recovery
            .as_ref()
            .map_or(self.mode, |status| status.mode);
        if mode == Mode::Safe {
            ui.horizontal(|ui| {
                ui.label(lang.text("ZIP password", "كلمة مرور ZIP"));
                ui.add(
                    egui::TextEdit::singleline(&mut self.password)
                        .password(true)
                        .hint_text(lang.text("When required", "عند الحاجة")),
                );
            });
        } else {
            ui.colored_label(ui.visuals().warn_fg_color, lang.text(SOLE_COPY_WARNING, "سيقص البرنامج الأرشيف الأصلي نهائيا.\nلا يمكن استرجاع الأرشيف إن كان نسختك الوحيدة."));
            ui.checkbox(
                &mut self.checked,
                lang.text(
                    "I confirm permanent truncation of the original archive",
                    "أؤكد قص الأرشيف الأصلي نهائيا",
                ),
            );
        }
        let confirmed = mode == Mode::Safe || self.checked;
        ui.horizontal(|ui| {
            if can_start
                && ui
                    .add_enabled(
                        confirmed,
                        appearance::primary(lang.text("Extract", "استخراج")),
                    )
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
            if can_resume
                && ui
                    .button(lang.text("Clean partial payload", "نظف الملفات المؤقتة"))
                    .clicked()
            {
                self.status = "Checking the checkpoint and cleaning staging…".into();
                let journal = PathBuf::from(self.journal.trim());
                self.spawn(ctx, move |sender, ctx| {
                    let result = arcsafe_core::clean(&journal)
                        .and_then(|_| arcsafe_core::journal_status(&journal));
                    send(
                        &sender,
                        &ctx,
                        Message::FoundJournal(result.map_err(|e| format!("{e:#}"))),
                    );
                });
            }
        });
    }

    fn start(&mut self, ctx: &egui::Context, resume: bool) {
        let job = self.request();
        let reviewed = self.preflight.take();
        let confirmed = self.checked;
        self.checked = false;
        let journal = PathBuf::from(self.journal.trim());
        let password = std::mem::take(&mut self.password).into_bytes();
        let control = Arc::new(AtomicU8::new(0));
        self.control = Some(Arc::clone(&control));
        self.reset_progress();
        self.status = "Validating the source and journal…".into();
        self.spawn(ctx, move |sender, ctx| {
            let mut buffered = 0u64;
            let mut last = Instant::now();
            let observe = |event| {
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
                        2 => anyhow::bail!("Stopped safely. Open the journal to continue."),
                        _ => return Ok(()),
                    }
                }
            };
            let secret = (!password.is_empty()).then_some(password.as_slice());
            let result = if resume {
                arcsafe_core::resume(&journal, confirmed, secret, observe)
            } else if let Some(reviewed) = reviewed {
                arcsafe_core::extract_checked(&job, &reviewed, confirmed, secret, observe)
            } else {
                Err(anyhow::anyhow!("Run preflight before extracting"))
            };
            send(
                &sender,
                &ctx,
                Message::Stopped(result.map_err(|e| format!("{e:#}"))),
            );
        });
    }

    fn receive(&mut self) {
        if let Some(receiver) = &self.messages {
            let mut messages = Vec::new();
            loop {
                match receiver.try_recv() {
                    Ok(message) => messages.push(message),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        if !messages.iter().any(|m| !matches!(m, Message::Progress(_))) {
                            messages.push(Message::Stopped(Err(
                                "The worker exited. Check the journal before continuing.".into(),
                            )));
                        }
                        break;
                    }
                }
            }
            for message in messages {
                match message {
                    Message::Planned(result) => {
                        self.messages = None;
                        self.status.clear();
                        match result {
                            Ok(report) => {
                                if report.journal.exists() {
                                    self.journal = report.journal.display().to_string();
                                }
                                self.preflight = Some(report);
                            }
                            Err(e) => self.status = e,
                        }
                    }
                    Message::FoundJournal(result) => {
                        self.messages = None;
                        self.status.clear();
                        match result {
                            Ok(status) => self.recovery = Some(status),
                            Err(e) => self.status = e,
                        }
                    }
                    Message::Progress(event) => match event {
                        Event::Journal(path) => {
                            self.journal = path.display().to_string();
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
                        Event::Released {
                            total, allocated, ..
                        } => {
                            self.released = total;
                            self.allocated_release = allocated;
                        }
                        Event::Finished => {}
                    },
                    Message::Stopped(result) => {
                        self.messages = None;
                        self.control = None;
                        self.reset_report();
                        self.status =
                            result.map_or_else(|err| err, |()| "Extraction complete".into());
                    }
                }
            }
        }
    }

    fn progress(&mut self, ui: &mut egui::Ui) {
        let lang = self.language;
        if !self.status.is_empty() {
            ui.label(lang.status(&self.status));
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
        if self.files.1 != 0 {
            ui.separator();
            ui.add(
                egui::ProgressBar::new(self.files.0 as f32 / self.files.1 as f32)
                    .text(format!("{} / {}", self.files.0, self.files.1)),
            );
            ui.label(format!(
                "{:?}  ·  {} / {}  ·  {}/s",
                self.current,
                bytes(self.bytes.0),
                bytes(self.bytes.1),
                bytes(self.speed as u64)
            ));
            metric(
                ui,
                lang.text("Logical archive bytes released", "التحرير المنطقي للأرشيف"),
                bytes(self.released),
            );
        }
        if let Some(n) = self.allocated_release {
            metric(
                ui,
                lang.text(
                    "Archive allocation released",
                    "المساحة المحررة من تخصيص الأرشيف",
                ),
                bytes(n),
            );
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
                                line,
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

fn field(ui: &mut egui::Ui, label: impl Into<egui::WidgetText>, value: &mut String) -> bool {
    ui.label(label.into());
    ui.add(egui::TextEdit::singleline(value).desired_width(f32::INFINITY))
        .changed()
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
    ui.separator();
    ui.label(egui::RichText::new(lang.text("Preflight", "نتيجة الفحص")).strong());
    metric(
        ui,
        lang.text("Entries", "الملفات"),
        format!(
            "{} · {} · {}",
            report.inspection.format,
            report.mode,
            report.inspection.entries.len()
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
        lang.text("Free on volume", "المساحة المتاحة"),
        bytes(report.free_bytes),
    );
    if let Some(peak) = report.peak_extra_bytes {
        metric(
            ui,
            lang.text("Peak extra space", "المساحة الإضافية المطلوبة"),
            bytes(peak),
        );
        if report.mode == Mode::MaxSpace {
            metric(
                ui,
                lang.text("Eligible logical release", "التحرير المنطقي المتوقع"),
                bytes(report.estimated_reclaimed_bytes),
            );
        }
    }
    for warning in &report.warnings {
        let text = if warning == SOLE_COPY_WARNING {
            lang.text(warning, "سيقص البرنامج الأرشيف الأصلي نهائيا.")
        } else {
            std::borrow::Cow::Borrowed(warning.as_str())
        };
        ui.colored_label(ui.visuals().warn_fg_color, text);
    }
    if let Some(reason) = &report.refusal {
        ui.colored_label(
            ui.visuals().error_fg_color,
            lang.text("Preflight refused", "لم يجتز الأرشيف الفحص"),
        );
        ui.label(reason);
        if report.mode == Mode::MaxSpace && report.inspection.safe_refusal.is_none() {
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
        ui.colored_label(appearance::ACCENT, status);
    }
}
