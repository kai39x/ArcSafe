use crate::{
    SOLE_COPY_WARNING, fsops,
    journal::{Journal, Phase, Record},
    plan::{self, Mode, Plan, Preflight, Request},
};
use anyhow::{Context, Result, bail, ensure};
use arcsafe_formats::{Check, Entry};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::SystemTime,
};

#[derive(Clone, Debug)]
pub enum Event {
    Journal(PathBuf),
    File {
        path: String,
        bytes: u64,
        index: usize,
        total: usize,
    },
    Written(u64),
    Published(String),
    Released {
        step: u64,
        total: u64,
        allocated: Option<u64>,
    },
    Finished,
}

#[derive(Clone, Debug)]
pub struct JournalStatus {
    pub archive: PathBuf,
    pub output: PathBuf,
    pub mode: Mode,
    pub completed: usize,
    pub total: usize,
    pub done: bool,
    pub recorded_released_bytes: u64,
    pub recorded_allocated_release: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Boundary {
    JournalCreated,
    StageSynced,
    Staged,
    Renamed,
    DirectoriesSynced,
    Published,
    BeforeTruncate,
    Truncated,
    BeforeAllocation,
    CutSynced,
    CutRecorded,
    Done,
}

type Observer<'a> = &'a mut dyn FnMut(Event) -> Result<()>;
type Hook<'a> = &'a mut dyn FnMut(Boundary) -> Result<()>;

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
    confirmed: bool,
    password: Option<&[u8]>,
    mut observer: impl FnMut(Event) -> Result<()>,
) -> Result<()> {
    extract_inner(
        request,
        confirmed,
        password,
        Some(reviewed),
        &mut observer,
        &mut |_| Ok(()),
    )
}

fn extract_inner(
    request: &Request,
    confirmed: bool,
    password: Option<&[u8]>,
    reviewed: Option<&Preflight>,
    observer: Observer<'_>,
    hook: Hook<'_>,
) -> Result<()> {
    confirm(request.mode, confirmed)?;
    let paths = plan::paths(request)?;
    let destructive = request.mode == Mode::MaxSpace;
    let mut source = fsops::archive(&paths.0, destructive)?;
    let initial = stamp(&source)?;
    let report = plan::preflight(&mut source, paths, request.mode)?;
    ensure!(
        stamp(&source)? == initial,
        "Archive changed during inspection"
    );
    if let Some(reason) = &report.refusal {
        bail!("{reason}");
    }
    if let Some(reviewed) = reviewed {
        ensure!(
            reviewed.refusal.is_none()
                && report.mode == reviewed.mode
                && report.archive == reviewed.archive
                && report.output == reviewed.output
                && report.journal == reviewed.journal
                && report.mtime == reviewed.mtime
                && report.original_bytes == reviewed.original_bytes
                && report.inspection.format == reviewed.inspection.format
                && report.inspection.entries == reviewed.inspection.entries,
            "The source or extraction plan changed. Run preflight again before confirming"
        );
    }
    if report.inspection.encrypted == Some(true) {
        ensure!(
            password.is_some() || report.inspection.format != arcsafe_formats::Format::Zip,
            "This ZIP requires a password"
        );
    }
    let _lock = destructive
        .then(|| lock_archive(&report.archive))
        .transpose()?;
    if destructive {
        source.sync_all()?;
        check_durable_parents(&source, &report.archive, &report.output, &report.journal)?;
    }
    let plan = plan::prepare(&mut source, report)?;
    fsops::identity_matches(&source, &plan.archive)?;
    ensure!(
        stamp(&source)? == initial,
        "Archive changed before the journal was created"
    );
    let mut journal = Journal::create(plan)?;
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
    run(&mut source, &mut journal, password, observer, hook)
}

pub fn resume(
    path: &Path,
    confirmed: bool,
    password: Option<&[u8]>,
    mut observer: impl FnMut(Event) -> Result<()>,
) -> Result<()> {
    resume_inner(path, confirmed, password, &mut observer, &mut |_| Ok(()))
}

