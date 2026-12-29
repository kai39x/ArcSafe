use crate::{
    MaxSpaceReport, Refusal, RefusalKind, SOLE_COPY_WARNING, SpaceEstimate, fsops,
    journal::{Journal, Phase, Record},
    plan::{self, Destination, Mode, Plan, Preflight, Request},
    profile::{self, Stage},
    split::{Volumes, cut_disabled},
};
use anyhow::{Context, Result, bail, ensure};
use arcsafe_formats::{Check, Damage, Entry};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::SystemTime,
};

mod parallel;
#[cfg(windows)]
pub(crate) mod queue;
pub(crate) use parallel::{BUFFER_BUDGET, MIN_BATCH_BYTES};
mod game;
mod recovery;
mod restore;
mod solid;
mod space;
mod stream;
pub use game::{GameFile, GameReport, export_game_report, game_report};
pub use recovery::{
    RecoveryDiagnosis, RecoveryFile, RecoveryFileState, RecoveryOperation, RecoveryScan,
    diagnose_recovery, export_recovery, repair_recovery_journal, scan_recovery_journals,
};
pub use restore::{restore, restore_with_password};

#[derive(Clone, Debug)]
pub enum Event {
    Verifying,
    Verified,
    Journal(PathBuf),
    DecodingBatch(usize),
    AdaptiveBatch {
        bytes: u64,
        checkpoints: usize,
    },
    WaitingForSpace {
        directory: PathBuf,
        available: u64,
        required: Option<u64>,
    },
    SpaceAvailable,
    File {
        path: String,
        bytes: u64,
        index: usize,
        total: usize,
    },
    Written(u64),
    Published(String),
    SpaceReport(MaxSpaceReport),
    SpaceSample(crate::SpaceSample),
    Released {
        step: u64,
        total: u64,
        allocated: Option<u64>,
    },
    Finished,
}

#[derive(Clone, Debug)]
pub struct JournalStatus {
    #[cfg(windows)]
    queue_checkpoint: Option<([u8; 32], u64)>,
    pub encrypted: bool,
    pub game: bool,
    id: uuid::Uuid,
    pub journal: PathBuf,
    pub archive: PathBuf,
    pub output: PathBuf,
    pub mode: Mode,
    pub completed: usize,
    pub total: usize,
    pub done: bool,
    pub recorded_released_bytes: u64,
    pub recorded_allocated_release: Option<u64>,
    pub space_estimate: Option<SpaceEstimate>,
    pub replaces_files: bool,
    pub full_safe_job: bool,
    pub deletes_consumed_parts: bool,
    pub hole_punch: bool,
    pub wait_for_space: bool,
}

