use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpaceEstimate {
    pub available_bytes: u64,
    pub peak_required_bytes: Option<u64>,
    pub expected_logical_release: Option<u64>,
    pub expected_allocated_release: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MaxSpaceReport {
    pub estimate: Option<SpaceEstimate>,
    pub logical_released_bytes: u64,
    pub allocated_released_bytes: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefusalKind {
    SplitArchive,
    EncryptedArchive,
    UnsupportedFormat,
    UnsupportedCompression,
    UnsupportedLayout,
    UnsupportedPlatform,
    Filesystem,
    ReadOnlySource,
    SourceAttributes,
    HardLinks,
    SameVolume,
    SourcePath,
    UnsafeEntries,
    OutputExists,
    JournalExists,
    OutputSpace { available: u64, required: u64 },
    JournalSpace { available: u64, required: u64 },
}

#[derive(Debug)]
pub struct Refusal {
    pub kind: RefusalKind,
    detail: String,
}

impl Refusal {
    pub(crate) fn new(kind: RefusalKind, detail: impl Into<String>) -> Self {
        Self {
            kind,
            detail: detail.into(),
        }
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.detail)
    }
}

impl std::error::Error for Refusal {}
