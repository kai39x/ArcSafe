#![forbid(unsafe_code)]

mod checksum;
mod compressed_tar;
mod credentials;
mod engine;
mod filesystem;
mod fsops;
mod integrity;
mod journal;
pub mod manager;
mod pack;
pub mod pack_max;
mod plan;
pub mod profile;
mod queue_io;
mod release_choice;
mod report;
mod salvage;
mod simulation;
pub mod smart;
mod solid;
mod split;
mod streaming;

pub use arcsafe_formats::{Entry, Format};
pub use checksum::SourceChecksum;
pub use credentials::{
    forget_journal_password, forget_password, load_journal_password, load_password,
    save_journal_password, save_password,
};
#[cfg(windows)]
pub use engine::queue::{QueueReview, QueueSummary};
pub use engine::{
    Boundary, CleanupFailure, Event, ExtractionConsent, GameFile, GameReport, JournalStatus,
    RecoveryDiagnosis, RecoveryFile, RecoveryFileState, RecoveryOperation, RecoveryScan, clean,
    diagnose_recovery, export_game_report, export_recovery, extract, extract_checked,
    extract_checked_with_checkpoints, extract_with_checkpoints, game_report,
    journal_contains_source, journal_status, repair_recovery_journal, restore,
    restore_with_password, resume, resume_checked, scan_recovery_journals, verified_checkpoint,
};
pub use filesystem::FilesystemCapabilities;
pub use fsops::doctor;
pub use integrity::{
    IntegrityReport, check_integrity, check_integrity_with_rar_parts, verify_integrity,
    verify_integrity_with_rar_parts,
};
pub use pack::{PackFormat, PackProgress, PackReport, PackRequest, pack};
pub use plan::{
    ArchivePreview, ExistingFiles, ExtractionOptions, Mode, Preflight, Request, inspect,
    inspect_with_credentials, inspect_with_rar_parts, plan, plan_selected,
    plan_selected_with_credentials, plan_selected_with_options, plan_selected_with_rar_parts,
    plan_selected_with_source_checksum, plan_with_credentials, plan_with_options,
    plan_with_rar_parts, plan_with_source_checksum, preview, preview_with_credentials,
    preview_with_rar_parts,
};
pub use queue_io::{QueueBandwidth, with_queue_bandwidth};
pub use report::{
    AdaptiveEstimate, FailureKind, JobFailure, MaxSpaceReport, Refusal, RefusalKind,
    ReleaseRecommendation, ReleaseStrategy, SevenBlockSpace, SpaceBudget, SpaceEstimate,
    SpaceSample,
};
pub use salvage::{
    SalvageEntry, SalvagePreview, SalvageReport, SalvageState, salvage, scan_salvage,
};
pub use split::archive_volumes;

pub use simulation::{SpacePhase, SpacePoint, SpaceSimulation};

pub const SOLE_COPY_WARNING: &str = "Max-Space permanently releases data from the original archive. If this is your only copy, the original archive cannot be recovered.";
pub const SPLIT_DELETE_WARNING: &str = "Max-Space removes fully consumed volumes after recording each cut. The first volume is kept and shortened.";

pub fn archive_path(path: &std::path::Path) -> anyhow::Result<std::path::PathBuf> {
    split::first_path(plan::input_path(path)?)
}

pub fn journal_path(request: &Request) -> anyhow::Result<std::path::PathBuf> {
    Ok(plan::paths(request)?.2)
}

pub fn queue_resume_status(request: &Request) -> anyhow::Result<JournalStatus> {
    let (archive, output, journal) = plan::paths(request)?;
    let status = journal_status(&journal)?;
    anyhow::ensure!(
        request.mode == Mode::Safe
            && status.full_safe_job
            && status.output == output
            && journal_contains_source(&journal, &archive)?,
        "The journal does not match this Safe queue job"
    );
    Ok(status)
}

#[cfg(windows)]
pub fn queue_disks(request: &Request) -> anyhow::Result<Vec<u32>> {
    use anyhow::Context;
    let (archive, output, journal) = plan::paths(request)?;
    let volumes = split::Volumes::for_extract(&archive, false, false, false, false)?;
    let sources: Vec<_> = if let Some(volumes) = &volumes {
        volumes
            .stamps()
            .iter()
            .map(|part| part.path.as_path())
            .collect()
    } else {
        vec![archive.as_path()]
    };
    let mut disks = Vec::new();
    for path in sources.into_iter().chain([
        output.parent().context("Missing output parent")?,
        journal.parent().context("Missing journal parent")?,
    ]) {
        disks.push(arcsafe_ntfs::single_disk(&fsops::open_named(path, false)?)?);
    }
    disks.sort_unstable();
    disks.dedup();
    Ok(disks)
}