impl JournalStatus {
    pub fn max_space_report(&self) -> Option<MaxSpaceReport> {
        (self.mode == Mode::MaxSpace).then_some(MaxSpaceReport {
            estimate: self.space_estimate,
            logical_released_bytes: self.recorded_released_bytes,
            allocated_released_bytes: self.recorded_allocated_release,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Boundary {
    JournalCreated,
    JournalBeforeWrite,
    JournalMidWrite,
    JournalBeforeSync,
    JournalAfterSync,
    StageWriting,
    StageSynced,
    Staged,
    Renamed,
    DirectoriesSynced,
    Published,
    BlockMemberPublished,
    BeforeTruncate,
    Truncated,
    BeforeAllocation,
    PartTruncated,
    PartSynced,
    CutSynced,
    CutRecorded,
    BeforeHole,
    SparseMarked,
    HoleZeroed,
    HoleSynced,
    HoleRecorded,
    StreamChunkReady,
    StreamBatchWriting,
    StreamSparseMarked,
    StreamHoleZeroed,
    StreamHoleSynced,
    StreamChunkRecorded,
    SolidReady,
    SolidSparseMarked,
    SolidPartZeroed,
    SolidSynced,
    SolidRecorded,
    PartDeleted,
    Done,
}

type Observer<'a> = &'a mut dyn FnMut(Event) -> Result<()>;
type Hook<'a> = &'a mut dyn FnMut(Boundary) -> Result<()>;

/// Consent is per invocation. In particular, a journal never authorizes final deletion.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ExtractionConsent {
    Unconfirmed,
    Confirmed,
    /// Windows Max-Space only. Includes removal of the recovery anchor after verification.
    RemoveAfterVerification,
}

impl From<bool> for ExtractionConsent {
    fn from(value: bool) -> Self {
        if value {
            Self::Confirmed
        } else {
            Self::Unconfirmed
        }
    }
}

#[derive(Debug)]
pub struct CleanupFailure;

impl std::fmt::Display for CleanupFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Extraction finished but final verification or source removal failed")
    }
}

pub fn extract(
    request: &Request,
    confirmed: bool,
    password: Option<&[u8]>,
    observer: impl FnMut(Event) -> Result<()>,
) -> Result<()> {
    extract_with_checkpoints(request, confirmed, password, observer, |_| Ok(()))
}

pub fn extract_with_checkpoints(
    request: &Request,
    confirmed: bool,
    password: Option<&[u8]>,
    mut observer: impl FnMut(Event) -> Result<()>,
    mut checkpoint: impl FnMut(Boundary) -> Result<()>,
) -> Result<()> {
    extract_inner(
        request,
        confirmed,
        password,
        None,
        &mut observer,
        &mut checkpoint,
    )
}

pub fn extract_checked(
    request: &Request,
    reviewed: &Preflight,
    confirmed: impl Into<ExtractionConsent>,
    password: Option<&[u8]>,
    observer: impl FnMut(Event) -> Result<()>,
) -> Result<()> {
    extract_checked_with_checkpoints(request, reviewed, confirmed, password, observer, |_| Ok(()))
}

pub fn extract_checked_with_checkpoints(
    request: &Request,
    reviewed: &Preflight,
    confirmed: impl Into<ExtractionConsent>,
    password: Option<&[u8]>,
    mut observer: impl FnMut(Event) -> Result<()>,
    mut checkpoint: impl FnMut(Boundary) -> Result<()>,
) -> Result<()> {
    extract_inner(
        request,
        confirmed,
        password,
        Some(reviewed),
        &mut observer,
        &mut checkpoint,
    )
}

fn extract_inner(
    request: &Request,
    confirmed: impl Into<ExtractionConsent>,
    password: Option<&[u8]>,
    reviewed: Option<&Preflight>,
    observer: Observer<'_>,
    hook: Hook<'_>,
) -> Result<()> {
    let confirmed = confirmed.into();
    let remove_after = confirm(request.mode, confirmed)?;
    ensure!(
        !remove_after || reviewed.is_some(),
        "Review the archive before removal"
    );
    let options = reviewed.map_or_else(Default::default, |reviewed| reviewed.options);
    let paths = plan::paths_with_options(request, options)?;
    let destructive = request.mode == Mode::MaxSpace;
    let mut volumes = if let Some(reviewed) = reviewed.filter(|r| r.explicit_rar_parts) {
        ensure!(
            reviewed
                .volume_stamps
                .iter()
                .any(|part| part.path == paths.0),
            "Selected RAR volume differs from the reviewed set"
        );
        Some(Volumes::open_reviewed_rar(
            &reviewed.volume_stamps,
            destructive && options.rar_split,
            options.stream_chunk_mib.is_none(),
            remove_after,
        )?)
    } else {
        Volumes::for_extract(
            &paths.0,
            destructive,
            options.stream_chunk_mib.is_none(),
            options.rar_split,
            remove_after,
        )?
    };
    let mut source = open_for_run(&paths.0, destructive, volumes.as_ref(), remove_after)?;
    let initial = stamp(&source)?;
    let selection = reviewed.and_then(|reviewed| reviewed.selection.clone());
    let mut report = loop {
        let report = profile::measure(Stage::ExecutionPreflight, || {
            plan::preflight(
                &mut source,
                volumes.as_mut(),
                paths.clone(),
                request.mode,
                selection.clone(),
                options,
                password,
                reviewed,
            )
        })?;
        if let Some(reason) = &report.refusal
            && let Some(kind) = report.refusal_kind
        {
            let error = anyhow::Error::new(Refusal::new(kind, reason.clone()));
            if options.wait_for_space && space::is_space(&error) {
                space::wait(&error, &report.output, &report.journal, observer)?;
                continue;
            }
        }
        break report;
    };
    ensure!(
        stamp(&source)? == initial,
        "Archive changed during inspection"
    );
    if let Some(reason) = &report.refusal {
        if let Some(kind) = report.refusal_kind {
            bail!(Refusal::new(kind, reason.clone()));
        }
        bail!("{reason}");
    }
    if let Some(reviewed) = reviewed {
        ensure!(
            (reviewed.refusal.is_none()
                || options.wait_for_space
                    && matches!(
                        reviewed.refusal_kind,
                        Some(RefusalKind::OutputSpace { .. } | RefusalKind::JournalSpace { .. })
                    ))
                && report.mode == reviewed.mode
                && report.archive == reviewed.archive
                && report.output == reviewed.output
                && report.journal == reviewed.journal
                && report.mtime == reviewed.mtime
                && report.original_bytes == reviewed.original_bytes
                && report.volume_stamps == reviewed.volume_stamps
                && report.inspection.format == reviewed.inspection.format
                && report.inspection.entries == reviewed.inspection.entries
                && report.inspection.rar_cut == reviewed.inspection.rar_cut
                && report.inspection.zip_aes == reviewed.inspection.zip_aes
                && report.destinations == reviewed.destinations
                && report.stream_chunks == reviewed.stream_chunks
                && report.solid_segments == reviewed.solid_segments,
            "The source or extraction plan changed. Run preflight again before confirming"
        );
        report.adaptive_estimate = reviewed.adaptive_estimate;
    }
    ensure!(
        !destructive || volumes.as_ref().is_none_or(Volumes::cut_candidate),
        cut_disabled()
    );
    crate::queue_io::validate(report.mode, report.inspection.format, volumes.is_some())?;
    if report.inspection.encrypted == Some(true) {
        ensure!(password.is_some(), arcsafe_formats::ArchivePassword);
    }
    if destructive {
        loop {
            match options.check_keep_free(
                report.archive.parent().context("Missing archive parent")?,
                0,
                false,
            ) {
                Err(error) if options.wait_for_space && space::is_space(&error) => {
                    space::wait(&error, &report.output, &report.journal, observer)?
                }
                result => {
                    result?;
                    break;
                }
            }
        }
    }
    let _lock = destructive
        .then(|| lock_archive(&report.archive))
        .transpose()?;
    if destructive {
        profile::measure(Stage::SourceSync, || source.sync_all())?;
        if let Some(parts) = &volumes {
            parts.check_cut_paths(
                report.output.parent().context("Missing output parent")?,
                report.journal.parent().context("Missing journal parent")?,
                true,
            )?;
        }
        check_durable_parents(
            &source,
            &report.archive,
            &report.output,
            &report.journal,
            false,
        )?;
    }
    let verification = (options.verify_first || options.encrypted_zip).then(|| {
        let mut inspection = report.inspection.clone();
        inspection
            .entries
            .sort_unstable_by_key(|entry| entry.ordinal);
        inspection
    });
    if verification.is_some() {
        observer(Event::Verifying)?;
    }
    let plan = plan::prepare(&mut source, volumes.as_mut(), report)?;
    let source_checks = reviewed.and_then(|reviewed| reviewed.source_checks.as_ref());
    if let Some(checks) = source_checks {
        let _timing = profile::span(Stage::VerifySource);
        observer(Event::Verifying)?;
        plan::verify_source_checks(checks, &plan.archive, &mut source, volumes.as_mut())?;
        if let Some(parts) = volumes.as_mut() {
            if plan.mode == Mode::MaxSpace {
                plan.verify_prefix(&mut parts.reader()?, plan.original)?;
            } else {
                parts.verify(plan.volumes.as_ref().context("Missing volume manifest")?)?;
            }
        } else {
            plan.verify(&mut source, plan.original)?;
        }
        observer(Event::Verified)?;
    }
    if let Some(inspection) = verification {
        let _timing = profile::span(Stage::VerifySource);
        if plan.compressed_tar_sparse() {
            for segment in &plan.solid_segments {
                let entries = &plan.entries[segment.first..segment.last];
                arcsafe_formats::compressed_tar::decode(
                    &mut source,
                    plan.format,
                    segment.start,
                    segment.end,
                    entries,
                    segment.last == plan.entries.len(),
                    |index, input| copy_payload(&entries[index], input, |_| Ok(())).map(|_| ()),
                )?;
            }
        } else if matches!(
            plan.format,
            arcsafe_formats::Format::Zip | arcsafe_formats::Format::Rar
        ) {
            for entry in &plan.entries {
                verify_member(&mut source, volumes.as_mut(), &plan, entry, password)
                    .with_context(|| format!("Verify first failed for {:?}", entry.path))?;
            }
        } else {
            let verified = if let Some(parts) = volumes.as_mut() {
                parts.integrity(&inspection, password)?
            } else {
                arcsafe_formats::verify_data(&mut source, &inspection, password)?
            };
            crate::integrity::require_checksums(verified).context("Verify first failed")?;
        }
        if let Some(parts) = volumes.as_mut() {
            parts.unchanged()?;
            plan.verify_prefix(&mut parts.reader()?, plan.original)?;
        } else {
            plan.verify(&mut source, plan.original)?;
        }
        observer(Event::Verified)?;
    }
    fsops::identity_matches(&source, &plan.archive)?;
    ensure!(
        stamp(&source)? == initial,
        "Archive changed before the journal was created"
    );
    let mut journal = if !options.wait_for_space {
        Journal::create(plan)?
    } else {
        loop {
            match Journal::create(plan.clone()) {
                Ok(journal) => break journal,
                Err(error) if options.wait_for_space && space::is_space(&error) => {
                    space::wait(&error, &plan.output, &plan.journal, observer)?;
                    if fsops::metadata(&plan.journal)?.is_some() {
                        let journal = Journal::open(&plan.journal, true)?;
                        ensure!(
                            journal.plan.id == plan.id,
                            "Journal was replaced while waiting for space"
                        );
                        break journal;
                    }
                }
                Err(error) => return Err(error),
            }
        }
    };
    let result = (|| {
        #[cfg(windows)]
        if destructive {
            journal.sync_all()?;
            fsops::flush_dir(
                &source,
                journal
                    .plan
                    .journal
                    .parent()
                    .context("Missing journal parent")?,
            )?;
        }
        hook(Boundary::JournalCreated)?;
        observer(Event::Journal(journal.plan.journal.clone()))?;
        report_max_space(&journal, observer)?;
        run_and_finish(
            remove_after,
            &mut source,
            volumes.as_mut(),
            &mut journal,
            password,
            observer,
            hook,
        )
    })();
    match result {
        Err(error) if !journal.state.done && options.wait_for_space && space::is_space(&error) => {
            let path = journal.plan.journal.clone();
            let output = journal.plan.output.clone();
            let id = journal.plan.id;
            drop(journal);
            drop(source);
            drop(volumes);
            drop(_lock);
            space::wait(&error, &output, &path, observer)?;
            let status = journal_status(&path)?;
            ensure!(status.id == id, "Journal changed while waiting for space");
            resume_loop(&path, &status, confirmed, password, observer, hook)
        }
        other => other,
    }
}

pub fn resume(
    path: &Path,
    confirmed: bool,
    password: Option<&[u8]>,
    mut observer: impl FnMut(Event) -> Result<()>,
) -> Result<()> {
    resume_inner(path, None, confirmed, password, &mut observer)
}

pub fn resume_checked(
    path: &Path,
    reviewed: &JournalStatus,
    confirmed: impl Into<ExtractionConsent>,
    password: Option<&[u8]>,
    mut observer: impl FnMut(Event) -> Result<()>,
) -> Result<()> {
    resume_inner(path, Some(reviewed), confirmed, password, &mut observer)
}

fn resume_inner(
    path: &Path,
    reviewed: Option<&JournalStatus>,
    confirmed: impl Into<ExtractionConsent>,
    password: Option<&[u8]>,
    observer: Observer<'_>,
) -> Result<()> {
    let status = journal_status(path)?;
    #[cfg(windows)]
    let status = JournalStatus {
        queue_checkpoint: reviewed.and_then(|r| r.queue_checkpoint),
        ..status
    };
    if let Some(reviewed) = reviewed {
        ensure!(
            status.id == reviewed.id
                && status.journal == reviewed.journal
                && status.mode == reviewed.mode
                && status.archive == reviewed.archive
                && status.output == reviewed.output,
            "The journal was replaced. Open it again before resuming"
        );
    }
    resume_loop(
        path,
        &status,
        confirmed.into(),
        password,
        observer,
        &mut |_| Ok(()),
    )
}

fn resume_loop(
    path: &Path,
    status: &JournalStatus,
    confirmed: ExtractionConsent,
    password: Option<&[u8]>,
    observer: Observer<'_>,
    hook: Hook<'_>,
) -> Result<()> {
    loop {
        match resume_once(path, status, confirmed, password, observer, hook) {
            Err(error)
                if !error.is::<CleanupFailure>()
                    && status.wait_for_space
                    && space::is_space(&error) =>
            {
                space::wait(&error, &status.output, &status.journal, observer)?
            }
            result => return result,
        }
    }
}

fn resume_once(
    path: &Path,
    reviewed: &JournalStatus,
    confirmed: ExtractionConsent,
    password: Option<&[u8]>,
    observer: Observer<'_>,
    hook: Hook<'_>,
) -> Result<()> {
    let path = fsops::target(path)?;
    let mut journal = Journal::open(&path, true).context("Cannot open journal for resume")?;
    #[cfg(windows)]
    if let Some(checkpoint) = reviewed.queue_checkpoint {
        ensure!(
            checkpoint == (journal.prefix_digest(), journal.trailing_bytes()?),
            "Journal advanced after queue review. Review again"
        );
    }
    {
        ensure!(
            journal.plan.id == reviewed.id
                && path == reviewed.journal
                && journal.plan.mode == reviewed.mode
                && journal.plan.archive == reviewed.archive
                && journal.plan.output == reviewed.output,
            "The journal was replaced. Open it again before resuming"
        );
    }
    let remove_after = confirm(journal.plan.mode, confirmed)?;
    ensure!(
        !remove_after || !journal.state.done,
        "Cannot remove a source from an already completed journal"
    );
    crate::queue_io::validate(
        journal.plan.mode,
        journal.plan.format,
        journal.plan.volumes.is_some(),
    )?;
    if journal.plan.encrypted {
        ensure!(
            password.is_some_and(|p| !p.is_empty()),
            arcsafe_formats::ArchivePassword
        );
    }
    let write = journal.plan.mode == Mode::MaxSpace;
    #[cfg(windows)]
    if write {
        ensure!(
            (journal.plan.ntfs_source.is_some() || journal.plan.windows_source.is_some())
                && plan::windows_cut_format(journal.plan.format, journal.plan.seven_tail.is_some()),
            "This journal requires a supported Windows NTFS archive protocol"
        );
    }
    ensure!(
        !journal.plan.solid_seven() || cfg!(all(windows, feature = "windows-ntfs-seven-zip")),
        "Solid 7z Max-Space is unavailable on this platform or build"
    );
    let (mut source, mut volumes) = open_recorded_for_run(&journal, write, remove_after)?;
    if write {
        let archive_parent = journal
            .plan
            .archive
            .parent()
            .context("Missing archive parent")?;
        journal
            .plan
            .options
            .check_keep_free(archive_parent, 0, false)?;
    }
    let _lock = write
        .then(|| lock_archive(&journal.plan.archive))
        .transpose()?;
    if write {
        #[cfg(windows)]
        fsops::verify_windows_source(&journal.plan, &source)?;
        check_durable_parents(
            &source,
            &journal.plan.archive,
            &journal.plan.output,
            &path,
            journal.plan.options.hole_punch || journal.plan.split_rar_stream(),
        )?;
        if let Some(parts) = &volumes {
            if journal.plan.solid_stream() || journal.plan.split_rar_stream() {
                parts.check_sparse_paths(
                    journal
                        .plan
                        .output
                        .parent()
                        .context("Missing output parent")?,
                    path.parent().context("Missing journal parent")?,
                )?;
            } else {
                parts.check_cut_paths(
                    journal
                        .plan
                        .output
                        .parent()
                        .context("Missing output parent")?,
                    path.parent().context("Missing journal parent")?,
                    false,
                )?;
            }
        }
        // A killed writer can leave a complete Published frame in the OS cache
        // before its sync_all returns. Make that authorization durable on resume.
        journal.sync_all()?;
    }
    let retained = validate_resume(&journal, &mut source, volumes.as_mut())?;
    if journal.plan.zip_aes.is_some() && !journal.state.done {
        observer(Event::Verifying)?;
        // Re-authenticate all complete retained AES members before any further
        // truncation or deletion. A partially consumed member can only reach
        // this point after its authenticated publication was verified above.
        for entry in &journal.plan.entries {
            if entry.extent.as_ref().is_some_and(|extent| {
                extent
                    .data
                    .checked_add(extent.packed)
                    .is_some_and(|end| end <= retained)
            }) {
                verify_member(
                    &mut source,
                    volumes.as_mut(),
                    &journal.plan,
                    entry,
                    password,
                )?;
            }
        }
        validate_retained_source(&journal, &mut source, volumes.as_mut())?;
        observer(Event::Verified)?;
    }
    prune_split(&journal, &source, volumes.as_mut(), hook)?;
    if journal.state.done {
        remove_stage_dir(&journal.plan)?;
        report_max_space(&journal, observer)?;
        observer(Event::Finished)?;
        return Ok(());
    }
    observer(Event::Journal(path))?;
    report_max_space(&journal, observer)?;
    run_and_finish(
        remove_after,
        &mut source,
        volumes.as_mut(),
        &mut journal,
        password,
        observer,
        hook,
    )
}

pub fn journal_status(path: &Path) -> Result<JournalStatus> {
    let path = fsops::target(path)?;
    let journal = Journal::open(&path, false)?;
    Ok(status_from_journal(journal))
}

fn status_from_journal(journal: Journal) -> JournalStatus {
    let total = journal.plan.entry_count();
    let recorded_allocated_release = released_allocation(&journal);
    let recorded_released_bytes = logical_release(&journal);
    JournalStatus {
        #[cfg(windows)]
        queue_checkpoint: None,
        encrypted: journal.plan.encrypted,
        game: journal.plan.options.game,
        id: journal.plan.id,
        journal: journal.plan.journal,
        archive: journal.plan.archive,
        output: journal.plan.output,
        mode: journal.plan.mode,
        completed: journal.state.count,
        total,
        done: journal.state.done,
        recorded_released_bytes,
        recorded_allocated_release,
        space_estimate: journal.plan.space_estimate,
        replaces_files: journal
            .plan
            .destinations
            .values()
            .any(|action| matches!(action, Destination::Replace { .. })),
        full_safe_job: journal.plan.mode == Mode::Safe
            && !journal.plan.options.archive_parent
            && !journal.plan.options.wait_for_space
            && journal.plan.selection.is_none()
            && journal.plan.destinations.is_empty(),
        deletes_consumed_parts: journal.plan.delete_consumed_split,
        hole_punch: journal.plan.options.hole_punch,
        wait_for_space: journal.plan.options.wait_for_space,
    }
}

pub fn journal_contains_source(path: &Path, archive: &Path) -> Result<bool> {
    let journal = Journal::open(&fsops::target(path)?, false)?;
    let archive = fsops::target(archive)?;
    let names = std::iter::once(journal.plan.archive.as_path()).chain(
        journal
            .plan
            .volumes
            .iter()
            .flat_map(crate::split::Manifest::paths),
    );
    Ok(names.into_iter().any(|name| {
        name == archive
            || (cfg!(windows)
                && name
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&archive.to_string_lossy()))
    }))
}

