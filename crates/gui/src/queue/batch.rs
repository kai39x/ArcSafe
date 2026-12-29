use super::{Job, Mode, OnFinish, Panel};
use crate::{App, ExtractionMode, Language, View, appearance, default_output, locale, paths};
use anyhow::{Context, Result, ensure};
use eframe::egui;
use std::{
    collections::{HashSet, VecDeque},
    path::{Path, PathBuf},
};

pub(crate) struct Volumes {
    stem: String,
    parts: Vec<PathBuf>,
    issue: Option<String>,
}

pub(super) struct Source {
    pub(super) path: PathBuf,
    volumes: Option<Volumes>,
    folder_name: Option<String>,
}

impl Volumes {
    fn discover(path: &Path) -> Option<Self> {
        match arcsafe_core::archive_volumes(path) {
            Ok(Some((stem, parts))) => Some(Self {
                stem,
                parts: parts
                    .iter()
                    .filter_map(|p| p.file_name().map(|name| path.with_file_name(name)))
                    .collect(),
                issue: None,
            }),
            Ok(None) => None,
            Err(e) => Some(Self {
                stem: String::new(),
                parts: vec![path.to_owned()],
                issue: Some(format!("{e:#}")),
            }),
        }
    }

    // A filename such as ".. .part1.rar" must never redirect output to an ancestor.
    fn leaf(&self) -> Option<&str> {
        let stem = self.stem.trim_end_matches(['.', ' ']);
        (!stem.is_empty() && Path::new(stem).file_name() == Some(stem.as_ref())).then_some(stem)
    }

    pub(crate) fn show(&self, ui: &mut egui::Ui, lang: Language) {
        if let Some(error) = &self.issue {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                lang.text(
                    "Check the archive parts before extracting.",
                    "تعذر اكتشاف كل الأجزاء. راجع الملفات قبل الاستخراج.",
                ),
            );
            locale::technical_details(ui, lang, error);
            return;
        }
        let title = format!(
            "{} · {}",
            lang.text("Parts in one archive", "أجزاء أرشيف واحد"),
            self.parts.len()
        );
        appearance::disclosure(
            ui,
            lang,
            "detected_parts",
            title,
            self.parts.len() <= 4,
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    for (index, part) in self.parts.iter().enumerate() {
                        if index != 0 {
                            ui.separator();
                        }
                        ui.weak(locale::file_name(part))
                            .on_hover_text(part.display().to_string());
                    }
                });
            },
        );
    }
}

impl Source {
    fn valid_name(&self) -> bool {
        self.folder_name.as_deref().is_none_or(|name| {
            !name.is_empty()
                && !name.ends_with(['.', ' '])
                && !name.contains(['/', '\\', ':', '?', '*', '|', '<', '>', '"'])
                && Path::new(name).file_name() == Some(name.as_ref())
        })
    }

    pub(super) fn output(&self, parent: Option<&Path>) -> PathBuf {
        let leaf = self
            .folder_name
            .as_deref()
            .filter(|_| self.valid_name())
            .or_else(|| self.volumes.as_ref().and_then(Volumes::leaf));
        let output = match leaf {
            Some(name) => self.path.with_file_name(name),
            None => PathBuf::from(default_output(&self.path)),
        };
        match (parent, output.file_name()) {
            (Some(dir), Some(leaf)) => dir.join(leaf),
            _ => output,
        }
    }
}

// Use the engine's own ordering and folder boundaries, including when only the
// last part is selected. Never concatenate files based on a loose name match.
pub(super) fn group(files: Vec<PathBuf>) -> Vec<Source> {
    let mut seen = HashSet::new();
    let mut sources = Vec::new();
    for file in files {
        let path = paths::display_path(&file).to_owned();
        if seen.contains(&path) {
            continue;
        }
        let volumes = Volumes::discover(&path);
        let first = volumes
            .as_ref()
            .and_then(|v| v.parts.first())
            .unwrap_or(&path)
            .clone();
        if !seen.insert(first.clone()) {
            continue;
        }
        if let Some(parts) = &volumes {
            seen.extend(parts.parts.iter().cloned());
        }
        sources.push(Source {
            path: first,
            volumes,
            folder_name: None,
        });
    }
    sources
}

#[derive(Default)]
pub(crate) struct Batch {
    files: Vec<Source>,
    destination: Option<PathBuf>,
    use_saved: bool,
    error: Option<String>,
}

