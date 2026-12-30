#![deny(unsafe_code)]
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod appearance;
mod archive_tree;
#[cfg(windows)]
mod drag;
mod explorer;
mod extract_ui;
mod locale;
mod manager;
mod pack;
mod pack_max;
mod paths;
#[cfg(windows)]
mod queue;
mod recent;
mod recovery_center;
mod settings;
mod sidebar;
mod space;
mod text_input;
mod translations;
#[cfg(windows)]
mod updates;

use arcsafe_core::smart::{self, ExtractionMode};
use arcsafe_core::{
    Event, ExistingFiles, ExtractionOptions, IntegrityReport, JournalStatus, MaxSpaceReport, Mode,
    Preflight, Refusal, RefusalKind, Request, SOLE_COPY_WARNING, SPLIT_DELETE_WARNING,
    SalvagePreview, SalvageReport, SalvageState,
};
use eframe::egui;
use extract_ui::progress::{WaitForSpace, WriteSpeed};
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
            if action == "--queue-worker" {
                if let Err(error) = queue::worker::main() {
                    eprintln!("{error:#}");
                    std::process::exit(1);
                }
                return Ok(());
            }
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
            .with_inner_size([1180.0, 790.0])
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
            #[cfg(windows)]
            let queue = queue::Panel::load(recent_dir.as_deref());
            let mut app = App {
                logo: Some(appearance::setup(&cc.egui_ctx, settings.theme)),
                recent_dir,
                #[cfg(windows)]
                queue,
                language: settings.language,
                mode: settings.default_mode,
                collision: settings.collision,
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
            #[cfg(windows)]
            if settings.auto_update {
                app.updates.check(&cc.egui_ctx);
            }
            Ok(Box::new(app))
        }),
    )
}

enum Message {
    Managed(Result<manager::Outcome, String>),
    MaxPacked(Result<pack_max::Outcome, String>),
    PackProgress(arcsafe_core::PackProgress),
    Packed(Result<arcsafe_core::PackReport, String>),
    Verified(IntegrityReport),
    SalvageScanned(Result<Arc<SalvagePreview>, String>),
    Salvaged(Result<SalvageReport, String>),
    CredentialResult(Result<(), String>),
    Previewed(Result<Box<archive_tree::Tree>, String>),
    #[cfg(windows)]
    DragPrepared(Result<drag::Prepared, String>),
    Planned(Result<Box<Preflight>, String>),
    FoundJournal(Result<JournalStatus, String>),
    RecoveryDiagnosis(Arc<arcsafe_core::RecoveryDiagnosis>),
    RecoveryScan(Result<arcsafe_core::RecoveryScan, String>),
    RecoveryAction(Result<String, String>),
    LoadedRecent(Result<Vec<recent::Operation>, String>),
    UpdatedRecent(Result<Vec<recent::Operation>, String>),
    Progress(Event, Instant),
    Stopped(Result<PathBuf, JobFailure>),
    CleanupFailed(PathBuf, String),
    GameVerified(Result<arcsafe_core::GameReport, String>),
}

struct JobFailure {
    detail: String,
    kind: Option<RefusalKind>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
enum View {
    #[default]
    Extract,
    Manager,
    Pack,
    #[cfg(windows)]
    Queue,
    Resume,
    Integrity,
    Salvage,
    Settings,
}

#[derive(Default)]
struct App {
    #[cfg(windows)]
    updates: updates::Updater,
    disk: sidebar::DiskUsage,
    collision: Collision,
    language: Language,
    settings: Settings,
    draft_settings: Settings,
    settings_error: Option<String>,
    view: View,
    logo: Option<egui::TextureHandle>,
    archive: String,
    pack: pack::Panel,
    #[cfg(windows)]
    queue: queue::Panel,
    #[cfg(windows)]
    batch: Option<queue::Batch>,
    #[cfg(windows)]
    series: Option<queue::Series>,
    #[cfg(windows)]
    volumes: Option<queue::Volumes>,
    manager: manager::Panel,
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
    salvage_archive: String,
    salvage_output: String,
    salvage_preview: Option<Arc<SalvagePreview>>,
    salvage_result: Option<SalvageReport>,
    salvage_confirm: bool,
    mode: ExtractionMode,
    tree: Option<Box<archive_tree::Tree>>,
    #[cfg(windows)]
    prepared_drag: Option<drag::Prepared>,
    preflight: Option<Box<Preflight>>,
    recovery: Option<JournalStatus>,
    recovery_center: recovery_center::Center,
    checked: bool,
    verify_first: bool,
    source_checksum: String,
    messages: Option<Receiver<Message>>,
    control: Option<Arc<AtomicU8>>,
    status: String,
    completed_output: Option<PathBuf>,
    operation_output: Option<PathBuf>,
    game_result: Option<Result<arcsafe_core::GameReport, String>>,
    game_export: Option<Result<(), String>>,
    open_output_error: Option<String>,
    log: VecDeque<String>,
    current: String,
    files: (usize, usize),
    bytes: (u64, u64),
    space_report: Option<MaxSpaceReport>,
    space_sample: Option<arcsafe_core::SpaceSample>,
    max_space_failure: Option<JobFailure>,
    cleanup_failure: Option<String>,
    write_speed: WriteSpeed,
    waiting_for_space: Option<WaitForSpace>,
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
        self.queue.tick(ctx, self.messages.is_some());
        #[cfg(windows)]
        if self.queue.exclusive() {
            self.view = View::Queue;
        }
        #[cfg(windows)]
        if !self.queue.exclusive()
            && self.explorer_picker_at.is_some_and(|at| {
                let remaining = at.saturating_duration_since(Instant::now());
                ctx.request_repaint_after(remaining);
                remaining.is_zero()
            })
        {
            self.explorer_picker_at = None;
            if let Some(output) = paths::pick_output(frame, self.language, &self.output) {
                self.output = output.display().to_string();
                self.preflight(ctx, false);
            }
        }
        let foreground_available = self.messages.is_none();
        #[cfg(windows)]
        let foreground_available = foreground_available && !self.queue.exclusive();
        if foreground_available && let Some(launch) = self.explorer_launch.take() {
            self.collision = self.settings.collision;
            self.archive = launch.archive.display().to_string();
            self.clear_source();
            self.output = default_output(&launch.archive);
            #[cfg(windows)]
            self.detect_volumes(true);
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
                    .iter()
                    .filter_map(|file| file.path.clone())
                    .collect::<Vec<_>>()
            });
            if !dropped.is_empty() {
                self.handle_drop(dropped);
            }
        }
        self.sidebar(ctx, busy);
        let padding = if ctx.available_rect().width() > 760.0 {
            26
        } else {
            12
        };
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(ctx.style().visuals.panel_fill)
                    .inner_margin(egui::Margin::symmetric(padding, 14)),
            )
            .show(ctx, |ui| {
                ui.with_layout(egui::Layout::top_down(self.language.align()), |ui| {
                    self.toolbar(ui);
                    let view = self.view;
                    egui::ScrollArea::vertical()
                        .id_salt(view)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.push_id(view, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.spacing_mut().item_spacing.y = 14.0;
                                self.page_title(ui, busy);
                                if Self::disk_in_content(ctx) {
                                    self.show_disk(ui);
                                }
                                match view {
                                    View::Settings => {
                                        self.preferences(ui);
                                        #[cfg(windows)]
                                        self.explorer_settings(ui);
                                    }
                                    View::Pack | View::Manager => {
                                        appearance::panel(ui).show(ui, |ui| {
                                            ui.set_min_width(ui.available_width());
                                            if view == View::Pack {
                                                self.pack.show(
                                                    ui,
                                                    frame,
                                                    self.language,
                                                    busy,
                                                    &mut self.messages,
                                                );
                                            } else {
                                                self.manager.show(
                                                    ui,
                                                    frame,
                                                    self.language,
                                                    &mut self.messages,
                                                );
                                            }
                                        });
                                    }
                                    #[cfg(windows)]
                                    View::Queue => {
                                        appearance::panel(ui).show(ui, |ui| {
                                            ui.set_min_width(ui.available_width());
                                            self.queue.show(
                                                ui,
                                                frame,
                                                self.language,
                                                self.settings.options(false).extra_reserve_bytes,
                                            );
                                        });
                                    }
                                    View::Extract => self.extract_setup(ui, ctx, frame, busy),
                                    View::Resume => self.journal_setup(ui, ctx, frame, busy),
                                    View::Integrity => self.integrity_setup(ui, ctx, frame, busy),
                                    View::Salvage => self.salvage_setup(ui, ctx, frame, busy),
                                }
                                if matches!(
                                    view,
                                    View::Extract | View::Resume | View::Integrity | View::Salvage
                                ) {
                                    self.review(ui, ctx, frame, busy || self.messages.is_some());
                                    self.recent_list(ui, ctx, busy || self.messages.is_some());
                                }
                            });
                        });
                });
            });
        self.refresh_disk(ctx);
    }
}