fn resume_inner(
    path: &Path,
    confirmed: bool,
    password: Option<&[u8]>,
    observer: Observer<'_>,
    hook: Hook<'_>,
) -> Result<()> {
    let path = fsops::target(path)?;
    let mut journal = Journal::open(&path, true).context("Cannot open journal for resume")?;
    confirm(journal.plan.mode, confirmed)?;
    let write = journal.plan.mode == Mode::MaxSpace;
    #[cfg(windows)]
    if write {
        ensure!(
            journal.plan.ntfs_source.is_some()
                && journal.plan.format == arcsafe_formats::Format::Zip,
            "This journal was not created by the Windows NTFS ZIP protocol"
        );
        ensure!(
            journal
                .plan
                .entries
                .iter()
                .all(|e| matches!(e.check, Check::Crc32(_) | Check::Directory)),
            "Unsupported NTFS ZIP verification method"
        );
    }
    let mut source = fsops::archive(&journal.plan.archive, write)?;
    let _lock = write
        .then(|| lock_archive(&journal.plan.archive))
        .transpose()?;
    if write {
        #[cfg(windows)]
        ensure!(
            journal.plan.ntfs_source.as_ref() == Some(&fsops::ntfs_id(&source)?),
            "NTFS source identity changed"
        );
        check_durable_parents(&source, &journal.plan.archive, &journal.plan.output, &path)?;
        // A killed writer can leave a complete Published frame in the OS cache
        // before its sync_all returns. Make that authorization durable on resume.
        journal.sync_all()?;
    }
    validate_resume(&mut journal, &mut source)?;
    if journal.state.done {
        remove_stage_dir(&journal.plan)?;
        observer(Event::Finished)?;
        return Ok(());
    }
    observer(Event::Journal(path))?;
    run(&mut source, &mut journal, password, observer, hook)
}

pub fn journal_status(path: &Path) -> Result<JournalStatus> {
    let path = fsops::target(path)?;
    let journal = Journal::open(&path, false)?;
    Ok(JournalStatus {
        archive: journal.plan.archive,
        output: journal.plan.output,
        mode: journal.plan.mode,
        completed: journal.state.count,
        total: journal.plan.entries.len(),
        done: journal.state.done,
        recorded_released_bytes: journal.plan.original - journal.state.length,
        recorded_allocated_release: journal
            .plan
            .original_allocated
            .zip(journal.state.allocated)
            .map(|(before, after)| before.saturating_sub(after)),
    })
}