fn released_allocation(journal: &Journal) -> Option<u64> {
    journal
        .plan
        .original_allocated
        .zip(journal.state.allocated)
        .map(|(before, after)| before.saturating_sub(after))
}

fn logical_release(journal: &Journal) -> u64 {
    if journal.plan.options.hole_punch {
        journal.state.hole_bytes
    } else {
        journal.plan.original - journal.state.length + journal.state.hole_bytes
    }
}

fn report_max_space(journal: &Journal, observer: Observer<'_>) -> Result<()> {
    if journal.plan.mode == Mode::MaxSpace {
        observer(Event::SpaceReport(MaxSpaceReport {
            estimate: journal.plan.space_estimate,
            logical_released_bytes: logical_release(journal),
            allocated_released_bytes: released_allocation(journal),
        }))?;
    }
    Ok(())
}

pub fn clean(path: &Path) -> Result<()> {
    let path = fsops::target(path)?;
    let mut journal = Journal::open(&path, true)?;
    ensure!(
        journal.state.stream_count == 0
            && !journal.state.stream_pending
            && !journal.state.solid_pending,
        "Streaming staging contains extracted ranges. Resume is required"
    );
    let (mut source, mut volumes) = open_recorded_source(&journal, false)?;
    validate_resume(&journal, &mut source, volumes.as_mut())?;
    if let Some(p) = &journal.state.pending {
        ensure!(
            p.phase == Phase::Staged,
            "Resume is required after publication. Cleanup would not advance this checkpoint"
        );
        let path = output_path(&journal.plan, &journal.plan.entries[p.index])?;
        ensure!(
            fsops::metadata(&path)?.is_none()
                || journal.plan.entries[p.index].directory
                || replacement_unchanged(&journal.plan, p.index, &path)?,
            "A final file already exists for the pending record. Resume to validate it"
        );
        let index = p.index;
        remove_stage_file(&journal.plan)?;
        journal.append(Record::Retry { index })?;
    } else {
        remove_stage_file(&journal.plan)?;
    }
    remove_stage_dir(&journal.plan)
}

fn confirm(mode: Mode, consent: ExtractionConsent) -> Result<bool> {
    let remove_after = consent == ExtractionConsent::RemoveAfterVerification;
    ensure!(
        !remove_after || (cfg!(windows) && mode == Mode::MaxSpace),
        "Source removal requires Windows Max-Space"
    );
    ensure!(
        mode == Mode::Safe || consent != ExtractionConsent::Unconfirmed,
        "{SOLE_COPY_WARNING} Explicit confirmation is required"
    );
    Ok(remove_after)
}

fn lock_archive(path: &Path) -> Result<File> {
    fsops::lock_sidecar(&fsops::archive_lock_path(path)?)
}

fn check_durable_parents(
    source: &File,
    archive: &Path,
    output: &Path,
    journal: &Path,
    allow_sparse: bool,
) -> Result<()> {
    let archive_parent = archive.parent().context("Missing archive parent")?;
    let output_parent = output.parent().context("Missing output parent")?;
    let journal_parent = journal.parent().context("Missing journal parent")?;
    #[cfg(windows)]
    fsops::max_reason_sparse(source, archive, output_parent, journal_parent, allow_sparse)?;
    #[cfg(not(windows))]
    {
        ensure!(!allow_sparse, "Sparse release requires Windows NTFS");
        fsops::max_reason(source, archive, output_parent, journal_parent)?;
    }
    for parent in [archive_parent, output_parent, journal_parent] {
        fsops::sync_dir(parent)?;
        #[cfg(windows)]
        {
            fsops::flush_dir(source, parent)?;
            if let Some(anchor) = parent.parent() {
                fsops::flush_dir(source, anchor)?;
            }
        }
    }
    Ok(())
}

fn stamp(source: &File) -> Result<(u64, SystemTime)> {
    let meta = source.metadata()?;
    Ok((meta.len(), meta.modified()?))
}

pub fn verified_checkpoint(path: &Path) -> Result<serde_json::Value> {
    let journal = Journal::open(&fsops::target(path)?, false)?;
    let (mut source, mut volumes) = open_recorded_source(&journal, false)?;
    validate_resume(&journal, &mut source, volumes.as_mut())?;
    let mut checkpoint = serde_json::json!({"completed":journal.state.count, "pending":journal.state.pending.as_ref().map(|p| format!("{:?}", p.phase)),
        "index":journal.state.pending.as_ref().map(|p| p.index), "recordedLength":journal.state.length, "done":journal.state.done});
    if journal.plan.options.hole_punch {
        checkpoint["holePunch"] = true.into();
        checkpoint["sourceLength"] = journal.plan.original.into();
        checkpoint["recordedHoleBytes"] = journal.state.hole_bytes.into();
        checkpoint["recordedAllocatedRelease"] = released_allocation(&journal).into();
    }
    if journal.plan.options.stream_chunk_mib.is_some() || journal.plan.split_rar_stream() {
        checkpoint["streamChunks"] = journal.state.stream_count.into();
        checkpoint["streamPending"] = journal.state.stream_pending.into();
        if journal.plan.options.adaptive {
            checkpoint["streamBatchEnd"] = journal.state.stream_pending_end.into();
        }
        checkpoint["streamOutputBytes"] = stream::checkpoint_bytes(&journal)?.into();
        if journal.plan.split_rar_stream() {
            checkpoint["recordedHoleBytes"] = journal.state.hole_bytes.into();
            checkpoint["recordedAllocatedRelease"] = released_allocation(&journal).into();
        }
    }
    if journal.plan.grouped_sparse() {
        checkpoint["solidSegments"] = journal.state.solid_count.into();
        checkpoint["solidPending"] = journal.state.solid_pending.into();
        checkpoint["solidTotalSegments"] = journal.plan.solid_segments.len().into();
        checkpoint["solidNextPackedOffset"] = journal
            .plan
            .solid_segments
            .get(journal.state.solid_count + usize::from(journal.state.solid_pending))
            .map(|segment| segment.start)
            .into();
        if journal.plan.compressed_tar_sparse() {
            checkpoint["compressedTar"] = true.into();
        }
    }
    Ok(checkpoint)
}

fn open_for_run(
    path: &Path,
    write: bool,
    volumes: Option<&Volumes>,
    remove_after: bool,
) -> Result<File> {
    #[cfg(windows)]
    if remove_after && let Some(parts) = volumes {
        for (file, path) in parts.live_parts() {
            ensure!(
                arcsafe_ntfs::archive_streams_only(file)?,
                "Archive has extra data streams: {}",
                path.display()
            );
        }
    }
    if remove_after && volumes.is_none() {
        ensure!(write, "Removal requires write access");
        let file = fsops::release_part(path, true)
            .context("Cannot open archive for Max-Space with deletion rights")?;
        #[cfg(windows)]
        ensure!(
            arcsafe_ntfs::archive_streams_only(&file)?,
            "Archive has extra data streams: {}",
            path.display()
        );
        Ok(file)
    } else {
        plan::open_source(path, write, volumes)
    }
}

fn open_recorded_source(journal: &Journal, write: bool) -> Result<(File, Option<Volumes>)> {
    open_recorded_for_run(journal, write, false)
}

fn open_recorded_for_run(
    journal: &Journal,
    write: bool,
    remove_after: bool,
) -> Result<(File, Option<Volumes>)> {
    let plan = &journal.plan;
    let volumes = if plan.volumes.is_some() {
        let manifest = plan.volumes.as_ref().context("Missing volume manifest")?;
        if plan.split_cut_ids.is_some() {
            Some(Volumes::reopen_cut(
                manifest,
                &plan.archive,
                write,
                plan.delete_consumed_split,
                journal.state.length,
                remove_after,
            )?)
        } else {
            ensure!(!write, cut_disabled());
            Some(Volumes::reopen_safe(manifest, &plan.archive)?)
        }
    } else {
        None
    };
    Ok((
        open_for_run(&plan.archive, write, volumes.as_ref(), remove_after)?,
        volumes,
    ))
}