// Foreground series remain available independently of queued reviews.
pub(crate) struct Series {
    remaining: VecDeque<Source>,
    total: usize,
    mode: ExtractionMode,
    parent: Option<PathBuf>,
    completed: Vec<PathBuf>,
}

impl Series {
    pub(crate) fn current_label(&self, ui: &mut egui::Ui, lang: Language) {
        ui.strong(format!(
            "{}   {} / {}",
            lang.text("Archive", "الأرشيف"),
            self.total - self.remaining.len(),
            self.total
        ));
    }
}

impl App {
    pub(crate) fn detect_volumes(&mut self, suggested: bool) {
        let path = Path::new(self.archive.trim());
        self.volumes = (!path.as_os_str().is_empty())
            .then(|| Volumes::discover(path))
            .flatten();
        if suggested && let Some(name) = self.volumes.as_ref().and_then(Volumes::leaf) {
            self.output = path.with_file_name(name).display().to_string();
        }
    }

    pub(crate) fn select_archives(&mut self, mut files: Vec<PathBuf>, from_picker: bool) {
        if files.is_empty() {
            return;
        }
        let mut batch = self.batch.take().unwrap_or_default();
        let mut current: Vec<PathBuf> = batch.files.iter().map(|s| s.path.clone()).collect();
        if self.series.is_none()
            && self.preflight.is_none()
            && self.completed_output.is_none()
            && !self.archive.trim().is_empty()
            && Path::new(&self.archive).is_file()
        {
            current.push(PathBuf::from(&self.archive));
        }
        current.append(&mut files);
        let mut grouped = group(current);
        for (new, old) in grouped.iter_mut().zip(&mut batch.files) {
            if new.path == old.path {
                new.folder_name = old.folder_name.take();
            }
        }
        batch.files = grouped;
        if batch.files.len() == 1 {
            let source = batch.files.pop().unwrap();
            let suggested = self.output.is_empty()
                || self.output == default_output(Path::new(self.archive.trim()));
            let output = source.output(batch.destination.as_deref());
            self.clear_source();
            if !from_picker || suggested || batch.destination.is_some() {
                self.output = output.display().to_string();
            }
            if !from_picker {
                self.collision = self.settings.collision;
                self.journal.clear();
            }
            self.archive = source.path.display().to_string();
            self.volumes = source.volumes;
            self.reset_report();
            self.reset_progress();
            self.status.clear();
        } else {
            let mode = self.mode;
            self.new_extraction();
            self.mode = mode;
            batch.error = None;
            self.batch = Some(batch);
        }
    }

    fn load_series_item(&mut self, mut series: Series) {
        let Some(source) = series.remaining.pop_front() else {
            return;
        };
        self.new_extraction();
        self.auto_extract = false;
        self.mode = series.mode;
        self.output = source
            .output(series.parent.as_deref())
            .display()
            .to_string();
        self.archive = source.path.display().to_string();
        self.volumes = source.volumes;
        self.series = Some(series);
    }

    pub(crate) fn advance_series(&mut self, ctx: &egui::Context) {
        let Some(mut series) = self.series.take() else {
            return;
        };
        if let Some(output) = &self.completed_output {
            series.completed.push(output.clone());
        }
        if series.remaining.is_empty() {
            self.series = Some(series);
        } else {
            self.load_series_item(series);
            self.preflight(ctx, false);
        }
    }

    pub(crate) fn series_header(&mut self, ui: &mut egui::Ui) {
        let Some(series) = &self.series else { return };
        let lang = self.language;
        let mut skip = false;
        ui.horizontal_wrapped(|ui| {
            series.current_label(ui, lang);
            ui.label(format!(
                "{}   {}",
                lang.text("Completed", "الأرشيفات المكتملة"),
                series.completed.len()
            ));
            if !series.remaining.is_empty() {
                skip = ui
                    .button(lang.text("Skip to next archive", "الانتقال إلى الأرشيف التالي"))
                    .clicked();
            }
        });
        if !series.completed.is_empty() {
            appearance::disclosure(
                ui,
                lang,
                "batch_outputs",
                lang.text("Completed outputs", "مجلدات الإخراج المكتملة"),
                false,
                |ui| {
                    for path in &series.completed {
                        if ui
                            .link(paths::display_path(path).display().to_string())
                            .clicked()
                        {
                            self.open_output_error =
                                paths::open_output(path).err().map(|e| format!("{e:#}"));
                        }
                    }
                },
            );
        }
        if skip {
            self.advance_series(ui.ctx());
        }
    }

