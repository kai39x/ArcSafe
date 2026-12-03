#![forbid(unsafe_code)]

mod engine;
mod fsops;
mod journal;
mod plan;

pub use arcsafe_formats::Format;
pub use engine::{
    Boundary, Event, JournalStatus, clean, extract, extract_checked, extract_with_checkpoints,
    journal_status, resume, verified_checkpoint,
};
pub use fsops::doctor;
pub use plan::{Mode, Preflight, Request, inspect, plan};

pub const SOLE_COPY_WARNING: &str = "Max-Space permanently truncates the original archive. If this is your only copy, the original archive cannot be recovered.";

pub fn archive_path(path: &std::path::Path) -> anyhow::Result<std::path::PathBuf> {
    plan::input_path(path)
}

pub fn journal_path(request: &Request) -> anyhow::Result<std::path::PathBuf> {
    Ok(plan::paths(request)?.2)
}
