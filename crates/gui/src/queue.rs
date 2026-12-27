mod batch;
pub(super) use batch::{Batch, Series, Volumes};
mod windows;
pub mod worker;

use crate::locale::Language;
use anyhow::{Context, Result, ensure};
use arcsafe_core::{Mode, Request};
use eframe::egui;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    process::ChildStdin,
    sync::mpsc::{Receiver, TryRecvError},
    time::{Duration, Instant},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
enum State {
    Waiting,
    Running,
    Paused,
    Complete,
    Failed(String),
}

#[derive(Clone, Serialize, Deserialize)]
struct Job {
    archive: PathBuf,
    output: PathBuf,
    state: State,
    reserve_bytes: u64,
    use_saved: bool,
}

impl Job {
    fn request(&self) -> Request {
        Request {
            archive: self.archive.clone(),
            output: self.output.clone(),
            journal: None,
            mode: Mode::Safe,
        }
    }
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
struct Limits {
    cpu_percent: u32,
    memory_mib: u32,
    read_mib: u32,
    write_mib: u32,
}

struct Active {
    index: usize,
    disks: Option<Vec<u32>>,
    control: Option<ChildStdin>,
    events: Receiver<worker::Reply>,
    progress: Option<(usize, usize)>,
}

impl Active {
    fn pause(&mut self) {
        // An EOF request also pauses a worker whose pipe closed early.
        if let Some(mut input) = self.control.take() {
            let _ = input.write_all(b"pause\n");
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum OnFinish {
    #[default]
    Stay,
    Close,
    Shutdown,
}

struct Store {
    file: PathBuf,
    _lock: File,
}

impl Store {
    fn open(dir: &Path) -> Result<(Self, Vec<Job>)> {
        fs::create_dir_all(dir)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("queue.lock"))?;
        lock.try_lock()
            .context("Extraction Queue is in use by another ArcSafe window")?;
        let file = dir.join("queue.json");
        let jobs = match File::open(&file) {
            Ok(source) => {
                serde_json::from_reader(source).context("Cannot read the extraction queue")?
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error.into()),
        };
        Ok((Self { file, _lock: lock }, jobs))
    }

    fn save(&self, jobs: &[Job]) -> Result<()> {
        let parent = self
            .file
            .parent()
            .context("Missing queue settings directory")?;
        let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer(&mut temporary, jobs)?;
        temporary.flush()?;
        temporary.as_file().sync_all()?;
        temporary.persist(&self.file)?;
        Ok(())
    }
}

#[derive(Default)]
pub struct Panel {
    store: Option<Store>,
    jobs: Vec<Job>,
    active: Vec<Active>,
    limits: Limits,
    parallel: u32,
    armed: bool,
    closing: bool,
    finish: OnFinish,
    confirm_shutdown: bool,
    countdown: Option<Instant>,
    error: Option<String>,
    use_saved: bool,
    destination: Option<PathBuf>,
}

impl Panel {
    pub fn load(dir: Option<&Path>) -> Self {
        let mut panel = Self {
            parallel: 1,
            ..Default::default()
        };
        match dir
            .context("Local queue directory unavailable")
            .and_then(Store::open)
        {
            Ok((store, mut jobs)) => {
                for job in &mut jobs {
                    if matches!(job.state, State::Running) {
                        job.state = State::Paused;
                    }
                }
                panel.store = Some(store);
                panel.jobs = jobs;
            }
            Err(error) => panel.error = Some(format!("{error:#}")),
        }
        panel
    }

    pub fn exclusive(&self) -> bool {
        self.armed || !self.active.is_empty() || self.countdown.is_some()
    }

    pub fn unfinished_journals(&self) -> impl Iterator<Item = PathBuf> + '_ {
        self.jobs.iter().filter_map(|job| {
            if matches!(job.state, State::Complete) {
                return None;
            }
            let mut name = job.output.file_name()?.to_os_string();
            name.push(".arcsafe-journal");
            let path = job.output.with_file_name(name);
            path.is_file().then_some(path)
        })
    }

    fn save(&mut self) -> bool {
        let saved = self
            .store
            .as_ref()
            .context("Queue storage unavailable")
            .and_then(|store| store.save(&self.jobs));
        if let Err(error) = saved {
            self.error = Some(format!("Cannot save queue: {error:#}"));
            self.armed = false;
            self.countdown = None;
            return false;
        }
        true
    }

    pub fn add(&mut self, paths: Vec<PathBuf>, reserve_bytes: u64) {
        if paths.is_empty() || self.exclusive() || self.store.is_none() {
            return;
        }
        self.error = None;
        for source in batch::group(paths) {
            let path = &source.path;
            match self.make_job(
                &source,
                reserve_bytes,
                self.destination.as_deref(),
                self.use_saved,
            ) {
                Ok(job) => self.jobs.push(job),
                Err(error) => self.error = Some(format!("{}: {error:#}", path.display())),
            }
        }
        self.save();
    }

    fn make_job(
        &self,
        source: &batch::Source,
        reserve_bytes: u64,
        destination: Option<&Path>,
        use_saved: bool,
    ) -> Result<Job> {
        let archive = source.path.canonicalize()?;
        ensure!(archive.is_file(), "Choose an archive file");
        let parent = destination
            .or_else(|| archive.parent())
            .context("Missing output parent")?;
        let output = source.output(Some(&parent.canonicalize()?));
        ensure!(
            self.jobs
                .iter()
                .all(|job| job.archive != archive && job.output != output),
            "The archive or destination is already queued"
        );
        Ok(Job {
            archive,
            output,
            state: State::Waiting,
            reserve_bytes,
            use_saved,
        })
    }

    pub fn tick(&mut self, ctx: &egui::Context, foreground_busy: bool) {
        if ctx.input(|input| input.viewport().close_requested()) {
            self.countdown = None;
            self.armed = false;
            if !self.active.is_empty() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.closing = true;
                for active in &mut self.active {
                    active.pause();
                }
            }
        }
        self.receive();
        if self.closing && self.active.is_empty() {
            self.closing = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        if foreground_busy {
            return;
        }
        while self.armed && self.active.len() < self.parallel as usize {
            let candidate = self
                .jobs
                .iter()
                .enumerate()
                .filter(|(_, job)| matches!(job.state, State::Waiting))
                .map(|(index, job)| (index, arcsafe_core::queue_disks(&job.request()).ok()))
                .find(|(_, disks)| {
                    self.active
                        .iter()
                        .all(|worker| disjoint(disks.as_deref(), worker.disks.as_deref()))
                });
            let Some((index, disks)) = candidate else {
                break;
            };
            self.jobs[index].state = State::Running;
            if !self.save() {
                self.jobs[index].state = State::Waiting;
                break;
            }
            match worker::launch(&self.jobs[index], self.limits, ctx) {
                Ok((control, events)) => self.active.push(Active {
                    index,
                    disks,
                    control: Some(control),
                    events,
                    progress: None,
                }),
                Err(error) => {
                    self.jobs[index].state = State::Failed(format!("{error:#}"));
                    self.save();
                }
            }
        }
        if self.armed
            && self.active.is_empty()
            && !self
                .jobs
                .iter()
                .any(|job| matches!(job.state, State::Waiting))
        {
            self.armed = false;
            let shutdown_allowed = std::mem::take(&mut self.confirm_shutdown);
            if !self.jobs.is_empty()
                && self
                    .jobs
                    .iter()
                    .all(|job| matches!(job.state, State::Complete))
            {
                match self.finish {
                    OnFinish::Stay => {}
                    OnFinish::Close => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                    OnFinish::Shutdown if shutdown_allowed => {
                        self.countdown = Some(Instant::now() + Duration::from_secs(30));
                    }
                    OnFinish::Shutdown => {}
                }
                self.finish = OnFinish::Stay;
            }
        }
        if let Some(at) = self.countdown {
            if Instant::now() >= at {
                self.countdown = None;
                if let Err(error) = windows::shutdown() {
                    self.error = Some(format!("{error:#}"));
                }
            } else {
                ctx.request_repaint_after(Duration::from_millis(200));
            }
        } else if self.exclusive() {
            ctx.request_repaint_after(Duration::from_millis(200));
        }
    }

    fn receive(&mut self) {
        let mut changed = false;
        self.active.retain_mut(|active| {
            loop {
                let state = match active.events.try_recv() {
                    Ok(worker::Reply::Progress(index, total)) => {
                        active.progress = Some((index, total));
                        continue;
                    }
                    Ok(worker::Reply::Finished(state)) => state,
                    Err(TryRecvError::Empty) => return true,
                    Err(TryRecvError::Disconnected) => {
                        State::Failed("Queue worker disconnected".into())
                    }
                };
                self.jobs[active.index].state = state;
                changed = true;
                return false;
            }
        });
        if changed {
            self.save();
        }
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        frame: &eframe::Frame,
        lang: Language,
        reserve_bytes: u64,
    ) {
        if let Some(error) = &self.error {
            crate::locale::error(ui, lang, "Queue error", "حدث خطأ في قائمة الانتظار", error);
        }
        if self.store.is_none() {
            return;
        }
        if let Some(at) = self.countdown {
            let seconds = at.saturating_duration_since(Instant::now()).as_secs() + 1;
            ui.label(format!(
                "{} {seconds}",
                lang.text("Windows will shut down in", "سيتم إيقاف تشغيل ويندوز خلال")
            ));
            if ui
                .button(lang.text("Cancel shutdown", "إلغاء إيقاف التشغيل"))
                .clicked()
            {
                self.countdown = None;
            }
            return;
        }
        let idle = !self.exclusive();
        ui.add_enabled_ui(idle, |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui
                    .button(lang.text("Add archives…", "أضف أرشيفات…"))
                    .clicked()
                    && let Some(files) = rfd::FileDialog::new()
                        .set_parent(frame)
                        .set_title(lang.logical(
                            "Add archives to the queue",
                            "إضافة أرشيفات إلى قائمة الانتظار",
                        ))
                        .pick_files()
                {
                    self.add(files, reserve_bytes);
                }
                if ui
                    .button(lang.text("Choose output location…", "اختر مكان الإخراج…"))
                    .clicked()
                {
                    self.destination = rfd::FileDialog::new()
                        .set_parent(frame)
                        .set_title(lang.logical(
                            "Choose where to create the output folders",
                            "اختر مكان إنشاء مجلدات الإخراج",
                        ))
                        .pick_folder();
                }
                if let Some(path) = &self.destination {
                    ui.label(path.display().to_string());
                    if ui
                        .small_button(lang.text("Use archive folder", "استخدم مجلد الأرشيف"))
                        .clicked()
                    {
                        self.destination = None;
                    }
                }
            });
            ui.checkbox(
                &mut self.use_saved,
                lang.text(
                    "Use saved passwords for new jobs",
                    "استخدم كلمات المرور المحفوظة للمهام الجديدة",
                ),
            );
            ui.label(lang.text(
                "Safe extraction · Limits per worker · 0 means unlimited",
                "تُطبّق الحدود على كل عملية استخراج في وضع Safe. تعني القيمة 0 عدم وجود حد.",
            ));
            ui.horizontal_wrapped(|ui| {
                limit(
                    ui,
                    lang.text("Concurrent jobs", "العمليات المتزامنة"),
                    &mut self.parallel,
                    1..=4,
                    "",
                );
                limit(
                    ui,
                    lang.text("CPU", "المعالج"),
                    &mut self.limits.cpu_percent,
                    0..=100,
                    "%",
                );
                limit(
                    ui,
                    lang.text("Memory", "الذاكرة"),
                    &mut self.limits.memory_mib,
                    0..=8192,
                    " MiB",
                );
                limit(
                    ui,
                    lang.text("Read", "القراءة"),
                    &mut self.limits.read_mib,
                    0..=1024,
                    " MiB/s",
                );
                limit(
                    ui,
                    lang.text("Write", "الكتابة"),
                    &mut self.limits.write_mib,
                    0..=1024,
                    " MiB/s",
                );
            });
            ui.horizontal_wrapped(|ui| {
                ui.label(lang.text("After all jobs succeed", "بعد نجاح كل العمليات"));
                ui.radio_value(
                    &mut self.finish,
                    OnFinish::Stay,
                    lang.text("Stay open", "إبقاء البرنامج مفتوحًا"),
                );
                ui.radio_value(
                    &mut self.finish,
                    OnFinish::Close,
                    lang.text("Close ArcSafe", "إغلاق ArcSafe"),
                );
                ui.radio_value(
                    &mut self.finish,
                    OnFinish::Shutdown,
                    lang.text("Shut down Windows", "إيقاف تشغيل ويندوز"),
                );
            });
            if self.finish == OnFinish::Shutdown {
                ui.checkbox(
                    &mut self.confirm_shutdown,
                    lang.text(
                        "Confirm shutdown after this run",
                        "أوافق على إيقاف تشغيل الكمبيوتر بعد نجاح جميع مهام الدفعة",
                    ),
                );
            } else {
                self.confirm_shutdown = false;
            }
        });
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    idle && self
                        .jobs
                        .iter()
                        .any(|job| matches!(job.state, State::Waiting))
                        && (self.finish != OnFinish::Shutdown || self.confirm_shutdown),
                    if self.finish == OnFinish::Shutdown {
                        crate::appearance::permanent(lang.text("Run queue", "تشغيل قائمة الانتظار"))
                    } else {
                        crate::appearance::primary(lang.text("Run queue", "تشغيل قائمة الانتظار"))
                    },
                )
                .clicked()
            {
                self.error = None;
                self.armed = true;
                ui.ctx().request_repaint();
            }
            if ui
                .add_enabled(
                    self.armed || !self.active.is_empty(),
                    egui::Button::new(lang.text("Pause queue", "إيقاف قائمة الانتظار مؤقتًا")),
                )
                .clicked()
            {
                self.armed = false;
                self.confirm_shutdown = false;
                for active in &mut self.active {
                    active.pause();
                }
            }
        });
        ui.separator();
        let mut remove = None;
        let mut changed = false;
        for (index, job) in self.jobs.iter_mut().enumerate() {
            ui.push_id(index, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.strong(crate::locale::file_name(&job.archive));
                    if let Some(active) =
                        self.active.iter_mut().find(|worker| worker.index == index)
                    {
                        if let Some((file, total)) = active.progress {
                            ui.label(format!("{file}/{total}"));
                        }
                        if ui
                            .add_enabled(
                                active.control.is_some(),
                                egui::Button::new(lang.text("Pause", "أوقف مؤقتًا")),
                            )
                            .clicked()
                        {
                            active.pause();
                        }
                    } else {
                        let status = match &job.state {
                            State::Waiting => lang.text("Waiting", "بانتظار التشغيل"),
                            State::Running => lang.text("Running", "قيد التنفيذ"),
                            State::Paused => lang.text("Paused", "متوقفة مؤقتًا"),
                            State::Complete => lang.text("Complete", "اكتملت"),
                            State::Failed(_) => lang.text("Failed", "تعذّرت"),
                        };
                        ui.label(status);
                        if matches!(job.state, State::Paused | State::Failed(_))
                            && ui
                                .small_button(lang.text("Requeue", "إعادة إلى قائمة الانتظار"))
                                .clicked()
                        {
                            job.state = State::Waiting;
                            changed = true;
                        }
                        if idle
                            && ui
                                .small_button(lang.text("Remove", "إزالة من قائمة الانتظار"))
                                .clicked()
                        {
                            remove = Some(index);
                        }
                    }
                });
                ui.weak(crate::locale::diagnostic(
                    &crate::paths::display_path(&job.archive).to_string_lossy(),
                ));
                ui.label(crate::locale::diagnostic(
                    &crate::paths::display_path(&job.output).to_string_lossy(),
                ));
                ui.separator();
                if let State::Failed(error) = &job.state {
                    crate::locale::technical_details(ui, lang, error);
                }
            });
        }
        if let Some(index) = remove {
            self.jobs.remove(index);
            changed = true;
        }
        if changed {
            self.save();
            ui.ctx().request_repaint();
        }
    }
}