    pub(crate) fn batch_setup(&mut self, ui: &mut egui::Ui, frame: &eframe::Frame) {
        let Some(mut batch) = self.batch.take() else {
            return;
        };
        let lang = self.language;
        let mut addition = None;
        appearance::banner(ui).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                if let Some(logo) = &self.logo {
                    ui.image((logo.id(), egui::vec2(56.0, 56.0)));
                }
                let file_count: usize = batch
                    .files
                    .iter()
                    .map(|src| src.volumes.as_ref().map_or(1, |v| v.parts.len()))
                    .sum();
                ui.heading(format!(
                    "{}  {}   ·   {}  {}",
                    lang.text("Files", "الملفات"),
                    file_count,
                    lang.text("Archives", "الأرشيفات"),
                    batch.files.len()
                ));
                if ui
                    .button(lang.text("Browse to add…", "استعراض وإضافة…"))
                    .clicked()
                {
                    addition = paths::pick_archives(frame, lang, &batch.files[0].path);
                }
            });
            ui.label(lang.text(
                "Each archive gets its own output folder. Drop more files here to add them.",
                "لكل أرشيف مجلد مستقل. اسحب ملفات أخرى هنا لإضافتها.",
            ));
        });
        if let Some(files) = addition {
            self.batch = Some(batch);
            self.select_archives(files, true);
            return;
        }
        let mut remove = None;
        appearance::panel(ui).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            egui::ScrollArea::vertical()
                .id_salt("batch_sources")
                .max_height(260.0)
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 6.0;
                    for (index, source) in batch.files.iter_mut().enumerate() {
                        ui.push_id(index, |ui| {
                            ui.horizontal(|ui| {
                                let file = &source.path;
                                if ui.small_button(lang.text("Remove", "إزالة")).clicked() {
                                    remove = Some(index);
                                }
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(locale::file_name(file)).strong(),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(file.display().to_string());
                                if ui
                                    .small_button(if source.folder_name.is_some() {
                                        lang.text("Default name", "الاسم الافتراضي")
                                    } else {
                                        lang.text("Rename folder", "إعادة تسمية المجلد")
                                    })
                                    .clicked()
                                {
                                    source.folder_name = if source.folder_name.is_some() {
                                        None
                                    } else {
                                        source
                                            .output(None)
                                            .file_name()
                                            .map(|n| n.to_string_lossy().into_owned())
                                    };
                                    batch.error = None;
                                }
                            });
                            if let Some(name) = &mut source.folder_name {
                                if crate::text_input::field(ui, name, "").changed() {
                                    batch.error = None;
                                }
                                if !source.valid_name() {
                                    ui.colored_label(
                                        ui.visuals().error_fg_color,
                                        lang.text(
                                            "Enter a folder name only.",
                                            "أدخل اسم المجلد فقط دون مسار.",
                                        ),
                                    );
                                }
                            }
                            if let Some(parts) = &source.volumes {
                                parts.show(ui, lang);
                            }
                            let output = source.output(batch.destination.as_deref());
                            ui.horizontal_wrapped(|ui| {
                                ui.weak(lang.text("Output", "الإخراج"));
                                ui.weak(locale::diagnostic(&output.to_string_lossy()));
                            });
                            ui.separator();
                        });
                    }
                });
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                ui.strong(lang.text("Output folders", "مجلدات الإخراج"));
                if ui
                    .button(lang.text("Choose output location…", "اختر مكان الإخراج…"))
                    .clicked()
                    && let Some(parent) = rfd::FileDialog::new()
                        .set_parent(frame)
                        .set_title(lang.logical(
                            "Choose where to create the output folders",
                            "اختر مكان إنشاء مجلدات الإخراج",
                        ))
                        .pick_folder()
                {
                    batch.destination = Some(parent);
                    batch.error = None;
                }
                if batch.destination.is_some()
                    && ui.button(lang.text("Reset", "إعادة ضبط")).clicked()
                {
                    batch.destination = None;
                    batch.error = None;
                }
            });
            if let Some(parent) = &batch.destination {
                ui.label(locale::diagnostic(&parent.to_string_lossy()));
            } else {
                ui.weak(lang.text("Beside each archive", "بجانب كل أرشيف"));
            }
        });
        if let Some(index) = remove {
            batch.files.remove(index);
            batch.error = None;
            if batch.files.len() == 1 {
                let source = batch.files.pop().unwrap();
                self.output = source
                    .output(batch.destination.as_deref())
                    .display()
                    .to_string();
                self.archive = source.path.display().to_string();
                self.volumes = source.volumes;
            } else {
                self.batch = Some(batch);
            }
            return;
        }
        self.modes(ui);
        let safe = self.mode == ExtractionMode::Safe;
        if safe {
            ui.checkbox(
                &mut batch.use_saved,
                lang.text("Use saved passwords", "استخدم كلمات المرور المحفوظة"),
            );
        } else {
            ui.weak(lang.text("ArcSafe checks each archive in turn and asks for your approval before removing any archive data.",
            "يفحص البرنامج الأرشيفات واحدًا تلو الآخر، ويطلب موافقتك قبل إزالة أي بيانات من كل أرشيف."));
        }
        if let Some(error) = &batch.error {
            ui.colored_label(
                ui.visuals().error_fg_color,
                lang.text(
                    "Check paths and existing queue entries.",
                    "راجع المسارات والمهام الموجودة في قائمة الانتظار.",
                ),
            );
            locale::technical_details(ui, lang, error);
        }
        let start = self.queue.can_start_batch();
        if safe && !start {
            ui.label(lang.text(
                "Review the queue before starting.",
                "راجع قائمة الانتظار قبل التشغيل.",
            ));
        }
        let (submit, queue_max, cancel) = ui
            .horizontal_wrapped(|ui| {
                let action = if !safe {
                    lang.text(
                        "Check first archive and space",
                        "فحص الأرشيف الأول والمساحة المتاحة",
                    )
                } else if start {
                    lang.text("Extract all · Safe", "استخراج الكل · Safe")
                } else {
                    lang.text("Add to queue", "أضف إلى قائمة الانتظار")
                };
                (
                    ui.add_enabled(
                        batch.files.iter().all(Source::valid_name),
                        appearance::primary(action),
                    )
                    .clicked(),
                    self.mode == ExtractionMode::MaxSpace
                        && ui
                            .add_enabled(
                                batch.files.iter().all(Source::valid_name),
                                egui::Button::new(
                                    lang.text("Add to queue", "أضف إلى قائمة الانتظار"),
                                ),
                            )
                            .clicked(),
                    ui.button(lang.text("Cancel", "إلغاء")).clicked(),
                )
            })
            .inner;
        if cancel {
            self.new_extraction();
            return;
        }
        if submit || queue_max {
            let mut outputs = HashSet::new();
            if batch.files.iter().any(|s| {
                !outputs.insert(
                    s.output(batch.destination.as_deref())
                        .to_string_lossy()
                        .to_lowercase(),
                )
            }) {
                batch.error = Some(
                    lang.text(
                        "Two archives would use the same folder. Choose separate locations.",
                        "مجلد الإخراج نفسه محدد لأرشيفين. اختر مجلدًا مستقلًا لكل أرشيف.",
                    )
                    .into_owned(),
                );
            } else if !safe && !queue_max {
                self.load_series_item(Series {
                    total: batch.files.len(),
                    remaining: batch.files.into(),
                    parent: batch.destination,
                    mode: self.mode,
                    completed: Vec::new(),
                });
                self.preflight(ui.ctx(), false);
                return;
            } else {
                match self.queue.enqueue_batch(
                    &batch,
                    self.settings.options(false).extra_reserve_bytes,
                    if queue_max {
                        Mode::MaxSpace
                    } else {
                        Mode::Safe
                    },
                ) {
                    Ok(()) => {
                        self.switch_view(View::Queue);
                        ui.ctx().request_repaint();
                        return;
                    }
                    Err(error) => batch.error = Some(format!("{error:#}")),
                }
            }
        }
        self.batch = Some(batch);
    }
}