fn validate_resume(
    journal: &Journal,
    source: &mut File,
    volumes: Option<&mut Volumes>,
) -> Result<u64> {
    let _timing = profile::span(Stage::ResumeValidation);
    let output = &journal.plan.output;
    ensure!(fsops::target(output)? == *output, "Output parent changed");
    if let Some(metadata) = fsops::metadata(output)? {
        ensure!(metadata.is_dir(), "Output root is not a directory");
    }
    let retained = validate_retained_source(journal, source, volumes)?;
    for (entry, hash) in journal.plan.entries.iter().zip(&journal.state.completed) {
        if let Some(hash) = hash {
            verify_final(&journal.plan, entry, hash).with_context(|| {
                format!("Previously completed output changed: {:?}", entry.path)
            })?;
        }
    }
    if let Some(p) = &journal.state.pending
        && p.phase == Phase::Published
    {
        verify_final(&journal.plan, &journal.plan.entries[p.index], &p.hash)?;
    }
    stream::validate_stage(journal)?;
    Ok(retained)
}

fn validate_retained_source(
    journal: &Journal,
    source: &mut File,
    volumes: Option<&mut Volumes>,
) -> Result<u64> {
    if journal.plan.grouped_sparse() {
        fsops::identity_matches(source, &journal.plan.archive)?;
        #[cfg(windows)]
        ensure!(
            journal.plan.ntfs_source.as_ref() == Some(&fsops::ntfs_id(source)?),
            "NTFS source identity changed"
        );
        if let Some(manifest) = &journal.plan.volumes {
            let parts = volumes.context("Missing split solid source")?;
            parts.verify_sparse_layout(
                manifest,
                journal
                    .plan
                    .split_cut_ids
                    .as_deref()
                    .context("Missing part identities")?,
            )?;
            journal.plan.verify_solid(
                &mut parts.reader()?,
                journal.state.solid_count,
                journal.state.solid_pending,
            )?;
        } else {
            let before = stamp(source)?;
            journal.plan.verify_solid(
                source,
                journal.state.solid_count,
                journal.state.solid_pending,
            )?;
            ensure!(
                stamp(source)? == before,
                "Solid source changed while verifying"
            );
        }
        Ok(
            if journal.plan.solid_stream() && journal.state.solid_pending {
                let segment = &journal.plan.solid_segments[journal.state.solid_count];
                journal.plan.entries[segment.first]
                    .extent
                    .as_ref()
                    .context("Missing solid block")?
                    .header
            } else {
                journal.state.length
            },
        )
    } else if journal.plan.options.hole_punch {
        fsops::identity_matches(source, &journal.plan.archive)?;
        #[cfg(windows)]
        ensure!(
            journal.plan.ntfs_source.as_ref() == Some(&fsops::ntfs_id(source)?),
            "NTFS source identity changed"
        );
        let pending = journal
            .state
            .pending
            .as_ref()
            .filter(|p| p.phase == Phase::Published)
            .map(|p| p.index);
        journal.plan.verify_sparse(
            source,
            journal.state.count,
            pending,
            journal.state.stream_count,
            journal.state.authorized_stream_count(),
        )?;
        // The logical frontier excludes every consumed member and any member
        // whose durable authorization permits an incomplete sparse operation.
        let active = if journal.state.stream_count > 0 || journal.state.stream_pending {
            Some(journal.state.count)
        } else {
            pending
        };
        Ok(active
            .and_then(|i| journal.plan.cut_extent(i))
            .map_or(journal.state.length, |extent| extent.header))
    } else if let Some(recorded) = &journal.plan.volumes {
        let volumes = volumes.context("The original archive volume set is missing")?;
        if let Some(ids) = &journal.plan.split_cut_ids {
            volumes.check_ids(ids)?;
            let len = retained_cut_length(journal, volumes)?;
            if journal.plan.split_rar_stream() && journal.state.authorized_stream_count() > 0 {
                journal.plan.verify_split_rar_ranges(
                    &mut volumes.reader()?,
                    0,
                    len,
                    journal.state.count,
                    journal.state.stream_count,
                    journal.state.authorized_stream_count(),
                )?;
                return Ok(journal
                    .plan
                    .cut_extent(journal.state.count)
                    .context("Missing streamed member extent")?
                    .header);
            }
            journal.plan.verify_prefix(&mut volumes.reader()?, len)?;
            Ok(len)
        } else {
            volumes.verify(recorded)?;
            Ok(journal.plan.original)
        }
    } else {
        #[cfg(windows)]
        if journal.plan.mode == Mode::MaxSpace {
            fsops::verify_windows_source(&journal.plan, source)?;
        }
        let observed = stamp(source)?;
        let len = observed.0;
        let possible_cut = journal
            .state
            .pending
            .as_ref()
            .filter(|p| p.phase == Phase::Published)
            .and_then(|p| journal.plan.cut_extent(p.index))
            .map(|x| x.header);
        if let Some(end) = possible_cut
            && journal.plan.recovers_ntfs_zip_truncate()
        {
            // validate_resume checks the Published output before accepting
            // this checkpoint or permitting any subsequent release.
            let retained = journal.plan.verify_ntfs_zip_truncate(
                source,
                observed,
                journal.state.length,
                end,
            )?;
            ensure!(
                stamp(source)? == observed,
                "Archive changed while verifying retained prefix"
            );
            fsops::identity_matches(source, &journal.plan.archive)?;
            return Ok(retained);
        }
        let interrupted_candidate = journal.plan.windows_source.is_some()
            && possible_cut.is_some_and(|end| end <= len && len <= journal.state.length);
        ensure!(
            len == journal.state.length || Some(len) == possible_cut || interrupted_candidate,
            "Archive does not end at a journal checkpoint"
        );
        // ReFS can roll EOF back while leaving already-authorized tail bytes
        // zeroed. Only the retained prefix is needed for recovery, and only
        // after a Published frame. validate_resume also verifies the outputs.
        let retained = match journal.plan.verify(source, len) {
            Ok(()) => len,
            Err(_) if interrupted_candidate => {
                let end = possible_cut.context("Missing authorized cut")?;
                let before = stamp(source)?;
                journal.plan.verify_prefix(source, end)?;
                ensure!(
                    stamp(source)? == before,
                    "Archive changed while verifying retained prefix"
                );
                end
            }
            Err(error) => return Err(error),
        };
        fsops::identity_matches(source, &journal.plan.archive)?;
        Ok(retained)
    }
}

fn run_and_finish(
    remove_after: bool,
    source: &mut File,
    volumes: Option<&mut Volumes>,
    journal: &mut Journal,
    password: Option<&[u8]>,
    observer: Observer<'_>,
    hook: Hook<'_>,
) -> Result<()> {
    if !remove_after {
        return run_measured(source, volumes, journal, password, observer, hook);
    }
    #[cfg(windows)]
    let mut volumes = volumes;
    run_measured(
        source,
        #[cfg(windows)]
        volumes.as_deref_mut(),
        #[cfg(not(windows))]
        volumes,
        journal,
        password,
        &mut |event| {
            if matches!(event, Event::Finished) {
                Ok(())
            } else {
                observer(event)
            }
        },
        hook,
    )?;
    #[cfg(windows)]
    {
        observer(Event::Verifying)
            .and_then(|()| remove_verified_sources(journal, source, volumes, observer))
            .context(CleanupFailure)?;
    }
    observer(Event::Finished)
}

#[cfg(windows)]
fn remove_verified_sources(
    journal: &Journal,
    source: &mut File,
    mut volumes: Option<&mut Volumes>,
    observer: Observer<'_>,
) -> Result<()> {
    // Keep the original exclusive handles through Done and the output hash pass.
    // Never discover new siblings or reopen a name to delete it.
    ensure!(
        journal.plan.mode == Mode::MaxSpace
            && journal.state.done
            && journal.state.pending.is_none()
            && journal.state.count == journal.plan.entry_count()
            && journal.state.completed.iter().any(Option::is_some),
        "A completed extraction with verified files is required"
    );
    journal.sync_all()?;
    validate_resume(journal, source, volumes.as_deref_mut())?;
    // Honor cancellation during the final hash pass before removing the anchor.
    observer(Event::Verified)?;
    let files: Vec<(&File, &Path)> = match volumes {
        Some(parts) => {
            parts.check_ids(
                journal
                    .plan
                    .split_cut_ids
                    .as_deref()
                    .context("Missing part identities")?,
            )?;
            parts.live_parts().rev().collect()
        }
        None => {
            fsops::verify_windows_source(&journal.plan, source)?;
            vec![(source, journal.plan.archive.as_path())]
        }
    };
    for (file, path) in &files {
        fsops::identity_matches(file, path)?;
        fsops::single_link(file)?;
        ensure!(
            arcsafe_ntfs::archive_streams_only(file)?,
            "Archive has extra data streams: {}",
            path.display()
        );
    }
    for (file, path) in files {
        arcsafe_ntfs::unlink_verified_file(file)
            .with_context(|| format!("Cannot remove {}", path.display()))?;
        fsops::flush_dir(source, path.parent().context("Missing source parent")?)?;
    }
    Ok(())
}

fn run_measured(
    source: &mut File,
    volumes: Option<&mut Volumes>,
    journal: &mut Journal,
    password: Option<&[u8]>,
    observer: Observer<'_>,
    hook: Hook<'_>,
) -> Result<()> {
    use std::{
        cell::Cell,
        time::{Duration, Instant},
    };
    let _timing = profile::span(Stage::Run);
    let parent = journal.plan.output.parent().map(Path::to_owned);
    let baseline = parent
        .as_ref()
        .filter(|_| journal.plan.mode == Mode::MaxSpace)
        .and_then(|path| space::sample_available(path));
    let sampling = parent.zip(baseline);
    let profiling = profile::enabled();
    if sampling.is_none() && !profiling {
        return run(source, volumes, journal, password, observer, hook);
    }
    let low = Cell::new(sampling.as_ref().map_or(0, |(_, baseline)| *baseline));
    let sample = |reason| {
        let (parent, baseline) = sampling.as_ref()?;
        if profiling {
            profile::count(reason, 1);
        }
        let _timing = profile::span(Stage::SpaceSample);
        let available_bytes = space::sample_available(parent)?;
        low.set(low.get().min(available_bytes));
        Some(crate::SpaceSample {
            available_bytes,
            observed_peak_extra_bytes: baseline - low.get(),
        })
    };
    let mut last = Instant::now();
    run(
        source,
        volumes,
        journal,
        password,
        &mut |event| {
            if sampling.is_some()
                && (last.elapsed() >= Duration::from_millis(250)
                    || matches!(event, Event::Finished))
            {
                let reason = if matches!(event, Event::Finished) {
                    "sample_finished"
                } else {
                    "sample_periodic"
                };
                if let Some(sample) = sample(reason) {
                    observer(Event::SpaceSample(sample))?;
                }
                last = Instant::now();
            }
            if profiling {
                profile::observe(&event);
            }
            observer(event)
        },
        &mut |point| {
            let reason = match point {
                Boundary::StageSynced => Some("sample_stage_synced"),
                Boundary::StreamChunkReady => Some("sample_stream_ready"),
                Boundary::SolidReady => Some("sample_solid_ready"),
                Boundary::BeforeTruncate => Some("sample_before_truncate"),
                Boundary::BeforeHole => Some("sample_before_hole"),
                _ => None,
            };
            if let Some(reason) = reason {
                sample(reason);
            }
            if profiling {
                profile::checkpoint(point);
                profile::measure(Stage::CheckpointCallback, || hook(point))
            } else {
                hook(point)
            }
        },
    )
}

