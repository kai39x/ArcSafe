use crate::{
    Refusal, RefusalKind, SevenBlockSpace, SpaceEstimate, fsops,
    split::{Manifest, NtfsPartId, PartStamp, Volumes, cut_disabled},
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
        Ok(())
    }

    pub(crate) fn reserve(self) -> u64 {
        MARGIN + self.extra_reserve_bytes
    }

    pub fn check_output_reserve(self, directory: &Path) -> Result<()> {
        self.check_keep_free(directory, 0, false)
    }

    pub(crate) fn check_keep_free(self, directory: &Path, bytes: u64, journal: bool) -> Result<()> {
        if self.extra_reserve_bytes == 0 {
            return Ok(());
        }
        let stats = fs2::statvfs(directory)?;
        let unit = stats.allocation_granularity().max(512);
        let required = round_up(bytes, unit)?
            .checked_add(unit)
            .and_then(|allocation| allocation.checked_add(self.extra_reserve_bytes))
            .context("Keep-free requirement overflow")?;
        let available = stats.available_space();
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
    pub refusal: Option<String>,
    pub refusal_kind: Option<RefusalKind>,
    pub warnings: Vec<String>,
    pub(crate) mtime: SystemTime,
    pub(crate) selection: Option<Selection>,
    pub(crate) volume_stamps: Vec<PartStamp>,
    pub(crate) options: ExtractionOptions,
    pub(crate) destinations: BTreeMap<usize, Destination>,
}

impl Preflight {
    pub fn keep_free_bytes(&self) -> u64 {
        self.options.extra_reserve_bytes
    }