impl Panel {
    // Never implicitly start somebody else's waiting jobs or a completion action.
    fn can_start_batch(&self) -> bool {
        self.finish == OnFinish::Stay && !self.jobs.iter().any(Job::pending)
    }

    fn enqueue_batch(&mut self, batch: &Batch, reserve: u64, mode: Mode) -> Result<()> {
        ensure!(!self.exclusive(), "Queue is busy");
        let start = mode == Mode::Safe && self.can_start_batch();
        let original = self.jobs.len();
        let result = (|| {
            for source in &batch.files {
                let job = self
                    .make_job(
                        source,
                        reserve,
                        batch.destination.as_deref(),
                        batch.use_saved,
                        mode,
                    )
                    .with_context(|| source.path.display().to_string())?;
                self.jobs.push(job);
            }
            self.store
                .as_ref()
                .context("Queue unavailable. Close other ArcSafe windows and reopen the app.")?
                .save(&self.jobs)
        })();
        if let Err(error) = result {
            self.jobs.truncate(original);
            return Err(error);
        }
        self.error = None;
        self.confirm_shutdown = false;
        self.armed = start;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn sources(dir: &Path) -> Result<Vec<PathBuf>> {
        let files = vec![dir.join("A file.zip"), dir.join("صور.7z")];
        for file in &files {
            fs::write(file, b"fixture")?;
        }
        Ok(files)
    }

    #[test]
    fn picker_and_drop_support_one_or_many_without_starting_a_job() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let files = sources(dir.path())?;
        for picker in [true, false] {
            let mut app = App::default();
            let choose = |app: &mut App, paths| {
                if picker {
                    app.select_archives(paths, true)
                } else {
                    app.handle_drop(paths)
                }
            };
            choose(&mut app, files.clone());
            assert_eq!(app.batch.as_ref().unwrap().files.len(), 2);
            assert!(!app.queue.exclusive());
            assert!(app.queue.jobs.is_empty());
            app.new_extraction();
            choose(&mut app, vec![files[1].clone()]);
            assert!(app.batch.is_none());
            assert_eq!(Path::new(&app.archive), files[1]);
            assert_eq!(app.output, default_output(&files[1]));
        }
        Ok(())
    }

