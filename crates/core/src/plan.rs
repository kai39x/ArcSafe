use crate::{
    Refusal, RefusalKind, ReleaseRecommendation, SevenBlockSpace, SpaceEstimate, SpacePhase,
    SpaceSimulation, fsops,
    profile::{self, Stage},
    simulation::Trace,
    split::{Manifest, NtfsPartId, PartStamp, Volumes, cut_disabled},
    streaming::DeflateProof,
};
use anyhow::{Context, Result, bail, ensure};
use arcsafe_formats::{Check, Entry, Extent, Format, Inspection};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};
use unicode_normalization::UnicodeNormalization;

pub const MARGIN: u64 = 8 * 1024 * 1024;
pub const FILE_OVERHEAD_BLOCKS: u64 = 4;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    #[default]
    Safe,
    MaxSpace,
}
impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if *self == Self::Safe {
            "safe"
        } else {
            "max-space"
        })
    }
}

#[derive(Clone, Debug)]
pub struct Request {
    pub archive: PathBuf,
    pub output: PathBuf,
    pub journal: Option<PathBuf>,
    pub mode: Mode,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExistingFiles {
    #[default]
    Refuse,
    Replace,
    Skip,
    KeepBoth,
}

impl ExistingFiles {
    fn is_default(&self) -> bool {
        *self == Self::Refuse
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Destination {
    Skip,
    Rename(String),
    Replace { size: u64, hash: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExtractionOptions {
    pub extra_reserve_bytes: u64,
    pub decoder_threads: u32,
    #[serde(skip_serializing_if = "one_worker")]
    pub workers: u32,
    pub archive_parent: bool,
    #[serde(skip_serializing_if = "ExistingFiles::is_default")]
    pub existing_files: ExistingFiles,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub verify_first: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub hole_punch: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_chunk_mib: Option<u32>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub adaptive: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub limit_streaming_peak: bool,
    /// Compare the qualified release profiles before opening a destructive job.
    #[serde(skip)]
    pub auto_max_space: bool,
    /// Prefer less extraction work when comparing qualified plans that fit.
    #[serde(skip)]
    pub prefer_speed: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub wait_for_space: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub rar_split: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub encrypted_zip: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub game: bool,
}

impl Default for ExtractionOptions {
    fn default() -> Self {
        Self {
            extra_reserve_bytes: 0,
            decoder_threads: 1,
            workers: 1,
            archive_parent: false,
            existing_files: ExistingFiles::Refuse,
            verify_first: false,
            hole_punch: false,
            stream_chunk_mib: None,
            adaptive: false,
            limit_streaming_peak: false,
            auto_max_space: false,
            prefer_speed: false,
            wait_for_space: false,
            rar_split: false,
            encrypted_zip: false,
            game: false,
        }
    }
}

impl ExtractionOptions {
    pub const MAX_RESERVE_MIB: u64 = 1024 * 1024;
    pub const MAX_DECODER_THREADS: u32 = 16;
    pub const MAX_WORKERS: u32 = 16;

    pub(crate) fn is_default(&self) -> bool {
        *self == Self::default()
    }

    fn validate(self, mode: Mode) -> Result<()> {
        ensure!(
            self.extra_reserve_bytes <= Self::MAX_RESERVE_MIB * 1024 * 1024
                && (1..=Self::MAX_DECODER_THREADS).contains(&self.decoder_threads)
                && (1..=Self::MAX_WORKERS).contains(&self.workers),
            "Invalid extraction preferences"
        );
        ensure!(
            !self.encrypted_zip
                || (mode == Mode::MaxSpace
                    && cfg!(all(windows, feature = "windows-ntfs"))
                    && !self.hole_punch
                    && !self.adaptive
                    && !self.rar_split),
            "Authenticated ZIP AES Max-Space requires a local Windows NTFS EOF profile"
        );
        ensure!(
            !self.rar_split
                || (mode == Mode::MaxSpace && cfg!(all(windows, feature = "windows-ntfs-rar"))),
            "Experimental split RAR requires Windows Max-Space"
        );
        ensure!(
            !self.archive_parent || mode == Mode::Safe,
            "Extract here requires Safe mode"
        );
        ensure!(
            self.existing_files == ExistingFiles::Refuse || mode == Mode::Safe,
            "Existing-file policies require Safe mode"
        );
        ensure!(
            !self.verify_first || mode == Mode::MaxSpace,
            "Verify first requires Max-Space mode"
        );
        ensure!(
            !self.hole_punch || mode == Mode::MaxSpace,
            "Hole punching requires Max-Space mode"
        );
        ensure!(
            !(self.adaptive || self.auto_max_space) || mode == Mode::MaxSpace,
            "Adaptive release requires Max-Space mode"
        );
        ensure!(
            !self.prefer_speed
                || (mode == Mode::MaxSpace
                    && (self.auto_max_space || self.adaptive)
                    && !self.game
                    && !self.hole_punch
                    && !self.rar_split
                    && !self.encrypted_zip),
            "The experimental speed preference requires Max-Space strategy comparison"
        );
        ensure!(
            !self.limit_streaming_peak || self.adaptive,
            "Streaming peak limits require an adaptive release plan"
        );
        ensure!(
            !self.hole_punch || cfg!(all(windows, feature = "windows-ntfs")),
            "Hole punching requires Windows NTFS"
        );
        ensure!(
            self.stream_chunk_mib
                .is_none_or(|mib| self.hole_punch && matches!(mib, 0 | 16 | 32 | 64 | 128 | 256)),
            "Streaming requires Max-Space sparse release and a 16, 32, 64, 128 or 256 MiB batch (or auto)"
        );
        Ok(())
    }

    pub(crate) fn reserve(self) -> u64 {
        MARGIN + self.extra_reserve_bytes
    }

    pub fn check_output_reserve(self, directory: &Path) -> Result<()> {
        self.check_keep_free(directory, 0, false)
    }

    pub(crate) fn check_keep_free(self, directory: &Path, bytes: u64, journal: bool) -> Result<()> {
        self.check_keep_free_with(bytes, journal, || {
            let stats = fs2::statvfs(directory)?;
            Ok((stats.available_space(), stats.allocation_granularity()))
        })
    }

    pub(crate) fn check_keep_free_with(
        self,
        bytes: u64,
        journal: bool,
        query: impl FnOnce() -> std::io::Result<(u64, u64)>,
    ) -> Result<()> {
        if self.extra_reserve_bytes == 0 {
            return Ok(());
        }
        let (available, unit) = profile::measure(Stage::SpaceCheck, query)?;
        let unit = unit.max(512);
        let required = round_up(bytes, unit)?
            .checked_add(unit)
            .and_then(|allocation| allocation.checked_add(self.extra_reserve_bytes))
            .context("Keep-free requirement overflow")?;
        ensure!(
            available >= required,
            Refusal::new(
                if journal {
                    RefusalKind::JournalSpace {
                        available,
                        required,
                    }
                } else {
                    RefusalKind::OutputSpace {
                        available,
                        required,
                    }
                },
                format!(
                    "Cannot keep {} bytes free: {available} available, {required} required",
                    self.extra_reserve_bytes
                ),
            )
        );
        Ok(())
    }
}

fn one_worker(workers: &u32) -> bool {
    *workers == 1
}

#[derive(Clone, Debug)]
pub struct Preflight {
    pub inspection: Inspection,
    pub source_filesystem: crate::FilesystemCapabilities,
    pub output_filesystem: crate::FilesystemCapabilities,
    pub archive: PathBuf,
    pub output: PathBuf,
    pub journal: PathBuf,
    pub mode: Mode,
    pub original_bytes: u64,
    pub output_bytes: u64,
    pub peak_extra_bytes: Option<u64>,
    pub free_bytes: u64,
    pub estimated_reclaimed_bytes: u64,
    pub estimated_allocated_release: Option<u64>,
    pub largest_seven_block: Option<SevenBlockSpace>,
    pub(crate) adaptive_estimate: Option<crate::report::AdaptiveEstimate>,
    pub(crate) budget: Option<crate::SpaceBudget>,
    pub release_recommendation: Option<ReleaseRecommendation>,
    /// Both Max-Space strategies fit and the experimental timing model can rank them.
    pub speed_preference_available: bool,
    pub smart: Option<crate::smart::Decision>,
    pub simulation: Option<SpaceSimulation>,
    pub refusal: Option<String>,
    pub refusal_kind: Option<RefusalKind>,
    pub warnings: Vec<String>,
    pub(crate) mtime: SystemTime,
    pub(crate) selection: Option<Selection>,
    pub(crate) volume_stamps: Vec<PartStamp>,
    pub(crate) explicit_rar_parts: bool,
    pub(crate) options: ExtractionOptions,
    pub(crate) destinations: BTreeMap<usize, Destination>,
    pub(crate) source_checks: Option<crate::checksum::Checks>,
    pub(crate) stream_chunks: BTreeMap<usize, Vec<crate::streaming::Chunk>>,
    deflate_review: Option<DeflateReview>,
    pub(crate) solid_segments: Vec<crate::solid::Segment>,
}

#[derive(Clone, Debug)]
struct DeflateReview {
    source: NtfsPartId,
    proofs: BTreeMap<usize, DeflateProof>,
}

impl Preflight {
    pub fn is_game(&self) -> bool {
        self.options.game
    }

    pub fn checked_source_count(&self) -> usize {
        self.source_checks
            .as_ref()
            .map_or(0, crate::checksum::Checks::len)
    }

    pub fn keep_free_bytes(&self) -> u64 {
        self.options.extra_reserve_bytes
    }

    pub fn can_start(&self) -> bool {
        self.refusal.is_none()
            || self.options.wait_for_space
                && matches!(
                    self.refusal_kind,
                    Some(RefusalKind::OutputSpace { .. } | RefusalKind::JournalSpace { .. })
                )
    }

    pub fn cut_target(&self, index: usize) -> Option<u64> {
        if self.mode != Mode::MaxSpace || self.options.hole_punch {
            return None;
        }
        let entries = &self.inspection.entries;
        cut_extent(entries.get(index)?, entries.get(index + 1)).map(|extent| extent.header)
    }

    pub fn hole_range(&self, index: usize) -> Option<(u64, u64)> {
        if !self.options.hole_punch
            || self.refusal.is_some()
            || self.inspection.format == Format::SevenZip
            || self.inspection.format.compressed_tar()
        {
            return None;
        }
        hole_range(self.inspection.entries.get(index)?).ok()
    }

    pub fn stream_checkpoint_count(&self) -> usize {
        self.stream_chunks.values().map(Vec::len).sum()
    }

    pub fn solid_segment_counts(&self) -> (usize, usize) {
        (
            self.solid_segments
                .iter()
                .filter(|s| !s.hashes.is_empty())
                .count(),
            self.solid_segments
                .iter()
                .filter(|s| s.hashes.is_empty())
                .count(),
        )
    }

    pub fn solid_segment_at(&self, index: usize) -> Option<(u64, u64, usize, u64, bool)> {
        let segment = self
            .solid_segments
            .iter()
            .find(|segment| segment.first == index)?;
        Some((
            segment.start,
            segment.end,
            segment.last - segment.first,
            segment.holes.iter().map(|&(start, end)| end - start).sum(),
            !segment.hashes.is_empty(),
        ))
    }

    pub fn stream_checkpoints(&self, index: usize) -> impl Iterator<Item = (u64, u64, u8)> + '_ {
        self.stream_chunks
            .get(&index)
            .into_iter()
            .flatten()
            .map(|chunk| (chunk.input, chunk.output, chunk.bits))
    }

    pub fn space_estimate(&self) -> SpaceEstimate {
        SpaceEstimate {
            available_bytes: self.free_bytes,
            peak_required_bytes: self.peak_extra_bytes,
            expected_logical_release: (self.mode == Mode::MaxSpace
                && self.peak_extra_bytes.is_some())
            .then_some(self.estimated_reclaimed_bytes),
            expected_allocated_release: self.estimated_allocated_release,
            largest_seven_block: self.largest_seven_block,
            adaptive: self.adaptive_estimate,
            budget: self.budget,
        }
    }

    pub fn entry_count(&self) -> usize {
        self.selection
            .as_ref()
            .map_or(self.inspection.entries.len(), |selection| {
                selection.ordinals.len()
            })
            - self.skipped_count()
    }

    pub fn skipped_count(&self) -> usize {
        self.destinations
            .values()
            .filter(|action| **action == Destination::Skip)
            .count()
    }

    pub fn replaces_files(&self) -> bool {
        self.replacement_count() != 0
    }

    pub fn replacement_count(&self) -> usize {
        self.destinations
            .values()
            .filter(|action| matches!(action, Destination::Replace { .. }))
            .count()
    }

    pub fn is_selective(&self) -> bool {
        self.selection
            .as_ref()
            .is_some_and(|selection| selection.ordinals.len() != self.inspection.entries.len())
    }
}

#[derive(Debug)]
pub struct ArchivePreview {
    archive: PathBuf,
    length: u64,
    mtime: SystemTime,
    inspection: Inspection,
    volume_stamps: Vec<PartStamp>,
}

impl ArchivePreview {
    pub fn entries(&self) -> &[Entry] {
        &self.inspection.entries
    }

    pub fn format(&self) -> arcsafe_formats::Format {
        self.inspection.format
    }

    pub fn encrypted(&self) -> bool {
        self.inspection.encrypted == Some(true)
    }

    /// Resolve exact archive paths and recursively select named folders.
    pub fn select_paths(&self, paths: &[String]) -> Result<BTreeSet<usize>> {
        let entries: BTreeMap<_, _> = self
            .entries()
            .iter()
            .filter(|entry| !entry.path.is_empty())
            .map(|entry| (entry.path.as_str(), entry))
            .collect();
        let mut selection = BTreeSet::new();
        for path in paths {
            let directory = path.ends_with('/');
            let name = normalized_name(path, directory)?;
            ensure!(!name.is_empty(), "Select an archive member or named folder");
            let mut matched = false;
            if let Some(entry) = entries.get(name.as_str())
                && (!directory || entry.directory)
            {
                selection.insert(entry.ordinal);
                matched = true;
            }
            let prefix = format!("{name}/");
            for (_, entry) in entries
                .range(prefix.as_str()..)
                .take_while(|(name, _)| name.starts_with(&prefix))
            {
                selection.insert(entry.ordinal);
                matched = true;
            }
            ensure!(matched, "Archive member or folder not found: {path:?}");
        }
        Ok(selection)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Selection {
    preview: Arc<ArchivePreview>,
    ordinals: BTreeSet<usize>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Plan {
    pub id: uuid::Uuid,
    pub archive: PathBuf,
    pub output: PathBuf,
    pub journal: PathBuf,
    pub mode: Mode,
    #[serde(default, skip_serializing_if = "ExtractionOptions::is_default")]
    pub options: ExtractionOptions,
    pub format: arcsafe_formats::Format,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub encrypted: bool,
    pub entries: Vec<Entry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<BTreeSet<usize>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub destinations: BTreeMap<usize, Destination>,
    pub original: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volumes: Option<Manifest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split_cut_ids: Option<Vec<NtfsPartId>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub delete_consumed_split: bool,
    pub original_allocated: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space_estimate: Option<SpaceEstimate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ntfs_source: Option<(String, u64)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows_source: Option<fsops::WindowsReleaseIdentity>,
    pub mtime: SystemTime,
    pub seven_tail: Option<arcsafe_formats::SevenTail>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rar_cut: Option<arcsafe_formats::RarCut>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zip_aes: Option<arcsafe_formats::ZipAesCut>,
    pub fingerprint: String,
    pub extents: Vec<Fingerprint>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub stream_chunks: BTreeMap<usize, Vec<crate::streaming::Chunk>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub solid_segments: Vec<crate::solid::Segment>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Fingerprint {
    end: u64,
    hash: String,
}

pub(crate) fn input_path(path: &Path) -> Result<PathBuf> {
    fsops::target(path)
}

pub(crate) fn paths(req: &Request) -> Result<(PathBuf, PathBuf, PathBuf)> {
    paths_with_options(req, ExtractionOptions::default())
}

pub(crate) fn paths_with_options(
    req: &Request,
    options: ExtractionOptions,
) -> Result<(PathBuf, PathBuf, PathBuf)> {
    options.validate(req.mode)?;
    let archive = input_path(&req.archive)?;
    if options.archive_parent {
        let output = archive
            .parent()
            .context("Missing archive parent")?
            .to_owned();
        let journal = here_journal(&archive, &output);
        return Ok((archive, output, journal));
    }
    let output = fsops::target(&req.output)?;
    let journal = if let Some(journal) = &req.journal {
        fsops::target(journal)?
    } else {
        let mut leaf = output
            .file_name()
            .context("Missing output name")?
            .to_os_string();
        leaf.push(".arcsafe-journal");
        output.with_file_name(leaf)
    };
    validate_paths(&archive, &output, &journal, options)?;
    Ok((archive, output, journal))
}

fn here_journal(archive: &Path, parent: &Path) -> PathBuf {
    let name = archive.file_name().expect("archive has a leaf");
    let hash = blake3::hash(name.as_encoded_bytes());
    parent.join(format!(".arcsafe-here-{hash}.arcsafe-journal"))
}

fn validate_paths(
    archive: &Path,
    output: &Path,
    journal: &Path,
    options: ExtractionOptions,
) -> Result<()> {
    ensure!(
        archive.is_absolute()
            && output.is_absolute()
            && journal.is_absolute()
            && archive != output
            && archive != journal
            && output != journal,
        "Invalid archive, output or journal paths"
    );
    if options.archive_parent {
        ensure!(
            archive.parent() == Some(output)
                && archive.file_name().is_some()
                && journal == here_journal(archive, output),
            "Invalid Extract here paths"
        );
    } else {
        ensure!(
            !journal.starts_with(output) && !archive.starts_with(output),
            "Archive, journal and output paths overlap"
        );
    }
    ensure!(
        journal != fsops::archive_lock_path(archive)?,
        "Journal path is reserved for the archive lock"
    );
    Ok(())
}

pub fn inspect(path: &Path) -> Result<Inspection> {
    inspect_with_rar_parts(path, &[])
}

pub fn inspect_with_rar_parts(path: &Path, parts: &[PathBuf]) -> Result<Inspection> {
    inspect_with_credentials(path, parts, None)
}

pub fn inspect_with_credentials(
    path: &Path,
    parts: &[PathBuf],
    password: Option<&[u8]>,
) -> Result<Inspection> {
    let path = input_path(path)?;
    let volumes = if parts.is_empty() {
        Volumes::open(&path)?
    } else {
        Some(Volumes::open_explicit_rar(&path, parts)?)
    };
    if let Some(mut volumes) = volumes {
        if volumes.is_rar() {
            let mut info = volumes.inspect_with_password(password)?;
            info.max_refusal =
                Some("Split RAR requires experimental opt-in and full preflight".into());
            return Ok(info);
        }
        if volumes.cut_candidate() && password.is_none() {
            return volumes.inspect_cut();
        }
        return volumes.inspect_with_password(password);
    }
    let mut file = fsops::archive(&path, false)?;
    inspect_open_with_password(&path, &mut file, password)
}

pub fn preview(path: &Path) -> Result<ArchivePreview> {
    preview_with_rar_parts(path, &[])
}

pub fn preview_with_rar_parts(path: &Path, parts: &[PathBuf]) -> Result<ArchivePreview> {
    preview_with_credentials(path, parts, None)
}

pub fn preview_with_credentials(
    path: &Path,
    parts: &[PathBuf],
    password: Option<&[u8]>,
) -> Result<ArchivePreview> {
    let archive = input_path(path)?;
    let mut volumes = if parts.is_empty() {
        Volumes::open(&archive)?
    } else {
        Some(Volumes::open_explicit_rar(&archive, parts)?)
    };
    let mut source = open_source(&archive, false, volumes.as_ref())?;
    let archive = volumes
        .as_ref()
        .map_or(archive.clone(), |volumes| volumes.first().to_owned());
    let before = source.metadata()?;
    let mtime = before.modified()?;
    let mut inspection = match &mut volumes {
        Some(volumes) => volumes.inspect_with_password(password)?,
        None => inspect_open_with_password(&archive, &mut source, password)?,
    };
    let after = source.metadata()?;
    ensure!(
        after.len() == before.len() && after.modified()? == mtime,
        "Archive changed while loading contents"
    );
    fsops::identity_matches(&source, &archive)?;
    if let Some(reason) = &inspection.safe_refusal {
        bail!("{reason}");
    }
    normalize_entries(&mut inspection.entries)?;
    Ok(ArchivePreview {
        archive,
        length: volumes.as_ref().map_or(before.len(), Volumes::bytes),
        mtime,
        inspection,
        volume_stamps: volumes.map_or_else(Vec::new, |volumes| volumes.stamps().to_vec()),
    })
}

pub(crate) fn inspect_open(path: &Path, file: &mut File) -> Result<Inspection> {
    inspect_open_with_password(path, file, None)
}

pub(crate) fn inspect_open_with_password(
    path: &Path,
    file: &mut File,
    password: Option<&[u8]>,
) -> Result<Inspection> {
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    let numeric_volume = name.rsplit_once('.').is_some_and(|(name, suffix)| {
        suffix.len() == 3
            && suffix.bytes().all(|b| b.is_ascii_digit())
            && (name.ends_with(".7z") || name.ends_with(".zip") || name.ends_with(".rar"))
    });
    arcsafe_formats::inspect_named_with_password(
        file,
        numeric_volume,
        password,
        path.file_name().and_then(|name| name.to_str()),
    )
}

pub fn plan(req: &Request) -> Result<Preflight> {
    plan_with_options(req, ExtractionOptions::default())
}

pub fn plan_with_options(req: &Request, options: ExtractionOptions) -> Result<Preflight> {
    plan_with_source_checksum(req, options, None)
}

pub fn plan_with_source_checksum(
    req: &Request,
    options: ExtractionOptions,
    checksum: Option<&crate::SourceChecksum>,
) -> Result<Preflight> {
    plan_with_rar_parts(req, options, checksum, &[])
}

pub fn plan_with_rar_parts(
    req: &Request,
    options: ExtractionOptions,
    checksum: Option<&crate::SourceChecksum>,
    parts: &[PathBuf],
) -> Result<Preflight> {
    plan_with_credentials(req, options, checksum, parts, None)
}

pub fn plan_with_credentials(
    req: &Request,
    options: ExtractionOptions,
    checksum: Option<&crate::SourceChecksum>,
    parts: &[PathBuf],
    password: Option<&[u8]>,
) -> Result<Preflight> {
    plan_with_selection(req, None, options, checksum, parts, password)
}

pub fn plan_selected(
    req: &Request,
    preview: Arc<ArchivePreview>,
    ordinals: BTreeSet<usize>,
) -> Result<Preflight> {
    plan_selected_with_options(req, preview, ordinals, ExtractionOptions::default())
}

pub fn plan_selected_with_options(
    req: &Request,
    preview: Arc<ArchivePreview>,
    ordinals: BTreeSet<usize>,
    options: ExtractionOptions,
) -> Result<Preflight> {
    plan_selected_with_source_checksum(req, preview, ordinals, options, None)
}

pub fn plan_selected_with_source_checksum(
    req: &Request,
    preview: Arc<ArchivePreview>,
    ordinals: BTreeSet<usize>,
    options: ExtractionOptions,
    checksum: Option<&crate::SourceChecksum>,
) -> Result<Preflight> {
    plan_selected_with_rar_parts(req, preview, ordinals, options, checksum, &[])
}

pub fn plan_selected_with_rar_parts(
    req: &Request,
    preview: Arc<ArchivePreview>,
    ordinals: BTreeSet<usize>,
    options: ExtractionOptions,
    checksum: Option<&crate::SourceChecksum>,
    parts: &[PathBuf],
) -> Result<Preflight> {
    plan_selected_with_credentials(req, preview, ordinals, options, checksum, parts, None)
}

pub fn plan_selected_with_credentials(
    req: &Request,
    preview: Arc<ArchivePreview>,
    ordinals: BTreeSet<usize>,
    options: ExtractionOptions,
    checksum: Option<&crate::SourceChecksum>,
    parts: &[PathBuf],
    password: Option<&[u8]>,
) -> Result<Preflight> {
    ensure!(!ordinals.is_empty(), "Select at least one file or folder");
    ensure!(
        ordinals
            .last()
            .is_some_and(|&index| index < preview.entries().len()),
        "Selection contains an unknown archive entry"
    );
    plan_with_selection(
        req,
        Some(Selection { preview, ordinals }),
        options,
        checksum,
        parts,
        password,
    )
}

fn plan_with_selection(
    req: &Request,
    selection: Option<Selection>,
    mut options: ExtractionOptions,
    checksum: Option<&crate::SourceChecksum>,
    parts: &[PathBuf],
    password: Option<&[u8]>,
) -> Result<Preflight> {
    let _timing = profile::span(Stage::InitialPreflight);
    let paths = paths_with_options(req, options)?;
    ensure!(
        parts.is_empty() || !options.archive_parent,
        "Explicit RAR volumes require a separate output directory"
    );
    let mut volumes = if parts.is_empty() {
        Volumes::open(&paths.0)?
    } else {
        Some(Volumes::open_explicit_rar(&paths.0, parts)?)
    };
    let automatic = std::mem::take(&mut options.auto_max_space);
    let prefer_speed = std::mem::take(&mut options.prefer_speed);
    if automatic
        && cfg!(all(windows, feature = "windows-ntfs-rar"))
        && !options.hole_punch
        && !options.encrypted_zip
        && volumes.as_ref().is_some_and(Volumes::is_rar)
    {
        options.rar_split = true;
        options.adaptive = true;
        options.limit_streaming_peak = true;
    }
    let mut source = open_source(&paths.0, false, volumes.as_ref())?;
    let source_checks = if let Some(checksum) = checksum {
        let sources = match &volumes {
            Some(parts) => parts
                .stamps()
                .iter()
                .map(|part| part.path.clone())
                .collect(),
            None => vec![paths.0.clone()],
        };
        let checks = checksum.resolve(&sources)?;
        verify_source_checks(&checks, &paths.0, &mut source, volumes.as_mut())?;
        Some(checks)
    } else {
        None
    };
    let mut report = preflight(
        &mut source,
        volumes.as_mut(),
        paths.clone(),
        req.mode,
        selection.clone(),
        options,
        password,
        None,
    )?;
    let mut sparse = None;
    let mut legacy_sparse_selected = false;
    let mut compare_peaks = false;
    if automatic
        && cfg!(all(windows, feature = "windows-ntfs"))
        && report.inspection.format == Format::Zip
        && report.inspection.encrypted == Some(true)
        && password.is_some_and(|value| !value.is_empty())
        && report.source_filesystem.name.eq_ignore_ascii_case("NTFS")
        && !options.encrypted_zip
        && !options.hole_punch
    {
        report = preflight(
            &mut source,
            volumes.as_mut(),
            paths,
            req.mode,
            selection,
            ExtractionOptions {
                encrypted_zip: true,
                adaptive: false,
                limit_streaming_peak: false,
                ..options
            },
            password,
            None,
        )?;
    } else if (automatic || options.adaptive)
        && !options.hole_punch
        && !options.rar_split
        && !options.encrypted_zip
    {
        let truncation_required = report.peak_extra_bytes;
        let format = report.inspection.format;
        let compressed_tar = automatic && format.compressed_tar();
        let single_compressed = automatic && format.single_compressed();
        let may_stream = match format {
            Format::SevenZip => options.adaptive || report.inspection.solid == Some(true),
            Format::Zip | Format::Tar | Format::Rar => {
                volumes.is_none()
                    && report
                        .inspection
                        .entries
                        .iter()
                        .any(|entry| entry.size >= 16 * crate::streaming::MIB)
            }
            _ => false,
        };
        if report.source_filesystem.hole_punching
            && (compressed_tar || single_compressed || may_stream)
            && (compressed_tar
                || single_compressed
                || report.refusal.is_none()
                || matches!(report.refusal_kind, Some(RefusalKind::OutputSpace { .. })))
        {
            let candidate = preflight(
                &mut source,
                volumes.as_mut(),
                paths,
                req.mode,
                selection,
                ExtractionOptions {
                    hole_punch: true,
                    stream_chunk_mib: (!compressed_tar).then_some(0),
                    adaptive: !compressed_tar,
                    limit_streaming_peak: automatic && !compressed_tar,
                    ..options
                },
                password,
                None,
            )?;
            legacy_sparse_selected = ((candidate.refusal.is_none()
                || matches!(
                    candidate.refusal_kind,
                    Some(RefusalKind::OutputSpace { .. })
                ))
                && candidate.peak_extra_bytes.is_some_and(|s| truncation_required.is_none_or(|t| s < t)))
                // Only the sparse profile can diagnose these formats' release layout.
                || (truncation_required.is_none() && (compressed_tar || single_compressed));
            sparse = Some(candidate);
        }
        compare_peaks = true;
    }
    let truncation_required = report.peak_extra_bytes;
    let sparse_required = sparse
        .as_ref()
        .and_then(|candidate| candidate.peak_extra_bytes);
    let speed_preference_available = sparse.as_ref().is_some_and(|candidate| {
        crate::release_choice::speed_preference_available(&report, candidate)
    });
    if prefer_speed {
        report = crate::release_choice::prefer_speed(report, sparse, legacy_sparse_selected);
    } else if legacy_sparse_selected {
        report = sparse.expect("Selected sparse plan was evaluated");
    }
    report.speed_preference_available = speed_preference_available;
    if compare_peaks && (options.adaptive || sparse_required.is_some()) {
        report.adaptive_estimate = Some(crate::report::AdaptiveEstimate {
            truncation_required,
            sparse_required,
            sparse_selected: report.options.hole_punch,
        });
    }
    report.source_checks = source_checks;
    Ok(report)
}

pub(crate) fn verify_source_checks(
    checks: &crate::checksum::Checks,
    archive: &Path,
    source: &mut File,
    volumes: Option<&mut Volumes>,
) -> Result<()> {
    if let Some(parts) = volumes {
        parts.verify_source_checks(checks)
    } else {
        ensure!(
            checks.len() == 1,
            "Archive volume set changed since checksum review"
        );
        checks.verify(archive, source)
    }
}

pub(crate) fn open_source(path: &Path, write: bool, volumes: Option<&Volumes>) -> Result<File> {
    match volumes {
        Some(volumes) => volumes.first_file(),
        None => fsops::archive(path, write),
    }
}

#[expect(clippy::too_many_arguments)]
pub(crate) fn preflight(
    source: &mut File,
    mut volumes: Option<&mut Volumes>,
    paths: (PathBuf, PathBuf, PathBuf),
    mode: Mode,
    selection: Option<Selection>,
    options: ExtractionOptions,
    password: Option<&[u8]>,
    reviewed: Option<&Preflight>,
) -> Result<Preflight> {
    profile::count("preflight_calls", 1);
    ensure!(
        selection.is_none() || mode == Mode::Safe,
        "Selective extraction requires Safe mode"
    );
    let (mut archive, output, mut journal) = paths;
    let initial = source.metadata()?;
    let mtime = initial.modified()?;
    let split_candidate = mode == Mode::MaxSpace
        && volumes
            .as_ref()
            .is_some_and(|v| v.cut_candidate() && (!v.is_rar() || options.rar_split));
    ensure!(
        !options.rar_split || volumes.as_ref().is_some_and(|v| v.is_rar()),
        "The RAR split option requires a RAR volume set"
    );
    let (mut inspection, original_bytes, volume_stamps) = if let Some(volumes) = volumes.as_mut() {
        archive = volumes.first().to_owned();
        if options.archive_parent {
            journal = here_journal(&archive, &output);
        }
        validate_paths(&archive, &output, &journal, options)?;
        volumes.validate_paths(&output, &journal, options.archive_parent)?;
        (
            if split_candidate {
                if options.encrypted_zip {
                    volumes.inspect_cut()?
                } else if password.is_some() {
                    let info = volumes.inspect_with_password(password)?;
                    if info.encrypted == Some(true) {
                        info
                    } else {
                        volumes.inspect_cut()?
                    }
                } else {
                    volumes.inspect_cut()?
                }
            } else {
                volumes.inspect_with_password(password)?
            },
            volumes.bytes(),
            volumes.stamps().to_vec(),
        )
    } else {
        (
            inspect_open_with_password(&archive, source, password)?,
            initial.len(),
            Vec::new(),
        )
    };
    if options.encrypted_zip {
        ensure!(
            inspection.format == Format::Zip && inspection.encrypted == Some(true),
            "Authenticated ZIP AES option requires an encrypted ZIP"
        );
        if inspection.zip_aes.is_some() {
            ensure!(
                password.is_some_and(|p| !p.is_empty()),
                arcsafe_formats::ArchivePassword
            );
            inspection.max_refusal = None;
        }
    }
    // Keep the original RAR EOF journal representation for ordinary cuts.
    // Raw Stored extents are needed only by the explicit sparse profile.
    if mode == Mode::MaxSpace && inspection.format == Format::Rar && !options.hole_punch {
        for entry in &mut inspection.entries {
            if let Some(extent) = &mut entry.extent
                && extent.method == 0
            {
                extent.method = arcsafe_formats::RAR_MEMBER_METHOD;
            }
        }
    }
    let after = source.metadata()?;
    ensure!(
        after.modified()? == mtime && after.len() == initial.len(),
        "Archive changed during preflight"
    );
    let output_parent =
        if options.archive_parent || fsops::metadata(&output)?.is_some_and(|meta| meta.is_dir()) {
            &output
        } else {
            output.parent().context("Missing output parent")?
        };
    let journal_parent = journal.parent().context("Missing journal parent")?;
    let source_filesystem = crate::filesystem::inspect(source)
        .unwrap_or_else(|_| crate::FilesystemCapabilities::unknown("unknown"));
    let output_filesystem = crate::filesystem::at_path(output_parent)
        .unwrap_or_else(|_| crate::FilesystemCapabilities::unknown("unknown"));
    let journal_filesystem = crate::filesystem::at_path(journal_parent)
        .unwrap_or_else(|_| crate::FilesystemCapabilities::unknown("unknown"));
    let fs = fs2::statvfs(output_parent)?;
    let free_bytes = fs.available_space();
    let mut options = options;
    let single_compressed =
        mode == Mode::MaxSpace && options.hole_punch && inspection.format.single_compressed();
    if single_compressed {
        // The existing streaming journal protects partial output. Each batch
        // ends at a complete checksummed compression unit, not a byte target.
        options.stream_chunk_mib.get_or_insert(0);
    }
    let compressed_tar =
        mode == Mode::MaxSpace && options.hole_punch && inspection.format.compressed_tar();
    let mut refusal = if mode == Mode::MaxSpace {
        let solid = inspection.format == arcsafe_formats::Format::SevenZip
            && inspection.solid == Some(true);
        inspection
            .max_refusal
            .as_ref()
            .filter(|_| !compressed_tar && !single_compressed)
            .or(inspection.safe_refusal.as_ref())
            .map(|reason| {
                let kind = if inspection.split && !split_candidate {
                    RefusalKind::SplitArchive
                } else if inspection.encrypted == Some(true) {
                    RefusalKind::EncryptedArchive
                } else if cfg!(windows)
                    && !matches!(
                        inspection.format,
                        Format::Zip | Format::SevenZip | Format::Tar | Format::Rar
                    )
                {
                    RefusalKind::UnsupportedFormat
                } else if inspection.format == arcsafe_formats::Format::Zip
                    && inspection.entries.iter().any(|entry| {
                        entry
                            .extent
                            .as_ref()
                            .is_some_and(|extent| !arcsafe_formats::zip_cut_method(extent.method))
                    })
                {
                    RefusalKind::UnsupportedCompression
                } else {
                    RefusalKind::UnsupportedLayout
                };
                Refusal::new(kind, reason.clone())
            })
            .or_else(|| {
                if solid && !cfg!(all(windows, feature = "windows-ntfs-seven-zip")) {
                    return Some(Refusal::new(
                        RefusalKind::UnsupportedLayout,
                        "Solid 7z Max-Space is unavailable on this platform or build",
                    ));
                }
                #[cfg(windows)]
                if !windows_cut_format(inspection.format, inspection.seven_tail.is_some())
                    || (inspection.encrypted != Some(false)
                        && !(options.encrypted_zip && inspection.zip_aes.is_some()))
                    || (inspection.split && !split_candidate)
                {
                    return Some(Refusal::new(
                        RefusalKind::UnsupportedFormat,
                        "Windows Max-Space requires a supported archive or compressed-file layout",
                    ));
                }
                let probe = if let Some(volumes) = &volumes {
                    volumes.check_cut_paths(output_parent, journal_parent, false)
                } else {
                    fsops::max_reason(source, &archive, output_parent, journal_parent)
                };
                probe.err().map(|e| {
                    Refusal::new(
                        e.downcast_ref::<Refusal>()
                            .map_or(RefusalKind::Filesystem, |refusal| refusal.kind),
                        format!("{e:#}"),
                    )
                })
            })
    } else {
        inspection
            .safe_refusal
            .as_ref()
            .map(|reason| Refusal::new(RefusalKind::UnsupportedFormat, reason.clone()))
    };
    if mode == Mode::MaxSpace && volumes.as_ref().is_some_and(|v| v.is_rar()) && !options.rar_split
    {
        refusal = Some(Refusal::new(
            RefusalKind::SplitArchive,
            "Split RAR Max-Space requires explicit experimental opt-in (--rar-split)",
        ));
    }
    #[cfg(windows)]
    if mode == Mode::MaxSpace
        && !source_filesystem.name.eq_ignore_ascii_case("NTFS")
        && refusal.is_none()
        && !candidate_zip_layout(
            inspection.format,
            &inspection.entries,
            inspection.encrypted != Some(false),
            volumes.is_some() || inspection.split,
            options,
        )
    {
        refusal = Some(Refusal::new(
            RefusalKind::UnsupportedLayout,
            "This filesystem's candidate release protocol only supports ordinary single-volume unencrypted Stored/Deflate ZIP/ZIP64",
        ));
    }
    let solid_stream = options.stream_chunk_mib.is_some() && inspection.format == Format::SevenZip;
    if compressed_tar
        && (volumes.is_some() || options.stream_chunk_mib.is_some() || options.adaptive)
    {
        refusal = Some(Refusal::new(
            RefusalKind::UnsupportedLayout,
            "Compressed TAR supports explicit --hole-punch at complete stream and TAR entry boundaries",
        ));
    }
    if options.hole_punch && refusal.is_none() && !source_filesystem.hole_punching {
        refusal = Some(Refusal::new(
            RefusalKind::Filesystem,
            format!(
                "{} has no qualified sparse release protocol. Choose ordinary Max-Space if available, or Safe.",
                source_filesystem.name
            ),
        ));
    }
    if options.hole_punch
        && refusal.is_none()
        && !solid_stream
        && !compressed_tar
        && (volumes.is_some()
            || !hole_eligible(
                inspection.format,
                &inspection.entries,
                options.stream_chunk_mib.is_some(),
            ))
    {
        refusal = Some(Refusal::new(
            RefusalKind::UnsupportedLayout,
            if options.stream_chunk_mib.is_some() {
                "Streaming requires verified 7z, qualified single-volume unencrypted ZIP/ZIP64 or RAR, or plain TAR"
            } else {
                "Hole punching requires a single unencrypted Stored ZIP/ZIP64, Stored RAR or plain TAR"
            },
        ));
    }
    if refusal.is_none()
        && let Err(err) = normalize_entries(&mut inspection.entries)
    {
        refusal = Some(Refusal::new(RefusalKind::UnsafeEntries, format!("{err:#}")));
    }
    if let Some(selection) = &selection {
        let preview = &selection.preview;
        ensure!(
            archive == preview.archive
                && original_bytes == preview.length
                && mtime == preview.mtime
                && volume_stamps == preview.volume_stamps
                && inspection.format == preview.inspection.format
                && inspection.encrypted == preview.inspection.encrypted
                && inspection.entries == preview.inspection.entries,
            "The archive changed since preview. Preview its contents again"
        );
    }
    let selected = |entry: &&Entry| {
        selection
            .as_ref()
            .is_none_or(|selection| selection.ordinals.contains(&entry.ordinal))
    };
    let mut destinations = BTreeMap::new();
    if refusal.is_none() {
        let existing_output = fsops::metadata(&output)?;
        if !options.archive_parent
            && existing_output.as_ref().is_some_and(|meta| {
                options.existing_files == ExistingFiles::Refuse || !meta.is_dir()
            })
        {
            refusal = Some(Refusal::new(
                RefusalKind::OutputExists,
                "Output directory already exists. Choose a new output or resume its journal",
            ));
        } else if fsops::metadata(&journal)?.is_some() {
            refusal = Some(Refusal::new(
                RefusalKind::JournalExists,
                "Journal already exists. Resume it or choose another journal and output",
            ));
        } else if existing_output.is_some() {
            let mut reserved = BTreeSet::new();
            if options.archive_parent {
                for source in
                    std::iter::once(&archive).chain(volume_stamps.iter().map(|part| &part.path))
                {
                    if let Some(leaf) = source.file_name().and_then(|leaf| leaf.to_str()) {
                        reserved.insert(path_key(leaf));
                    }
                }
            }
            match destinations_for(
                &output,
                &inspection.entries,
                selected,
                options.existing_files,
                &reserved,
            ) {
                Ok(actions) => destinations = actions,
                Err(error) => {
                    refusal = Some(Refusal::new(
                        RefusalKind::OutputExists,
                        format!("{error:#}"),
                    ))
                }
            }
        }
    }
    let included = |entry: &&Entry| {
        selected(entry) && destinations.get(&entry.ordinal) != Some(&Destination::Skip)
    };
    if refusal.is_none()
        && let Some(entry) = inspection
            .entries
            .iter()
            .filter(included)
            .find(|entry| !output_filesystem.accepts_file(entry.size))
    {
        refusal = Some(Refusal::new(
            RefusalKind::FileSizeLimit,
            format!(
                "{} cannot store {:?}: {} bytes exceeds its maximum file size of {} bytes",
                output_filesystem.name,
                entry.path,
                entry.size,
                output_filesystem.max_file_bytes.unwrap()
            ),
        ));
    }
    let mut warnings = Vec::new();
    if mode == Mode::MaxSpace {
        warnings.push(crate::SOLE_COPY_WARNING.into());
        if options.encrypted_zip {
            warnings.push("Experimental ZIP AES: every member is authenticated before the first cut and again before publication. The password is required for resume.".into());
        }
        if split_candidate && !solid_stream {
            warnings.push(crate::SPLIT_DELETE_WARNING.into());
        }
    }
    if inspection.format == arcsafe_formats::Format::Tar {
        warnings.push("TAR contains no payload checksum. ArcSafe compares against a BLAKE3 baseline from preflight; damage already present at preflight cannot be detected.".into());
    } else if inspection.format.extended() {
        warnings.push("This container has no independently verified payload checksum. ArcSafe compares against a BLAKE3 baseline from preflight; damage already present at preflight may not be detected.".into());
    }
    let output_bytes = inspection
        .entries
        .iter()
        .filter(included)
        .try_fold(0u64, |sum, entry| sum.checked_add(entry.size))
        .context("Total output size overflow")?;
    let mut peak_extra_bytes = None;
    let mut budget = None;
    let mut simulation = None;
    let mut estimated_reclaimed_bytes = 0;
    let mut estimated_allocated_release = None;
    let mut largest_seven_block = None;
    let mut stream_chunks = BTreeMap::new();
    let mut deflate_review = None;
    let mut solid_segments = Vec::new();
    if refusal.is_none() && compressed_tar {
        match crate::compressed_tar::preflight(
            source,
            inspection.format,
            &inspection.entries,
            original_bytes,
        ) {
            Ok(segments) => solid_segments = segments,
            Err(error) => {
                refusal = Some(Refusal::new(
                    RefusalKind::UnsupportedLayout,
                    format!("Compressed TAR release refused: {error:#}"),
                ))
            }
        }
    }
    if refusal.is_none() && single_compressed {
        match crate::streaming::index(source, &inspection.entries[0], 0) {
            Ok(chunks) => {
                stream_chunks.insert(0, chunks);
            }
            Err(error) => {
                refusal = Some(Refusal::new(
                    RefusalKind::UnsupportedLayout,
                    format!("Single compressed file release refused: {error:#}"),
                ));
            }
        }
    }
    if refusal.is_none() {
        order(&mut inspection.entries, mode)?;
        if compressed_tar {
            warnings.push("Experimental compressed TAR release uses independently checksummed streams and complete TAR entry groups. A single stream needs all its output before release. Source EOF is preserved.".into());
        } else if solid_stream {
            let tail = inspection
                .seven_tail
                .as_ref()
                .context("Missing 7z metadata tail")?;
            if let Some(parts) = volumes.as_mut() {
                let lengths: Vec<_> = volume_stamps.iter().map(PartStamp::length).collect();
                solid_segments = crate::solid::preflight(
                    &mut parts.reader()?,
                    &inspection.entries,
                    tail,
                    &lengths,
                )?;
            } else {
                solid_segments =
                    crate::solid::preflight(source, &inspection.entries, tail, &[original_bytes])?;
            }
            warnings.push("7z streaming uses verified LZMA2 dictionary resets at member boundaries. Other blocks use whole-block release. Physical source lengths are preserved.".into());
        } else if single_compressed {
            warnings.push("Experimental single compressed file release uses independently checksummed compression units. A single unit needs its entire decoded output before release. Keep the verified staging file and journal for resume.".into());
        } else if options.rar_split
            && let Some(cut) = &inspection.rar_cut
        {
            let parts = volumes.as_mut().context("Missing split RAR volumes")?;
            let lengths = volume_stamps
                .iter()
                .map(PartStamp::length)
                .collect::<Vec<_>>();
            for (index, entry) in inspection.entries.iter().enumerate() {
                let ranges = crate::streaming::split_stored_ranges(cut, entry, options.adaptive)?;
                if ranges
                    .iter()
                    .take(ranges.len().saturating_sub(1))
                    .try_fold(false, |found, range| {
                        let (start, end) = split_rar_hole(&lengths, range.clone())?;
                        Ok::<_, anyhow::Error>(found || start < end)
                    })?
                {
                    stream_chunks.insert(
                        index,
                        crate::streaming::index_split_stored(&mut parts.reader()?, entry, &ranges)?,
                    );
                }
            }
            if !stream_chunks.is_empty() {
                warnings.push("Large split Stored RAR members release aligned source ranges after each verified staging checkpoint. Keep the staging file and journal for resume. Consumed volumes are deleted after the completed member is published.".into());
            }
        } else if let Some(mib) = options.stream_chunk_mib {
            let usable = free_bytes.saturating_sub(options.reserve());
            // The execution handle denies writes and deletion on Windows. Limit
            // reuse to single-volume, unencrypted NTFS ZIPs on that handle.
            #[cfg(windows)]
            let deflate_source = (mode == Mode::MaxSpace
                && inspection.format == Format::Zip
                && inspection.encrypted == Some(false)
                && !inspection.split
                && volumes.is_none()
                && source_filesystem.name.eq_ignore_ascii_case("NTFS")
                && inspection.entries.iter().any(|entry| {
                    entry
                        .extent
                        .as_ref()
                        .is_some_and(|extent| extent.method == 8)
                }))
            .then(|| fsops::ntfs_id(source).ok())
            .flatten();
            #[cfg(not(windows))]
            let deflate_source: Option<NtfsPartId> = None;
            let prior = reviewed.filter(|report| {
                report
                    .deflate_review
                    .as_ref()
                    .is_some_and(|review| deflate_source.as_ref() == Some(&review.source))
            });
            let mut proofs = BTreeMap::new();
            for (index, entry) in inspection.entries.iter().enumerate() {
                if !entry.directory
                    && entry
                        .extent
                        .as_ref()
                        .is_some_and(|e| matches!(e.method, 0 | 8))
                {
                    let target = if options.adaptive {
                        16 * crate::streaming::MIB
                    } else if options.wait_for_space && mib == 0 {
                        64 * crate::streaming::MIB
                    } else {
                        crate::streaming::batch_target(mib, usable, entry.size)
                    };
                    if let Some(prior) = prior
                        && let Some(proof) = prior
                            .deflate_review
                            .as_ref()
                            .and_then(|review| review.proofs.get(&index))
                        && let Some(chunks) = prior.stream_chunks.get(&index)
                        && proof.matches(source, entry, target)?
                    {
                        profile::count("deflate_indexes_reused", 1);
                        stream_chunks.insert(index, chunks.clone());
                        continue;
                    }
                    let (chunks, proof) = crate::streaming::index_with_proof(
                        source,
                        entry,
                        target,
                        deflate_source.is_some() && reviewed.is_none(),
                    )?;
                    stream_chunks.insert(index, chunks);
                    if let Some(proof) = proof {
                        proofs.insert(index, proof);
                    }
                }
            }
            deflate_review = deflate_source
                .filter(|_| !proofs.is_empty())
                .map(|source| DeflateReview { source, proofs });
            warnings.push(
                "Streaming preflight verified the payloads and indexed restartable checkpoints."
                    .into(),
            );
        }
        let unit = fs.allocation_granularity().max(512);
        if mode == Mode::MaxSpace
            && inspection.format == Format::SevenZip
            && inspection.solid == Some(true)
        {
            largest_seven_block = seven_block_space(&inspection.entries, unit, options.reserve())?;
        }
        let index_bytes = if mode == Mode::MaxSpace {
            inspection
                .seven_tail
                .as_ref()
                .map_or(0, |t| t.bytes.len() as u64 * 4)
                + inspection
                    .rar_cut
                    .as_ref()
                    .map_or(0, arcsafe_formats::RarCut::journal_bytes)
                + inspection
                    .zip_aes
                    .as_ref()
                    .map_or(0, arcsafe_formats::ZipAesCut::journal_bytes)
        } else {
            0
        };
        let volume_budget = volume_stamps
            .iter()
            .map(PartStamp::journal_bytes)
            .sum::<u64>();
        let destination_budget =
            destinations
                .iter()
                .try_fold(0u64, |bytes, (_, destination)| {
                    bytes
                        .checked_add(match destination {
                            Destination::Rename(name) => name.len() as u64 * 6 + 64,
                            Destination::Replace { .. } => 180,
                            Destination::Skip => 32,
                        })
                        .context("Destination journal estimate overflow")
                })?;
        let journal_bytes = journal_budget(&inspection.entries, unit)?
            .checked_add(index_bytes)
            .and_then(|bytes| bytes.checked_add(volume_budget))
            .and_then(|bytes| bytes.checked_add(destination_budget))
            .and_then(|bytes| {
                bytes.checked_add(
                    solid_segments
                        .iter()
                        .map(|segment| {
                            1024 + segment.holes.len() as u64 * 512
                                + segment.hashes.len() as u64 * 100
                        })
                        .sum::<u64>(),
                )
            })
            .and_then(|bytes| {
                bytes.checked_add(
                    stream_chunks
                        .values()
                        .map(|chunks| chunks.len() as u64 * 1024)
                        .sum::<u64>(),
                )
            })
            .context("Journal estimate overflow")?;
        if !journal_filesystem.accepts_file(journal_bytes) {
            refusal = Some(Refusal::new(
                RefusalKind::FileSizeLimit,
                format!(
                    "Estimated journal size exceeds the maximum file size on {}",
                    journal_filesystem.name
                ),
            ));
        }
        let original_allocated = if mode == Mode::MaxSpace {
            if let Some(volumes) = &volumes {
                Some(volumes.allocation()?)
            } else {
                fsops::allocated_bytes(source)?
            }
        } else {
            None
        };
        let credit = mode == Mode::MaxSpace
            && source_filesystem.allocation_credit
            && original_allocated.is_some_and(|bytes| bytes >= original_bytes);
        #[cfg(windows)]
        let credit = credit
            && match &volumes {
                Some(parts) => parts.fully_allocated(unit)?,
                None => true,
            };
        let baseline = journal_bytes
            .checked_add(options.reserve())
            .context("Space estimate overflow")?;
        let lengths = volume_stamps
            .iter()
            .map(PartStamp::length)
            .collect::<Vec<_>>();
        let mut trace = Trace::new(
            free_bytes,
            options.reserve(),
            inspection
                .entries
                .len()
                .saturating_add(stream_chunks.values().map(Vec::len).sum::<usize>()),
        );
        trace.record(SpacePhase::Journal, baseline);
        let rar_stream = options.rar_split && !stream_chunks.is_empty();
        if mode == Mode::MaxSpace {
            use crate::ReleaseStrategy::*;
            let strategy = if options.encrypted_zip {
                AuthenticatedZip
            } else if compressed_tar {
                CompressedTarGroups
            } else if solid_stream {
                SolidStreaming
            } else if rar_stream {
                SplitRarStreaming
            } else if !stream_chunks.is_empty() {
                if inspection
                    .entries
                    .iter()
                    .enumerate()
                    .any(|(i, entry)| !entry.directory && !stream_chunks.contains_key(&i))
                {
                    HybridMemberStreaming
                } else {
                    MemberStreaming
                }
            } else if options.hole_punch {
                HolePunching
            } else if volumes.is_some() {
                SplitVolumes
            } else {
                ReverseTruncation
            };
            let mut parents = BTreeSet::new();
            let conventional_output_allocation =
                inspection.entries.iter().try_fold(0u64, |total, entry| {
                    total
                        .checked_add(allocation_unique(entry, unit, &mut parents)?)
                        .context("Conventional output allocation overflow")
                })?;
            budget = Some(crate::SpaceBudget {
                strategy,
                source_logical_bytes: original_bytes,
                source_allocated_bytes: original_allocated,
                output_logical_bytes: output_bytes,
                conventional_output_allocation,
                largest_write_unit: largest_write_unit(
                    &inspection.entries,
                    &stream_chunks,
                    &solid_segments,
                ),
                journal_bytes,
            });
        }
        let specialized =
            solid_stream || compressed_tar || options.stream_chunk_mib.is_some() || rar_stream;
        let mut measurement = estimate_parts(
            inspection.entries.iter().filter(included),
            mode,
            original_bytes,
            AllocationBudget {
                unit,
                baseline,
                credit: credit && !options.hole_punch,
            },
            &lengths,
            (!specialized).then_some(&mut trace),
        )?;
        if solid_stream || compressed_tar {
            let (peak, logical, expected) = solid_peak(
                &inspection.entries,
                &solid_segments,
                unit,
                baseline,
                credit,
                &mut trace,
            )?;
            measurement = (peak, logical);
            estimated_allocated_release = credit.then_some(expected);
        } else if rar_stream {
            measurement.0 = streaming_peak(
                &inspection.entries,
                &stream_chunks,
                unit,
                baseline,
                credit,
                &mut trace,
                Some(&lengths),
            )?
            .0;
        } else if options.hole_punch {
            // The original whole-member sparse profile keeps its conservative
            // full-output budget. Streaming uses the indexed batch boundaries.
            measurement.1 = inspection.entries.iter().try_fold(0u64, |sum, entry| {
                let (start, end) = hole_range(entry)?;
                sum.checked_add(end - start)
                    .context("Sparse release estimate overflow")
            })?;
            if options.stream_chunk_mib.is_some() {
                let (peak, expected_release) = streaming_peak(
                    &inspection.entries,
                    &stream_chunks,
                    unit,
                    baseline,
                    credit,
                    &mut trace,
                    None,
                )?;
                measurement.0 = peak;
                estimated_allocated_release = credit.then_some(expected_release);
                warnings.push("Streaming estimates credit conservative aligned release. Each batch checks actual available space before writing.".into());
            } else {
                warnings.push("Sparse release preserves archive length and zeroes only aligned published payload ranges. Free-space budgeting does not credit future holes.".into());
            }
        }
        peak_extra_bytes = Some(measurement.0);
        simulation = Some(trace.finish(measurement.0));
        estimated_reclaimed_bytes = measurement.1;
        if mode == Mode::MaxSpace {
            if measurement.1 == 0 || original_allocated == Some(0) {
                estimated_allocated_release = Some(0);
            } else if credit && !options.hole_punch {
                let remaining = rounded_retained(original_bytes - measurement.1, unit, &lengths)?;
                estimated_allocated_release =
                    original_allocated.map(|allocated| allocated.saturating_sub(remaining));
            }
        }
        if mode == Mode::MaxSpace
            && (!credit
                || (options.hole_punch && options.stream_chunk_mib.is_none() && !compressed_tar))
        {
            warnings.push("The estimate gives no credit for released blocks on this filesystem or allocation layout.".into());
        }
        if refusal.is_none() && free_bytes < measurement.0 {
            refusal = Some(Refusal::new(
                RefusalKind::OutputSpace {
                    available: free_bytes,
                    required: measurement.0,
                },
                format!(
                    "Insufficient free space: {} bytes available, {} estimated required",
                    free_bytes, measurement.0
                ),
            ));
        } else if refusal.is_none() && mode == Mode::Safe {
            let available = fs2::available_space(journal_parent)?;
            let required = journal_bytes
                .checked_add(options.extra_reserve_bytes)
                .context("Journal reservation overflow")?;
            if available < required {
                refusal = Some(Refusal::new(
                    RefusalKind::JournalSpace {
                        available,
                        required,
                    },
                    format!("Journal volume requires {required} bytes of free space"),
                ));
            }
        }
    }
    Ok(Preflight {
        inspection,
        source_filesystem,
        output_filesystem,
        archive,
        output,
        journal,
        mode,
        original_bytes,
        output_bytes,
        peak_extra_bytes,
        free_bytes,
        estimated_reclaimed_bytes,
        estimated_allocated_release,
        largest_seven_block,
        adaptive_estimate: None,
        budget,
        release_recommendation: None,
        speed_preference_available: false,
        smart: None,
        simulation,
        refusal_kind: refusal.as_ref().map(|refusal| refusal.kind),
        refusal: refusal.map(|refusal| refusal.to_string()),
        warnings,
        mtime,
        selection,
        volume_stamps,
        explicit_rar_parts: volumes.as_ref().is_some_and(|v| v.explicit_paths()),
        options,
        destinations,
        source_checks: None,
        stream_chunks,
        deflate_review,
        solid_segments,
    })
}

fn destinations_for(
    output: &Path,
    entries: &[Entry],
    selected: impl Fn(&&Entry) -> bool,
    policy: ExistingFiles,
    reserved: &BTreeSet<String>,
) -> Result<BTreeMap<usize, Destination>> {
    let mut dirs = BTreeSet::new();
    let mut names = BTreeSet::new();
    for entry in entries {
        let mut name = entry.path.as_str();
        loop {
            if !names.insert(path_key(name)) {
                break;
            }
            let Some((parent, _)) = name.rsplit_once('/') else {
                break;
            };
            name = parent;
        }
    }
    let mut actions = BTreeMap::new();
    for entry in entries
        .iter()
        .filter(selected)
        .filter(|entry| !entry.path.is_empty())
    {
        let mut path = output.to_owned();
        let mut components = entry.path.split('/').peekable();
        while let Some(component) = components.next() {
            path.push(component);
            let directory = components.peek().is_some() || entry.directory;
            if directory && !dirs.insert(path.clone()) {
                continue;
            }
            let Some(meta) = fsops::metadata(&path)? else {
                continue;
            };
            if directory && meta.is_dir() {
                continue;
            }
            ensure!(
                !directory && meta.is_file() && !reserved.contains(&path_key(&entry.path)),
                "An archive member conflicts with an existing path: {}",
                path.display()
            );
            let action = match policy {
                ExistingFiles::Refuse => bail!(
                    "An archive member conflicts with an existing path: {}",
                    path.display()
                ),
                ExistingFiles::Skip => Destination::Skip,
                ExistingFiles::Replace => {
                    let mut file = fsops::volume(&path)?;
                    fsops::single_link(&file)?;
                    let (hash, size) = arcsafe_formats::hash_reader(&mut file)?;
                    ensure!(
                        size == meta.len(),
                        "Existing file changed during preflight: {}",
                        path.display()
                    );
                    Destination::Replace { size, hash }
                }
                ExistingFiles::KeepBoth => Destination::Rename(numbered_destination(
                    output,
                    &entry.path,
                    &mut names,
                    reserved,
                )?),
            };
            actions.insert(entry.ordinal, action);
        }
    }
    Ok(actions)
}

fn numbered_destination(
    output: &Path,
    name: &str,
    names: &mut BTreeSet<String>,
    reserved: &BTreeSet<String>,
) -> Result<String> {
    let (parent, leaf) = name
        .rsplit_once('/')
        .map_or(("", name), |(parent, leaf)| (parent, leaf));
    let (stem, extension) = leaf
        .rfind('.')
        .filter(|&index| index > 0)
        .map_or((leaf, ""), |index| leaf.split_at(index));
    for number in 2..=100_000 {
        let leaf = format!("{stem} ({number}){extension}");
        let candidate = if parent.is_empty() {
            leaf
        } else {
            format!("{parent}/{leaf}")
        };
        normalized_name(&candidate, false)?;
        let key = path_key(&candidate);
        if !names.contains(&key)
            && !reserved.contains(&key)
            && fsops::metadata(&output.join(&candidate))?.is_none()
        {
            names.insert(key);
            return Ok(candidate);
        }
    }
    bail!("No unused name for {name:?}")
}

pub(crate) fn path_key(path: &str) -> String {
    path.to_uppercase().to_lowercase().nfc().collect()
}

pub(crate) fn order(entries: &mut [Entry], mode: Mode) -> Result<()> {
    if mode == Mode::MaxSpace {
        entries.sort_by_key(|e| {
            (
                e.extent.is_some(),
                std::cmp::Reverse(e.extent.as_ref().map(|x| x.header)),
            )
        });
    }
    Ok(())
}

pub(crate) fn journal_budget(entries: &[Entry], unit: u64) -> Result<u64> {
    let names: u64 = entries.iter().map(|e| e.path.len() as u64).sum();
    let bytes = names
        .checked_mul(7)
        .and_then(|n| n.checked_add(4096 + entries.len() as u64 * 1400))
        .context("Journal size overflow")?;
    round_up(bytes, unit)
}

fn allocation_unique(entry: &Entry, unit: u64, parents: &mut BTreeSet<String>) -> Result<u64> {
    let mut extra = 0u64;
    for (index, _) in entry.path.match_indices('/') {
        if parents.insert(entry.path[..index].to_owned()) {
            extra += 1;
        }
    }
    round_up(entry.size, unit)?
        .checked_add(
            unit.checked_mul(FILE_OVERHEAD_BLOCKS + 1 + extra)
                .context("Output allocation overflow")?,
        )
        .context("Output allocation overflow")
}

pub(crate) fn allocation_for<'a>(
    entries: impl IntoIterator<Item = &'a Entry>,
    unit: u64,
    reserve: u64,
) -> Result<u64> {
    let mut parents = BTreeSet::new();
    entries.into_iter().try_fold(reserve, |total, entry| {
        total
            .checked_add(allocation_unique(entry, unit, &mut parents)?)
            .context("Output allocation overflow")
    })
}

fn seven_block_space(
    entries: &[Entry],
    unit: u64,
    reserve: u64,
) -> Result<Option<SevenBlockSpace>> {
    let mut largest: Option<SevenBlockSpace> = None;
    for group in entries.chunk_by(same_seven_block).filter(|group| {
        group[0]
            .extent
            .as_ref()
            .is_some_and(|extent| extent.method == 7)
    }) {
        let required_bytes = allocation_for(group, unit, reserve)?;
        if largest.is_none_or(|largest| required_bytes > largest.required_bytes) {
            let unpacked_bytes = group
                .iter()
                .try_fold(0u64, |total, entry| total.checked_add(entry.size))
                .context("7z block output size overflow")?;
            largest = Some(SevenBlockSpace {
                unpacked_bytes,
                required_bytes,
            });
        }
    }
    Ok(largest)
}

struct AllocationBudget {
    unit: u64,
    baseline: u64,
    credit: bool,
}

fn rounded_retained(mut remaining: u64, unit: u64, parts: &[u64]) -> Result<u64> {
    if parts.is_empty() {
        return round_up(remaining, unit);
    }
    let mut total = 0u64;
    for &part in parts {
        let retained = remaining.min(part);
        total = total
            .checked_add(round_up(retained, unit)?)
            .context("Split allocation overflow")?;
        remaining -= retained;
    }
    ensure!(remaining == 0, "Retained bytes exceed volume set");
    Ok(total)
}

fn estimate_parts<'a>(
    entries: impl IntoIterator<Item = &'a Entry>,
    mode: Mode,
    original: u64,
    AllocationBudget {
        unit,
        baseline,
        credit,
    }: AllocationBudget,
    parts: &[u64],
    mut trace: Option<&mut Trace>,
) -> Result<(u64, u64)> {
    let mut allocated = baseline;
    let mut peak = baseline;
    let mut remaining = original;
    let mut reclaimed = 0;
    let mut entries = entries.into_iter().peekable();
    let mut parents = BTreeSet::new();
    let original_blocks = rounded_retained(original, unit, parts)?;
    while let Some(entry) = entries.next() {
        allocated = allocated
            .checked_add(allocation_unique(entry, unit, &mut parents)?)
            .context("Output allocation overflow")?;
        peak = peak.max(allocated.saturating_sub(reclaimed));
        if let Some(trace) = trace.as_deref_mut() {
            trace.record(
                SpacePhase::Write,
                i128::from(allocated) - i128::from(reclaimed),
            );
        }
        if mode == Mode::MaxSpace
            && let Some(extent) = cut_extent(entry, entries.peek().copied())
        {
            let next = extent.header;
            ensure!(next < remaining, "Duplicate or unordered cut boundaries");
            remaining = next;
            if credit {
                let after =
                    original_blocks.saturating_sub(rounded_retained(remaining, unit, parts)?);
                if after > reclaimed
                    && let Some(trace) = trace.as_deref_mut()
                {
                    trace.record(
                        SpacePhase::Release,
                        i128::from(allocated) - i128::from(after),
                    );
                }
                reclaimed = after;
            }
        }
    }
    let logical = original - remaining;
    Ok((peak, logical))
}

fn round_up(value: u64, unit: u64) -> Result<u64> {
    value
        .div_ceil(unit)
        .checked_mul(unit)
        .context("Block rounding overflow")
}

pub(crate) fn normalized_name(path: &str, directory: bool) -> Result<String> {
    let path = if directory {
        path.trim_end_matches('/')
    } else {
        path
    };
    if directory && path == "." {
        return Ok(String::new());
    }
    let path = path.strip_prefix("./").unwrap_or(path);
    ensure!(
        !path.is_empty() && path.len() <= arcsafe_formats::MAX_NAME,
        "Empty or oversized archive path"
    );
    for (depth, part) in path.split('/').enumerate() {
        ensure!(
            depth < 64 && !part.is_empty() && part != "." && part != "..",
            "Unsafe archive path {path:?}"
        );
        let component_length = if cfg!(windows) {
            part.encode_utf16().count()
        } else {
            part.len()
        };
        ensure!(
            component_length <= 255
                && !part.ends_with([' ', '.'])
                && !part.chars().any(|c| c.is_control()
                    || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
                    || matches!(c, '\\' | ':' | '<' | '>' | '|' | '?' | '*' | '"')),
            "Nonportable archive path {path:?}"
        );
        let lower = part.to_lowercase();
        let base = lower.split('.').next().unwrap_or_default();
        let numbered = base
            .strip_prefix("com")
            .or_else(|| base.strip_prefix("lpt"))
            .is_some_and(|n| {
                n.len() == 1 && n.as_bytes()[0].is_ascii_digit() || matches!(n, "¹" | "²" | "³")
            });
        ensure!(
            !lower.starts_with(".arcsafe-")
                && !numbered
                && !matches!(
                    base.trim_end(),
                    "con" | "prn" | "aux" | "nul" | "conin$" | "conout$"
                ),
            "Reserved archive path {path:?}"
        );
    }
    Ok(path.to_owned())
}

pub(crate) fn normalize_entries(entries: &mut [Entry]) -> Result<()> {
    #[derive(PartialEq)]
    enum Kind {
        Implicit,
        Directory,
        File,
    }
    let mut names = BTreeMap::<String, (String, Kind)>::new();
    ensure!(
        entries.len() <= arcsafe_formats::MAX_ENTRIES
            && entries.iter().map(|e| e.path.len() as u64).sum::<u64>() <= 16 * 1024 * 1024,
        "Archive names exceed the index budget"
    );
    for entry in entries {
        let name = normalized_name(&entry.path, entry.directory)?;
        let parts: Vec<_> = name.split('/').collect();
        for end in 1..=parts.len() {
            let prefix = parts[..end].join("/");
            let key = path_key(&prefix);
            let kind = if end != parts.len() {
                Kind::Implicit
            } else if entry.directory {
                Kind::Directory
            } else {
                Kind::File
            };
            match names.entry(key) {
                std::collections::btree_map::Entry::Vacant(slot) => {
                    slot.insert((prefix, kind));
                }
                std::collections::btree_map::Entry::Occupied(mut slot) => {
                    let (old, old_kind) = slot.get_mut();
                    ensure!(
                        *old == prefix
                            && *old_kind != Kind::File
                            && kind != Kind::File
                            && (*old_kind != Kind::Directory || kind != Kind::Directory),
                        "Duplicate, case collision or file/directory conflict at {prefix:?}"
                    );
                    if kind == Kind::Directory {
                        *old_kind = kind;
                    }
                }
            }
        }
        entry.path = name;
    }
    Ok(())
}

pub(crate) fn prepare(
    source: &mut File,
    volumes: Option<&mut Volumes>,
    report: Preflight,
) -> Result<Plan> {
    let _timing = profile::span(Stage::Prepare);
    let meta = source.metadata()?;
    ensure!(
        volumes
            .as_ref()
            .map_or(meta.len(), |volumes| volumes.bytes())
            == report.original_bytes,
        "Archive length changed during planning"
    );
    let mtime = meta.modified()?;
    ensure!(
        mtime == report.mtime,
        "Archive was modified after preflight"
    );
    let mut ends = cut_ends(
        &report.inspection.entries,
        report.mode,
        report.original_bytes,
    )
    .collect::<Vec<_>>();
    let solid_stream =
        report.options.stream_chunk_mib.is_some() && report.inspection.format == Format::SevenZip;
    if solid_stream || (report.options.hole_punch && report.inspection.format.compressed_tar()) {
        add_solid_boundaries(&report.solid_segments, &mut ends);
    } else if report.options.hole_punch {
        add_hole_boundaries(&report.inspection.entries, &report.stream_chunks, &mut ends)?;
    } else if report.options.rar_split {
        let lengths = report
            .volume_stamps
            .iter()
            .map(PartStamp::length)
            .collect::<Vec<_>>();
        add_split_rar_boundaries(&lengths, &report.stream_chunks, &mut ends)?;
    }
    let mut split_cut_ids = None;
    let mut split_allocation = None;
    let (fingerprint, extents, manifest) = match volumes {
        Some(volumes) => {
            ensure!(
                volumes.stamps() == report.volume_stamps,
                "Invalid split archive extraction plan"
            );
            let manifest = profile::measure(Stage::SourceFingerprint, || volumes.fingerprint())?;
            if report.mode == Mode::MaxSpace {
                ensure!(volumes.cut_candidate(), cut_disabled());
                split_cut_ids = Some(volumes.ids()?);
                split_allocation = Some(volumes.allocation()?);
                ends.extend(manifest.part_ends());
                ends.sort_unstable();
                ends.dedup();
                let (hash, extents) = fingerprint(&mut volumes.reader()?, ends)?;
                (hash, extents, Some(manifest))
            } else {
                (String::new(), Vec::new(), Some(manifest))
            }
        }
        None => {
            let (digest, extents) = fingerprint(source, ends)?;
            (digest, extents, None)
        }
    };
    ensure!(
        mtime == source.metadata()?.modified()? && meta.len() == source.metadata()?.len(),
        "Archive changed during preflight fingerprinting"
    );
    let space_estimate = (report.mode == Mode::MaxSpace).then(|| report.space_estimate());
    let selection = report
        .selection
        .filter(|selection| selection.ordinals.len() != report.inspection.entries.len());
    Ok(Plan {
        id: uuid::Uuid::new_v4(),
        archive: report.archive,
        output: report.output,
        journal: report.journal,
        mode: report.mode,
        options: report.options,
        format: report.inspection.format,
        encrypted: report.inspection.encrypted == Some(true),
        entries: report.inspection.entries,
        selection: selection.map(|selection| selection.ordinals),
        destinations: report.destinations,
        original: report.original_bytes,
        volumes: manifest,
        delete_consumed_split: split_cut_ids.is_some() && !solid_stream,
        split_cut_ids,
        original_allocated: if split_allocation.is_some() {
            split_allocation
        } else if !report.volume_stamps.is_empty() || (cfg!(windows) && report.mode == Mode::Safe) {
            None
        } else {
            fsops::allocated_bytes(source)?
        },
        space_estimate,
        ntfs_source: {
            #[cfg(windows)]
            {
                if report.mode == Mode::MaxSpace
                    && report.source_filesystem.name.eq_ignore_ascii_case("NTFS")
                {
                    Some(fsops::ntfs_id(source)?)
                } else {
                    None
                }
            }
            #[cfg(not(windows))]
            {
                None
            }
        },
        windows_source: {
            #[cfg(windows)]
            {
                if report.mode == Mode::MaxSpace
                    && !report.source_filesystem.name.eq_ignore_ascii_case("NTFS")
                {
                    Some(fsops::windows_release_id(source)?)
                } else {
                    None
                }
            }
            #[cfg(not(windows))]
            {
                None
            }
        },
        mtime,
        fingerprint,
        extents,
        stream_chunks: report.stream_chunks,
        solid_segments: report.solid_segments,
        warnings: report.warnings,
        seven_tail: if report.mode == Mode::MaxSpace {
            report.inspection.seven_tail
        } else {
            None
        },
        rar_cut: if report.mode == Mode::MaxSpace {
            report.inspection.rar_cut
        } else {
            None
        },
        zip_aes: if report.mode == Mode::MaxSpace && report.options.encrypted_zip {
            report.inspection.zip_aes
        } else {
            None
        },
    })
}

fn fingerprint(
    file: &mut (impl Read + Seek),
    ends: impl IntoIterator<Item = u64>,
) -> Result<(String, Vec<Fingerprint>)> {
    let mut timing = profile::span(Stage::SourceFingerprint);
    file.rewind()?;
    let mut overall = blake3::Hasher::new();
    let mut result = Vec::new();
    let mut prev = 0;
    let mut buffer = vec![0u8; 128 * 1024];
    for end in ends {
        let mut left = end.checked_sub(prev).context("Invalid fingerprint range")?;
        let mut hash = blake3::Hasher::new();
        while left > 0 {
            let n = left.min(buffer.len() as u64) as usize;
            file.read_exact(&mut buffer[..n])?;
            hash.update(&buffer[..n]);
            overall.update(&buffer[..n]);
            left -= n as u64;
        }
        result.push(Fingerprint {
            end,
            hash: hash.finalize().to_hex().to_string(),
        });
        prev = end;
    }
    timing.add_bytes(prev);
    Ok((overall.finalize().to_hex().to_string(), result))
}

fn cut_ends(entries: &[Entry], mode: Mode, original: u64) -> impl Iterator<Item = u64> + '_ {
    entries
        .iter()
        .enumerate()
        .rev()
        .filter_map(|(index, entry)| cut_extent(entry, entries.get(index + 1)).map(|x| x.header))
        .filter(move |&end| mode == Mode::MaxSpace && end != 0)
        .chain(std::iter::once(original))
}

// A MiB is a multiple of the NTFS sparse allocation unit even with 64 KiB
// clusters. Restrict reclamation to the interior of each independently proved payload.
pub(crate) const HOLE_ALIGNMENT: u64 = 1024 * 1024;

fn candidate_zip_layout(
    format: Format,
    entries: &[Entry],
    encrypted: bool,
    split: bool,
    options: ExtractionOptions,
) -> bool {
    format == Format::Zip
        && !encrypted
        && !split
        && !options.hole_punch
        && !options.encrypted_zip
        && !options.adaptive
        && !options.rar_split
        && entries.iter().all(|entry| {
            !entry.directory
                && entry
                    .extent
                    .as_ref()
                    .is_some_and(|extent| matches!(extent.method, 0 | 8))
        })
}

fn hole_eligible(format: Format, entries: &[Entry], stream: bool) -> bool {
    if let Some(method) = format.single_method() {
        return stream
            && entries.len() == 1
            && entries[0].extent.as_ref().is_some_and(|extent| {
                extent.method == method
                    && extent.header == 0
                    && extent.data == 0
                    && !entries[0].directory
                    && matches!(entries[0].check, Check::Blake3(_))
            });
    }
    matches!(format, Format::Zip | Format::Tar | Format::Rar)
        && entries.iter().all(|entry| {
            entry.extent.as_ref().is_some_and(|extent| {
                (extent.method == 0 && extent.packed == entry.size)
                    || (stream
                        && !entry.directory
                        && matches!(entry.check, Check::Crc32(_))
                        && ((format == Format::Zip
                            && extent.method != 0
                            && arcsafe_formats::zip_cut_method(extent.method))
                            || (format == Format::Rar
                                && extent.method == arcsafe_formats::RAR_MEMBER_METHOD)))
            })
        })
}

pub(crate) fn hole_range(entry: &Entry) -> Result<(u64, u64)> {
    let extent = entry
        .extent
        .as_ref()
        .context("Missing sparse payload extent")?;
    let end = extent
        .data
        .checked_add(extent.packed)
        .context("Sparse payload overflow")?;
    let start = round_up(extent.data, HOLE_ALIGNMENT)?;
    let end = end / HOLE_ALIGNMENT * HOLE_ALIGNMENT;
    if start >= end {
        Ok((extent.data, extent.data))
    } else {
        Ok((start, end))
    }
}

pub(crate) fn chunk_hole(
    entry: &Entry,
    chunks: &[crate::streaming::Chunk],
    index: usize,
) -> Result<(u64, u64)> {
    let (first, last) = hole_range(entry)?;
    let extent = entry.extent.as_ref().context("Missing stream extent")?;
    let boundary = |chunk: &crate::streaming::Chunk| -> Result<u64> {
        let retained = extent
            .data
            .checked_add(chunk.input)
            .and_then(|v| v.checked_sub(u64::from(chunk.bits != 0)))
            .context("Invalid stream boundary")?;
        Ok((retained / HOLE_ALIGNMENT * HOLE_ALIGNMENT).clamp(first, last))
    };
    Ok((
        if index == 0 {
            first
        } else {
            boundary(&chunks[index - 1])?
        },
        boundary(&chunks[index])?,
    ))
}

fn split_rar_hole(lengths: &[u64], range: std::ops::Range<u64>) -> Result<(u64, u64)> {
    let mut base = 0;
    for &length in lengths {
        let limit = base + length;
        if range.start >= base && range.start < range.end && range.end <= limit {
            let start = round_up(range.start - base, HOLE_ALIGNMENT)? + base;
            let end = (range.end - base) / HOLE_ALIGNMENT * HOLE_ALIGNMENT + base;
            return Ok(if start < end {
                (start, end)
            } else {
                (range.start, range.start)
            });
        }
        base = limit;
    }
    bail!("Stored RAR checkpoint spans physical volumes")
}

fn add_split_rar_boundaries(
    lengths: &[u64],
    streams: &BTreeMap<usize, Vec<crate::streaming::Chunk>>,
    ends: &mut Vec<u64>,
) -> Result<()> {
    for chunks in streams.values() {
        for i in 0..chunks.len() - 1 {
            let (start, end) =
                split_rar_hole(lengths, crate::streaming::split_chunk_range(chunks, i)?)?;
            if start < end {
                ends.extend([start, end]);
            }
        }
    }
    Ok(())
}

fn add_hole_boundaries(
    entries: &[Entry],
    streams: &BTreeMap<usize, Vec<crate::streaming::Chunk>>,
    ends: &mut Vec<u64>,
) -> Result<()> {
    for (index, entry) in entries.iter().enumerate() {
        if let Some(chunks) = streams.get(&index) {
            for i in 0..chunks.len() {
                let (start, end) = chunk_hole(entry, chunks, i)?;
                if start < end {
                    ends.extend([start, end]);
                }
            }
        } else {
            let (start, end) = hole_range(entry)?;
            if start < end {
                ends.extend([start, end]);
            }
        }
    }
    // A compressed file can release a range beginning at offset zero.
    // Zero is the implicit first boundary, not a zero-length fingerprint.
    ends.retain(|&end| end != 0);
    ends.sort_unstable();
    ends.dedup();
    Ok(())
}

fn largest_write_unit(
    entries: &[Entry],
    streams: &BTreeMap<usize, Vec<crate::streaming::Chunk>>,
    segments: &[crate::solid::Segment],
) -> u64 {
    let mut largest = 0;
    let mut index = 0;
    let mut segments = segments.iter().peekable();
    while index < entries.len() {
        if segments
            .peek()
            .is_some_and(|segment| segment.first == index)
        {
            let segment = segments.next().unwrap();
            largest = largest.max(
                entries[index..segment.last]
                    .iter()
                    .map(|entry| entry.size)
                    .sum(),
            );
            index = segment.last;
        } else if let Some(chunks) = streams.get(&index) {
            let mut previous = 0;
            for chunk in chunks {
                largest = largest.max(chunk.output - previous);
                previous = chunk.output;
            }
            index += 1;
        } else {
            let start = index;
            index += 1;
            while index < entries.len() && same_seven_block(&entries[index - 1], &entries[index]) {
                index += 1;
            }
            largest = largest.max(entries[start..index].iter().map(|entry| entry.size).sum());
        }
    }
    largest
}

// Charge for an allocation unit at each unaligned end, and one unit even
// for aligned ranges. The estimate takes credit only for fully allocated sources.
fn sparse_credit(bytes: u64, unit: u64) -> u64 {
    let alignment = unit.max(64 * 1024);
    let loss = if HOLE_ALIGNMENT.is_multiple_of(alignment) {
        alignment
    } else {
        alignment * 2
    };
    bytes.saturating_sub(loss)
}

fn streaming_peak(
    entries: &[Entry],
    streams: &BTreeMap<usize, Vec<crate::streaming::Chunk>>,
    unit: u64,
    baseline: u64,
    credit: bool,
    trace: &mut Trace,
    split_lengths: Option<&[u64]>,
) -> Result<(u64, u64)> {
    let mut used = baseline;
    let mut peak = baseline;
    let mut released = 0u64;
    let mut parents = BTreeSet::new();
    let mut retained = split_lengths.map(|lengths| lengths.iter().sum());
    for (index, entry) in entries.iter().enumerate() {
        let split_release = match (credit, split_lengths, retained.as_mut()) {
            (true, Some(lengths), Some(before)) => {
                let end = entry
                    .extent
                    .as_ref()
                    .context("Missing RAR cut extent")?
                    .header;
                let amount = rounded_retained(*before, unit, lengths)?
                    - rounded_retained(end, unit, lengths)?;
                *before = end;
                amount
            }
            _ => 0,
        };
        let Some(chunks) = streams.get(&index) else {
            used = used
                .checked_add(allocation_unique(entry, unit, &mut parents)?)
                .context("Space estimate overflow")?;
            peak = peak.max(used);
            trace.record(SpacePhase::Write, used);
            let amount = if credit && split_lengths.is_none() {
                let (start, end) = hole_range(entry)?;
                sparse_credit(end - start, unit)
            } else {
                split_release
            };
            if amount > 0 {
                used = used.saturating_sub(amount);
                released = released
                    .checked_add(amount)
                    .context("Streaming release estimate overflow")?;
                trace.record(SpacePhase::Release, used);
            }
            continue;
        };
        used = used
            .checked_add(
                allocation_unique(entry, unit, &mut parents)? - round_up(entry.size, unit)?,
            )
            .context("Space estimate overflow")?;
        let mut prior = 0;
        let mut member_release = 0;
        for (i, chunk) in chunks.iter().enumerate() {
            used = used
                .checked_add(round_up(chunk.output, unit)? - round_up(prior, unit)?)
                .context("Space estimate overflow")?;
            peak = peak.max(used);
            trace.record(SpacePhase::Write, used);
            if credit {
                let current = if let Some(lengths) = split_lengths {
                    if i + 1 == chunks.len() {
                        split_release.saturating_sub(member_release)
                    } else {
                        let (start, end) = split_rar_hole(
                            lengths,
                            crate::streaming::split_chunk_range(chunks, i)?,
                        )?;
                        sparse_credit(end - start, unit)
                    }
                } else {
                    let (start, end) = chunk_hole(entry, chunks, i)?;
                    sparse_credit(end - start, unit)
                };
                member_release += current;
                used = used.saturating_sub(current);
                released = released
                    .checked_add(current)
                    .context("Streaming release estimate overflow")?;
                if current > 0 {
                    trace.record(SpacePhase::Release, used);
                }
            }
            prior = chunk.output;
        }
    }
    Ok((peak, released))
}

fn add_solid_boundaries(segments: &[crate::solid::Segment], ends: &mut Vec<u64>) {
    ends.extend(
        segments
            .iter()
            .flat_map(|segment| segment.holes.iter().flat_map(|&(start, end)| [start, end]))
            .filter(|&end| end != 0),
    );
    ends.sort_unstable();
    ends.dedup();
}

fn solid_peak(
    entries: &[Entry],
    segments: &[crate::solid::Segment],
    unit: u64,
    baseline: u64,
    credit: bool,
    trace: &mut Trace,
) -> Result<(u64, u64, u64)> {
    let mut parents = BTreeSet::new();
    let mut used = baseline;
    let before_first = segments
        .first()
        .map_or(entries.len(), |segment| segment.first);
    for entry in entries.iter().take(before_first) {
        used = used
            .checked_add(allocation_unique(entry, unit, &mut parents)?)
            .context("Space estimate overflow")?;
    }
    if before_first > 0 {
        trace.record(SpacePhase::Write, used);
    }
    let mut peak = used;
    let mut logical = 0u64;
    let mut released = 0u64;
    for segment in segments {
        for entry in &entries[segment.first..segment.last] {
            used = used
                .checked_add(allocation_unique(entry, unit, &mut parents)?)
                .context("Space estimate overflow")?;
        }
        peak = peak.max(used);
        trace.record(SpacePhase::Write, used);
        let before_release = used;
        for &(start, end) in &segment.holes {
            logical = logical
                .checked_add(end - start)
                .context("Solid release estimate overflow")?;
            if credit {
                let amount = sparse_credit(end - start, unit);
                released = released
                    .checked_add(amount)
                    .context("Solid release estimate overflow")?;
                used = used.saturating_sub(amount);
            }
        }
        if used < before_release {
            trace.record(SpacePhase::Release, used);
        }
    }
    Ok((peak, logical, released))
}

pub(crate) fn verify_zero_range(
    source: &mut (impl Read + Seek),
    start: u64,
    end: u64,
) -> Result<()> {
    let mut timing = profile::span(Stage::VerifySource);
    source.seek(SeekFrom::Start(start))?;
    let mut buffer = vec![0u8; 128 * 1024];
    static ZERO_BLOCK: [u8; 128 * 1024] = [0; 128 * 1024];
    let mut left = end.checked_sub(start).context("Invalid sparse range")?;
    while left > 0 {
        let n = left.min(buffer.len() as u64) as usize;
        source.read_exact(&mut buffer[..n])?;
        timing.add_bytes(n as u64);
        ensure!(
            buffer[..n] == ZERO_BLOCK[..n],
            "Released sparse range contains data"
        );
        left -= n as u64;
    }
    Ok(())
}

fn same_seven_block(entry: &Entry, next: &Entry) -> bool {
    entry
        .extent
        .as_ref()
        .is_some_and(|extent| extent.method == 7 && next.extent.as_ref() == Some(extent))
}

#[cfg(windows)]
pub(crate) fn windows_cut_format(format: Format, has_seven_tail: bool) -> bool {
    match format {
        Format::Zip => true,
        Format::SevenZip => cfg!(feature = "windows-ntfs-seven-zip") && has_seven_tail,
        Format::Tar => cfg!(feature = "windows-ntfs-tar"),
        Format::Ar => cfg!(feature = "windows-ntfs"),
        Format::Rar => cfg!(feature = "windows-ntfs-rar"),
        f => (f.compressed_tar() || f.single_compressed()) && cfg!(feature = "windows-ntfs"),
    }
}

fn cut_extent<'a>(entry: &'a Entry, next: Option<&Entry>) -> Option<&'a Extent> {
    entry
        .extent
        .as_ref()
        .filter(|_| !next.is_some_and(|next| same_seven_block(entry, next)))
}

impl Plan {
    pub(crate) fn split_rar_stream(&self) -> bool {
        self.options.rar_split && !self.stream_chunks.is_empty()
    }

    pub(crate) fn stream_hole(&self, index: usize, chunk: usize) -> Result<(u64, u64)> {
        let chunks = &self.stream_chunks[&index];
        if self.split_rar_stream() {
            let lengths = self
                .volumes
                .as_ref()
                .context("Missing RAR manifest")?
                .lengths();
            split_rar_hole(
                &lengths,
                crate::streaming::split_chunk_range(chunks, chunk)?,
            )
        } else {
            chunk_hole(&self.entries[index], chunks, chunk)
        }
    }

    pub(crate) fn solid_stream(&self) -> bool {
        self.format == Format::SevenZip && self.options.stream_chunk_mib.is_some()
    }
    pub(crate) fn compressed_tar_sparse(&self) -> bool {
        self.mode == Mode::MaxSpace && self.options.hole_punch && self.format.compressed_tar()
    }
    pub(crate) fn grouped_sparse(&self) -> bool {
        self.solid_stream() || self.compressed_tar_sparse()
    }
    pub(crate) fn release_range(&self, index: usize) -> Result<(u64, u64)> {
        if let Some(chunks) = self.stream_chunks.get(&index) {
            chunk_hole(&self.entries[index], chunks, chunks.len() - 1)
        } else {
            hole_range(&self.entries[index])
        }
    }
    pub fn cut_extent(&self, index: usize) -> Option<&Extent> {
        cut_extent(self.entries.get(index)?, self.entries.get(index + 1))
    }

    pub fn solid_seven(&self) -> bool {
        self.mode == Mode::MaxSpace
            && self
                .entries
                .windows(2)
                .any(|pair| same_seven_block(&pair[0], &pair[1]))
    }

    pub fn seven_group(&self, index: usize) -> std::ops::Range<usize> {
        let member = &self.entries[index];
        let prior = self.entries[..index]
            .iter()
            .rev()
            .take_while(|entry| same_seven_block(member, entry))
            .count();
        let following = self.entries[index + 1..]
            .iter()
            .take_while(|entry| same_seven_block(member, entry))
            .count();
        index - prior..index + 1 + following
    }

    pub fn includes(&self, index: usize) -> bool {
        self.selection
            .as_ref()
            .is_none_or(|selection| selection.contains(&index))
            && self.destinations.get(&index) != Some(&Destination::Skip)
    }

    pub fn entry_count(&self) -> usize {
        self.selection
            .as_ref()
            .map_or(self.entries.len(), BTreeSet::len)
            - self
                .destinations
                .values()
                .filter(|action| **action == Destination::Skip)
                .count()
    }

    fn validate_destinations(&self) -> Result<()> {
        if self.destinations.is_empty() {
            return Ok(());
        }
        let mut entries = self.entries.clone();
        for (&index, action) in &self.destinations {
            let entry = entries
                .get_mut(index)
                .context("Unknown destination entry")?;
            ensure!(
                entry.ordinal == index
                    && !entry.directory
                    && self
                        .selection
                        .as_ref()
                        .is_none_or(|selection| selection.contains(&index)),
                "Invalid destination entry"
            );
            match (self.options.existing_files, action) {
                (ExistingFiles::Skip, Destination::Skip) => {}
                (ExistingFiles::Replace, Destination::Replace { hash, .. }) => {
                    blake3::Hash::from_hex(hash).context("Invalid replacement fingerprint")?;
                }
                (ExistingFiles::KeepBoth, Destination::Rename(name)) => {
                    ensure!(
                        Path::new(name).parent() == Path::new(&entry.path).parent()
                            && normalized_name(name, false)? == *name,
                        "Invalid alternate destination name"
                    );
                    entry.path.clone_from(name);
                }
                _ => bail!("Destination does not match its existing-file policy"),
            }
        }
        if let Some(root) = entries.iter_mut().find(|entry| entry.path.is_empty()) {
            root.path = ".".into();
        }
        normalize_entries(&mut entries)
    }

    pub fn validate(&self) -> Result<()> {
        self.options.validate(self.mode)?;
        if let Some(id) = &self.windows_source {
            ensure!(
                fsops::candidate_filesystem(&id.filesystem)
                    && self.ntfs_source.is_none()
                    && self.mode == Mode::MaxSpace
                    && candidate_zip_layout(
                        self.format,
                        &self.entries,
                        self.encrypted,
                        self.volumes.is_some(),
                        self.options
                    ),
                "Unsupported Windows filesystem release journal"
            );
        }
        if let Some(method) = self.format.single_method() {
            ensure!(
                self.volumes.is_none()
                    && self.entries.len() == 1
                    && self.entries[0].ordinal == 0
                    && !self.entries[0].directory
                    && matches!(&self.entries[0].check, Check::Blake3(hash) if blake3::Hash::from_hex(hash).is_ok())
                    && self.entries[0]
                        .extent
                        .as_ref()
                        .is_some_and(|extent| extent.method == method
                            && extent.header == 0
                            && extent.data == 0
                            && extent.packed == self.original)
                    && !self.encrypted
                    && (self.mode == Mode::Safe
                        || (self.options.hole_punch && self.options.stream_chunk_mib.is_some())),
                "Invalid single compressed file plan"
            );
        }
        ensure!(
            !self.encrypted || self.mode == Mode::Safe || self.zip_aes.is_some(),
            "Encrypted Max-Space requires authenticated ZIP AES framing"
        );
        if let Some(cut) = &self.zip_aes {
            ensure!(
                self.encrypted
                    && self.options.encrypted_zip
                    && self.mode == Mode::MaxSpace
                    && self.format == Format::Zip,
                "Invalid ZIP AES cut journal"
            );
            cut.validate(&self.entries)?;
        }
        ensure!(
            !self.options.encrypted_zip || self.zip_aes.is_some(),
            "Missing ZIP AES cut framing"
        );
        ensure!(
            !self.options.hole_punch
                || (self.grouped_sparse() && self.ntfs_source.is_some())
                || (self.volumes.is_none()
                    && self.ntfs_source.is_some()
                    && hole_eligible(
                        self.format,
                        &self.entries,
                        self.options.stream_chunk_mib.is_some()
                    )),
            "Invalid sparse archive journal"
        );
        if self.compressed_tar_sparse() {
            ensure!(
                self.volumes.is_none()
                    && self.seven_tail.is_none()
                    && !self.delete_consumed_split
                    && self.options.stream_chunk_mib.is_none()
                    && !self.options.adaptive
                    && !self.encrypted,
                "Invalid compressed TAR sparse plan"
            );
            crate::compressed_tar::validate(&self.entries, &self.solid_segments, self.original)?;
        } else if self.solid_stream() {
            ensure!(
                self.options.hole_punch && self.seven_tail.is_some() && !self.delete_consumed_split,
                "Invalid solid streaming plan"
            );
            let lengths = self
                .volumes
                .as_ref()
                .map_or_else(|| vec![self.original], Manifest::lengths);
            crate::solid::validate(&self.entries, &self.solid_segments, &lengths)?;
        } else {
            ensure!(
                self.solid_segments.is_empty(),
                "Unexpected solid streaming index"
            );
        }
        ensure!(
            self.options.stream_chunk_mib.is_some()
                || self.split_rar_stream()
                || self.stream_chunks.is_empty(),
            "Unexpected streaming index"
        );
        if self.options.stream_chunk_mib.is_some() {
            for (index, entry) in self.entries.iter().enumerate() {
                if !entry.directory
                    && entry.extent.as_ref().is_some_and(|e| {
                        matches!(e.method, 0 | 8) || self.format.single_method() == Some(e.method)
                    })
                {
                    crate::streaming::validate(
                        entry,
                        self.stream_chunks
                            .get(&index)
                            .context("Missing streaming index")?,
                    )?;
                } else {
                    ensure!(
                        !self.stream_chunks.contains_key(&index),
                        "Unexpected streaming member"
                    );
                }
            }
            ensure!(
                self.stream_chunks.keys().all(|i| *i < self.entries.len()),
                "Invalid streaming index entry"
            );
        }
        validate_paths(&self.archive, &self.output, &self.journal, self.options)?;
        let mut entries = self.entries.clone();
        for entry in &mut entries {
            if entry.path.is_empty() && entry.directory {
                entry.path = ".".into();
            }
        }
        normalize_entries(&mut entries)?;
        ensure!(entries == self.entries, "Plan contains noncanonical paths");
        let mut ordinals: Vec<_> = entries.iter().map(|e| e.ordinal).collect();
        ordinals.sort_unstable();
        ensure!(
            ordinals.into_iter().eq(0..entries.len()),
            "Invalid entry ordering in journal plan"
        );
        if let Some(selection) = &self.selection {
            ensure!(
                self.mode == Mode::Safe
                    && self
                        .entries
                        .iter()
                        .enumerate()
                        .all(|(index, entry)| index == entry.ordinal)
                    && selection
                        .last()
                        .is_some_and(|&index| index < self.entries.len()),
                "Invalid selection in journal plan"
            );
        }
        self.validate_destinations()?;
        if let Some(cut) = &self.rar_cut {
            ensure!(
                self.format == Format::Rar
                    && self.mode == Mode::MaxSpace
                    && cut.is_split() == self.volumes.is_some(),
                "Invalid RAR cut journal format"
            );
            cut.validate(self.original)?;
            if let Some(volumes) = &self.volumes {
                ensure!(
                    self.options.rar_split && !self.options.hole_punch,
                    "Invalid split RAR options"
                );
                cut.validate_split(&self.entries, &volumes.lengths())?;
                if self.split_rar_stream() {
                    for (&index, chunks) in &self.stream_chunks {
                        let entry = self
                            .entries
                            .get(index)
                            .context("Unknown streamed RAR member")?;
                        crate::streaming::validate_split_stored(cut, entry, chunks)?;
                    }
                }
            }
        }
        ensure!(
            self.mode != Mode::MaxSpace || self.format != Format::Rar || self.rar_cut.is_some(),
            "RAR cut journal is missing its framing"
        );
        ensure!(
            !self.options.rar_split
                || (self.format == Format::Rar
                    && self.ntfs_source.is_some()
                    && self.delete_consumed_split
                    && self
                        .rar_cut
                        .as_ref()
                        .is_some_and(arcsafe_formats::RarCut::is_split)),
            "RAR split journal is missing its NTFS cut protocol"
        );
        ensure!(
            !self.delete_consumed_split || self.split_cut_ids.is_some(),
            "Split-part deletion requires recorded NTFS identities"
        );
        if let Some(volumes) = &self.volumes {
            volumes.validate(
                &self.archive,
                &self.output,
                &self.journal,
                self.original,
                self.format,
                self.options.archive_parent,
            )?;
            if let Some(ids) = &self.split_cut_ids {
                ensure!(
                    self.mode == Mode::MaxSpace
                        && match self.format {
                            Format::Zip => self.seven_tail.is_none(),
                            Format::SevenZip =>
                                (self.delete_consumed_split || self.solid_stream())
                                    && self.seven_tail.is_some(),
                            Format::Rar =>
                                self.delete_consumed_split
                                    && self.options.rar_split
                                    && self
                                        .rar_cut
                                        .as_ref()
                                        .is_some_and(arcsafe_formats::RarCut::is_split),
                            _ => false,
                        },
                    "Invalid NTFS split archive plan"
                );
                volumes.validate_cut_ids(ids)?;
            } else {
                ensure!(
                    self.mode == Mode::Safe
                        && self.extents.is_empty()
                        && self.fingerprint.is_empty(),
                    "Invalid split archive mode or fingerprint layout"
                );
                return Ok(());
            }
        } else {
            ensure!(
                self.split_cut_ids.is_none(),
                "NTFS part identities require a split manifest"
            );
        }
        let mut remaining = self.original;
        if self.mode == Mode::MaxSpace && !self.compressed_tar_sparse() {
            for (index, entry) in self.entries.iter().enumerate() {
                let Some(extent) = &entry.extent else {
                    ensure!(
                        self.format == arcsafe_formats::Format::SevenZip
                            && entry.size == 0
                            && remaining == self.original,
                        "Entry is missing a cut extent"
                    );
                    continue;
                };
                let Extent {
                    header,
                    data,
                    packed,
                    method,
                } = *extent;
                let supported = match self.format {
                    Format::Zip => {
                        (self.zip_aes.is_some()
                            && method == arcsafe_formats::ZIP_AES_METHOD
                            && matches!(
                                entry.check,
                                Check::Crc32(_) | Check::Decoder | Check::Directory
                            ))
                            || (arcsafe_formats::zip_cut_method(method)
                                && (method != 95 || self.volumes.is_none())
                                && (method != 0 || packed == entry.size)
                                && matches!(entry.check, Check::Crc32(_) | Check::Directory))
                    }
                    Format::Tar => {
                        method == 0
                            && packed == entry.size
                            && header % 512 == 0
                            && header.checked_add(512) == Some(data)
                            && round_up(packed, 512)?.checked_add(data).is_some_and(|end| {
                                if index == 0 {
                                    end <= remaining
                                } else {
                                    end == remaining
                                }
                            })
                            && match &entry.check {
                                Check::Blake3(hash) => {
                                    !entry.directory && blake3::Hash::from_hex(hash).is_ok()
                                }
                                Check::Directory => entry.directory && packed == 0,
                                _ => false,
                            }
                    }
                    Format::Ar => {
                        cfg!(windows)
                            && method == 0
                            && !entry.directory
                            && packed == entry.size
                            && header >= 8
                            && header.checked_add(60) == Some(data)
                            && packed
                                .checked_add(packed % 2)
                                .and_then(|n| data.checked_add(n))
                                == Some(remaining)
                            && matches!(&entry.check, Check::Blake3(hash) if blake3::Hash::from_hex(hash).is_ok())
                    }
                    Format::SevenZip => {
                        method == 7
                            && self.seven_tail.is_some()
                            && header == data
                            && packed > 0
                            && matches!(entry.check, Check::Crc32(_))
                    }
                    Format::Rar => self.rar_cut.as_ref().is_some_and(|cut| {
                        let expected_end = if index == 0 {
                            cut.member_end
                        } else {
                            remaining
                        };
                        (method == arcsafe_formats::RAR_MEMBER_METHOD
                            || (!cut.is_split()
                                && self.options.hole_punch
                                && method == 0
                                && packed == entry.size))
                            && header < data
                            && (if cut.is_split() {
                                data.checked_add(packed)
                                    .is_some_and(|end| end <= expected_end)
                            } else {
                                data.checked_add(packed) == Some(expected_end)
                            })
                            && (if entry.directory {
                                packed == 0 && matches!(entry.check, Check::Directory)
                            } else {
                                matches!(entry.check, Check::Crc32(_))
                            })
                    }),
                    f if f.single_compressed() => {
                        self.options.hole_punch
                            && self.options.stream_chunk_mib.is_some()
                            && f.single_method() == Some(method)
                            && data == 0
                            && header == 0
                            && packed == self.original
                    }
                    _ => false,
                };
                ensure!(
                    header <= data
                        && header < remaining
                        && data.checked_add(packed).is_some_and(|end| end <= remaining)
                        && supported,
                    "Journal has an invalid cut extent"
                );
                if let Some(next) = self
                    .entries
                    .get(index + 1)
                    .filter(|next| same_seven_block(entry, next))
                {
                    ensure!(
                        entry.ordinal.checked_add(1) == Some(next.ordinal),
                        "Out-of-order 7z block in journal"
                    );
                } else {
                    remaining = header;
                }
            }
            ensure!(
                self.format != Format::Tar || self.entries.is_empty() || remaining == 0,
                "TAR journal does not cover the complete contiguous source layout"
            );
            ensure!(
                self.format != Format::Ar || (!self.entries.is_empty() && remaining == 8),
                "AR journal does not cover the complete contiguous source layout"
            );
            if let Some(cut) = &self.rar_cut {
                ensure!(
                    !self.entries.is_empty() && remaining == cut.first_member_offset(),
                    "RAR cut journal must preserve the archive header"
                );
            }
        }
        let mut expected_ends =
            cut_ends(&self.entries, self.mode, self.original).collect::<Vec<_>>();
        if self.grouped_sparse() {
            add_solid_boundaries(&self.solid_segments, &mut expected_ends);
        } else if self.options.hole_punch {
            add_hole_boundaries(&self.entries, &self.stream_chunks, &mut expected_ends)?;
        }
        if let Some(volumes) = &self.volumes {
            if self.split_rar_stream() {
                add_split_rar_boundaries(
                    &volumes.lengths(),
                    &self.stream_chunks,
                    &mut expected_ends,
                )?;
            }
            expected_ends.extend(volumes.part_ends());
            expected_ends.sort_unstable();
            expected_ends.dedup();
        }
        ensure!(
            self.extents.iter().map(|x| x.end).eq(expected_ends),
            "Invalid fingerprint boundaries"
        );
        Ok(())
    }

    pub(crate) fn verify_solid(
        &self,
        source: &mut (impl Read + Seek),
        completed: usize,
        pending: bool,
    ) -> Result<()> {
        ensure!(
            source.seek(SeekFrom::End(0))? == self.original,
            "Solid source length changed"
        );
        let mut holes = BTreeMap::new();
        for (index, segment) in self
            .solid_segments
            .iter()
            .enumerate()
            .take(completed + usize::from(pending))
        {
            for &(start, end) in &segment.holes {
                holes.insert(start, (end, index < completed));
            }
        }
        let mut start = 0;
        for range in &self.extents {
            if let Some(&(end, committed)) = holes.get(&start) {
                ensure!(
                    end == range.end,
                    "Solid sparse fingerprint boundary changed"
                );
                if committed {
                    verify_zero_range(source, start, end)?;
                }
            } else {
                source.seek(SeekFrom::Start(start))?;
                let (hash, size) =
                    arcsafe_formats::hash_reader(&mut source.take(range.end - start))?;
                ensure!(
                    size == range.end - start && hash == range.hash,
                    "Retained solid archive bytes changed"
                );
            }
            start = range.end;
        }
        Ok(())
    }

    pub fn verify(&self, source: &mut File, len: u64) -> Result<()> {
        let meta = source.metadata()?;
        ensure!(meta.len() == len, "Archive length changed while verifying");
        if len == self.original {
            ensure!(
                meta.modified()? == self.mtime,
                "Original archive modification time changed"
            );
        }
        self.verify_prefix(source, len)?;
        let after = source.metadata()?;
        ensure!(
            after.len() == len && after.modified()? == meta.modified()?,
            "Archive changed while verifying"
        );
        Ok(())
    }

    pub(crate) fn verify_sparse(
        &self,
        source: &mut File,
        completed: usize,
        pending: Option<usize>,
        stream_count: usize,
        stream_authorized: usize,
    ) -> Result<()> {
        let before = source.metadata()?;
        ensure!(before.len() == self.original, "Sparse archive EOF changed");
        let mut holes = BTreeMap::new();
        for (index, entry) in self.entries.iter().enumerate().take(completed) {
            if let Some(chunks) = self.stream_chunks.get(&index) {
                for i in 0..chunks.len() {
                    let (start, end) = chunk_hole(entry, chunks, i)?;
                    if start < end {
                        holes.insert(start, (end, true));
                    }
                }
            } else {
                let (start, end) = hole_range(entry)?;
                if start < end {
                    holes.insert(start, (end, true));
                }
            }
        }
        if let Some(chunks) = self.stream_chunks.get(&completed) {
            for i in 0..stream_authorized {
                let (start, end) = chunk_hole(&self.entries[completed], chunks, i)?;
                if start < end {
                    holes.insert(start, (end, i < stream_count));
                }
            }
        }
        if let Some(index) = pending {
            let (start, end) = self.release_range(index)?;
            if start < end {
                holes.insert(start, (end, false));
            }
        }
        let mut start = 0;
        for range in &self.extents {
            source.seek(SeekFrom::Start(start))?;
            match holes.get(&start) {
                Some(&(end, committed)) => {
                    ensure!(
                        end == range.end,
                        "Sparse range does not match fingerprint boundary"
                    );
                    if committed {
                        verify_zero_range(source, start, end)?;
                    }
                    // A published but unrecorded operation may be partially zeroed.
                    // The corresponding final output is verified by validate_resume.
                }
                None => {
                    let (hash, bytes) =
                        arcsafe_formats::hash_reader(&mut source.take(range.end - start))?;
                    ensure!(
                        bytes == range.end - start && hash == range.hash,
                        "Retained archive bytes changed"
                    );
                }
            }
            start = range.end;
        }
        let after = source.metadata()?;
        ensure!(
            after.len() == before.len() && after.modified()? == before.modified()?,
            "Sparse archive changed while verifying"
        );
        Ok(())
    }

    pub(crate) fn verify_sparse_range(
        &self,
        source: &mut (impl Read + Seek),
        start: u64,
        end: u64,
    ) -> Result<()> {
        if start == end {
            return Ok(());
        }
        let mut timing = profile::span(Stage::VerifySource);
        let index = self
            .extents
            .binary_search_by_key(&end, |range| range.end)
            .map_err(|_| anyhow::anyhow!("Missing sparse fingerprint"))?;
        ensure!(
            self.extents
                .get(index.wrapping_sub(1))
                .map_or(0, |range| range.end)
                == start,
            "Invalid sparse fingerprint boundary"
        );
        source.seek(SeekFrom::Start(start))?;
        let (hash, bytes) = arcsafe_formats::hash_reader(&mut source.take(end - start))?;
        timing.add_bytes(bytes);
        ensure!(
            bytes == end - start && hash == self.extents[index].hash,
            "Archive bytes scheduled for sparse release changed"
        );
        Ok(())
    }

    pub(crate) fn verify_split_rar_ranges(
        &self,
        source: &mut (impl Read + Seek),
        start: u64,
        end: u64,
        member: usize,
        committed: usize,
        authorized: usize,
    ) -> Result<()> {
        let mut holes = BTreeMap::new();
        for chunk in 0..authorized {
            let (start, end) = self.stream_hole(member, chunk)?;
            if start < end {
                holes.insert(start, (end, chunk < committed));
            }
        }
        let mut at = start;
        let first = self.extents.partition_point(|range| range.end <= start);
        ensure!(
            self.extents
                .get(first.wrapping_sub(1))
                .map_or(0, |range| range.end)
                == start,
            "Invalid RAR verification start"
        );
        for range in self.extents[first..]
            .iter()
            .take_while(|range| range.end <= end)
        {
            match holes.get(&at) {
                Some(&(hole_end, committed)) => {
                    ensure!(
                        hole_end == range.end,
                        "Invalid RAR sparse fingerprint boundary"
                    );
                    if committed {
                        verify_zero_range(source, at, hole_end)?;
                    }
                }
                None => self.verify_sparse_range(source, at, range.end)?,
            }
            at = range.end;
        }
        ensure!(at == end, "Invalid RAR verification end");
        Ok(())
    }

    fn prefix_ends(&self, len: u64) -> Result<Vec<u64>> {
        let ends: Vec<_> = self
            .extents
            .iter()
            .take_while(|x| x.end <= len)
            .map(|x| x.end)
            .collect();
        ensure!(
            ends.last().copied().unwrap_or(0) == len,
            "Archive ends outside a verified cut boundary"
        );
        Ok(ends)
    }

    pub(crate) fn recovers_ntfs_zip_truncate(&self) -> bool {
        self.mode == Mode::MaxSpace
            && self.ntfs_source.is_some()
            && self.format == arcsafe_formats::Format::Zip
            && !self.encrypted
            && self.volumes.is_none()
            && !self.options.hole_punch
    }

    pub(crate) fn verify_ntfs_zip_truncate(
        &self,
        source: &mut File,
        observed: (u64, SystemTime),
        previous: u64,
        target: u64,
    ) -> Result<u64> {
        let (len, modified) = observed;
        ensure!(
            target < previous && (len == target || len == previous),
            "Archive ends outside the authorized cut"
        );
        let retained_ends = self.prefix_ends(target)?;
        let retained_count = retained_ends.len();
        let ends = if len == previous {
            self.prefix_ends(previous)?
        } else {
            retained_ends
        };
        let (all, ranges) = fingerprint(source, ends)?;
        let mut matches = ranges
            .iter()
            .zip(&self.extents)
            .map(|(got, expected)| got.hash == expected.hash);
        ensure!(
            matches.by_ref().take(retained_count).all(|equal| equal),
            "Retained archive bytes changed"
        );
        // NTFS may restore the previous EOF with different bytes in the
        // already-published member's range. Keep the old frontier only
        // when its original checks still pass.
        if len == previous
            && (len != self.original || (all == self.fingerprint && modified == self.mtime))
            && matches.all(|equal| equal)
        {
            Ok(previous)
        } else {
            Ok(target)
        }
    }

    pub fn verify_prefix(&self, source: &mut (impl Read + Seek), len: u64) -> Result<()> {
        let (all, ranges) = fingerprint(source, self.prefix_ends(len)?)?;
        if len == self.original {
            ensure!(
                all == self.fingerprint,
                "Original archive fingerprint differs"
            );
        }
        ensure!(
            ranges
                .iter()
                .zip(&self.extents)
                .all(|(got, expected)| got.hash == expected.hash),
            "Retained archive bytes changed"
        );
        Ok(())
    }

    pub fn verify_tail(
        &self,
        source: &mut (impl Read + Seek),
        len: u64,
        target: u64,
    ) -> Result<()> {
        let mut timing = profile::span(Stage::VerifySource);
        let boundary = |offset| -> Result<usize> {
            if offset == 0 {
                return Ok(0);
            }
            self.extents
                .binary_search_by_key(&offset, |range| range.end)
                .map(|index| index + 1)
                .map_err(|_| anyhow::anyhow!("Cut is not a verified release range"))
        };
        let start = boundary(target)?;
        let stop = boundary(len)?;
        ensure!(
            start < stop && (self.volumes.is_some() || stop - start == 1),
            "Cut is not a verified release range"
        );
        let mut at = target;
        source.seek(SeekFrom::Start(target))?;
        for range in &self.extents[start..stop] {
            let (hash, size) = arcsafe_formats::hash_reader(&mut source.take(range.end - at))?;
            ensure!(
                size == range.end - at && hash == range.hash,
                "Archive bytes scheduled for release changed"
            );
            at = range.end;
            timing.add_bytes(size);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn split_allocation_rounds_each_physical_volume() -> Result<()> {
        assert_eq!(rounded_retained(10_000, 4096, &[5000, 5000])?, 16384);
        assert_eq!(rounded_retained(4500, 4096, &[5000, 5000])?, 8192);
        assert_eq!(rounded_retained(5001, 4096, &[5000, 5000])?, 12288);
        Ok(())
    }

    proptest! {
        #[test]
        fn peak_matches_a_block_allocation_simulation(pieces in prop::collection::vec((1u64..20_000, 0u64..50_000), 1..30)) {
            let unit = 4096;
            let mut offset = 0;
            let mut entries = Vec::new();
            for (ordinal, &(packed, unpacked)) in pieces.iter().enumerate() {
                entries.push(Entry {
                    ordinal, path: format!("file{ordinal}"), directory: false, size: unpacked,
                    check: Check::Crc32(0),
                    extent: Some(Extent { header: offset, data: offset, packed, method: 8 }),
                });
                offset += packed;
            }
            let original = offset + 128;
            order(&mut entries, Mode::MaxSpace).unwrap();
            let budget = journal_budget(&entries, unit).unwrap();
            let baseline = MARGIN + budget;
            let mut trace = Trace::new(100_000, MARGIN, entries.len());
            trace.record(SpacePhase::Journal, baseline);
            let disk = AllocationBudget { unit, baseline, credit: true };
            let (peak, released) = estimate_parts(&entries, Mode::MaxSpace, original, disk, &[], Some(&mut trace)).unwrap();
            let simulation = trace.finish(peak);
            let mut balance = i128::from(MARGIN + budget);
            let mut model_peak = balance;
            let mut previous = original.div_ceil(unit);
            for entry in &entries {
                let extent = entry.extent.as_ref().unwrap();
                balance += (entry.size.div_ceil(unit) + 5) as i128 * i128::from(unit);
                model_peak = model_peak.max(balance);
                let after = extent.header.div_ceil(unit);
                balance -= i128::from((previous - after) * unit);
                previous = after;
            }
            prop_assert_eq!(peak, model_peak as u64);
            prop_assert_eq!(released, original);
            prop_assert_eq!(simulation.lowest_free_bytes, 100_000 + i128::from(MARGIN) - model_peak);
            prop_assert_eq!(simulation.finish_free_bytes, 100_000 + i128::from(MARGIN) - balance);
            prop_assert_eq!(simulation.shortfall_bytes, peak.saturating_sub(100_000));
            let disk = AllocationBudget { unit, baseline, credit: false };
            let (without_credit, _) = estimate_parts(&entries, Mode::MaxSpace, original, disk, &[], None).unwrap();
            prop_assert!(without_credit >= peak);
        }
    }

    #[test]
    fn detects_file_directory_collisions_and_unicode_aliases() {
        for names in [
            ["a/b", "a"],
            ["Caf\u{e9}", "Cafe\u{301}"],
            ["Foo/f", "foo/g"],
        ] {
            let mut entries = names
                .into_iter()
                .enumerate()
                .map(|(ordinal, path)| Entry {
                    ordinal,
                    path: path.into(),
                    size: 0,
                    directory: false,
                    check: Check::Crc32(0),
                    extent: None,
                })
                .collect::<Vec<_>>();
            assert!(normalize_entries(&mut entries).is_err());
        }
    }
}
