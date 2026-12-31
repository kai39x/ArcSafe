use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpaceEstimate {
    pub available_bytes: u64,
    pub peak_required_bytes: Option<u64>,
    pub expected_logical_release: Option<u64>,
    pub expected_allocated_release: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub largest_seven_block: Option<SevenBlockSpace>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adaptive: Option<AdaptiveEstimate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<SpaceBudget>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReleaseStrategy {
    ReverseTruncation,
    SplitVolumes,
    HolePunching,
    MemberStreaming,
    HybridMemberStreaming,
    SolidStreaming,
    SplitRarStreaming,
    CompressedTarGroups,
    AuthenticatedZip,
}

impl fmt::Display for ReleaseStrategy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ReverseTruncation => "Reverse truncation",
            Self::SplitVolumes => "Split-volume reclamation",
            Self::HolePunching => "Hole punching",
            Self::MemberStreaming => "Member streaming",
            Self::HybridMemberStreaming => "Streaming and whole-member release",
            Self::SolidStreaming => "Solid block streaming",
            Self::SplitRarStreaming => "Split RAR streaming and volume reclamation",
            Self::CompressedTarGroups => "Compressed TAR group release",
            Self::AuthenticatedZip => "Authenticated ZIP member release",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpaceBudget {
    pub strategy: ReleaseStrategy,
    pub source_logical_bytes: u64,
    pub source_allocated_bytes: Option<u64>,
    pub output_logical_bytes: u64,
    pub conventional_output_allocation: u64,
    pub largest_write_unit: u64,
    pub journal_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpaceSample {
    pub available_bytes: u64,
    pub observed_peak_extra_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdaptiveEstimate {
    pub truncation_required: Option<u64>,
    pub sparse_required: Option<u64>,
    pub sparse_selected: bool,
}

/// Why an opt-in Max-Space review selected a strategy, or declined to do so.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReleaseRecommendation {
    LessCheckpointWork,
    FewerSpaceChecks,
    OnlyFittingPlan,
    LeastSpaceFallback,
    NoFittingPlan,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SevenBlockSpace {
    pub unpacked_bytes: u64,
    pub required_bytes: u64,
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
    FileSizeLimit,
    OutputSpace { available: u64, required: u64 },
    JournalSpace { available: u64, required: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureKind {
    Space,
    Corrupt,
    Password,
    Unavailable,
    Conflict,
    Other,
}

impl FailureKind {
    pub fn classify(error: &anyhow::Error) -> Self {
        if let Some(failure) = error.downcast_ref::<JobFailure>() {
            return failure.kind;
        }
        if let Some(refusal) = error.downcast_ref::<Refusal>() {
            return match refusal.kind {
                RefusalKind::OutputSpace { .. } | RefusalKind::JournalSpace { .. } => Self::Space,
                RefusalKind::OutputExists | RefusalKind::JournalExists => Self::Conflict,
                _ => Self::Unavailable,
            };
        }
        if arcsafe_formats::is_password_error(error) {
            return Self::Password;
        }
        if arcsafe_formats::is_damage(error) {
            return Self::Corrupt;
        }
        if error
            .downcast_ref::<arcsafe_formats::Unsupported>()
            .is_some()
        {
            return Self::Unavailable;
        }
        if error.chain().any(|cause| {
            cause.downcast_ref::<std::io::Error>().is_some_and(|io| {
                matches!(
                    io.kind(),
                    std::io::ErrorKind::StorageFull | std::io::ErrorKind::QuotaExceeded
                )
            })
        }) {
            return Self::Space;
        }
        Self::Other
    }
}

#[derive(Debug)]
pub struct JobFailure {
    pub kind: FailureKind,
    pub detail: String,
}

impl fmt::Display for JobFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.detail)
    }
}

impl std::error::Error for JobFailure {}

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
