//! Read-only review for a single Windows Max-Space worker. No persistent consent.
use super::*;
use crate::{ExtractionOptions, ReleaseStrategy, checksum::Checks};
use serde::{Deserialize, Serialize};

#[derive(Clone, Serialize, Deserialize)]
pub struct QueueSummary {
    pub token: String,
    pub parts: Vec<PathBuf>,
    pub output: PathBuf,
    pub journal: PathBuf,
    pub completed: Option<usize>,
    pub total: usize,
    pub free: u64,
    pub required: Option<u64>,
    pub reserve: u64,
    pub strategy: Option<ReleaseStrategy>,
}

enum Action {
    Extract(Request, Box<Preflight>),
    Resume(Box<JournalStatus>),
}

type FileId = (u64, [u8; 16]);

pub struct QueueReview {
    summary: QueueSummary,
    parent: FileId,
    output_id: Option<FileId>,
    action: Action,
}

fn identity(path: &Path) -> Result<FileId> {
    Ok(arcsafe_ntfs::file_id_128(&fsops::open_named(path, false)?)?)
}

impl QueueReview {
    pub fn inspect(req: &Request, reserve: u64) -> Result<Self> {
        ensure!(
            req.mode == Mode::MaxSpace && req.journal.is_none(),
            "Expected a Max-Space queue job"
        );
        let (archive, output, journal) = plan::paths(req)?;
        let dir = output.parent().context("Missing output parent")?;
        let parent = identity(dir)?;
        let output_id = fsops::metadata(&output)?
            .map(|_| identity(&output))
            .transpose()?;
        let mut summary = QueueSummary {
            token: uuid::Uuid::new_v4().to_string(),
            parts: vec![archive.clone()],
            output: output.clone(),
            journal: journal.clone(),
            completed: None,
            total: 0,
            free: fs2::available_space(dir)?,
            required: None,
            reserve,
            strategy: None,
        };
        let action = if fsops::metadata(&journal)?.is_some() {
            // A consumed tail may already be absent. Use the recorded set, never
            // rediscover a smaller archive or restart the operation from scratch.
            let log = Journal::open(&journal, false)?;
            let plan = &log.plan;
            ensure!(
                plan.mode == Mode::MaxSpace
                    && plan.archive == archive
                    && plan.output == output
                    && plan.selection.is_none()
                    && plan.destinations.is_empty()
                    && !plan.encrypted
                    && !plan.options.game
                    && !plan.options.wait_for_space
                    && !plan.options.archive_parent
                    && !log.state.done,
                "Expected a matching unfinished full Max-Space journal. Check Recovery"
            );
            let (mut source, mut volumes) = open_recorded_source(&log, false)?;
            fsops::verify_windows_source(plan, &source)?;
            validate_resume(&log, &mut source, volumes.as_mut())?;
            if let Some(volumes) = volumes {
                summary.parts = volumes
                    .live_parts()
                    .map(|(_, path)| path.to_owned())
                    .collect();
            }
            plan.options.check_output_reserve(dir)?;
            summary.reserve = plan.options.extra_reserve_bytes;
            ensure!(
                summary.free >= summary.reserve.saturating_add(4096),
                "Insufficient space for the journal"
            );
            let checkpoint = (log.prefix_digest(), log.trailing_bytes()?);
            let mut status = status_from_journal(log);
            summary.completed = Some(status.completed);
            summary.total = status.total;
            summary.strategy = status
                .space_estimate
                .and_then(|e| e.budget)
                .map(|b| b.strategy);
            status.queue_checkpoint = Some(checkpoint);
            Action::Resume(Box::new(status))
        } else {
            let mut report = crate::plan_with_options(
                req,
                ExtractionOptions {
                    extra_reserve_bytes: reserve,
                    auto_max_space: true,
                    ..Default::default()
                },
            )?;
            if let Some(reason) = &report.refusal {
                bail!("{reason}");
            }
            ensure!(
                report.archive == archive
                    && report.output == output
                    && report.journal == journal
                    && report.inspection.encrypted != Some(true),
                "Check the first archive part, paths and encryption"
            );
            if !report.volume_stamps.is_empty() {
                summary.parts = report
                    .volume_stamps
                    .iter()
                    .map(|p| p.path.clone())
                    .collect();
            }
            summary.total = report.entry_count();
            summary.free = report.free_bytes;
            summary.required = report.peak_extra_bytes;
            summary.strategy = report.budget.map(|b| b.strategy);
            report.source_checks = Some(Checks::capture(&summary.parts)?);
            Action::Extract(req.clone(), Box::new(report))
        };
        Ok(Self {
            summary,
            parent,
            output_id,
            action,
        })
    }

    pub fn summary(&self) -> &QueueSummary {
        &self.summary
    }