fn limit(
    ui: &mut egui::Ui,
    label: impl Into<egui::WidgetText>,
    value: &mut u32,
    range: std::ops::RangeInclusive<u32>,
    units: &str,
) {
    ui.label(label);
    ui.add(egui::DragValue::new(value).range(range).suffix(units));
}

fn disjoint(left: Option<&[u32]>, right: Option<&[u32]>) -> bool {
    left.zip(right)
        .is_some_and(|(left, right)| left.iter().all(|disk| !right.contains(disk)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jobs_can_overlap_only_when_all_disk_numbers_are_disjoint() {
        assert!(disjoint(Some(&[1, 2]), Some(&[3, 4])));
        assert!(!disjoint(Some(&[1, 2]), Some(&[2, 3])));
        assert!(!disjoint(None, Some(&[2])));
        assert!(!disjoint(Some(&[2]), None));
    }

    #[test]
    fn a_confirmed_shutdown_countdown_requires_every_job_to_succeed() {
        let case = |state, confirmed| {
            let mut panel = Panel {
                jobs: vec![Job {
                    archive: "sample.zip".into(),
                    output: "out".into(),
                    state,
                    reserve_bytes: 0,
                    use_saved: false,
                }],
                armed: true,
                parallel: 1,
                finish: OnFinish::Shutdown,
                confirm_shutdown: confirmed,
                ..Panel::default()
            };
            let ctx = egui::Context::default();
            let _frame = ctx.run(egui::RawInput::default(), |ctx| panel.tick(ctx, false));
            assert!(!panel.armed);
            assert!(!panel.confirm_shutdown);
            panel.countdown.is_some()
        };
        assert!(case(State::Complete, true));
        assert!(!case(State::Complete, false));
        assert!(!case(State::Paused, true));
        assert!(!case(State::Failed("test failure".into()), true));
    }

    #[test]
    #[ignore = "requires generated ZIP fixtures on two disposable Windows disks"]
    fn queue_resolves_disjoint_windows_disks() -> Result<()> {
        let first = PathBuf::from(std::env::var("ARCSAFE_QUEUE_DISK_ONE")?);
        let second = PathBuf::from(std::env::var("ARCSAFE_QUEUE_DISK_TWO")?);
        let request = |archive: PathBuf, output: PathBuf| Request {
            archive,
            output,
            journal: None,
            mode: Mode::Safe,
        };
        let left =
            arcsafe_core::queue_disks(&request(first.join("fixture.zip"), first.join("test-a")))?;
        let right =
            arcsafe_core::queue_disks(&request(second.join("fixture.zip"), second.join("test-b")))?;
        let crossed =
            arcsafe_core::queue_disks(&request(first.join("fixture.zip"), second.join("test-c")))?;
        assert!(disjoint(Some(&left), Some(&right)));
        assert!(!disjoint(Some(&left), Some(&crossed)));
        assert!(!disjoint(Some(&right), Some(&crossed)));
        println!("first={left:?}; second={right:?}; crossed={crossed:?}");
        Ok(())
    }
}
