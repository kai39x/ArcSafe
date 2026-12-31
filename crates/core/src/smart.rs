//! Select a concrete, existing engine without changing the journal format.
use crate::{
    ArchivePreview, ExistingFiles, ExtractionOptions, Mode, Preflight, RefusalKind, Request,
    SourceChecksum, fsops,
};
use anyhow::{Result, ensure};
use arcsafe_formats::{Entry, Format, Inspection};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExtractionMode {
    #[default]
    Safe,
    MaxSpace,
    Smart,
    Game,
}

impl ExtractionMode {
    /// Initial request for the planner. Smart always checks Safe first.
    pub const fn initial_mode(self) -> Mode {
        match self {
            Self::Safe | Self::Smart | Self::Game => Mode::Safe,
            Self::MaxSpace => Mode::MaxSpace,
        }
    }
}

pub const DEFAULT_WORKER_CAP: u32 = 4;
const MIB: u64 = 1024 * 1024;
const FAST_READ: u64 = 128 * MIB;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    SafeFits,
    SafeRequired,
    SafeBlocked,
    MaxSpaceFits,
    GameSpacePriority,
    MaxSpaceUnavailable,
}

#[derive(Clone, Debug)]
pub struct Decision {
    pub reason: Reason,
    pub safe_required: Option<u64>,
    pub max_space_required: Option<u64>,
    pub max_space_refusal: Option<String>,
    pub read_bytes_per_second: Option<u64>,
    pub workers: u32,
}

/// Review Smart without writing the source or creating outputs or a journal.
/// Execute the returned report using its concrete mode and the existing
/// checked extraction API. Resume always uses the engine stored in the journal.
pub fn plan_smart(
    request: &Request,
    mut options: ExtractionOptions,
    selection: Option<(Arc<ArchivePreview>, BTreeSet<usize>)>,
    checksum: Option<&SourceChecksum>,
    parts: &[PathBuf],
    password: Option<&[u8]>,
) -> Result<Preflight> {
    ensure!(
        !options.adaptive
            && !options.auto_max_space
            && !options.hole_punch
            && options.stream_chunk_mib.is_none()
            && !options.rar_split
            && !options.encrypted_zip
            && !options.verify_first,
        "Choose Max-Space explicitly to use its advanced release options"
    );
    ensure!(
        !options.game
            || (!options.archive_parent && options.existing_files == ExistingFiles::Refuse),
        "Game mode requires a separate output folder without existing-file actions"
    );
    ensure!(
        !options.game || !options.prefer_speed,
        "The experimental speed preference is available in Smart and Max-Space modes"
    );
    let prefer_speed = std::mem::take(&mut options.prefer_speed);
    let worker_cap = options.workers;
    ensure!(
        (1..=ExtractionOptions::MAX_WORKERS).contains(&worker_cap),
        "Invalid worker cap"
    );
    options.workers = 1;
    let safe_request = Request {
        mode: Mode::Safe,
        ..request.clone()
    };
    let safe_required_by_options = selection.is_some()
        || options.archive_parent
        || options.existing_files != ExistingFiles::Refuse;
    let safe = if let Some((preview, ordinals)) = selection {
        crate::plan_selected_with_credentials(
            &safe_request,
            preview,
            ordinals,
            options,
            checksum,
            parts,
            password,
        )?
    } else {
        crate::plan_with_credentials(&safe_request, options, checksum, parts, password)?
    };
    let safe_required = safe.peak_extra_bytes;
    let mut decision = Decision {
        reason: initial_reason(&safe, safe_required_by_options),
        safe_required,
        max_space_required: None,
        max_space_refusal: None,
        read_bytes_per_second: None,
        workers: 1,
    };
    let space_priority = options.game && decision.reason == Reason::SafeFits;
    let mut report = if decision.reason == Reason::MaxSpaceUnavailable || space_priority {
        // Explicit RAR sets and encrypted layouts never get automatic destructive
        // opt-in. All other candidates must pass the normal Max-Space preflight.
        if !parts.is_empty() || safe.inspection.encrypted == Some(true) {
            decision.max_space_refusal =
                Some("This layout requires an explicit choice of release profile".into());
            safe
        } else {
            let max_request = Request {
                mode: Mode::MaxSpace,
                ..safe_request
            };
            let max_options = ExtractionOptions {
                auto_max_space: !options.game,
                prefer_speed,
                ..options
            };
            match crate::plan_with_credentials(&max_request, max_options, checksum, parts, password)
            {
                Ok(candidate) => {
                    ensure!(
                        candidate.archive == safe.archive
                            && candidate.original_bytes == safe.original_bytes
                            && candidate.mtime == safe.mtime
                            && candidate.volume_stamps == safe.volume_stamps,
                        "The archive changed while Smart compared its plans; run preflight again"
                    );
                    decision.max_space_required = candidate.peak_extra_bytes;
                    if candidate.refusal.is_none() && candidate.estimated_reclaimed_bytes > 0 {
                        if space_priority {
                            decision.reason = Reason::GameSpacePriority;
                            candidate
                        } else if !options.game
                            && safe_required
                                .is_some_and(|required| candidate.free_bytes >= required)
                        {
                            // A concurrent writer may have freed space. Ask the
                            // user to recheck instead of proposing a needless cut.
                            decision.max_space_refusal = Some(
                                "Free space changed during review; run preflight again".into(),
                            );
                            safe
                        } else {
                            decision.reason = Reason::MaxSpaceFits;
                            candidate
                        }
                    } else {
                        decision.max_space_refusal = candidate
                            .refusal
                            .or_else(|| Some("The candidate would release no source bytes".into()));
                        safe
                    }
                }
                Err(error) => {
                    decision.max_space_refusal = Some(format!("{error:#}"));
                    safe
                }
            }
        }
    } else {
        safe
    };
    if report.refusal.is_none()
        && !report.is_selective()
        && zip_buffer_candidate(&report.inspection)
    {
        decision.read_bytes_per_second = sample_read_speed(&report.archive);
        let cpus = std::thread::available_parallelism().map_or(1, |value| value.get() as u32);
        decision.workers = worker_count(decision.read_bytes_per_second, worker_cap, cpus);
        // The existing space estimate is independent of the worker count.
        // The checked extraction call reuses these options to create the journal.
        report.options.workers = decision.workers;
    }
    if report.refusal.is_none()
        && options.game
        && report.inspection.format == Format::SevenZip
        && options.decoder_threads == 1
    {
        let cpus = std::thread::available_parallelism().map_or(1, |cpus| cpus.get() as u32);
        report.options.decoder_threads = cpus.min(worker_cap).min(DEFAULT_WORKER_CAP);
    }
    report.smart = Some(decision);
    Ok(report)
}