impl App {
    fn handle_drop(&mut self, dropped: Vec<PathBuf>) {
        match self.view {
            View::Pack => return self.pack.add(dropped),
            #[cfg(windows)]
            View::Queue => {
                return self
                    .queue
                    .add(dropped, self.settings.options(false).extra_reserve_bytes);
            }
            _ => {}
        }
        #[cfg(windows)]
        if let Some(drag) = &self.prepared_drag
            && dropped.iter().any(|path| drag.contains(path))
        {
            self.status = "Drop the selection into an Explorer folder.".into();
            return;
        }
        #[cfg(windows)]
        if !matches!(self.view, View::Manager | View::Integrity | View::Salvage) {
            self.view = View::Extract;
            self.select_archives(dropped, false);
            return;
        }
        let Some(path) = dropped.into_iter().next() else {
            return;
        };
        if self.view == View::Manager {
            self.manager.set_archive(path);
        } else if self.view == View::Salvage {
            self.salvage_archive = path.display().to_string();
            self.salvage_output = format!("{}.salvaged", path.display());
            self.reset_salvage();
        } else if self.view == View::Integrity {
            self.verify_archive = path.display().to_string();
            self.verify_rar_parts.clear();
            self.verify_password.zeroize();
            self.verify_remember_password = false;
        } else {
            self.view = View::Extract;
            self.archive = path.display().to_string();
            self.clear_source();
            self.collision = self.settings.collision;
            self.output = default_output(&path);
            self.journal.clear();
        }
        self.status.clear();
        self.reset_progress();
        self.reset_report();
    }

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

