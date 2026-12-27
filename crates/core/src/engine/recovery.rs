use super::{
    logical_release, open_recorded_source, output_path, released_allocation, stage_file, stream,
    validate_retained_source, verify_final,
};
use crate::{
    Mode, fsops,
    journal::{Journal, Phase},
};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryFileState {
    Verified,
    Required,
    Pending,
    Remaining,
}

#[derive(Debug, Serialize)]
pub struct RecoveryFile {
    pub member: String,
    pub output: Option<PathBuf>,
    pub state: RecoveryFileState,
    pub problem: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct RecoveryOperation {
    pub archive: PathBuf,
    pub output: PathBuf,
    pub mode: Mode,
    pub format: String,
    pub encrypted: bool,
    pub done: bool,
    pub original_bytes: u64,
    pub recorded_length: u64,
    /// Verified retained frontier. For sparse release this is not the physical EOF.
    pub verified_frontier: Option<u64>,
    pub sparse_release: bool,
    pub logical_released_bytes: u64,
    pub allocated_released_bytes: Option<u64>,
    pub source_required: Vec<PathBuf>,
    pub stage_required: Option<PathBuf>,
    pub files: Vec<RecoveryFile>,
    pub issues: Vec<String>,
    pub restore_available: bool,
}

#[derive(Debug, Serialize)]
pub struct RecoveryDiagnosis {
    pub journal: PathBuf,
    pub journal_error: Option<String>,
    pub incomplete_tail_bytes: u64,
    pub operation: Option<RecoveryOperation>,
    #[serde(skip)]
    reviewed_prefix: Option<(u64, [u8; 32])>,
}

pub fn diagnose_recovery(path: &Path) -> RecoveryDiagnosis {
    let mut report = RecoveryDiagnosis {
        journal: path.to_owned(),
        journal_error: None,
        incomplete_tail_bytes: 0,
        operation: None,
        reviewed_prefix: None,
    };
    let result = (|| {
        report.journal = fsops::target(path)?;
        let journal = Journal::open(&report.journal, false)?;
        report.incomplete_tail_bytes = journal.trailing_bytes()?;
        report.reviewed_prefix = Some((journal.prefix_end(), journal.prefix_digest()));
        report.operation = Some(inspect(&journal));
        Ok::<_, anyhow::Error>(())
    })();
    if let Err(error) = result {
        report.journal_error = Some(format!("{error:#}"));
    }
    report
}

fn inspect(journal: &Journal) -> RecoveryOperation {
    let plan = &journal.plan;
    let state = &journal.state;
    let mut issues = Vec::new();
    match fsops::target(&plan.output) {
        Ok(path) if path == plan.output => {}
        Ok(_) => issues.push("Output parent differs from the recorded path".into()),
        Err(error) => issues.push(format!("Output parent: {error:#}")),
    }
    // A verified Max-Space completion may have intentionally removed every volume.
    // The output hashes below still have to match, even without a source.
    let source_removed = state.done
        && plan.mode == Mode::MaxSpace
        && matches!(fsops::metadata(&plan.archive), Ok(None));
    let verified_frontier = if source_removed {
        None
    } else {
        match open_recorded_source(journal, false).and_then(|(mut file, mut parts)| {
            #[cfg(windows)]
            if plan.mode == Mode::MaxSpace {
                fsops::verify_windows_source(plan, &file)?;
            }
            validate_retained_source(journal, &mut file, parts.as_mut())
        }) {
            Ok(retained) => Some(retained),
            Err(error) => {
                issues.push(format!("Source: {error:#}"));
                None
            }
        }
    };
    let source_required = if source_removed {
        Vec::new()
    } else if let Some(parts) = &plan.volumes {
        let streaming = plan.split_rar_stream()
            && state.authorized_stream_count() != 0
            && state
                .pending
                .as_ref()
                .is_none_or(|pending| pending.phase != Phase::Published);
        let retained = if streaming {
            state.length
        } else {
            verified_frontier.unwrap_or(state.length)
        };
        let keep = if plan.delete_consumed_split {
            parts.part_ends().take_while(|&end| end < retained).count() + 1
        } else {
            usize::MAX
        };
        parts.paths().take(keep).map(Path::to_owned).collect()
    } else {
        vec![plan.archive.clone()]
    };
    let mut stage_required = None;
    if state.authorized_stream_count() != 0
        && state
            .pending
            .as_ref()
            .is_none_or(|pending| pending.phase != Phase::Published)
    {
        let published = state
            .pending
            .as_ref()
            .and_then(|pending| output_path(plan, &plan.entries[pending.index]).ok())
            .filter(|path| fsops::metadata(path).is_ok_and(|meta| meta.is_some()));
        stage_required = Some(published.unwrap_or_else(|| stage_file(plan)));
    }
    if let Err(error) = stream::validate_stage(journal) {
        issues.push(format!("Staging: {error:#}"));
    }
    let files = plan
        .entries
        .iter()
        .enumerate()
        .filter(|(index, _)| plan.includes(*index))
        .map(|(index, entry)| {
            let pending = state
                .pending
                .as_ref()
                .filter(|pending| pending.index == index);
            let hash = state.completed[index].as_ref().or_else(|| {
                pending
                    .filter(|pending| pending.phase == Phase::Published)
                    .map(|pending| &pending.hash)
            });
            let (state, problem) = match hash {
                Some(hash) => match verify_final(plan, entry, hash) {
                    Ok(()) => (RecoveryFileState::Verified, None),
                    Err(error) => (RecoveryFileState::Required, Some(format!("{error:#}"))),
                },
                None if pending.is_some() => (RecoveryFileState::Pending, None),
                None => (RecoveryFileState::Remaining, None),
            };
            RecoveryFile {
                member: entry.path.clone(),
                output: output_path(plan, entry).ok(),
                state,
                problem,
            }
        })
        .collect();
    let sparse_release = plan.options.hole_punch
        || (plan.split_rar_stream() && state.authorized_stream_count() != 0);
    let restore_available = plan.mode == Mode::MaxSpace
        && verified_frontier.is_some_and(|end| super::restore::has_retained_members(journal, end));
    RecoveryOperation {
        archive: plan.archive.clone(),
        output: plan.output.clone(),
        mode: plan.mode,
        encrypted: plan.encrypted,
        done: state.done,
        format: format!("{:?}", plan.format),
        original_bytes: plan.original,
        recorded_length: state.length,
        verified_frontier,
        sparse_release,
        logical_released_bytes: logical_release(journal),
        allocated_released_bytes: released_allocation(journal),
        source_required,
        stage_required,
        files,
        issues,
        restore_available,
    }
}

pub fn repair_recovery_journal(report: &RecoveryDiagnosis, backup: &Path) -> Result<u64> {
    ensure!(
        report.incomplete_tail_bytes > 0,
        "No repairable tail was found"
    );
    let mut journal = Journal::open(&report.journal, true)?;
    ensure!(
        report.reviewed_prefix == Some((journal.prefix_end(), journal.prefix_digest()))
            && report.incomplete_tail_bytes == journal.trailing_bytes()?,
        "The journal changed after diagnosis. Verify it again"
    );
    journal.backup_and_trim(&fsops::target(backup)?)
}

pub fn export_recovery(report: &RecoveryDiagnosis, path: &Path) -> Result<()> {
    export_json(report, path)
}

pub(super) fn export_json(report: &impl Serialize, path: &Path) -> Result<()> {
    let path = fsops::target(path)?;
    let parent = path.parent().context("Missing report parent")?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut temporary, report)?;
    temporary.write_all(b"\n")?;
    temporary.as_file().sync_all()?;
    temporary
        .persist_noclobber(&path)
        .map_err(|error| error.error)?;
    fsops::sync_dir(parent)
}