fn run(
    source: &mut File,
    mut volumes: Option<&mut Volumes>,
    journal: &mut Journal,
    password: Option<&[u8]>,
    observer: Observer<'_>,
    hook: Hook<'_>,
) -> Result<()> {
    // Verify the whole encrypted archive before creating output. The journal
    // records layout and fingerprints only, never the password.
    let encrypted_safe =
        if journal.plan.mode == Mode::Safe && (journal.plan.encrypted || password.is_some()) {
            let info = if let Some(parts) = volumes.as_deref_mut() {
                parts.inspect_with_password(password)?
            } else {
                plan::inspect_open_with_password(&journal.plan.archive, source, password)?
            };
            if info.encrypted == Some(true) {
                ensure!(password.is_some(), arcsafe_formats::ArchivePassword);
                observer(Event::Verifying)?;
                let verified = if let Some(parts) = volumes.as_deref_mut() {
                    parts.integrity(&info, password)?
                } else {
                    arcsafe_formats::verify_data(source, &info, password)?
                };
                crate::integrity::require_checksums(verified)?;
                if let Some(parts) = volumes.as_deref_mut() {
                    parts.verify(
                        journal
                            .plan
                            .volumes
                            .as_ref()
                            .context("Missing volume manifest")?,
                    )?;
                } else {
                    journal.plan.verify(source, journal.plan.original)?;
                }
                observer(Event::Verified)?;
                true
            } else {
                false
            }
        } else {
            false
        };
    let container = if journal.plan.options.archive_parent {
        &journal.plan.output
    } else {
        journal
            .plan
            .output
            .parent()
            .context("Missing output parent")?
    };
    journal.plan.options.check_keep_free(container, 0, false)?;
    fsops::ensure_dir(&journal.plan.output)?;
    if !journal.plan.options.archive_parent {
        fsops::sync_dir(
            journal
                .plan
                .output
                .parent()
                .context("Missing output parent")?,
        )?;
    }
    journal
        .plan
        .options
        .check_keep_free(&journal.plan.output, 0, false)?;
    fsops::ensure_dir(&stage_dir(&journal.plan))?;
    fsops::sync_dir(&journal.plan.output)?;
    if journal.plan.mode == Mode::MaxSpace {
        fsops::same_device(source, &stage_dir(&journal.plan))?;
    }
    if journal.state.pending.is_some() {
        recover_pending(source, volumes.as_deref_mut(), journal, observer, hook)?;
    }
    if journal.state.stream_count == 0 && !journal.state.stream_pending {
        remove_stage_file(&journal.plan)?;
    }
    if journal.plan.grouped_sparse() {
        solid::run(source, volumes, journal, observer, hook)?;
        journal.append_with_checkpoint(Record::Done, hook)?;
        hook(Boundary::Done)?;
        remove_stage_dir(&journal.plan)?;
        return observer(Event::Finished);
    }
    let mut expected = stamp(source)?;
    let mode = journal.plan.mode;
    let bandwidth = crate::queue_io::limits();
    match mode {
        Mode::Safe
            if volumes.is_none()
                && !encrypted_safe
                && bandwidth.read_bytes_per_second == 0
                && bandwidth.write_bytes_per_second == 0
                && parallel::run_safe(source, journal, expected, observer, hook)? => {}
        Mode::Safe => {
            let format = journal.plan.format;
            let threads = journal.plan.options.decoder_threads;
            let entries = journal.plan.entries.len();
            let mut seen = vec![false; entries];
            let selection = if journal
                .plan
                .destinations
                .values()
                .any(|action| *action == Destination::Skip)
            {
                Some(
                    (0..entries)
                        .filter(|&index| journal.plan.includes(index))
                        .collect(),
                )
            } else {
                journal.plan.selection.clone()
            };
            let visit = |index: usize, input: &mut dyn Read| {
                let entry = journal
                    .plan
                    .entries
                    .get(index)
                    .context("Unexpected archive entry")?;
                ensure!(
                    entry.ordinal == index && !seen[index],
                    "Unexpected stream order or duplicate archive entry"
                );
                seen[index] = true;
                if journal.plan.includes(index) && journal.state.completed[index].is_none() {
                    publish_input(journal, index, input, None, observer, hook)?;
                } else {
                    let n = io::copy(
                        &mut input.take(entry.size.saturating_add(1)),
                        &mut io::sink(),
                    )?;
                    ensure!(
                        n == entry.size,
                        "Skipped archive entry has a different length"
                    );
                }
                Ok(())
            };
            if bandwidth.read_bytes_per_second != 0 {
                let mut reader = crate::queue_io::Reader(
                    &mut *source,
                    crate::queue_io::Pacer::new(bandwidth.read_bytes_per_second),
                );
                arcsafe_formats::stream_metered(
                    &mut reader,
                    format,
                    password,
                    selection.as_ref(),
                    visit,
                )?;
            } else if let Some(volumes) = volumes {
                volumes.stream(password, selection.as_ref(), threads, visit)?;
                volumes.unchanged()?;
            } else if format == arcsafe_formats::Format::Zip && profile::enabled() {
                arcsafe_formats::stream_metered(
                    &mut profile::Reader(&mut *source),
                    format,
                    password,
                    selection.as_ref(),
                    visit,
                )?;
            } else if let Some(selection) = &selection
                && format == arcsafe_formats::Format::Zip
            {
                arcsafe_formats::stream_selected_zip(source, password, selection, visit)?;
            } else {
                arcsafe_formats::stream_with_threads(source, format, password, threads, visit)?;
            }
            ensure!(
                seen.into_iter()
                    .enumerate()
                    .all(|(index, seen)| seen || !journal.plan.includes(index)),
                "Archive stream omitted planned entries"
            );
            ensure!(
                stamp(source)? == expected,
                "Archive changed during extraction"
            );
            fsops::identity_matches(source, &journal.plan.archive)?;
        }
        Mode::MaxSpace => {
            if journal.plan.options.workers <= 1 {
                profile::count("parallel_disabled_worker_limit", 1);
            } else if volumes.is_some() {
                profile::count("parallel_disabled_split", 1);
            } else if !matches!(
                journal.plan.format,
                arcsafe_formats::Format::Zip | arcsafe_formats::Format::SevenZip
            ) {
                profile::count("parallel_disabled_format", 1);
            }
            let seven = journal
                .plan
                .seven_tail
                .as_ref()
                .map(|tail| seven_decoder(source, volumes.as_deref_mut(), tail))
                .transpose()?;
            let mut worker_limit = journal.plan.options.workers;
            while journal.state.count < journal.plan.entries.len() {
                let index = journal.state.count;
                ensure!(
                    stamp(source)? == expected,
                    "Archive changed between cut checkpoints"
                );
                if journal.plan.stream_chunks.contains_key(&index) {
                    profile::count("parallel_streaming_members", 1);
                    stream::run_member(source, volumes.as_deref_mut(), journal, observer, hook)?;
                    expected = stamp(source)?;
                    continue;
                }
                if journal.plan.options.workers > 1
                    && volumes.is_none()
                    && matches!(
                        journal.plan.format,
                        arcsafe_formats::Format::Zip | arcsafe_formats::Format::SevenZip
                    )
                    && parallel::run_max_batch(
                        source,
                        journal,
                        seven.as_ref(),
                        expected,
                        observer,
                        hook,
                        &mut worker_limit,
                    )?
                {
                    expected = stamp(source)?;
                    continue;
                }
                let entry = journal.plan.entries[index].clone();
                if entry
                    .extent
                    .as_ref()
                    .is_some_and(|extent| extent.method == 7)
                {
                    run_seven_block(
                        source,
                        volumes.as_deref_mut(),
                        journal,
                        seven.as_ref().context("Missing saved 7z directory")?,
                        expected,
                        observer,
                        hook,
                    )?;
                    expected = stamp(source)?;
                    continue;
                }
                check_space(&journal.plan, &entry)?;
                observe_file(journal, &entry, observer)?;
                let mut hash = None;
                let mut consume = |input: &mut dyn Read| {
                    hash = Some(stage(&journal.plan, &entry, input, observer, hook)?);
                    Ok(())
                };
                if entry.extent.is_some() {
                    decode_member(
                        source,
                        volumes.as_deref_mut(),
                        &journal.plan,
                        &entry,
                        password,
                        consume,
                    )?;
                } else {
                    consume(&mut io::empty())?;
                }
                ensure!(
                    stamp(source)? == expected,
                    "Archive changed during extraction"
                );
                hook(Boundary::StageSynced)?;
                record_staged(journal, index, hash.context("File was not staged")?, hook)?;
                publish_staged(journal, Some(source), observer, hook)?;
                if entry.extent.is_some() {
                    cut(
                        source,
                        volumes.as_deref_mut(),
                        journal,
                        expected,
                        false,
                        observer,
                        hook,
                    )?;
                    expected = stamp(source)?;
                }
            }
        }
    }
    journal.append_with_checkpoint(Record::Done, hook)?;
    hook(Boundary::Done)?;
    remove_stage_dir(&journal.plan)?;
    observer(Event::Finished)
}

fn seven_decoder(
    source: &mut File,
    volumes: Option<&mut Volumes>,
    tail: &arcsafe_formats::SevenTail,
) -> Result<arcsafe_formats::SevenCut> {
    if let Some(parts) = volumes {
        arcsafe_formats::SevenCut::new(&mut parts.reader()?, tail)
    } else {
        arcsafe_formats::SevenCut::new(source, tail)
    }
}

fn verify_member(
    source: &mut File,
    volumes: Option<&mut Volumes>,
    plan: &Plan,
    entry: &Entry,
    password: Option<&[u8]>,
) -> Result<()> {
    // Only translate failures of this read-only verification pass. Errors
    // writing staged output must never be treated as password failures.
    decode_member(source, volumes, plan, entry, password, |input| {
        copy_payload(entry, input, |_| Ok(())).map(|_| ())
    })
    .map_err(|error| {
        if plan.zip_aes.is_some() && arcsafe_formats::is_damage(&error) {
            arcsafe_formats::ArchivePassword.into()
        } else {
            error
        }
    })
}