    #[test]
    fn additions_keep_the_selected_mode_and_group_reversed_rar_parts() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let part1 = dir.path().join("Holiday.part01.rar");
        let part2 = dir.path().join("Holiday.part02.rar");
        let separate = dir.path().join("Other.zip");
        for path in [&part1, &part2, &separate] {
            fs::write(path, b"fixture")?;
        }
        let mut app = App {
            mode: ExtractionMode::MaxSpace,
            ..App::default()
        };
        app.handle_drop(vec![part2.clone()]);
        assert_eq!(app.output, dir.path().join("Holiday").display().to_string());
        assert_eq!(
            app.volumes.as_ref().unwrap().parts,
            vec![part1.clone(), part2]
        );
        app.select_archives(vec![part1, separate], true);
        let batch = app.batch.as_ref().unwrap();
        assert_eq!(batch.files.len(), 2);
        assert_eq!(app.mode, ExtractionMode::MaxSpace);
        assert!(!app.checked);
        Ok(())
    }

    #[test]
    fn next_archive_requires_new_consent_and_uses_its_own_output() -> Result<()> {
        let dir = tempfile::tempdir()?;
        for mode in [ExtractionMode::Smart, ExtractionMode::MaxSpace] {
            let files = group(sources(dir.path())?);
            let mut app = App::default();
            app.load_series_item(Series {
                total: 2,
                mode,
                parent: Some(dir.path().into()),
                remaining: files.into(),
                completed: vec![],
            });
            let first = app.output.clone();
            app.checked = true;
            app.password.push_str("fixture");
            app.journal = "first.journal".into();
            let remaining = app.series.take().unwrap();
            app.load_series_item(remaining);
            assert_ne!(first, app.output);
            assert_eq!(app.mode, mode);
            assert!(!app.checked && !app.auto_extract);
            assert!(app.journal.is_empty() && app.password.is_empty());
        }
        Ok(())
    }

    #[test]
    fn named_folder_for_a_split_set_stays_inside_chosen_parent() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let first = dir.path().join("Project.zip.001");
        let tail = dir.path().join("Project.zip.002");
        fs::write(&first, b"first")?;
        fs::write(&tail, b"second")?;
        let mut files = group(vec![tail, first]);
        let out = dir.path().join("out");
        fs::create_dir(&out)?;
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].output(Some(&out)), out.join("Project"));
        files[0].folder_name = Some("..".into());
        assert!(!files[0].valid_name());
        files[0].folder_name = Some("My archive".into());
        let batch = Batch {
            files,
            destination: Some(out.clone()),
            ..Default::default()
        };
        let mut queue = Panel::load(Some(dir.path()));
        queue.enqueue_batch(&batch, 0, Mode::Safe)?;
        assert_eq!(queue.jobs[0].output, out.canonicalize()?.join("My archive"));
        Ok(())
    }

    #[test]
    fn split_parts_and_duplicate_inputs_create_one_entry() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let a = dir.path().join("photos.z01");
        let b = dir.path().join("photos.zip");
        fs::write(&a, b"first")?;
        fs::write(&b, b"tail")?;
        let groups = group(vec![b.clone(), a.clone(), b]);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].path, a);
        assert_eq!(groups[0].output(None), dir.path().join("photos"));
        Ok(())
    }

    #[test]
    fn batch_uses_separate_safe_outputs_and_persists_before_start() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut queue = Panel::load(Some(dir.path()));
        let parent = dir.path().join("output");
        fs::create_dir(&parent)?;
        let batch = Batch {
            files: group(sources(dir.path())?),
            destination: Some(parent.clone()),
            ..Default::default()
        };
        queue.enqueue_batch(&batch, 123, Mode::Safe)?;
        assert!(queue.armed);
        drop(queue);
        let queue = Panel::load(Some(dir.path()));
        assert_eq!(queue.jobs.len(), 2);
        for (job, path) in queue.jobs.iter().zip(&batch.files) {
            assert_eq!(job.request().mode, arcsafe_core::Mode::Safe);
            assert_eq!(job.reserve_bytes, 123);
            assert_eq!(
                job.output,
                parent
                    .canonicalize()?
                    .join(Path::new(&default_output(&path.path)).file_name().unwrap())
            );
            assert!(!job.use_saved);
        }
        Ok(())
    }

    #[test]
    fn max_space_batch_waits_for_every_archive_even_after_reopen() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut queue = Panel::load(Some(dir.path()));
        queue.confirm_shutdown = true;
        let batch = Batch {
            files: group(sources(dir.path())?),
            use_saved: true,
            ..Default::default()
        };
        queue.enqueue_batch(&batch, 321, Mode::MaxSpace)?;
        assert!(!queue.armed && !queue.confirm_shutdown && !queue.can_start_batch());
        drop(queue);
        let mut queue = Panel::load(Some(dir.path()));
        assert_eq!(queue.jobs.len(), 2);
        for job in &queue.jobs {
            assert!(matches!(job.state, super::super::State::AwaitingApproval));
            assert_eq!(job.request().mode, Mode::MaxSpace);
            assert!(!job.use_saved && job.reserve_bytes == 321);
        }
        assert!(!queue.exclusive());
        queue.enqueue_batch(
            &Batch {
                files: {
                    let extra = dir.path().join("extra.zip");
                    fs::write(&extra, b"fixture")?;
                    group(vec![extra])
                },
                ..Default::default()
            },
            0,
            Mode::Safe,
        )?;
        assert!(!queue.armed);
        Ok(())
    }

    #[test]
    fn duplicate_destination_rolls_back_the_batch() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut queue = Panel::load(Some(dir.path()));
        let mut files = sources(dir.path())?;
        let other = dir.path().join("other");
        fs::create_dir(&other)?;
        let copy = other.join(files[0].file_name().unwrap());
        fs::copy(&files[0], &copy)?;
        files.push(copy);
        let batch = Batch {
            files: group(files),
            destination: Some(dir.path().into()),
            ..Default::default()
        };
        assert!(queue.enqueue_batch(&batch, 0, Mode::Safe).is_err());
        assert!(queue.jobs.is_empty());
        assert!(!queue.armed);
        Ok(())
    }

    #[test]
    fn batch_does_not_auto_start_pending_jobs_or_inherit_shutdown_confirmation() -> Result<()> {
        for finish in [OnFinish::Stay, OnFinish::Close, OnFinish::Shutdown] {
            let dir = tempfile::tempdir()?;
            let mut queue = Panel::load(Some(dir.path()));
            queue.finish = finish;
            if finish == OnFinish::Stay {
                let pending = dir.path().join("pending.zip");
                fs::write(&pending, b"pending")?;
                queue.add(vec![pending], 0);
            }
            queue.confirm_shutdown = finish == OnFinish::Shutdown;
            let batch = Batch {
                files: group(sources(dir.path())?),
                ..Default::default()
            };
            queue.enqueue_batch(&batch, 0, Mode::Safe)?;
            assert!(!queue.armed);
            assert!(!queue.confirm_shutdown);
        }
        Ok(())
    }
}