#[derive(Default)]
pub struct RecoveryScan {
    pub journals: Vec<PathBuf>,
    pub skipped: usize,
}

pub fn scan_recovery_journals(root: &Path) -> Result<RecoveryScan> {
    ensure!(
        fsops::metadata(root)?.is_some_and(|meta| meta.is_dir()),
        "Choose a recovery folder"
    );
    let root = root.canonicalize()?;
    let mut scan = RecoveryScan::default();
    let mut directories = vec![root];
    while let Some(directory) = directories.pop() {
        let Ok(children) = fs::read_dir(&directory) else {
            scan.skipped += 1;
            continue;
        };
        for child in children {
            let Ok(child) = child else {
                scan.skipped += 1;
                continue;
            };
            let path = child.path();
            let Ok(Some(meta)) = fsops::metadata(&path) else {
                scan.skipped += 1;
                continue;
            };
            if meta.is_dir() {
                directories.push(path);
            } else if meta.is_file()
                && is_journal_candidate(&path)
                && !Journal::open(&path, false).is_ok_and(|journal| journal.state.done)
            {
                scan.journals.push(path);
            }
        }
    }
    scan.journals.sort_unstable();
    Ok(scan)
}

fn is_journal_candidate(path: &Path) -> bool {
    let Some(extension) = path.extension().and_then(|value| value.to_str()) else {
        return false;
    };
    if extension.eq_ignore_ascii_case("arcsafe-journal") {
        return true;
    }
    if !extension.eq_ignore_ascii_case("journal") {
        return false;
    }
    let mut magic = [0; 7];
    fsops::volume(path)
        .and_then(|mut file| Ok(file.read_exact(&mut magic)?))
        .is_ok()
        && &magic == b"ARCSAFE"
}