fn decode_member(
    source: &mut File,
    volumes: Option<&mut Volumes>,
    plan: &Plan,
    entry: &Entry,
    password: Option<&[u8]>,
    visit: impl FnOnce(&mut dyn Read) -> Result<()>,
) -> Result<()> {
    if let Some(cut) = &plan.zip_aes
        && entry
            .extent
            .as_ref()
            .is_some_and(|e| e.method == arcsafe_formats::ZIP_AES_METHOD)
    {
        return if let Some(parts) = volumes {
            cut.decode(&mut parts.reader()?, entry, password, visit)
        } else {
            cut.decode(source, entry, password, visit)
        };
    }
    if let Some(cut) = &plan.rar_cut {
        return if let Some(parts) = volumes {
            parts.decode_rar(entry, cut, visit)
        } else {
            arcsafe_formats::decode_rar_range(source, entry, cut, visit)
        };
    }
    let extent = entry.extent.as_ref().context("Missing member extent")?;
    if let Some(parts) = volumes {
        arcsafe_formats::direct(&mut profile::Reader(parts.reader()?), extent, visit)
    } else {
        arcsafe_formats::direct(&mut profile::Reader(source), extent, visit)
    }
}

fn publish_input(
    journal: &mut Journal,
    index: usize,
    input: &mut dyn Read,
    source: Option<&File>,
    observer: Observer<'_>,
    hook: Hook<'_>,
) -> Result<()> {
    let entry = &journal.plan.entries[index];
    check_space(&journal.plan, entry)?;
    observe_file(journal, entry, observer)?;
    let hash = stage(&journal.plan, entry, input, observer, hook)?;
    hook(Boundary::StageSynced)?;
    record_staged(journal, index, hash, hook)?;
    publish_staged(journal, source, observer, hook)
}

fn run_seven_block(
    source: &mut File,
    mut volumes: Option<&mut Volumes>,
    journal: &mut Journal,
    decoder: &arcsafe_formats::SevenCut,
    expected: (u64, SystemTime),
    observer: Observer<'_>,
    hook: Hook<'_>,
) -> Result<()> {
    let group = journal.plan.seven_group(journal.state.count);
    check_seven_space(journal, group.clone())?;
    let last = group.end - 1;
    let members = journal.plan.entries[group.clone()].to_vec();
    let mut last_hash = None;
    // The decoder holds a mutable stream while publication uses the locked handle for barriers.
    let visit = |offset: usize, input: &mut dyn Read| {
        let index = group.start + offset;
        let entry = &members[offset];
        if let Some(recorded) = &journal.state.completed[index] {
            let (hash, size) = arcsafe_formats::hash_reader(input)?;
            ensure!(
                &hash == recorded && size == entry.size,
                "7z replay differs from the published file"
            );
            return Ok(());
        }
        check_space(&journal.plan, entry)?;
        observe_file(journal, entry, observer)?;
        let hash = stage(&journal.plan, entry, input, observer, hook)?;
        ensure!(
            stamp(source)? == expected,
            "Archive changed during 7z decoding"
        );
        if index == last {
            last_hash = Some(hash);
        } else {
            hook(Boundary::StageSynced)?;
            record_staged(journal, index, hash, hook)?;
            publish_staged(journal, Some(source), observer, hook)?;
        }
        Ok(())
    };
    if let Some(parts) = volumes.as_deref_mut() {
        decoder.decode_block(&mut parts.reader()?, &members, visit)?;
    } else {
        decoder.decode_block(&mut source.try_clone()?, &members, visit)?;
    }
    // A pending final publication authorizes a cut on recovery, so record it only after the decoder finishes.
    hook(Boundary::StageSynced)?;
    record_staged(
        journal,
        last,
        last_hash.context("7z block's final file was not staged")?,
        hook,
    )?;
    publish_staged(journal, Some(source), observer, hook)?;
    cut(source, volumes, journal, expected, false, observer, hook)
}

fn observe_file(journal: &Journal, entry: &Entry, observer: Observer<'_>) -> Result<()> {
    observer(Event::File {
        path: entry.path.clone(),
        bytes: entry.size,
        index: journal.state.count + 1,
        total: journal.entry_count,
    })
}

fn check_space(plan: &Plan, entry: &Entry) -> Result<()> {
    check_space_for(plan, std::iter::once(entry), "the next file")
}

fn check_seven_space(journal: &Journal, group: std::ops::Range<usize>) -> Result<()> {
    if group.len() < 2 {
        return Ok(());
    }
    let entries = group
        .filter(|&index| journal.state.completed[index].is_none())
        .map(|index| &journal.plan.entries[index]);
    check_space_for(
        &journal.plan,
        entries,
        "the remaining files in the next 7z block",
    )
}

fn check_space_for<'a>(
    plan: &Plan,
    entries: impl IntoIterator<Item = &'a Entry>,
    subject: &str,
) -> Result<()> {
    let (available, unit) = profile::measure(Stage::SpaceCheck, || {
        space::entry_capacity(&plan.output, plan.mode)
    })?;
    let needed = plan::allocation_for(entries, unit.max(512), plan.options.reserve())?;
    ensure!(
        available >= needed,
        Refusal::new(
            RefusalKind::OutputSpace {
                available,
                required: needed
            },
            format!(
                "Insufficient free space for {subject}: {available} available, {needed} needed"
            )
        )
    );
    let parent = plan.journal.parent().context("Missing journal parent")?;
    let (available, _) = profile::measure(Stage::SpaceCheck, || {
        space::entry_capacity(parent, plan.mode)
    })?;
    let required = 4096 + plan.options.extra_reserve_bytes;
    ensure!(
        available >= required,
        Refusal::new(
            RefusalKind::JournalSpace {
                available,
                required
            },
            "Insufficient free space for the next journal records"
        )
    );
    Ok(())
}

fn stage_dir(plan: &Plan) -> PathBuf {
    plan.output.join(format!(".arcsafe-{}", plan.id))
}
fn stage_file(plan: &Plan) -> PathBuf {
    stage_dir(plan).join("payload.part")
}

fn remove_stage_dir(plan: &Plan) -> Result<()> {
    if let Some(meta) = fsops::metadata(&plan.output)? {
        ensure!(meta.is_dir(), "Output root is not a directory");
    } else {
        return Ok(());
    }
    let work = stage_dir(plan);
    if let Some(meta) = fsops::metadata(&work)? {
        ensure!(meta.is_dir(), "Invalid staging directory");
        fs::remove_dir(work).context("Staging directory is not empty")?;
        fsops::sync_dir(&plan.output)?;
    }
    Ok(())
}

fn remove_stage_file(plan: &Plan) -> Result<()> {
    if let Some(meta) = fsops::metadata(&plan.output)? {
        ensure!(meta.is_dir(), "Output root is not a directory");
    } else {
        return Ok(());
    }
    let work = stage_dir(plan);
    if let Some(meta) = fsops::metadata(&work)? {
        ensure!(meta.is_dir(), "Invalid staging directory");
        let payload = stage_file(plan);
        if let Some(meta) = fsops::metadata(&payload)? {
            ensure!(meta.is_file(), "Invalid staging file");
            fs::remove_file(&payload)?;
            fsops::sync_dir(&work)?;
        }
    }
    Ok(())
}

const COPY_BUFFER_BYTES: u64 = 128 * 1024;

#[cfg(windows)]
fn stage_volume(
    file: &File,
    output: &Path,
    size: u64,
    reserve: u64,
) -> Option<arcsafe_ntfs::VolumeSpaceQuery> {
    // Only amortize volume discovery across multiple writes. Bind it to this
    // open payload, never to a previous member or the journal.
    if reserve == 0 || size <= COPY_BUFFER_BYTES {
        return None;
    }
    fsops::same_device(file, output).ok()?;
    arcsafe_ntfs::VolumeSpaceQuery::new(file).ok()
}

fn stage(
    plan: &Plan,
    entry: &Entry,
    input: &mut dyn Read,
    observer: Observer<'_>,
    hook: Hook<'_>,
) -> Result<String> {
    let _timing = profile::span(Stage::Staging);
    let path = stage_file(plan);
    let mut temp = if entry.directory {
        None
    } else {
        plan.options.check_keep_free(&plan.output, 0, false)?;
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // Retain the same file against replacement through synchronized readback.
            options.read(true).share_mode(1);
        }
        Some(profile::measure(Stage::StageOpen, || options.open(&path))?)
    };
    #[cfg(windows)]
    let volume = temp.as_ref().and_then(|file| {
        stage_volume(
            file,
            &plan.output,
            entry.size,
            plan.options.extra_reserve_bytes,
        )
    });
    let check_write = |bytes| {
        // A failed live query must stop the write. Only discovery may fall back.
        #[cfg(windows)]
        if let Some(volume) = &volume {
            return plan
                .options
                .check_keep_free_with(bytes, false, || volume.query());
        }
        plan.options.check_keep_free(&plan.output, bytes, false)
    };
    let mut staged_bytes = 0u64;
    let mut checkpointed = false;
    let mut write_rate =
        crate::queue_io::Pacer::new(crate::queue_io::limits().write_bytes_per_second);
    let hash = copy_payload(entry, input, |bytes| {
        if let Some(temp) = &mut temp {
            check_write(bytes.len() as u64)?;
            write_rate.wait(bytes.len());
            {
                let mut timing = profile::span(Stage::StageWrite);
                temp.write_all(bytes)?;
                timing.add_bytes(bytes.len() as u64);
            }
            staged_bytes += bytes.len() as u64;
            if !checkpointed && staged_bytes < entry.size {
                checkpointed = true;
                hook(Boundary::StageWriting)?;
            }
        }
        observer(Event::Written(bytes.len() as u64))
    })
    .with_context(|| format!("Cannot stage {:?}", entry.path))?;
    if let Some(mut temp) = temp {
        profile::measure(Stage::StageSync, || -> io::Result<()> {
            temp.flush()?;
            temp.sync_all()
        })?;
        fsops::sync_dir(&stage_dir(plan))?;
        #[cfg(windows)]
        {
            let mut timing = profile::span(Stage::VerifyOutput);
            io::Seek::rewind(&mut temp)?;
            let (actual, bytes) = arcsafe_formats::hash_reader(&mut temp)?;
            timing.add_bytes(bytes);
            ensure!(
                bytes == entry.size && actual == hash,
                "Staged payload checksum differs"
            );
            fsops::identity_matches(&temp, &path)?;
        }
        #[cfg(not(windows))]
        {
            drop(temp);
            verify_file(&path, entry.size, &hash)?;
        }
    }
    Ok(hash)
}

pub(crate) fn copy_payload(
    entry: &Entry,
    input: &mut dyn Read,
    mut write: impl FnMut(&[u8]) -> Result<()>,
) -> Result<String> {
    let mut hash = blake3::Hasher::new();
    let mut crc = crc32fast::Hasher::new();
    let mut written = 0u64;
    let mut buffer = vec![0u8; entry.size.clamp(1, COPY_BUFFER_BYTES) as usize];
    loop {
        let n = {
            let mut timing = profile::span(Stage::DecoderRead);
            let n = input
                .read(&mut buffer)
                .context("Decoder could not verify the archive payload")?;
            timing.add_bytes(n as u64);
            n
        };
        if n == 0 {
            break;
        }
        written = written
            .checked_add(n as u64)
            .context("Payload length overflow")?;
        ensure!(
            written <= entry.size,
            Damage("Decoder exceeded the planned payload size")
        );
        profile::measure(Stage::VerifyPayload, || {
            hash.update(&buffer[..n]);
            if matches!(entry.check, Check::Crc32(_)) {
                crc.update(&buffer[..n]);
            }
        });
        write(&buffer[..n])?;
    }
    ensure!(written == entry.size, Damage("Truncated archive payload"));
    finish_payload_hash(entry, hash, crc)
}