    /// Background changes to free bytes alone are harmless if admission and
    /// the selected plan still agree. Both inspections enforce the reserve.
    pub fn same_plan(&self, other: &Self) -> bool {
        let a = &self.summary;
        let b = &other.summary;
        self.parent == other.parent
            && self.output_id == other.output_id
            && a.output == b.output
            && a.journal == b.journal
            && a.parts == b.parts
            && a.required == b.required
            && a.reserve == b.reserve
            && a.strategy == b.strategy
            && match (&self.action, &other.action) {
                (Action::Extract(_, x), Action::Extract(_, y)) => {
                    x.options == y.options
                        && x.mtime == y.mtime
                        && x.volume_stamps == y.volume_stamps
                        && x.source_checks == y.source_checks
                        && x.inspection.entries == y.inspection.entries
                        && x.stream_chunks == y.stream_chunks
                        && x.solid_segments == y.solid_segments
                }
                (Action::Resume(x), Action::Resume(y)) => {
                    x.id == y.id && x.queue_checkpoint == y.queue_checkpoint
                }
                _ => false,
            }
    }

    pub fn run(
        self,
        consent: ExtractionConsent,
        observe: impl FnMut(Event) -> Result<()>,
    ) -> Result<()> {
        let path = &self.summary.output;
        ensure!(
            identity(path.parent().context("Missing output parent")?)? == self.parent
                && fsops::metadata(path)?.map(|_| identity(path)).transpose()? == self.output_id,
            "Queue destination changed. Review again"
        );
        match self.action {
            Action::Extract(req, report) => extract_checked(&req, &report, consent, None, observe),
            Action::Resume(status) => {
                resume_checked(&status.journal, &status, consent, None, observe)
            }
        }
    }
}

#[cfg(all(test, feature = "windows-ntfs"))]
mod tests {
    use super::*;
    use std::io::Write;

    fn sample(dir: &Path) -> Result<Request> {
        let req = Request {
            archive: dir.join("job.zip"),
            output: dir.join("out"),
            journal: None,
            mode: Mode::MaxSpace,
        };
        arcsafe_testsupport::zip(
            &req.archive,
            &[("a", b"one"), ("b", b"two")],
            false,
            false,
            None,
        )?;
        Ok(req)
    }

    #[test]
    fn queue_rechecks_identity_under_lock_before_journal_creation() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let req = sample(dir.path())?;
        let review = QueueReview::inspect(&req, 0)?;
        let old = dir.path().join("original");
        fs::rename(&req.archive, &old)?;
        fs::copy(&old, &req.archive)?;
        File::options()
            .write(true)
            .open(&req.archive)?
            .set_modified(old.metadata()?.modified()?)?;
        let error = review
            .run(ExtractionConsent::RemoveAfterVerification, |_| Ok(()))
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("identity or contents"),
            "{error:#}"
        );
        assert_eq!(fs::read(&req.archive)?, fs::read(old)?);
        assert!(!req.output.exists() && !crate::journal_path(&req)?.exists());
        Ok(())
    }

    #[test]
    fn queue_resume_refuses_unconfirmed_or_changed_checkpoint() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let req = sample(dir.path())?;
        let review = QueueReview::inspect(&req, 0)?;
        let original = fs::read(&req.archive)?;
        assert!(
            review
                .run(ExtractionConsent::Unconfirmed, |_| Ok(()))
                .is_err()
        );
        let journal = crate::journal_path(&req)?;
        assert!(!journal.exists());
        let result = QueueReview::inspect(&req, 0)?.run(
            ExtractionConsent::RemoveAfterVerification,
            |event| {
                ensure!(!matches!(event, Event::Journal(_)), "test pause");
                Ok(())
            },
        );
        assert_eq!(result.unwrap_err().to_string(), "test pause");
        let review = QueueReview::inspect(&req, 0)?;
        assert!(
            review
                .run(ExtractionConsent::Unconfirmed, |_| Ok(()))
                .is_err()
        );
        let review = QueueReview::inspect(&req, 0)?;
        OpenOptions::new()
            .append(true)
            .open(&journal)?
            .write_all(&[1])?;
        let bytes = fs::read(&journal)?;
        let error = review
            .run(ExtractionConsent::RemoveAfterVerification, |_| Ok(()))
            .unwrap_err();
        assert!(error.to_string().contains("Journal advanced"), "{error:#}");
        assert_eq!(bytes, fs::read(&journal)?);
        assert_eq!(original, fs::read(&req.archive)?);
        QueueReview::inspect(&req, 0)?
            .run(ExtractionConsent::RemoveAfterVerification, |_| Ok(()))?;
        assert_eq!(fs::read(req.output.join("a"))?, b"one");
        assert_eq!(fs::read(req.output.join("b"))?, b"two");
        Ok(())
    }
}