fn initial_reason(safe: &Preflight, safe_required: bool) -> Reason {
    if safe_required {
        Reason::SafeRequired
    } else {
        match safe.refusal_kind {
            None if safe.refusal.is_none() => Reason::SafeFits,
            Some(RefusalKind::OutputSpace { .. }) => Reason::MaxSpaceUnavailable,
            _ => Reason::SafeBlocked,
        }
    }
}

fn zip_buffer_candidate(inspection: &Inspection) -> bool {
    inspection.format == Format::Zip
        && inspection.encrypted == Some(false)
        && !inspection.split
        && inspection.max_refusal.is_none()
        && inspection.entries.windows(2).any(|pair| {
            let cost = |entry: &Entry| {
                entry
                    .extent
                    .as_ref()
                    .filter(|extent| !entry.directory && extent.method == 8 && extent.packed != 0)
                    .and_then(|extent| entry.size.checked_add(1)?.checked_add(extent.packed))
            };
            pair[0].size.saturating_add(pair[1].size) >= crate::engine::MIN_BATCH_BYTES
                && cost(&pair[0])
                    .zip(cost(&pair[1]))
                    .and_then(|(a, b)| a.checked_add(b))
                    .is_some_and(|bytes| bytes <= crate::engine::BUFFER_BUDGET)
        })
}

fn worker_count(rate: Option<u64>, cap: u32, cpus: u32) -> u32 {
    if rate.is_some_and(|rate| rate >= FAST_READ) {
        cap.min(cpus).max(1)
    } else {
        1
    }
}

fn sample_read_speed(path: &Path) -> Option<u64> {
    // A bounded, buffered source-read sample. Caching and competing I/O can
    // affect it, so it is used only to tune decode scheduling.
    let mut file = fsops::volume(path).ok()?;
    let length = file.metadata().ok()?.len();
    if length < 8 * MIB {
        return None;
    }
    let mut buffer = vec![0u8; MIB as usize];
    let start = Instant::now();
    for offset in [0, length / 3, 2 * (length / 3), length - MIB] {
        file.seek(SeekFrom::Start(offset)).ok()?;
        file.read_exact(&mut buffer).ok()?;
    }
    let nanos = start.elapsed().as_nanos();
    (4 * u128::from(MIB) * 1_000_000_000)
        .checked_div(nanos)
        .and_then(|rate| u64::try_from(rate).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workers_use_the_rate_cap_and_available_cpus() {
        assert_eq!(worker_count(None, 4, 8), 1);
        assert_eq!(worker_count(Some(FAST_READ - 1), 4, 8), 1);
        assert_eq!(worker_count(Some(FAST_READ), 4, 2), 2);
        assert_eq!(worker_count(Some(FAST_READ), 1, 8), 1);
    }
}