fn finish_payload_hash(
    entry: &Entry,
    hash: blake3::Hasher,
    crc: crc32fast::Hasher,
) -> Result<String> {
    let hash = hash.finalize().to_hex().to_string();
    match &entry.check {
        Check::Crc32(expected) => ensure!(
            crc.finalize() == *expected,
            Damage("Archive payload CRC mismatch")
        ),
        Check::Blake3(expected) => {
            ensure!(&hash == expected, Damage("Archive payload digest mismatch"))
        }
        Check::Decoder | Check::Directory => {}
    }
    Ok(hash)
}

fn record_staged(journal: &mut Journal, index: usize, hash: String, hook: Hook<'_>) -> Result<()> {
    journal.append_with_checkpoint(Record::Staged { index, hash }, hook)?;
    hook(Boundary::Staged)
}

fn output_path(plan: &Plan, entry: &Entry) -> Result<PathBuf> {
    let _timing = profile::span(Stage::OutputPath);
    let mut path = plan.output.clone();
    if entry.path.is_empty() {
        return Ok(path);
    }
    let name = match plan.destinations.get(&entry.ordinal) {
        Some(Destination::Rename(name)) => name,
        _ => &entry.path,
    };
    let mut components = name.split('/').peekable();
    while let Some(component) = components.next() {
        path.push(component);
        if components.peek().is_some()
            && let Some(meta) = fsops::metadata(&path)?
        {
            ensure!(
                meta.is_dir(),
                "Output parent is not a directory at {}",
                path.display()
            );
        }
    }
    Ok(path)
}

fn create_output_parents(plan: &Plan, entry: &Entry) -> Result<()> {
    let mut path = plan.output.clone();
    let mut components = entry.path.split('/').peekable();
    while let Some(component) = components.next() {
        if components.peek().is_none() {
            break;
        }
        path.push(component);
        let parent = path.parent().context("Missing ancestor")?;
        plan.options.check_keep_free(parent, 0, false)?;
        fsops::ensure_dir(&path)?;
        fsops::sync_dir(parent)?;
    }
    Ok(())
}

fn verify_file(path: &Path, size: u64, expected: &str) -> Result<()> {
    verified_file(path, size, expected).map(drop)
}

fn verified_file(path: &Path, size: u64, expected: &str) -> Result<File> {
    let mut timing = profile::span(Stage::VerifyOutput);
    let meta = fsops::metadata(path)?
        .with_context(|| format!("Expected output is missing at {}", path.display()))?;
    ensure!(
        meta.is_file() && meta.len() == size,
        "Output type or size changed at {}",
        path.display()
    );
    let mut file = fsops::volume(path)?;
    let (hash, actual) = arcsafe_formats::hash_reader(&mut file)?;
    timing.add_bytes(actual);
    ensure!(
        actual == size && hash == expected,
        "Output checksum differs at {}",
        path.display()
    );
    fsops::identity_matches(&file, path)?;
    Ok(file)
}

fn replacement_unchanged(plan: &Plan, index: usize, path: &Path) -> Result<bool> {
    let Some(Destination::Replace { size, hash }) = plan.destinations.get(&index) else {
        return Ok(false);
    };
    if !fsops::metadata(path)?.is_some_and(|meta| meta.is_file() && meta.len() == *size) {
        return Ok(false);
    }
    let mut file = fsops::volume(path)?;
    fsops::single_link(&file)?;
    let target = path.canonicalize()?;
    for protected in [plan.archive.as_path(), plan.journal.as_path()]
        .into_iter()
        .chain(plan.volumes.iter().flat_map(crate::split::Manifest::paths))
    {
        ensure!(
            target != protected.canonicalize()?,
            "Replacement would modify the source or journal"
        );
    }
    let (actual, count) = arcsafe_formats::hash_reader(&mut file)?;
    Ok(count == *size && actual == *hash)
}

fn verify_final(plan: &Plan, entry: &Entry, hash: &str) -> Result<()> {
    ensure!(
        fsops::metadata(&plan.output)?
            .context("Output root is missing")?
            .is_dir(),
        "Output root is not a directory"
    );
    let path = output_path(plan, entry)?;
    if entry.directory {
        ensure!(
            fsops::metadata(&path)?
                .context("Output directory is missing")?
                .is_dir(),
            "Expected an output directory"
        );
    } else {
        verify_file(&path, entry.size, hash)?;
    }
    Ok(())
}

#[cfg(windows)]
fn sync_publication(source: &File, plan: &Plan, path: &Path, directory: bool) -> Result<()> {
    fsops::flush_dir(source, &stage_dir(plan))?;
    let parent = plan.output.parent().context("Missing output parent")?;
    let leaf = if directory {
        path
    } else {
        path.parent().context("Missing final parent")?
    };
    ensure!(
        leaf.starts_with(&plan.output),
        "Final directory lies outside output"
    );
    for dir in leaf.ancestors() {
        fsops::flush_dir(source, dir)?;
        if dir == parent {
            break;
        }
    }
    fsops::flush_dir(
        source,
        plan.journal.parent().context("Missing journal parent")?,
    )
}

fn publish_staged(
    journal: &mut Journal,
    _source: Option<&File>,
    observer: Observer<'_>,
    hook: Hook<'_>,
) -> Result<()> {
    let _timing = profile::span(Stage::Publication);
    let pending = journal.state.pending.as_ref().context("No staged entry")?;
    let index = pending.index;
    let plan = &journal.plan;
    let entry = &plan.entries[index];
    profile::measure(Stage::EnsureParents, || create_output_parents(plan, entry))?;
    let path = output_path(plan, entry)?;
    plan.options.check_keep_free(&plan.output, 0, false)?;
    journal.check_record_space(&Record::Published { index })?;
    if entry.directory {
        fsops::ensure_dir(&path)?;
        fsops::sync_dir(&path)?;
    } else if matches!(
        plan.destinations.get(&index),
        Some(Destination::Replace { .. })
    ) && fsops::metadata(&stage_file(plan))?.is_some()
    {
        ensure!(
            replacement_unchanged(plan, index, &path)?,
            Refusal::new(
                RefusalKind::OutputExists,
                format!(
                    "The reviewed replacement target changed: {}",
                    path.display()
                )
            )
        );
        fs::rename(stage_file(plan), &path)
            .with_context(|| format!("Cannot replace {}", path.display()))?;
    } else if fsops::metadata(&path)?.is_some() {
        // Crash after atomic publication and before its journal record.
        verify_final(plan, entry, &pending.hash)?;
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)?
            .sync_all()?;
    } else {
        profile::measure(Stage::PublishMove, || {
            fsops::publish(&stage_file(plan), &path, plan.mode)
        })?;
    }
    hook(Boundary::Renamed)?;
    #[cfg(windows)]
    if let Some(source) = _source {
        sync_publication(source, plan, &path, entry.directory)?;
    }
    fsops::sync_dir(path.parent().unwrap_or(&plan.output))?;
    fsops::sync_dir(&stage_dir(plan))?;
    hook(Boundary::DirectoriesSynced)?;
    let label = match plan.destinations.get(&index) {
        Some(Destination::Rename(name)) => name.clone(),
        _ => entry.path.clone(),
    };
    let boundary = if plan.mode == Mode::MaxSpace
        && entry
            .extent
            .as_ref()
            .is_some_and(|extent| extent.method == 7)
        && plan.cut_extent(index).is_none()
    {
        Boundary::BlockMemberPublished
    } else {
        Boundary::Published
    };
    journal.append_with_checkpoint(Record::Published { index }, hook)?;
    hook(boundary)?;
    observer(Event::Published(label))
}

fn recover_pending(
    source: &mut File,
    volumes: Option<&mut Volumes>,
    journal: &mut Journal,
    observer: Observer<'_>,
    hook: Hook<'_>,
) -> Result<()> {
    let pending = journal
        .state
        .pending
        .as_ref()
        .context("Missing pending checkpoint")?;
    let recovering_published = pending.phase == Phase::Published;
    if pending.phase == Phase::Staged {
        let entry = &journal.plan.entries[pending.index];
        if !entry.directory {
            let staged = stage_file(&journal.plan);
            let output = output_path(&journal.plan, entry)?;
            if fsops::metadata(&staged)?.is_none()
                && replacement_unchanged(&journal.plan, pending.index, &output)?
            {
                return journal.append(Record::Retry {
                    index: pending.index,
                });
            }
            if matches!(
                journal.plan.destinations.get(&pending.index),
                Some(Destination::Replace { .. })
            ) && fsops::metadata(&staged)?.is_some()
            {
                verify_file(&staged, entry.size, &pending.hash)?;
            }
            if fsops::metadata(&output)?.is_none() {
                if fsops::metadata(&staged)?.is_none() {
                    return journal.append(Record::Retry {
                        index: pending.index,
                    });
                }
                verify_file(&staged, entry.size, &pending.hash)
                    .context("Staged file is invalid. Cleanup can discard it before resuming")?;
            }
        }
        let destructive = journal.plan.mode == Mode::MaxSpace;
        publish_staged(journal, destructive.then_some(&*source), observer, hook)?;
    }
    if journal.state.pending.is_some() {
        let expected = stamp(source)?;
        if journal.plan.options.hole_punch {
            punch_cut(source, journal, expected, true, observer, hook)?;
        } else {
            cut(
                source,
                volumes,
                journal,
                expected,
                recovering_published,
                observer,
                hook,
            )?;
        }
    }
    Ok(())
}

// Read the published bytes after the last pre-cut checkpoint. On Windows keep
// the read handles open through the release so new writers and deletes fail.
fn verify_cut_outputs(source: &File, journal: &Journal) -> Result<Vec<File>> {
    let plan = &journal.plan;
    let pending = journal
        .state
        .pending
        .as_ref()
        .context("No authorized cut")?;
    let index = pending.index;
    let group = if plan
        .cut_extent(index)
        .is_some_and(|extent| extent.method == 7)
    {
        plan.seven_group(index)
    } else {
        index..index + 1
    };
    ensure!(
        fsops::metadata(&plan.output)?
            .context("Output root is missing")?
            .is_dir(),
        "Output root is not a directory"
    );
    let mut held = Vec::new();
    for member in group {
        let entry = &plan.entries[member];
        let hash = if member == index {
            &pending.hash
        } else {
            journal.state.completed[member]
                .as_ref()
                .context("7z block has an unpublished file")?
        };
        let path = output_path(plan, entry)?;
        fsops::same_device(source, &path)?;
        #[cfg(windows)]
        sync_publication(source, plan, &path, entry.directory)?;
        if entry.directory {
            verify_final(plan, entry, hash)?;
        } else {
            let file = verified_file(&path, entry.size, hash)?;
            if cfg!(windows) {
                held.push(file);
            }
        }
    }
    Ok(held)
}

