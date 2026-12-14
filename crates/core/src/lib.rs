#![forbid(unsafe_code)]

mod engine;
mod fsops;
mod integrity;
mod journal;
mod plan;
mod report;
mod split;

pub use arcsafe_formats::{Entry, Format};
pub use engine::{
    Boundary, Event, JournalStatus, clean, extract, extract_checked,
    extract_checked_with_checkpoints, extract_with_checkpoints, journal_contains_source,
    journal_status, restore, resume, resume_checked, verified_checkpoint,
};
pub use fsops::doctor;
pub use integrity::{IntegrityReport, check_integrity, verify_integrity};
pub use plan::{
    ArchivePreview, ExistingFiles, ExtractionOptions, Mode, Preflight, Request, inspect, plan,
    plan_selected, plan_selected_with_options, plan_with_options, preview,
};
pub use report::{
    FailureKind, JobFailure, MaxSpaceReport, Refusal, RefusalKind, SevenBlockSpace, SpaceEstimate,
};

pub const SOLE_COPY_WARNING: &str = "Max-Space permanently truncates the original archive. If this is your only copy, the original archive cannot be recovered.";
pub const SPLIT_DELETE_WARNING: &str = "Max-Space removes fully consumed volumes after recording each cut. The first volume is kept and shortened.";

pub fn archive_path(path: &std::path::Path) -> anyhow::Result<std::path::PathBuf> {
    split::first_path(plan::input_path(path)?)
}

pub fn journal_path(request: &Request) -> anyhow::Result<std::path::PathBuf> {
    Ok(plan::paths(request)?.2)
}