pub fn clean(path: &Path) -> Result<()> {
    let path = fsops::target(path)?;
    let mut journal = Journal::open(&path, true)?;
    let mut source = fsops::archive(&journal.plan.archive, false)?;
    validate_resume(&mut journal, &mut source)?;
    if let Some(p) = &journal.state.pending {
        ensure!(
            p.phase == Phase::Staged,
            "Resume is required after publication. Cleanup would not advance this checkpoint"
        );
        let path = output_path(&journal.plan, &journal.plan.entries[p.index])?;
        ensure!(
            fsops::metadata(&path)?.is_none() || journal.plan.entries[p.index].directory,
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

fn confirm(mode: Mode, confirmed: bool) -> Result<()> {
    ensure!(
        mode == Mode::Safe || confirmed,
        "{SOLE_COPY_WARNING} Explicit confirmation is required"
    );
    Ok(())
}

fn lock_archive(path: &Path) -> Result<File> {
    fsops::lock_sidecar(&fsops::archive_lock_path(path)?)
}

fn check_durable_parents(
    source: &File,
    archive: &Path,
    output: &Path,
    journal: &Path,
) -> Result<()> {
    let archive_parent = archive.parent().context("Missing archive parent")?;
    let output_parent = output.parent().context("Missing output parent")?;
    let journal_parent = journal.parent().context("Missing journal parent")?;
    fsops::max_reason(source, archive, output_parent, journal_parent)?;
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
    let mut journal = Journal::open(&fsops::target(path)?, false)?;
    let mut source = fsops::archive(&journal.plan.archive, false)?;
    validate_resume(&mut journal, &mut source)?;
    Ok(
        serde_json::json!({"completed":journal.state.count, "pending":journal.state.pending.as_ref().map(|p| format!("{:?}", p.phase)),
        "index":journal.state.pending.as_ref().map(|p| p.index), "recordedLength":journal.state.length, "done":journal.state.done}),
    )
}

fn validate_resume(journal: &mut Journal, source: &mut File) -> Result<()> {
    let len = source.metadata()?.len();
    let possible_cut = journal
        .state
        .pending
        .as_ref()
        .filter(|p| p.phase == Phase::Published)
        .and_then(|p| journal.plan.entries[p.index].extent.as_ref())
        .map(|x| x.header);
    ensure!(
        len == journal.state.length || Some(len) == possible_cut,
        "Archive does not end at a journal checkpoint"
    );
    journal.plan.verify(source, len)?;
    fsops::identity_matches(source, &journal.plan.archive)?;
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
    Ok(())
}

fn run(
    source: &mut File,
    journal: &mut Journal,
    password: Option<&[u8]>,
    observer: Observer<'_>,
    hook: Hook<'_>,
) -> Result<()> {
    fsops::ensure_dir(&journal.plan.output)?;
    fsops::sync_dir(
        journal
            .plan
            .output
            .parent()
            .context("Missing output parent")?,
    )?;
    fsops::ensure_dir(&stage_dir(&journal.plan))?;
    fsops::sync_dir(&journal.plan.output)?;
    if journal.plan.mode == Mode::MaxSpace {
        fsops::same_device(source, &stage_dir(&journal.plan))?;
    }
    if journal.state.pending.is_some() {
        recover_pending(source, journal, observer, hook)?;
    }
    remove_stage_file(&journal.plan)?;
    let mut expected = stamp(source)?;
    match journal.plan.mode {
        Mode::Safe => {
            let format = journal.plan.format;
            let entries = journal.plan.entries.len();
            let mut seen = vec![false; entries];
            arcsafe_formats::stream(source, format, password, |index, input| {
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
                if journal.state.completed[index].is_none() {
                    let entry = entry.clone();
                    check_space(&journal.plan, &entry)?;
                    observe_file(journal, &entry, observer)?;
                    let hash = stage(&journal.plan, &entry, input, observer)?;
                    hook(Boundary::StageSynced)?;
                    record_staged(journal, index, hash, hook)?;
                    publish_staged(journal, None, observer, hook)?;
                } else {
                    let n = io::copy(
                        &mut input.take(entry.size.saturating_add(1)),
                        &mut io::sink(),
                    )?;
                    ensure!(
                        n == entry.size,
                        "Completed archive entry has a different length"
                    );
                }
                Ok(())
            })?;
            ensure!(
                seen.into_iter().all(|seen| seen),
                "Archive stream omitted planned entries"
            );
            ensure!(
                stamp(source)? == expected,
                "Archive changed during extraction"
            );
            fsops::identity_matches(source, &journal.plan.archive)?;
        }
        Mode::MaxSpace => {
            let seven = journal
                .plan
                .seven_tail
                .as_ref()
                .map(|tail| arcsafe_formats::SevenCut::new(source, tail))
                .transpose()?;
            for index in journal.state.count..journal.plan.entries.len() {
                ensure!(
                    stamp(source)? == expected,
                    "Archive changed between cut checkpoints"
                );
                let entry = journal.plan.entries[index].clone();
                check_space(&journal.plan, &entry)?;
                observe_file(journal, &entry, observer)?;
                let mut hash = None;
                let mut consume = |input: &mut dyn Read| {
                    hash = Some(stage(&journal.plan, &entry, input, observer)?);
                    Ok(())
                };
                if let Some(extent) = &entry.extent {
                    if extent.method == 7 {
                        seven
                            .as_ref()
                            .context("Missing saved 7z directory")?
                            .decode(source, &entry, consume)?;
                    } else {
                        arcsafe_formats::direct(source, extent, consume)?;
                    }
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
                    cut(source, journal, expected, observer, hook)?;
                    expected = stamp(source)?;
                }
            }
        }
    }
    journal.append(Record::Done)?;
    hook(Boundary::Done)?;
    remove_stage_dir(&journal.plan)?;
    observer(Event::Finished)
}

fn observe_file(journal: &Journal, entry: &Entry, observer: Observer<'_>) -> Result<()> {
    observer(Event::File {
        path: entry.path.clone(),
        bytes: entry.size,
        index: journal.state.count + 1,
        total: journal.plan.entries.len(),
    })
}

fn check_space(plan: &Plan, entry: &Entry) -> Result<()> {
    let stats = fs2::statvfs(&plan.output)?;
    let needed = plan::allocation(entry, stats.allocation_granularity().max(512))?
        .checked_add(plan::MARGIN)
        .context("Free space requirement overflow")?;
    ensure!(
        stats.available_space() >= needed,
        "Insufficient free space for the next file: {} available, {needed} needed",
        stats.available_space()
    );
    let parent = plan.journal.parent().context("Missing journal parent")?;
    ensure!(
        fs2::available_space(parent)? >= 4096,
        "Insufficient free space for the next journal records"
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

fn stage(
    plan: &Plan,
    entry: &Entry,
    input: &mut dyn Read,
    observer: Observer<'_>,
) -> Result<String> {
    let path = stage_file(plan);
    let mut temp = if entry.directory {
        None
    } else {
        Some(
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)?,
        )
    };
    let mut hash = blake3::Hasher::new();
    let mut crc = crc32fast::Hasher::new();
    let mut written = 0u64;
    let mut buffer = vec![0u8; 128 * 1024];
    loop {
        let n = input
            .read(&mut buffer)
            .context("Decoder could not verify the archive payload")?;
        if n == 0 {
            break;
        }
        written = written
            .checked_add(n as u64)
            .context("Payload length overflow")?;
        ensure!(
            written <= entry.size,
            "Decoder exceeded the planned size for {:?}",
            entry.path
        );
        hash.update(&buffer[..n]);
        crc.update(&buffer[..n]);
        if let Some(temp) = &mut temp {
            temp.write_all(&buffer[..n])?;
        }
        observer(Event::Written(n as u64))?;
    }
    ensure!(
        written == entry.size,
        "Truncated payload for {:?}",
        entry.path
    );
    if let Some(mut temp) = temp {
        temp.flush()?;
        temp.sync_all()?;
        drop(temp);
        fsops::sync_dir(&stage_dir(plan))?;
    }
    let hash = hash.finalize().to_hex().to_string();
    match &entry.check {
        Check::Crc32(expected) => ensure!(
            crc.finalize() == *expected,
            "CRC mismatch for {:?}",
            entry.path
        ),
        Check::Blake3(expected) => ensure!(
            &hash == expected,
            "Payload digest mismatch for {:?}",
            entry.path
        ),
        Check::Decoder | Check::Directory => {}
    }
    if !entry.directory {
        verify_file(&path, entry.size, &hash)?;
    }
    Ok(hash)
}

fn record_staged(journal: &mut Journal, index: usize, hash: String, hook: Hook<'_>) -> Result<()> {
    journal.append(Record::Staged { index, hash })?;
    hook(Boundary::Staged)
}

fn output_path(plan: &Plan, entry: &Entry) -> Result<PathBuf> {
    let mut path = plan.output.clone();
    if entry.path.is_empty() {
        return Ok(path);
    }
    let mut components = entry.path.split('/').peekable();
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
        fsops::ensure_dir(&path)?;
        fsops::sync_dir(path.parent().context("Missing ancestor")?)?;
    }
    Ok(())
}

fn verify_file(path: &Path, size: u64, expected: &str) -> Result<()> {
    let meta = fsops::metadata(path)?
        .with_context(|| format!("Expected output is missing at {}", path.display()))?;
    ensure!(
        meta.is_file() && meta.len() == size,
        "Output type or size changed at {}",
        path.display()
    );
    let (hash, actual) = arcsafe_formats::hash_reader(&mut File::open(path)?)?;
    ensure!(
        actual == size && hash == expected,
        "Output checksum differs at {}",
        path.display()
    );
    Ok(())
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
    let pending = journal.state.pending.as_ref().context("No staged entry")?;
    let index = pending.index;
    let plan = &journal.plan;
    let entry = &plan.entries[index];
    create_output_parents(plan, entry)?;
    let path = output_path(plan, entry)?;
    if entry.directory {
        fsops::ensure_dir(&path)?;
        fsops::sync_dir(&path)?;
    } else if fsops::metadata(&path)?.is_some() {
        // Crash after atomic publication and before its journal record.
        verify_final(plan, entry, &pending.hash)?;
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)?
            .sync_all()?;
    } else {
        fsops::publish(&stage_file(plan), &path)?;
    }
    hook(Boundary::Renamed)?;
    #[cfg(windows)]
    if let Some(source) = _source {
        sync_publication(source, plan, &path, entry.directory)?;
    }
    fsops::sync_dir(path.parent().context("Missing publication parent")?)?;
    fsops::sync_dir(&stage_dir(plan))?;
    hook(Boundary::DirectoriesSynced)?;
    let label = entry.path.clone();
    journal.append(Record::Published { index })?;
    hook(Boundary::Published)?;
    observer(Event::Published(label))
}

fn recover_pending(
    source: &mut File,
    journal: &mut Journal,
    observer: Observer<'_>,
    hook: Hook<'_>,
) -> Result<()> {
    let pending = journal
        .state
        .pending
        .as_ref()
        .context("Missing pending checkpoint")?;
    if pending.phase == Phase::Staged {
        let entry = &journal.plan.entries[pending.index];
        if !entry.directory {
            let staged = stage_file(&journal.plan);
            let output = output_path(&journal.plan, entry)?;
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
        cut(source, journal, expected, observer, hook)?;
    }
    Ok(())
}

fn cut(
    source: &mut File,
    journal: &mut Journal,
    expected: (u64, SystemTime),
    observer: Observer<'_>,
    hook: Hook<'_>,
) -> Result<()> {
    let plan = &journal.plan;
    let pending = journal
        .state
        .pending
        .as_ref()
        .context("No authorized cut")?;
    let index = pending.index;
    let entry = &plan.entries[index];
    let end = entry.extent.as_ref().context("Missing cut target")?.header;
    let prev = journal.state.length;
    ensure!(
        pending.phase == Phase::Published && end < prev,
        "Invalid cut checkpoint"
    );
    fsops::identity_matches(source, &plan.archive)?;
    fsops::single_link(source)?;
    let path = output_path(plan, entry)?;
    verify_final(plan, entry, &pending.hash)?;
    fsops::same_device(source, &path)?;
    fsops::same_device(source, &plan.journal)?;
    #[cfg(windows)]
    {
        ensure!(
            plan.ntfs_source.as_ref() == Some(&fsops::ntfs_id(source)?),
            "NTFS source identity changed"
        );
        sync_publication(source, plan, &path, entry.directory)?;
    }
    ensure!(stamp(source)? == expected, "Archive changed before cut");
    if expected.0 == prev {
        plan.verify_tail(source, prev, end)?;
        ensure!(
            stamp(source)? == expected,
            "Archive changed while validating the release range"
        );
        hook(Boundary::BeforeTruncate)?;
        source.set_len(end)?;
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
        arcsafe_ntfs::trim_to_eof(source, end)?;
        let cluster = fs2::allocation_granularity(&plan.archive)?;
        ensure!(
            cluster > 0
                && source.metadata()?.len() == end
                && fs2::FileExt::allocated_size(source)?
                    <= end
                        .checked_next_multiple_of(cluster)
                        .context("Allocation overflow")?,
            "NTFS allocation or EOF differs after trim"
        );
    }
    source.sync_all()?;
    hook(Boundary::CutSynced)?;
    let total = plan.original - end;
    let remaining = fsops::allocated_bytes(source)?;
    let allocated = plan
        .original_allocated
        .zip(remaining)
        .map(|(before, after)| before.saturating_sub(after));
    journal.append(Record::Cut {
        index,
        end,
        allocated: remaining,
    })?;
    hook(Boundary::CutRecorded)?;
    observer(Event::Released {
        step: prev - end,
        total,
        allocated,
    })
}

#[cfg(test)]
mod tests;
