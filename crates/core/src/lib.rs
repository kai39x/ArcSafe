#![forbid(unsafe_code)]

mod checksum;
mod compressed_tar;
mod credentials;
mod engine;
mod filesystem;
mod fsops;
mod integrity;
mod journal;
mod plan;
mod report;
mod solid;
mod split;
mod streaming;

pub use arcsafe_formats::{Entry, Format};
pub use checksum::SourceChecksum;
pub use credentials::{
    forget_journal_password, forget_password, load_journal_password, load_password,
    save_journal_password, save_password,
};
pub use engine::{
    Boundary, Event, JournalStatus, clean, extract, extract_checked,
    extract_checked_with_checkpoints, extract_with_checkpoints, journal_contains_source,
    journal_status, restore, restore_with_password, resume, resume_checked, verified_checkpoint,
};
pub use filesystem::FilesystemCapabilities;
pub use fsops::doctor;
pub use integrity::{
    IntegrityReport, check_integrity, check_integrity_with_rar_parts, verify_integrity,
    verify_integrity_with_rar_parts,
};
pub use plan::{
    ArchivePreview, ExistingFiles, ExtractionOptions, Mode, Preflight, Request, inspect,
    inspect_with_credentials, inspect_with_rar_parts, plan, plan_selected,
    plan_selected_with_credentials, plan_selected_with_options, plan_selected_with_rar_parts,
    plan_selected_with_source_checksum, plan_with_credentials, plan_with_options,
    plan_with_rar_parts, plan_with_source_checksum, preview, preview_with_credentials,
    preview_with_rar_parts,
};
pub use report::{
    AdaptiveEstimate, FailureKind, JobFailure, MaxSpaceReport, Refusal, RefusalKind,
    SevenBlockSpace, SpaceEstimate,
};

pub const SOLE_COPY_WARNING: &str = "Max-Space permanently releases data from the original archive. If this is your only copy, the original archive cannot be recovered.";
pub const SPLIT_DELETE_WARNING: &str = "Max-Space removes fully consumed volumes after recording each cut. The first volume is kept and shortened.";

pub fn archive_path(path: &std::path::Path) -> anyhow::Result<std::path::PathBuf> {
    split::first_path(plan::input_path(path)?)
}

pub fn journal_path(request: &Request) -> anyhow::Result<std::path::PathBuf> {
    Ok(plan::paths(request)?.2)
}