fn cut(
    source: &mut File,
    mut volumes: Option<&mut Volumes>,
    journal: &mut Journal,
    expected: (u64, SystemTime),
    recovering_published: bool,
    observer: Observer<'_>,
    hook: Hook<'_>,
) -> Result<()> {
    if journal.plan.options.hole_punch {
        return punch_cut(source, journal, expected, false, observer, hook);
    }
    let _timing = profile::span(Stage::ReleaseProtocol);
    let plan = &journal.plan;
    let pending = journal
        .state
        .pending
        .as_ref()
        .context("No authorized cut")?;
    let index = pending.index;
    let extent = plan.cut_extent(index).context("Missing cut target")?;
    let end = extent.header;
    let prev = journal.state.length;
    let streamed = journal.state.hole_bytes;
    ensure!(
        pending.phase == Phase::Published && end < prev,
        "Invalid cut checkpoint"
    );
    fsops::identity_matches(source, &plan.archive)?;
    fsops::single_link(source)?;
    fsops::same_device(source, &plan.journal)?;
    #[cfg(windows)]
    {
        fsops::verify_windows_source(plan, source)?;
    }
    ensure!(stamp(source)? == expected, "Archive changed before cut");
    // Budget the largest possible allocation value before modifying the source.
    journal.check_record_space(&Record::Cut {
        index,
        end,
        allocated: Some(u64::MAX),
    })?;
    let remaining = if let Some(parts) = volumes.as_deref_mut() {
        Some(cut_split(source, journal, parts, end, hook)?)
    } else {
        let recover_candidate = recovering_published
            && (plan.windows_source.is_some() || plan.recovers_ntfs_zip_truncate());
        if recover_candidate {
            ensure!(
                end <= expected.0 && expected.0 <= prev,
                "Archive ends outside the authorized cut"
            );
            plan.verify_prefix(source, end)?;
            if expected.0 != end {
                hook(Boundary::BeforeTruncate)?;
            }
        } else if expected.0 == prev {
            plan.verify_tail(source, prev, end)?;
            hook(Boundary::BeforeTruncate)?;
        }
        let _verified_outputs = verify_cut_outputs(source, journal)?;
        fsops::identity_matches(source, &plan.archive)?;
        fsops::single_link(source)?;
        ensure!(
            stamp(source)? == expected,
            "Archive changed while validating the release range"
        );
        if expected.0 == prev || (recover_candidate && expected.0 != end) {
            profile::measure(Stage::SourceMutation, || source.set_len(end))?;
            hook(Boundary::Truncated)?;
        } else {
            ensure!(
                expected.0 == end,
                "Archive ends outside the pending cut checkpoint"
            );
        }
        #[cfg(windows)]
        {
            hook(Boundary::BeforeAllocation)?;
            profile::measure(Stage::SourceMutation, || {
                trim_ntfs(source, &plan.archive, end)
            })?;
        }
        profile::measure(Stage::SourceSync, || source.sync_all())?;
        fsops::allocated_bytes(source)?
    };
    hook(Boundary::CutSynced)?;
    let total = plan.original - end;
    let allocated = plan
        .original_allocated
        .zip(remaining)
        .map(|(before, after)| before.saturating_sub(after));
    journal.append_with_checkpoint(
        Record::Cut {
            index,
            end,
            allocated: remaining,
        },
        hook,
    )?;
    hook(Boundary::CutRecorded)?;
    prune_split(journal, source, volumes, hook)?;
    observer(Event::Released {
        step: prev - end - streamed,
        total,
        allocated,
    })
}

#[cfg(not(windows))]
fn punch_cut(
    _: &mut File,
    _: &mut Journal,
    _: (u64, SystemTime),
    _: bool,
    _: Observer<'_>,
    _: Hook<'_>,
) -> Result<()> {
    bail!("Sparse release requires Windows NTFS")
}

#[cfg(windows)]
fn punch_cut(
    source: &mut File,
    journal: &mut Journal,
    expected: (u64, SystemTime),
    recovering: bool,
    observer: Observer<'_>,
    hook: Hook<'_>,
) -> Result<()> {
    let _timing = profile::span(Stage::ReleaseProtocol);
    let plan = &journal.plan;
    let pending = journal
        .state
        .pending
        .as_ref()
        .context("Missing sparse publication")?;
    let index = pending.index;
    ensure!(
        pending.phase == Phase::Published,
        "Sparse release requires publication"
    );
    let (start, end) = plan.release_range(index)?;
    journal.check_record_space(&Record::Hole {
        index,
        start,
        end,
        allocated: u64::MAX,
    })?;
    if !recovering {
        plan.verify_sparse_range(source, start, end)?;
    }
    hook(Boundary::BeforeHole)?;
    let _verified_outputs = verify_cut_outputs(source, journal)?;
    fsops::identity_matches(source, &plan.archive)?;
    fsops::single_link(source)?;
    ensure!(
        plan.ntfs_source.as_ref() == Some(&fsops::ntfs_id(source)?)
            && stamp(source)? == expected
            && expected.0 == plan.original,
        "Sparse archive changed before release"
    );
    if start < end {
        profile::measure(Stage::SourceMutation, || arcsafe_ntfs::mark_sparse(source))?;
        profile::measure(Stage::SourceSync, || source.sync_all())?;
        hook(Boundary::SparseMarked)?;
        profile::measure(Stage::SourceMutation, || {
            arcsafe_ntfs::punch(source, start, end)
        })?;
        hook(Boundary::HoleZeroed)?;
    }
    profile::measure(Stage::SourceSync, || source.sync_all())?;
    ensure!(
        source.metadata()?.len() == plan.original,
        "Sparse release changed EOF"
    );
    plan::verify_zero_range(source, start, end)?;
    let allocated = fs2::FileExt::allocated_size(source)?;
    hook(Boundary::HoleSynced)?;
    journal.append_with_checkpoint(
        Record::Hole {
            index,
            start,
            end,
            allocated,
        },
        hook,
    )?;
    hook(Boundary::HoleRecorded)?;
    observer(Event::Released {
        step: end - start,
        total: journal.state.hole_bytes,
        allocated: released_allocation(journal),
    })
}

fn prune_split(
    journal: &Journal,
    source: &File,
    volumes: Option<&mut Volumes>,
    hook: Hook<'_>,
) -> Result<()> {
    #[cfg(not(windows))]
    let _ = (journal, source, volumes, hook);
    #[cfg(windows)]
    if journal.plan.delete_consumed_split {
        let parts = volumes.context("Missing split archive parts")?;
        let manifest = journal
            .plan
            .volumes
            .as_ref()
            .context("Missing split manifest")?;
        parts.prune(manifest, journal.state.length, source, || {
            hook(Boundary::PartDeleted)
        })?;
    }
    Ok(())
}

fn retained_cut_length(journal: &Journal, parts: &Volumes) -> Result<u64> {
    let manifest = journal
        .plan
        .volumes
        .as_ref()
        .context("Missing split manifest")?;
    let len = parts.retained_length(manifest)?;
    let prev = journal.state.length;
    if len == prev {
        return Ok(len);
    }
    let end = journal
        .state
        .pending
        .as_ref()
        .filter(|pending| pending.phase == Phase::Published)
        .and_then(|pending| journal.plan.entries[pending.index].extent.as_ref())
        .context("Split archive length changed without durable publication")?
        .header;
    ensure!(
        len == end || (end < len && len < prev && manifest.part_ends().any(|offset| offset == len)),
        "Split archive does not end at an authorized release checkpoint"
    );
    Ok(len)
}

#[cfg(not(windows))]
fn cut_split(_: &File, _: &Journal, _: &mut Volumes, _: u64, _: Hook<'_>) -> Result<u64> {
    bail!(cut_disabled());
}

#[cfg(windows)]
fn cut_split(
    source: &File,
    journal: &Journal,
    parts: &mut Volumes,
    end: u64,
    hook: Hook<'_>,
) -> Result<u64> {
    let plan = &journal.plan;
    let manifest = plan.volumes.as_ref().context("Missing split manifest")?;
    parts.check_ids(
        plan.split_cut_ids
            .as_deref()
            .context("Missing NTFS part identities")?,
    )?;
    let len = retained_cut_length(journal, parts)?;
    if len > end {
        if plan.split_rar_stream() && journal.state.stream_count > 0 {
            plan.verify_split_rar_ranges(
                &mut parts.reader()?,
                end,
                len,
                journal.state.count,
                journal.state.stream_count,
                journal.state.stream_count,
            )?;
        } else {
            plan.verify_tail(&mut parts.reader()?, len, end)?;
        }
    }
    hook(Boundary::BeforeTruncate)?;
    let _verified_outputs = verify_cut_outputs(source, journal)?;
    parts.cut_parts(
        manifest,
        journal.state.length,
        end,
        |file, path, keep, first| {
            fsops::single_link(file)?;
            if file.metadata()?.len() != keep {
                file.set_len(keep)?;
            }
            if first {
                hook(Boundary::PartTruncated)?;
            }
            trim_ntfs(file, path, keep)?;
            file.sync_all()?;
            if first {
                hook(Boundary::PartSynced)?;
            }
            Ok(())
        },
    )?;
    ensure!(
        parts.retained_length(manifest)? == end,
        "Unexpected length after split archive release"
    );
    parts.allocation()
}

#[cfg(windows)]
fn trim_ntfs(source: &File, path: &Path, end: u64) -> Result<()> {
    use std::os::windows::fs::MetadataExt;

    let cluster = fs2::allocation_granularity(path)?;
    let rounded = end
        .checked_next_multiple_of(cluster)
        .context("Allocation overflow")?;
    if arcsafe_ntfs::is_ntfs(source)? || fs2::FileExt::allocated_size(source)? > rounded {
        arcsafe_ntfs::trim_to_eof(source, end)?;
    }
    let metadata = source.metadata()?;
    let eof = metadata.len();
    // NTFS can retain a 64 KiB sparse allocation unit around a partial EOF.
    let limit = if metadata.file_attributes() & 0x200 != 0 {
        end.checked_next_multiple_of(cluster.max(64 * 1024))
            .context("Sparse allocation overflow")?
    } else {
        rounded
    };
    let allocation = fs2::FileExt::allocated_size(source)?;
    ensure!(
        cluster > 0 && eof == end && allocation <= limit,
        "NTFS allocation or EOF differs after trim for {}: EOF {eof} (expected {end}), allocation {allocation} (limit {limit})",
        path.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests;