    pub fn cut_target(&self, index: usize) -> Option<u64> {
        if self.mode != Mode::MaxSpace {
            return None;
        }
        let entries = &self.inspection.entries;
        cut_extent(entries.get(index)?, entries.get(index + 1)).map(|extent| extent.header)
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
    pub mtime: SystemTime,
    pub seven_tail: Option<arcsafe_formats::SevenTail>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rar_cut: Option<arcsafe_formats::RarCut>,
    pub fingerprint: String,
    pub extents: Vec<Fingerprint>,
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
    let path = input_path(path)?;
    if let Some(mut volumes) = Volumes::open(&path)? {
        if volumes.cut_candidate() {
            return volumes.inspect_cut();
        }
        return volumes.inspect();
    }
    let mut file = fsops::archive(&path, false)?;
    inspect_open(&path, &mut file)
}

pub fn preview(path: &Path) -> Result<ArchivePreview> {
    let archive = input_path(path)?;
    let mut volumes = Volumes::open(&archive)?;
    let mut source = open_source(&archive, false, volumes.as_ref())?;
    let archive = volumes
        .as_ref()
        .map_or(archive.clone(), |volumes| volumes.first().to_owned());
    let before = source.metadata()?;
    let mtime = before.modified()?;
    let mut inspection = match &mut volumes {
        Some(volumes) => volumes.inspect()?,
        None => inspect_open(&archive, &mut source)?,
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
    arcsafe_formats::inspect(file, numeric_volume)
}

pub fn plan(req: &Request) -> Result<Preflight> {
    plan_with_options(req, ExtractionOptions::default())
}

pub fn plan_with_options(req: &Request, options: ExtractionOptions) -> Result<Preflight> {
    plan_with_selection(req, None, options)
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
    ensure!(!ordinals.is_empty(), "Select at least one file or folder");
    ensure!(
        ordinals
            .last()
            .is_some_and(|&index| index < preview.entries().len()),
        "Selection contains an unknown archive entry"
    );
    plan_with_selection(req, Some(Selection { preview, ordinals }), options)
}

fn plan_with_selection(
    req: &Request,
    selection: Option<Selection>,
    options: ExtractionOptions,
) -> Result<Preflight> {
    let paths = paths_with_options(req, options)?;
    let mut volumes = Volumes::open(&paths.0)?;
    let mut source = open_source(&paths.0, false, volumes.as_ref())?;
    preflight(
        &mut source,
        volumes.as_mut(),
        paths,
        req.mode,
        selection,
        options,
    )
}

pub(crate) fn open_source(path: &Path, write: bool, volumes: Option<&Volumes>) -> Result<File> {
    match volumes {
        Some(volumes) => volumes.first_file(),
        None => fsops::archive(path, write),
    }
}

pub(crate) fn preflight(
    source: &mut File,
    mut volumes: Option<&mut Volumes>,
    paths: (PathBuf, PathBuf, PathBuf),
    mode: Mode,
    selection: Option<Selection>,
    options: ExtractionOptions,
) -> Result<Preflight> {
    ensure!(
        selection.is_none() || mode == Mode::Safe,
        "Selective extraction requires Safe mode"
    );
    let (mut archive, output, mut journal) = paths;
    let initial = source.metadata()?;
    let mtime = initial.modified()?;
    let split_candidate =
        mode == Mode::MaxSpace && volumes.as_ref().is_some_and(|v| v.cut_candidate());
    let (mut inspection, original_bytes, volume_stamps) = if let Some(volumes) = volumes.as_mut() {
        archive = volumes.first().to_owned();
        if options.archive_parent {
            journal = here_journal(&archive, &output);
        }
        volumes.validate_paths(&output, &journal, options.archive_parent)?;
        (
            if split_candidate {
                volumes.inspect_cut()?
            } else {
                volumes.inspect()?
            },
            volumes.bytes(),
            volumes.stamps().to_vec(),
        )
    } else {
        (inspect_open(&archive, source)?, initial.len(), Vec::new())
    };
    let after = source.metadata()?;
    ensure!(
        after.modified()? == mtime && after.len() == initial.len(),
        "Archive changed during preflight"
    );
    let output_parent = if options.archive_parent {
        &output
    } else {
        output.parent().context("Missing output parent")?
    };
    let journal_parent = journal.parent().context("Missing journal parent")?;
    let fs = fs2::statvfs(output_parent)?;
    let free_bytes = fs.available_space();
    let mut refusal = if mode == Mode::MaxSpace {
        let solid = inspection.format == arcsafe_formats::Format::SevenZip
            && inspection.solid == Some(true);
        inspection
            .max_refusal
            .as_ref()
            .or(inspection.safe_refusal.as_ref())
            .map(|reason| {
                let kind = if inspection.split && !split_candidate {
                    RefusalKind::SplitArchive
                } else if inspection.encrypted == Some(true) {
                    RefusalKind::EncryptedArchive
                } else if cfg!(windows)
                    && !matches!(inspection.format, Format::Zip | Format::SevenZip | Format::Tar | Format::Rar)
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
                    || inspection.encrypted != Some(false)
                    || (inspection.split && !split_candidate)
                {
                    return Some(Refusal::new(
                        RefusalKind::UnsupportedFormat,
                        "Windows Max-Space requires a supported ZIP, ZIP64, 7z, RAR or plain TAR layout",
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
    let mut warnings = Vec::new();
    if mode == Mode::MaxSpace {
        warnings.push(crate::SOLE_COPY_WARNING.into());
        if split_candidate {
            warnings.push(crate::SPLIT_DELETE_WARNING.into());
        }
    }
    if inspection.format == arcsafe_formats::Format::Tar {
        warnings.push("TAR contains no payload checksum. ArcSafe compares against a BLAKE3 baseline from preflight; damage already present at preflight cannot be detected.".into());
    }
    let output_bytes = inspection
        .entries
        .iter()
        .filter(included)
        .try_fold(0u64, |sum, entry| sum.checked_add(entry.size))
        .context("Total output size overflow")?;
    let mut peak_extra_bytes = None;
    let mut estimated_reclaimed_bytes = 0;
    let mut estimated_allocated_release = None;
    let mut largest_seven_block = None;
    if refusal.is_none() {
        order(&mut inspection.entries, mode)?;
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
            .context("Journal estimate overflow")?;
        let original_allocated = if mode == Mode::MaxSpace {
            if let Some(volumes) = &volumes {
                Some(volumes.allocation()?)
            } else {
                fsops::allocated_bytes(source)?
            }
        } else {
            None
        };
        let credit = {
            #[cfg(target_os = "linux")]
            if mode == Mode::MaxSpace {
                let fs_type = rustix::fs::fstatfs(&*source)?.f_type as u64;
                // Other allowed filesystems can share or compress extents. Give
                // credit only for allocated bytes on the ext family.
                fs_type == 0xef53 && original_allocated.is_some_and(|bytes| bytes >= original_bytes)
            } else {
                false
            }
            #[cfg(windows)]
            {
                mode == Mode::MaxSpace
                    && volumes.is_none()
                    && original_allocated.is_some_and(|bytes| bytes >= original_bytes)
            }
            #[cfg(not(any(target_os = "linux", windows)))]
            false
        };
        let measurement = estimate(
            inspection.entries.iter().filter(included),
            mode,
            original_bytes,
            unit,
            journal_bytes
                .checked_add(options.reserve())
                .context("Space estimate overflow")?,
            credit,
        )?;
        peak_extra_bytes = Some(measurement.0);
        estimated_reclaimed_bytes = measurement.1;
        if mode == Mode::MaxSpace {
            if measurement.1 == 0 || original_allocated == Some(0) {
                estimated_allocated_release = Some(0);
            } else if credit {
                let remaining = round_up(original_bytes - measurement.1, unit)?;
                estimated_allocated_release =
                    original_allocated.map(|allocated| allocated.saturating_sub(remaining));
            }
        }
        if mode == Mode::MaxSpace && !credit {
            warnings.push("The estimate gives no credit for released blocks on this filesystem or allocation layout.".into());
        }
        if free_bytes < measurement.0 {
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
        } else if mode == Mode::Safe {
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
        refusal_kind: refusal.as_ref().map(|refusal| refusal.kind),
        refusal: refusal.map(|refusal| refusal.to_string()),
        warnings,
        mtime,
        selection,
        volume_stamps,
        options,
        destinations,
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

fn path_key(path: &str) -> String {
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

pub(crate) fn allocation(entry: &Entry, unit: u64) -> Result<u64> {
    let depth = entry.path.split('/').count() as u64;
    round_up(entry.size, unit)?
        .checked_add(unit * (depth + FILE_OVERHEAD_BLOCKS))
        .context("Allocation overflow")
}

pub(crate) fn allocation_for<'a>(
    entries: impl IntoIterator<Item = &'a Entry>,
    unit: u64,
    reserve: u64,
) -> Result<u64> {
    entries.into_iter().try_fold(reserve, |total, entry| {
        total
            .checked_add(allocation(entry, unit)?)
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

fn estimate<'a>(
    entries: impl IntoIterator<Item = &'a Entry>,
    mode: Mode,
    original: u64,
    unit: u64,
    baseline: u64,
    credit: bool,
) -> Result<(u64, u64)> {
    let mut allocated = baseline;
    let mut peak = baseline;
    let mut remaining = original;
    let mut entries = entries.into_iter().peekable();
    while let Some(entry) = entries.next() {
        allocated = allocated
            .checked_add(allocation(entry, unit)?)
            .context("Output allocation overflow")?;
        let reclaimed = round_up(original, unit)?.saturating_sub(round_up(remaining, unit)?);
        peak = peak.max(allocated.saturating_sub(if credit { reclaimed } else { 0 }));
        if mode == Mode::MaxSpace
            && let Some(extent) = cut_extent(entry, entries.peek().copied())
        {
            let next = extent.header;
            ensure!(next < remaining, "Duplicate or unordered cut boundaries");
            remaining = next;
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

fn normalized_name(path: &str, directory: bool) -> Result<String> {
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
        ensure!(
            part.len() <= 255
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

fn normalize_entries(entries: &mut [Entry]) -> Result<()> {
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
    let mut split_cut_ids = None;
    let mut split_allocation = None;
    let (fingerprint, extents, manifest) = match volumes {
        Some(volumes) => {
            ensure!(
                volumes.stamps() == report.volume_stamps,
                "Invalid split archive extraction plan"
            );
            let manifest = volumes.fingerprint()?;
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
        entries: report.inspection.entries,
        selection: selection.map(|selection| selection.ordinals),
        destinations: report.destinations,
        original: report.original_bytes,
        volumes: manifest,
        delete_consumed_split: split_cut_ids.is_some(),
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
                if report.mode == Mode::MaxSpace {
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
        mtime,
        fingerprint,
        extents,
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
    })
}

fn fingerprint(
    file: &mut (impl Read + Seek),
    ends: impl IntoIterator<Item = u64>,
) -> Result<(String, Vec<Fingerprint>)> {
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
        Format::Rar => cfg!(feature = "windows-ntfs-rar"),
        _ => false,
    }
}

fn cut_extent<'a>(entry: &'a Entry, next: Option<&Entry>) -> Option<&'a Extent> {
    entry
        .extent
        .as_ref()
        .filter(|_| !next.is_some_and(|next| same_seven_block(entry, next)))
}

impl Plan {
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
                self.format == Format::Rar && self.mode == Mode::MaxSpace && self.volumes.is_none(),
                "Invalid RAR cut journal format"
            );
            cut.validate(self.original)?;
        }
        ensure!(
            self.mode != Mode::MaxSpace || self.format != Format::Rar || self.rar_cut.is_some(),
            "RAR cut journal is missing its framing"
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
                                self.delete_consumed_split && self.seven_tail.is_some(),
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
        if self.mode == Mode::MaxSpace {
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
                        arcsafe_formats::zip_cut_method(method)
                            && (method != 0 || packed == entry.size)
                            && matches!(entry.check, Check::Crc32(_) | Check::Directory)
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
                        method == arcsafe_formats::RAR_MEMBER_METHOD
                            && header < data
                            && data.checked_add(packed) == Some(expected_end)
                            && (if entry.directory {
                                packed == 0 && matches!(entry.check, Check::Directory)
                            } else {
                                matches!(entry.check, Check::Crc32(_))
                            })
                    }),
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
            if let Some(cut) = &self.rar_cut {
                ensure!(
                    !self.entries.is_empty() && remaining == cut.first_member_offset(),
                    "RAR cut journal must preserve the archive header"
                );
            }
        }
        let mut expected_ends =
            cut_ends(&self.entries, self.mode, self.original).collect::<Vec<_>>();
        if let Some(volumes) = &self.volumes {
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

    pub fn verify_prefix(&self, source: &mut (impl Read + Seek), len: u64) -> Result<()> {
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
        let (all, ranges) = fingerprint(source, ends)?;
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
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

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
            let (peak, released) = estimate(&entries, Mode::MaxSpace, original, unit, MARGIN + budget, true).unwrap();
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
            let (without_credit, _) = estimate(&entries, Mode::MaxSpace, original, unit, MARGIN + budget, false).unwrap();
            prop_assert!(without_credit >= peak);
        }
    }

    #[test]
    fn detects_file_directory_collisions_and_unicode_aliases() {
        for names in [["a/b", "a"], ["Café", "Cafe\u{301}"], ["Foo/f", "foo/g"]] {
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
