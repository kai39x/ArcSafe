//! Journaled batch compression with a separate NTFS deletion protocol.
use serde::Serialize;
use std::path::PathBuf;

pub const WARNING: &str = "Max-Space Pack permanently deletes verified original files. Keep the job folder and all of its batch archives to restore them.";

pub struct Request {
    pub sources: Vec<PathBuf>,
    pub job: PathBuf,
    pub level: u8,
    pub batch_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Boundary {
    Planned,
    Staged,
    Named,
    Authorized,
    Unlinked,
    SourceSynced,
    Recorded,
}

#[derive(Debug, Serialize)]
pub struct Status {
    pub total_batches: usize,
    pub completed_batches: usize,
    pub archived_files: usize,
    pub skipped_batches: usize,
}

pub const fn deletion_enabled() -> bool {
    cfg!(all(windows, feature = "windows-ntfs-pack"))
}

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{restore, resume, start, status};

#[cfg(not(windows))]
mod unsupported {
    use super::*;
    use anyhow::Result;
    use std::path::Path;

    pub fn start(_: &Request, _: bool, _: impl FnMut(Boundary) -> bool) -> Result<Status> {
        anyhow::bail!("Max-Space Pack requires Windows NTFS")
    }

    pub fn resume(_: &Path, _: bool, _: impl FnMut(Boundary) -> bool) -> Result<Status> {
        anyhow::bail!("Max-Space Pack requires Windows NTFS")
    }

    pub fn status(_: &Path) -> Result<Status> {
        anyhow::bail!("Max-Space Pack requires Windows NTFS")
    }

    pub fn restore(_: &Path, _: &Path) -> Result<usize> {
        anyhow::bail!("Max-Space Pack requires Windows NTFS")
    }
}

#[cfg(not(windows))]
pub use unsupported::{restore, resume, start, status};