    fn switch_view(&mut self, view: View) {
        self.pack.clear_password();
        self.manager.clear_password();
        self.view = view;
        if view == View::Salvage && self.salvage_archive.is_empty() && !self.archive.is_empty() {
            self.salvage_archive.clone_from(&self.archive);
            self.salvage_output = format!("{}.salvaged", self.archive);
        }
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
        if self.settings.collision != settings.collision {
            self.collision = settings.collision;
        }
        #[cfg(windows)]
        if settings.auto_update != self.settings.auto_update {
            self.updates = updates::Updater::default();
            if settings.auto_update {
                self.updates.check(ctx);
            }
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
            #[cfg(windows)]
            ui.checkbox(&mut draft.auto_update, lang.text("Automatically check GitHub for updates at startup", "البحث تلقائيًا عن تحديثات على GitHub عند التشغيل"));
            ui.horizontal_wrapped(|ui| {
                ui.label(lang.text("Language", "اللغة"));
                for language in Language::ALL {
                    ui.radio_value(&mut draft.language, language, language.name());
                }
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
                ui.radio_value(&mut draft.default_mode, ExtractionMode::Safe, "Safe");
                ui.radio_value(&mut draft.default_mode, ExtractionMode::MaxSpace, "Max-Space");
                ui.radio_value(&mut draft.default_mode, ExtractionMode::Smart, "Smart");
            });
            ui.weak(lang.text(
                "Max-Space always asks before changing the archive.",
                "يتطلب Max-Space تأكيدك قبل تعديل الأرشيف في كل مرة.",
            ));
            ui.horizontal_wrapped(|ui| {
                ui.label(lang.text("Minimum free space", "الحد الأدنى للمساحة الحرة"));
                ui.add(
                    egui::DragValue::new(&mut draft.reserve_mib)
                        .range(0..=ExtractionOptions::MAX_RESERVE_MIB)
                        .suffix(" MiB"),
                );
            });
            ui.weak(lang.text(
                "Applies to the output and journal volumes. The output also has an 8 MiB margin.",
                "ينطبق الحد على وحدتي تخزين المخرجات والسجل.\nيُضاف هامش قدره \u{200e}8 MiB على وحدة تخزين المخرجات.",
            ));
            ui.label(lang.text(
                "If output paths already exist",
                "عند تعارض ملفات أو مجلدات الإخراج",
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
                ui.radio_value(&mut draft.collision, Collision::Skip, lang.text("Skip", "تخطّي"));
                ui.radio_value(&mut draft.collision, Collision::KeepBoth, lang.text("Keep both", "الاحتفاظ بالنسختين"));
            });
            ui.weak(lang.text(
                "Replace, Skip and Keep both apply to Safe. Keep both adds a number, as in name (2).ext.",
                "تتوفر خيارات الاستبدال والتخطي والاحتفاظ بالنسختين في وضع Safe.\nعند الاحتفاظ بالنسختين، يُضاف رقم إلى اسم الملف الجديد، مثل name (2).ext.",
            ));
            ui.checkbox(
                &mut draft.close_progress,
                lang.text(
                    "Close progress details when extraction succeeds",
                    "إغلاق تفاصيل التقدم بعد نجاح الاستخراج",
                ),
            );
            appearance::disclosure(ui, lang, "preferences_advanced", lang.text("Advanced options", "خيارات متقدمة"), false, |ui| {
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
                ui.label(lang.text("Parallel decode workers", "عدد عمليات فك الضغط المتوازية"));
                ui.add(
                    egui::DragValue::new(&mut draft.workers)
                        .range(1..=ExtractionOptions::MAX_WORKERS),
                );
            });
            });
            if let Some(error) = &self.settings_error {
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    lang.text(
                        "Could not read or save local preferences.",
                        "تعذرت قراءة التفضيلات المحلية أو حفظها.",
                    ),
                );
                locale::technical_details(ui, lang, error);
            }
            if ui
                .add(appearance::primary(
                    lang.text("Save preferences", "حفظ التفضيلات"),
                ))
                .clicked()
                && self.save_settings(ui.ctx(), self.draft_settings)
            {
                self.status = "Preferences saved".into();
            }
            if self.status == "Preferences saved" && self.settings == self.draft_settings {
                ui.colored_label(
                    ui.visuals().hyperlink_color,
                    lang.text("Preferences saved", "حُفظت التفضيلات"),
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

    fn recent_list(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, busy: bool) {
        if matches!(self.view, View::Integrity | View::Salvage)
            || (self.recent.is_empty() && self.recent_error.is_none())
        {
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
                        "تعذر الوصول إلى عمليات الاستخراج الأخيرة",
                    ),
                );
                locale::technical_details(ui, lang, error);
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
                                        egui::Button::new(lang.text("Review", "مراجعة")),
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

    fn review(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        frame: &eframe::Frame,
        busy: bool,
    ) {
        if self.view == View::Salvage {
            self.salvage_review(ui, busy);
            return;
        }
        if self.view == View::Integrity {
            self.integrity_review(ui, busy);
            return;
        }
        let lang = self.language;
        if self.view == View::Resume {
            self.recovery_tools(ui, ctx, frame, busy);
        }
        if self.view == View::Extract
            && self.mode != ExtractionMode::MaxSpace
            && self.control.is_none()
            && self.completed_output.is_none()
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
        if self.view == View::Extract
            && !busy
            && self.preflight.is_none()
            && self.status.is_empty()
            && self.max_space_failure.is_none()
            && self.completed_output.is_none()
            && self.control.is_none()
        {
            return;
        }
        appearance::panel(ui).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            if self.view == View::Resume {
                // Recovery information takes the place of the preflight in this panel.
                if let Some(record) = &self.recovery {
                    ui.label(
                        egui::RichText::new(lang.text("Journal checkpoint", "نقطة الحفظ")).strong(),
                    );
                    metric(
                        ui,
                        lang.text("Recorded entries", "العناصر المسجلة"),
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
                            "اترك الأرشيف ومجلد الإخراج والسجل في مواقعها الحالية.",
                        ));
                    }
                } else if !busy && self.status.is_empty() {
                    ui.label(lang.text(
                        "Open a journal to inspect the saved checkpoint.",
                        "افتح سجل العملية لعرض نقطة الحفظ.",
                    ));
                }
            } else if let Some(report) = &self.preflight {
                report_ui(ui, lang, report, self.destination_volume(&report.output));
                if !busy {
                    let prefer_speed = report.release_recommendation.is_some();
                    if report.speed_preference_available
                        && ui
                            .button(space::preference_action(lang, prefer_speed))
                            .clicked()
                    {
                        self.preflight_with_preference(ctx, false, !prefer_speed);
                    } else if ui
                        .button(
                            lang.text("Change destination or options", "غيّر الوجهة أو الخيارات"),
                        )
                        .clicked()
                    {
                        self.reset_report();
                        self.reset_progress();
                        self.status.clear();
                    }
                }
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
            mode: self.mode.initial_mode(),
        }
    }

    fn reset_report(&mut self) {
        self.integrity = None;
        self.reset_salvage();
        self.preflight = None;
        self.recovery = None;
        self.recovery_center.clear_review();
        self.prepared_plan_changed();
    }

    fn reset_progress(&mut self) {
        self.completed_output = None;
        self.operation_output = None;
        self.game_result = None;
        self.game_export = None;
        self.open_output_error = None;
        self.files = (0, 0);
        self.bytes = (0, 0);
        self.space_report = None;
        self.space_sample = None;
        self.max_space_failure = None;
        self.cleanup_failure = None;
        self.write_speed = WriteSpeed::default();
        self.waiting_for_space = None;
        self.current.clear();
        self.log.clear();
    }

    fn preflight(&mut self, ctx: &egui::Context, here: bool) {
        self.preflight_with_preference(ctx, here, false);
    }

    fn preflight_with_preference(&mut self, ctx: &egui::Context, here: bool, prefer_speed: bool) {
        let selection = if self.mode != ExtractionMode::MaxSpace {
            self.tree.as_ref().and_then(|tree| tree.selection())
        } else {
            None
        };
        self.reset_report();
        self.reset_progress();
        self.status = "Reading archive metadata and checking free space…".into();
        let job = self.request();
        let mode = self.mode;
        let settings = Settings {
            collision: self.collision,
            ..self.settings
        };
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
                options.prefer_speed = prefer_speed;
                if matches!(mode, ExtractionMode::Smart | ExtractionMode::Game) {
                    if mode == ExtractionMode::Game {
                        options.game = true;
                        options.existing_files = ExistingFiles::Refuse;
                    }
                    if options.workers == 1 {
                        options.workers = smart::DEFAULT_WORKER_CAP;
                    }
                    return smart::plan_smart(
                        job,
                        options,
                        selection.clone(),
                        checksum.as_ref(),
                        &rar_parts,
                        secret,
                    );
                }
                if job.mode == Mode::MaxSpace {
                    options.existing_files = ExistingFiles::Refuse;
                    options.verify_first = verify_first;
                    options.rar_split = rar_split;
                    options.encrypted_zip = encrypted_zip;
                    options.hole_punch = compressed_sparse;
                    options.auto_max_space = !encrypted_zip && !compressed_sparse && !rar_split;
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
                "Use the Extract tab when you add RAR parts manually.",
                "استخدم تبويب الاستخراج عند إضافة أجزاء RAR يدويًا.",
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
                egui::Button::new(
                    lang.text("Prepare selection to drag", "تجهيز الملفات المحددة للسحب"),
                ),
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

    fn reset_salvage(&mut self) {
        self.salvage_preview = None;
        self.salvage_result = None;
        self.salvage_confirm = false;
    }

    fn salvage_setup(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        frame: &eframe::Frame,
        busy: bool,
    ) {
        let lang = self.language;
        appearance::panel(ui).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(lang.text(
                "Scan the archive and recover only verified files to a new folder.",
                "افحص الأرشيف واحفظ الملفات التي يجتاز محتواها التحقق في مجلد جديد.",
            ));
            ui.add_enabled_ui(!busy, |ui| {
                if paths::field(
                    ui,
                    frame,
                    lang,
                    lang.text("Archive", "الأرشيف"),
                    &mut self.salvage_archive,
                    Picker::Archive,
                ) {
                    self.reset_salvage();
                    self.salvage_output = if self.salvage_archive.trim().is_empty() {
                        String::new()
                    } else {
                        format!("{}.salvaged", self.salvage_archive.trim())
                    };
                    self.status.clear();
                }
                paths::field(
                    ui,
                    frame,
                    lang,
                    lang.text("Output", "مجلد الإخراج"),
                    &mut self.salvage_output,
                    Picker::Output,
                );
                if ui
                    .add_enabled(
                        !self.salvage_archive.trim().is_empty(),
                        appearance::primary(
                            lang.text("Scan for recoverable files", "البحث عن ملفات قابلة للإنقاذ"),
                        ),
                    )
                    .clicked()
                {
                    let archive = PathBuf::from(self.salvage_archive.trim());
                    self.reset_salvage();
                    self.status = "Scanning archive…".into();
                    self.spawn(ctx, move |sender, ctx| {
                        send(
                            &sender,
                            &ctx,
                            Message::SalvageScanned(
                                arcsafe_core::scan_salvage(&archive)
                                    .map(Arc::new)
                                    .map_err(|e| format!("{e:#}")),
                            ),
                        );
                    });
                }
                if let Some(preview) = self.salvage_preview.clone() {
                    let needs = preview.report().requires_skip_confirmation();
                    if needs {
                        ui.checkbox(
                            &mut self.salvage_confirm,
                            lang.text(
                                "I approve skipping damaged or unknown members",
                                "أوافق على تجاوز الملفات التالفة أو التي يتعذر تحديدها",
                            ),
                        );
                    }
                    let ready = preview.report().recoverable_count() > 0
                        && !self.salvage_output.trim().is_empty()
                        && (!needs || self.salvage_confirm)
                        && self.salvage_result.is_none();
                    if ui
                        .add_enabled(
                            ready,
                            appearance::primary(lang.text(
                                "Recover verified files",
                                "إنقاذ الملفات التي اجتازت التحقق",
                            )),
                        )
                        .clicked()
                    {
                        let output = PathBuf::from(self.salvage_output.trim());
                        let confirmed = self.salvage_confirm;
                        self.status = "Recovering verified files…".into();
                        self.spawn(ctx, move |sender, ctx| {
                            send(
                                &sender,
                                &ctx,
                                Message::Salvaged(
                                    arcsafe_core::salvage(&preview, &output, confirmed)
                                        .map_err(|e| format!("{e:#}")),
                                ),
                            );
                        });
                    }
                }
            });
        });
    }

    fn salvage_review(&mut self, ui: &mut egui::Ui, busy: bool) {
        let lang = self.language;
        if !busy
            && self.status.is_empty()
            && self.salvage_result.is_none()
            && self.salvage_preview.is_none()
        {
            return;
        }
        appearance::panel(ui).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            heading(ui, lang, "Salvage report", "تقرير الإنقاذ");
            if busy {
                ui.spinner();
            }
            if !self.status.is_empty() {
                self.show_status(ui, lang);
            }
            if let Some(report) = self
                .salvage_result
                .as_ref()
                .or_else(|| self.salvage_preview.as_ref().map(|p| p.report()))
            {
                if !report.inventory_complete {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        lang.text(
                            "Incomplete inventory; later members may be unknown.",
                            "فهرس الأرشيف غير مكتمل. قد توجد ملفات أخرى تعذر تحديدها.",
                        ),
                    );
                    if let Some(note) = &report.inventory_warning {
                        ui.label(locale::diagnostic(note));
                    }
                }
                let recovered = report
                    .entries
                    .iter()
                    .filter(|e| e.state == SalvageState::Recovered)
                    .count();
                metric(
                    ui,
                    lang.text("Recoverable files", "الملفات القابلة للإنقاذ"),
                    report.recoverable_count(),
                );
                metric(ui, lang.text("Recovered", "تم إنقاذها"), recovered);
                metric(
                    ui,
                    lang.text(
                        "Skipped or unavailable",
                        "ملفات تم تجاوزها أو تعذر الوصول إليها",
                    ),
                    report.entries.len() - report.recoverable_count() - recovered,
                );
                egui::ScrollArea::vertical()
                    .id_salt("salvage-entries")
                    .max_height(440.0)
                    .show(ui, |ui| {
                        for item in &report.entries {
                            let label = match item.state {
                                SalvageState::Recoverable => lang.text("Verified", "متحقق منه"),
                                SalvageState::Recovered => lang.text("Recovered", "تم الإنقاذ"),
                                SalvageState::Corrupt => lang.text("Corrupt", "تالف"),
                                SalvageState::Missing => lang.text("Missing data", "بيانات مفقودة"),
                                SalvageState::Unsupported => lang.text("Unsupported", "غير مدعوم"),
                                SalvageState::Unsafe => lang.text("Unsafe path", "مسار غير آمن"),
                                SalvageState::NotRecovered => {
                                    lang.text("Not recovered", "لم يتم الإنقاذ")
                                }
                            };
                            ui.group(|ui| {
                                ui.label(locale::diagnostic(&item.path));
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(label);
                                    if let Some(size) = item.size {
                                        ui.label(format!("{size} B"));
                                    }
                                });
                                if !matches!(
                                    item.state,
                                    SalvageState::Recoverable | SalvageState::Recovered
                                ) {
                                    ui.label(locale::diagnostic(&item.reason));
                                }
                                if let Some(warning) = &item.descriptor_warning {
                                    ui.colored_label(
                                        ui.visuals().warn_fg_color,
                                        lang.text(
                                            "Data Descriptor warning",
                                            "تحذير واصف البيانات (Data Descriptor)",
                                        ),
                                    );
                                    ui.label(locale::diagnostic(warning));
                                }
                            });
                        }
                    });
                if let Some(error) = &report.error {
                    ui.colored_label(ui.visuals().error_fg_color, locale::diagnostic(error));
                }
                if let Some(output) = &report.output {
                    ui.label(lang.text(
                        "Detailed JSON report: .arcsafe-salvage.json",
                        "التقرير المفصل: .arcsafe-salvage.json",
                    ));
                    if ui
                        .button(lang.text("Open output folder", "فتح مجلد الإخراج"))
                        .clicked()
                    {
                        self.open_output_error =
                            paths::open_output(output).err().map(|e| format!("{e:#}"));
                    }
                }
            }
            if let Some(error) = &self.open_output_error {
                locale::error(
                    ui,
                    lang,
                    "Could not open the output folder",
                    "تعذر فتح مجلد الإخراج",
                    error,
                );
            }
        });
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
                        appearance::primary(lang.text("Check integrity", "فحص سلامة الأرشيف")),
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
                        lang.text("Verified entries", "العناصر التي اجتازت التحقق"),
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
                    if self.completed_output.is_some() {
                        ui.colored_label(ui.visuals().hyperlink_color, lang.status(&self.status));
                    } else {
                        ui.label(lang.status(&self.status));
                    }
                }
                None => {
                    ui.label(lang.text(
                        "Checks archive data in read-only mode.",
                        "يجري الفحص دون تعديل الأرشيف.",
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
            let diagnosis = Arc::new(arcsafe_core::diagnose_recovery(&journal));
            let result = arcsafe_core::journal_status(&journal).and_then(|status| {
                if let Some(operation) = &recent {
                    anyhow::ensure!(
                        operation.matches(&status),
                        "The journal does not match this recent extraction"
                    );
                }
                Ok(status)
            });
            send(&sender, &ctx, Message::RecoveryDiagnosis(diagnosis));
            send(
                &sender,
                &ctx,
                Message::FoundJournal(result.map_err(|e| format!("{e:#}"))),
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
        let can_resume = self.recovery.as_ref().is_some_and(|status| !status.done)
            && !self.recovery_center.blocked();
        if !can_start && !can_resume {
            return;
        }
        let mode = self
            .recovery
            .as_ref()
            .map(|status| status.mode)
            .or_else(|| self.preflight.as_ref().map(|report| report.mode))
            .unwrap_or(Mode::Safe);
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
        #[cfg(windows)]
        if self.view == View::Extract
            && let Some(series) = &self.series
        {
            ui.separator();
            series.current_label(ui, lang);
            ui.strong(locale::diagnostic(&self.archive));
        }
        if mode == Mode::Safe {
            if replaces_files {
                ui.checkbox(
                    &mut self.checked,
                    lang.text(
                        "I agree to replace the existing files identified during the check",
                        "أوافق على استبدال الملفات الموجودة التي حددها الفحص",
                    ),
                );
            }
        } else {
            max_space_confirmation(
                ui,
                lang,
                &mut self.checked,
                self.recovery
                    .as_ref()
                    .is_some_and(|status| status.deletes_consumed_parts),
            );
        }
        let confirmed = can_extract(mode, replaces_files, self.checked);
        let extract_label = if self
            .preflight
            .as_ref()
            .is_some_and(|report| report.is_selective())
        {
            lang.text("Extract selected", "استخراج العناصر المحددة")
        } else {
            lang.text("Extract", "استخراج")
        };
        let action = |label| {
            if mode == Mode::MaxSpace || replaces_files {
                appearance::permanent(label)
            } else {
                appearance::primary(label)
            }
        };
        ui.horizontal_wrapped(|ui| {
            if can_start && ui.add_enabled(confirmed, action(extract_label)).clicked() {
                self.start(ctx, false);
            }
            if can_resume
                && ui
                    .add_enabled(
                        confirmed,
                        action(lang.text("Resume extraction", "استأنف الاستخراج")),
                    )
                    .clicked()
            {
                self.start(ctx, true);
            }
            if let Some(status) = self.recovery.as_ref().filter(|status| !status.done)
                && ui
                    .button(lang.text("Clean up partial files", "تنظيف الملفات المؤقتة"))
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
                        Message::FoundJournal(result.map_err(|e| format!("{e:#}"))),
                    );
                });
            }
        });
    }

    fn start(&mut self, ctx: &egui::Context, resume: bool) {
        if self.messages.is_some() {
            return;
        }
        let authorized = if resume {
            !self.recovery_center.blocked()
                && self.recovery.as_ref().is_some_and(|status| {
                    !status.done && can_extract(status.mode, status.replaces_files, self.checked)
                })
        } else {
            self.preflight.as_ref().is_some_and(|report| {
                report.can_start()
                    && can_extract(report.mode, report.replaces_files(), self.checked)
            })
        };
        if !authorized {
            return;
        }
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
        let game = resume_status.as_ref().is_some_and(|status| status.game)
            || reviewed.as_ref().is_some_and(|report| report.is_game());
        let confirmed = if cfg!(windows) && self.checked && operation.mode == Mode::MaxSpace {
            arcsafe_core::ExtractionConsent::RemoveAfterVerification
        } else {
            self.checked.into()
        };
        self.checked = false;
        let password = Zeroizing::new(self.password.as_bytes().to_vec());
        self.password.zeroize();
        let remember = std::mem::take(&mut self.remember_password);
        let control = Arc::new(AtomicU8::new(0));
        self.control = Some(Arc::clone(&control));
        self.reset_progress();
        self.operation_output = Some(operation.output.clone());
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
                    send(&sender, &ctx, Message::Progress(event, Instant::now()));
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
                        Message::Progress(
                            Event::Written(std::mem::take(&mut buffered)),
                            Instant::now(),
                        ),
                    );
                    last = Instant::now();
                }
                if !matches!(event, Event::Written(_)) {
                    send(&sender, &ctx, Message::Progress(event, Instant::now()));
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
            if let Err(error) = &result
                && error.is::<arcsafe_core::CleanupFailure>()
            {
                send(
                    &sender,
                    &ctx,
                    Message::CleanupFailed(operation.output, format!("{error:#}")),
                );
                return;
            }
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
            if game && result.is_ok() {
                send(
                    &sender,
                    &ctx,
                    Message::GameVerified(
                        arcsafe_core::game_report(&operation.journal).map_err(|e| format!("{e:#}")),
                    ),
                );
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
                                Message::Progress(..)
                                    | Message::PackProgress(_)
                                    | Message::UpdatedRecent(_)
                                    | Message::CredentialResult(_)
                            )
                        }) {
                            if self.view == View::Pack {
                                let error = self
                                    .language
                                    .text(
                                        "The pack worker stopped unexpectedly.",
                                        "توقفت عملية الضغط بشكل غير متوقع.",
                                    )
                                    .into();
                                messages.push(if self.pack.max_space_selected() {
                                    Message::MaxPacked(Err(error))
                                } else {
                                    Message::Packed(Err(error))
                                });
                            } else if self.view == View::Manager {
                                messages.push(Message::Managed(Err(self
                                    .language
                                    .text(
                                        "Archive manager worker stopped.",
                                        "توقفت عملية إدارة الأرشيف.",
                                    )
                                    .into())));
                            } else {
                                messages.push(Message::Stopped(Err(JobFailure {
                                    detail:
                                        "The worker exited. Check the journal before continuing."
                                            .into(),
                                    kind: None,
                                })));
                            }
                        }
                        break;
                    }
                }
            }
            for message in messages {
                match message {
                    Message::Managed(result) => {
                        self.messages = None;
                        self.manager.finish(result);
                    }
                    Message::MaxPacked(result) => {
                        self.messages = None;
                        self.pack.max_space.finish(result);
                    }
                    Message::PackProgress(progress) => self.pack.progress = Some(progress),
                    Message::Packed(result) => {
                        self.messages = None;
                        self.pack.progress = None;
                        self.pack.result = Some(result);
                    }
                    Message::CredentialResult(result) => {
                        let lang = self.language;
                        self.credential_feedback = Some(match result {
                            Ok(()) => lang
                                .text(
                                    "Password saved in Windows Credential Manager",
                                    "حُفظت كلمة المرور في إدارة بيانات اعتماد ويندوز",
                                )
                                .to_string(),
                            Err(error) => error,
                        });
                    }
                    Message::SalvageScanned(result) => {
                        self.messages = None;
                        self.status.clear();
                        match result {
                            Ok(preview) => self.salvage_preview = Some(preview),
                            Err(error) => self.status = error,
                        }
                    }
                    Message::Salvaged(result) => {
                        self.messages = None;
                        self.status.clear();
                        match result {
                            Ok(report) => self.salvage_result = Some(report),
                            Err(error) => self.status = error,
                        }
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
                            Err(detail) if self.mode == ExtractionMode::MaxSpace => {
                                self.max_space_failure = Some(JobFailure { detail, kind: None });
                            }
                            Err(e) => self.status = e,
                        }
                    }
                    Message::RecoveryDiagnosis(report) => {
                        self.recovery_center.diagnosis = Some(report)
                    }
                    Message::RecoveryScan(result) => {
                        self.messages = None;
                        self.recovery_center.set_scan(result);
                    }
                    Message::RecoveryAction(result) => {
                        self.messages = None;
                        self.recovery_center.feedback = Some(result);
                    }
                    Message::FoundJournal(result) => {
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
                                self.recovery = Some(status);
                            }
                            Err(e) => self.status = e,
                        }
                    }
                    Message::LoadedRecent(result) => {
                        self.messages = None;
                        self.set_recent(result);
                    }
                    Message::UpdatedRecent(result) => self.set_recent(result),
                    Message::Progress(event, at) => self.extraction_event(event, at),
                    Message::GameVerified(report) => self.game_result = Some(report),
                    Message::CleanupFailed(output, detail) => {
                        self.messages = None;
                        self.control = None;
                        self.waiting_for_space = None;
                        self.reset_report();
                        self.status.clear();
                        self.completed_output = Some(output);
                        self.cleanup_failure = Some(detail);
                    }
                    Message::Stopped(result) => {
                        self.messages = None;
                        self.control = None;
                        self.waiting_for_space = None;
                        self.status = match result {
                            Ok(output) => {
                                self.reset_report();
                                // The last cut sample predates unlink of the first part.
                                // On successful Windows Max-Space return all source handles
                                // have closed, including sparse and header-only remnants.
                                if cfg!(windows)
                                    && let Some(report) = self.space_report.as_mut()
                                    && let Some(budget) = report.estimate.and_then(|e| e.budget)
                                {
                                    report.logical_released_bytes = budget.source_logical_bytes;
                                    report.allocated_released_bytes = budget.source_allocated_bytes;
                                }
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
                        #[cfg(windows)]
                        if self.view == View::Extract && self.completed_output.is_some() {
                            self.advance_series(ctx);
                        }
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

    fn extraction_event(&mut self, event: Event, at: Instant) {
        match event {
            Event::Verifying => {
                self.write_speed = WriteSpeed::default();
                self.status = "Verifying checksums…".into();
            }
            Event::Verified => self.status = "Continuing after verification…".into(),
            Event::WaitingForSpace {
                directory,
                available,
                required,
            } => {
                self.write_speed = WriteSpeed::default();
                self.space_sample = None;
                self.waiting_for_space = Some(WaitForSpace {
                    directory,
                    available,
                    required,
                });
                self.status = "Waiting for disk space…".into();
            }
            Event::SpaceAvailable => {
                self.waiting_for_space = None;
                self.status = "Validating the source and journal…".into();
            }
            Event::AdaptiveBatch { .. } | Event::DecodingBatch(_) => {
                self.status = "Extracting…".into();
            }
            Event::Journal(path) => {
                self.journal = paths::display_path(&path).display().to_string();
                self.space_sample = None;
                self.write_speed = WriteSpeed::default();
                self.status = "Extracting…".into();
            }
            Event::File {
                path,
                bytes,
                index,
                total,
            } => {
                self.current = path;
                self.files = (index.saturating_sub(1), total);
                self.bytes = (0, bytes);
                self.write_speed = WriteSpeed::default();
                self.status = "Extracting…".into();
            }
            Event::Written(n) => {
                self.bytes.0 = self.bytes.0.saturating_add(n).min(self.bytes.1);
                if self.write_progress_active() {
                    self.write_speed.record(at, self.bytes.0);
                }
            }
            Event::Published(name) => {
                self.write_speed = WriteSpeed::default();
                if self.log.len() >= 200 {
                    self.log.pop_front();
                }
                self.log.push_back(name);
                self.files.0 = (self.files.0 + 1).min(self.files.1);
            }
            Event::SpaceReport(report) => self.space_report = Some(report),
            Event::SpaceSample(sample) => self.space_sample = Some(sample),
            Event::Released {
                total, allocated, ..
            } => {
                if let Some(report) = &mut self.space_report {
                    report.logical_released_bytes = total;
                    report.allocated_released_bytes = allocated;
                }
            }
            Event::Finished => self.write_speed = WriteSpeed::default(),
        }
    }

    fn write_progress_active(&self) -> bool {
        self.status == "Extracting…"
            && self.waiting_for_space.is_none()
            && self
                .control
                .as_ref()
                .is_some_and(|control| control.load(Ordering::Relaxed) == 0)
    }

    fn show_status(&self, ui: &mut egui::Ui, lang: Language) {
        let status = lang.status(&self.status);
        if self.completed_output.is_some() {
            ui.colored_label(ui.visuals().hyperlink_color, status);
        } else if lang.arabic() && status == self.status {
            let (en, ar) = match self.view {
                View::Salvage => ("Could not recover files", "تعذر إنقاذ الملفات"),
                View::Resume => ("Could not continue recovery", "تعذرت متابعة الاستعادة"),
                _ => ("Could not complete the operation", "تعذر إكمال العملية"),
            };
            locale::error(ui, lang, en, ar, &self.status);
        } else {
            ui.label(status);
        }
    }

    fn progress(&mut self, ui: &mut egui::Ui) {
        let lang = self.language;
        if !self.status.is_empty() {
            self.show_status(ui, lang);
        }
        if let Some(wait) = &self.waiting_for_space {
            wait.show(ui, lang);
        }
        if let Some(error) = &self.max_space_failure {
            space::refusal(ui, lang, error.kind, &error.detail, Mode::MaxSpace);
        }
        if let Some(report) = self.space_report {
            ui.separator();
            space::observed(ui, lang, report.estimate, self.space_sample);
            appearance::disclosure(
                ui,
                lang,
                "running_space_details",
                lang.text("Max-Space report", "تقرير مساحة Max-Space"),
                false,
                |ui| space::report(ui, lang, report.estimate, Some(report)),
            );
        }
        if let Some(folder) = &self.completed_output {
            if let Some(error) = &self.cleanup_failure {
                ui.colored_label(ui.visuals().error_fg_color, lang.text(
                    "Files extracted. Final verification or source deletion failed. Check the output and remaining parts.",
                    "استُخرجت الملفات، لكن تعذّر التحقق النهائي أو حذف المصدر. راجع المخرجات والأجزاء المتبقية.",
                ));
                locale::technical_details(ui, lang, error);
            } else if cfg!(windows) && self.space_report.is_some() {
                ui.label(lang.text(
                    "Output verified. The original archive and its parts were deleted.",
                    "تم التحقق من المخرجات وحذف الأرشيف الأصلي وأجزائه.",
                ));
            }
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
            locale::technical_details(ui, lang, error);
        }
        if let Some(result) = &self.game_result {
            match result {
                Ok(report) => {
                    let verified = report.files.iter().filter(|file| file.verified).count();
                    metric(
                        ui,
                        lang.text("Game files verified", "ملفات اللعبة التي اجتازت التحقق"),
                        format!("{verified}/{}", report.files.len()),
                    );
                    metric(
                        ui,
                        lang.text("Game folder", "مجلد اللعبة"),
                        paths::display_path(&report.game_folder).display(),
                    );
                    if report.executables.is_empty() {
                        ui.label(lang.text(
                            "No Windows executable detected.",
                            "تعذر العثور على ملف تنفيذي لنظام ويندوز.",
                        ));
                    } else {
                        ui.collapsing(
                            lang.text("Detected executables", "الملفات التنفيذية المكتشفة"),
                            |ui| {
                                for path in &report.executables {
                                    ui.label(locale::diagnostic(
                                        &paths::display_path(path).to_string_lossy(),
                                    ));
                                }
                            },
                        );
                    }
                    if !report.verified {
                        ui.colored_label(
                            ui.visuals().error_fg_color,
                            lang.text(
                                "Game verification failed. See the JSON report.",
                                "تعذر التحقق من بعض ملفات اللعبة. راجع تقرير JSON.",
                            ),
                        );
                    }
                    #[cfg(windows)]
                    if ui
                        .button(lang.text("Save game report", "احفظ تقرير اللعبة"))
                        .clicked()
                        && let Some(path) = rfd::FileDialog::new()
                            .set_title(lang.logical("Save game report", "حفظ تقرير اللعبة"))
                            .set_file_name("arcsafe-game-report.json")
                            .save_file()
                    {
                        self.game_export = Some(
                            arcsafe_core::export_game_report(report, &path)
                                .map_err(|e| format!("{e:#}")),
                        );
                    }
                }
                Err(error) => {
                    ui.colored_label(
                        ui.visuals().error_fg_color,
                        lang.text(
                            "Could not verify the game outputs",
                            "تعذر التحقق من مخرجات اللعبة",
                        ),
                    );
                    locale::technical_details(ui, lang, error);
                }
            }
        }
        if let Some(result) = &self.game_export {
            match result {
                Ok(()) => {
                    ui.label(lang.text("Game report saved.", "تم حفظ تقرير اللعبة."));
                }
                Err(error) => locale::error(
                    ui,
                    lang,
                    "Could not save the game report",
                    "تعذر حفظ تقرير اللعبة",
                    error,
                ),
            }
        }
        if let Some(control) = &self.control {
            ui.horizontal_wrapped(|ui| {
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
                    self.write_speed = WriteSpeed::default();
                }
                if ui
                    .add_enabled(
                        state != 2,
                        egui::Button::new(lang.text("Cancel safely", "إلغاء بأمان")),
                    )
                    .clicked()
                {
                    control.store(2, Ordering::Relaxed);
                    self.write_speed = WriteSpeed::default();
                    self.waiting_for_space = None;
                    self.status = "Stopping at the next checkpoint…".into();
                }
            });
            if control.load(Ordering::Relaxed) == 1 {
                ui.label(lang.text("Paused", "متوقف مؤقتًا"));
            }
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
                ui.label(format!("{} / {}", bytes(self.bytes.0), bytes(self.bytes.1)));
            });
            if self.write_progress_active() {
                self.write_speed
                    .show(ui, lang, self.bytes.1.saturating_sub(self.bytes.0));
            }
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
                                lang.text("Verified and saved", "تم التحقق والحفظ"),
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

fn heading(ui: &mut egui::Ui, lang: Language, en: &str, ar: &'static str) {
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
fn can_extract(mode: Mode, replaces_files: bool, checked: bool) -> bool {
    checked || (mode == Mode::Safe && !replaces_files)
}

fn report_ui(ui: &mut egui::Ui, lang: Language, report: &Preflight, volume: Option<&str>) {
    heading(ui, lang, "Preflight", "نتيجة الفحص");
    metric(
        ui,
        lang.text("Destination volume", "وحدة تخزين الوجهة"),
        volume.map_or_else(
            || lang.text("Space unavailable", "تعذّر قراءة المساحة"),
            locale::diagnostic,
        ),
    );
    metric(
        ui,
        lang.text("Destination", "الوجهة"),
        locale::diagnostic(&paths::display_path(&report.output).to_string_lossy()),
    );
    space::summary(ui, lang, report);
    if let Some(reason) = &report.refusal {
        space::refusal(ui, lang, report.refusal_kind, reason, report.mode);
        if report.can_start() {
            ui.label(lang.text(
                "Extraction will wait until space is available.",
                "سينتظر الاستخراج حتى تتوفر مساحة كافية.",
            ));
        } else if report.mode == Mode::MaxSpace
            && report.inspection.safe_refusal.is_none()
            && !matches!(
                report.refusal_kind,
                Some(RefusalKind::OutputSpace { .. } | RefusalKind::JournalSpace { .. })
            )
        {
            ui.label(lang.text("Choose Safe and check again.", "اختر وضع Safe وأعد الفحص."));
        }
    } else {
        ui.colored_label(
            ui.visuals().hyperlink_color,
            lang.text(
                "There is enough space for this plan.",
                "المساحة كافية لهذه الخطة.",
            ),
        );
    }
    space::preference(ui, lang, report);
    for warning in &report.warnings {
        let text = if warning == SOLE_COPY_WARNING {
            lang.text(
                warning,
                "سيزيل البرنامج بيانات الأرشيف الأصلي نهائيًا لتحرير المساحة.",
            )
        } else if warning == SPLIT_DELETE_WARNING {
            split_delete_warning(lang)
        } else {
            locale::preflight_warning(lang, warning)
        };
        ui.colored_label(ui.visuals().warn_fg_color, text);
    }
    appearance::disclosure(
        ui,
        lang,
        "review_details",
        lang.text("Plan details", "تفاصيل الخطة"),
        false,
        |ui| report_details(ui, lang, report),
    );
}

fn report_details(ui: &mut egui::Ui, lang: Language, report: &Preflight) {
    if let Some(decision) = &report.smart {
        use smart::Reason::*;
        let reason = match decision.reason {
            SafeFits => lang.text(
                "Safe fits in the available space.",
                "المساحة المتاحة تكفي للاستخراج في وضع Safe.",
            ),
            SafeRequired => lang.text(
                "The selected extraction options require Safe.",
                "خيارات الاستخراج المحددة تتطلب Safe.",
            ),
            SafeBlocked => lang.text(
                "The Safe check stopped before comparing disk space.",
                "توقف فحص وضع Safe قبل مقارنة المساحة المتاحة بالمطلوبة.",
            ),
            MaxSpaceFits => lang.text(
                "Safe needs more space. The Max-Space plan fits.",
                "يحتاج Safe إلى مساحة إضافية. خطة Max-Space المؤهلة تناسب المساحة.",
            ),
            GameSpacePriority => lang.text(
                "The Max-Space plan prioritizes reclaiming disk space.",
                "تعطي خطة Max-Space الأولوية لتحرير مساحة القرص.",
            ),
            MaxSpaceUnavailable => lang.text(
                "Safe needs more space. No eligible Max-Space plan fits.",
                "يحتاج Safe إلى مساحة إضافية، ولا توجد خطة Max-Space مؤهلة تناسب المساحة.",
            ),
        };
        metric(
            ui,
            if report.is_game() {
                lang.text("Game recommendation", "اقتراح وضع الألعاب")
            } else {
                lang.text("Smart recommendation", "اقتراح Smart")
            },
            match report.mode {
                Mode::Safe => "Safe",
                Mode::MaxSpace => "Max-Space",
            },
        );
        ui.label(reason);
        if let Some(required) = decision.safe_required {
            metric(
                ui,
                lang.text("Safe peak requirement", "ذروة المساحة المطلوبة في Safe"),
                bytes(required),
            );
        }
        if let Some(required) = decision.max_space_required {
            metric(
                ui,
                lang.text(
                    "Max-Space peak requirement",
                    "ذروة المساحة المطلوبة في Max-Space",
                ),
                bytes(required),
            );
        }
        if let Some(refusal) = &decision.max_space_refusal {
            ui.label(refusal);
        }
        if let Some(rate) = decision.read_bytes_per_second {
            metric(
                ui,
                lang.text("Sample source read speed", "عيّنة سرعة قراءة المصدر"),
                format!("{}/s", bytes(rate)),
            );
        }
        metric(
            ui,
            lang.text(
                "Maximum parallel decoding tasks",
                "الحد الأقصى لعمليات فك الضغط المتوازية",
            ),
            decision.workers,
        );
    }
    if report.checked_source_count() > 0 {
        ui.label(lang.text("Source checksums verified", "تم التحقق من بصمات المصدر"));
    }
    if let Some(count) = report.inspection.volume_count {
        metric(ui, lang.text("Archive parts", "أجزاء الأرشيف"), count);
    }
    metric(
        ui,
        if report.is_selective() {
            lang.text("Selected items", "العناصر المحددة")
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
        lang.text("Archive size", "حجم الأرشيف"),
        bytes(report.original_bytes),
    );
    metric(
        ui,
        lang.text("Output size", "حجم المخرجات"),
        bytes(report.output_bytes),
    );
    ui.horizontal_wrapped(|ui| {
        ui.weak(lang.text("Source filesystem", "نظام ملفات المصدر"));
        ui.label(&report.source_filesystem.name);
        ui.separator();
        ui.weak(lang.text("Output filesystem", "نظام ملفات الإخراج"));
        ui.label(&report.output_filesystem.name);
    });
    if let Some(limit) = report.output_filesystem.max_file_bytes {
        metric(
            ui,
            lang.text("Maximum file size", "الحد الأقصى لحجم الملف"),
            bytes(limit),
        );
    }
    if report.mode == Mode::MaxSpace {
        let release = if report.source_filesystem.hole_punching {
            lang.text(
                "Truncation and hole punching",
                "تقليص الأرشيف وتحرير المساحة داخله",
            )
        } else if report.source_filesystem.truncation {
            lang.text("Truncation", "القص")
        } else {
            lang.text("Safe only", "Safe فقط")
        };
        metric(
            ui,
            lang.text(
                "Supported space recovery methods",
                "طرق تحرير المساحة المدعومة",
            ),
            release,
        );
    }
    if report.keep_free_bytes() != 0 {
        metric(
            ui,
            lang.text("Minimum free space", "المساحة الحرة المحجوزة"),
            bytes(report.keep_free_bytes()),
        );
    }
    if report.skipped_count() != 0 {
        metric(
            ui,
            lang.text("Existing files to skip", "ملفات موجودة سيتجاوزها الاستخراج"),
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
        space::report(ui, lang, Some(report.space_estimate()), None);
    }
    space::simulation(ui, lang, report.simulation.as_ref());
}

fn max_space_confirmation(ui: &mut egui::Ui, lang: Language, checked: &mut bool, split: bool) {
    ui.colored_label(ui.visuals().warn_fg_color, lang.text(SOLE_COPY_WARNING, "سيزيل البرنامج بيانات الأرشيف الأصلي نهائيًا لتحرير المساحة.\nإذا كانت هذه نسختك الوحيدة، فلن تتمكن من استعادة الأرشيف."));
    if split {
        ui.colored_label(ui.visuals().warn_fg_color, split_delete_warning(lang));
    }
    let label = if cfg!(windows) {
        lang.text(
            "I agree to free disk space during extraction and permanently delete the archive and any remaining parts after verification",
            "أوافق على تحرير مساحة القرص أثناء الاستخراج، وحذف الأرشيف وأي أجزاء متبقية نهائيًا\nبعد التحقق من الملفات المستخرجة",
        )
    } else {
        lang.text(
            "I confirm permanent release of original archive data",
            "أوافق على إزالة بيانات الأرشيف الأصلي نهائيًا لتحرير المساحة",
        )
    };
    ui.checkbox(checked, label);
}

fn split_delete_warning(lang: Language) -> std::borrow::Cow<'static, str> {
    lang.text(
        "Eligible parts are deleted when the extraction no longer needs them and records the space released. The first part is deleted after final verification.",
        "تُحذف الأجزاء المؤهلة عندما تنتهي الحاجة إليها ويسجل البرنامج المساحة المحررة. يُحذف الجزء الأول بعد التحقق النهائي.",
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
        ui.horizontal_wrapped(|ui| {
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
                                    "تعذر قراءة كلمة المرور المحفوظة بترميز UTF-8",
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
