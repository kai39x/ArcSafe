use crate::{Refusal, RefusalKind, fsops};
use anyhow::{Context, Result, ensure};
use arcsafe_formats::{Inspection, VolumeKind, hash_reader};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{Read, Seek},
    path::{Path, PathBuf},
    time::SystemTime,
};

pub(crate) const MAX_VOLUMES: usize = 256;

pub(crate) type NtfsPartId = (String, u64);

fn cut_allowed(kind: VolumeKind, count: usize) -> bool {
    count > 1
        && ((kind == VolumeKind::ZipChunks
            && cfg!(all(windows, feature = "windows-ntfs-split-zip")))
            || (kind == VolumeKind::ZipDisks
                && cfg!(all(windows, feature = "windows-ntfs-zip-disks")))
            || (kind == VolumeKind::SevenChunks
                && cfg!(all(windows, feature = "windows-ntfs-split-seven")))
            || (kind == VolumeKind::Rar && cfg!(all(windows, feature = "windows-ntfs-rar"))))
}

pub(crate) fn cut_disabled() -> Refusal {
    Refusal::new(
        RefusalKind::SplitArchive,
        "Max-Space is unavailable for this split archive layout or platform. Use Safe to keep all parts.",
    )
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PartStamp {
    pub(crate) path: PathBuf,
    length: u64,
    modified: SystemTime,
}

impl PartStamp {
    pub(crate) fn length(&self) -> u64 {
        self.length
    }
    pub fn journal_bytes(&self) -> u64 {
        self.path.as_os_str().len() as u64 * 6 + 256
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Manifest {
    kind: VolumeKind,
    parts: Vec<PartStamp>,
    digests: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    explicit_paths: bool,
}

impl Manifest {
    pub(crate) fn explicit_paths(&self) -> bool {
        self.explicit_paths
    }
    pub(crate) fn lengths(&self) -> Vec<u64> {
        self.parts.iter().map(|part| part.length).collect()
    }
    pub fn paths(&self) -> impl Iterator<Item = &Path> {
        self.parts.iter().map(|part| part.path.as_path())
    }

    pub fn part_ends(&self) -> impl Iterator<Item = u64> + '_ {
        self.parts.iter().scan(0, |sum, part| {
            *sum += part.length;
            Some(*sum)
        })
    }

    pub fn validate_cut_ids(&self, ids: &[NtfsPartId]) -> Result<()> {
        ensure!(cut_allowed(self.kind, self.parts.len()), cut_disabled());
        ensure!(
            ids.len() == self.parts.len() && ids.iter().collect::<BTreeSet<_>>().len() == ids.len(),
            "Invalid NTFS part identities"
        );
        Ok(())
    }

    pub fn validate(
        &self,
        first: &Path,
        output: &Path,
        journal: &Path,
        original: u64,
        format: arcsafe_formats::Format,
        archive_parent: bool,
    ) -> Result<()> {
        ensure!(
            (!self.explicit_paths || (self.kind == VolumeKind::Rar && !archive_parent))
                && self.kind.format() == format
                && !self.parts.is_empty()
                && self.parts.len() <= MAX_VOLUMES
                && self.parts.len() == self.digests.len()
                && self.parts[0].path == first,
            "Invalid split archive manifest"
        );
        let (family, stem, position) = first
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(parse)
            .context("Invalid first archive volume name")?;
        ensure!(
            position == Position::Number(1) && family.kind() == self.kind,
            "Archive volume name does not match its manifest"
        );
        let mut unique = BTreeSet::new();
        let mut length = 0u64;
        for (index, (part, digest)) in self.parts.iter().zip(&self.digests).enumerate() {
            let position = if family == Naming::ZipDisks && index + 1 == self.parts.len() {
                Position::ZipTail
            } else {
                Position::Number(index + 1)
            };
            let name = part
                .path
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(parse);
            ensure!(
                (part.path.parent() == first.parent() || self.explicit_paths)
                    && part.path.is_absolute()
                    && unique.insert(&part.path)
                    && (archive_parent || !part.path.starts_with(output))
                    && part.path != journal
                    && part.length > 0
                    && name.is_some_and(|(kind, prefix, index)| kind == family
                        && same_stem(stem, prefix)
                        && index == position)
                    && blake3::Hash::from_hex(digest).is_ok(),
                "Invalid split archive part"
            );
            length = length
                .checked_add(part.length)
                .context("Volume size overflow")?;
        }
        ensure!(
            length == original,
            "Split archive length differs from its manifest"
        );
        Ok(())
    }
}

pub(crate) struct Volumes {
    kind: VolumeKind,
    parts: Vec<PartStamp>,
    files: Vec<File>,
    bytes: u64,
    explicit_paths: bool,
}

impl Volumes {
    pub fn open(path: &Path) -> Result<Option<Self>> {
        let Some((kind, ordered)) = discover(path)? else {
            return Ok(None);
        };
        Ok(Some(Self::open_parts(
            kind, ordered, false, false, false, false,
        )?))
    }

    pub fn open_explicit_rar(path: &Path, extra: &[PathBuf]) -> Result<Self> {
        let (family, stem, _) = path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(parse)
            .context("Expected a numbered RAR volume")?;
        ensure!(
            family.kind() == VolumeKind::Rar,
            "Explicit volumes require RAR"
        );
        let mut numbered = BTreeMap::new();
        ensure!(
            !extra.is_empty() && extra.len() < MAX_VOLUMES,
            "Invalid explicit volume count"
        );
        for part in std::iter::once(path).chain(extra.iter().map(PathBuf::as_path)) {
            let part = fsops::target(part)?;
            let (candidate, prefix, position) = part
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(parse)
                .context("Invalid RAR volume name")?;
            ensure!(
                candidate == family && same_stem(stem, prefix),
                "RAR volume names belong to different sets"
            );
            let Position::Number(index) = position else {
                anyhow::bail!("Invalid RAR volume number");
            };
            ensure!(
                index > 0 && numbered.insert(index, part).is_none(),
                "Duplicate RAR volume {index}"
            );
        }
        ensure!(
            numbered.keys().copied().eq(1..=numbered.len()),
            "Missing RAR volume in explicit set"
        );
        let mut volumes = Self::open_parts(
            VolumeKind::Rar,
            numbered.into_values().collect(),
            false,
            false,
            false,
            false,
        )?;
        volumes.explicit_paths = true;
        Ok(volumes)
    }

    pub fn open_reviewed_rar(
        stamps: &[PartStamp],
        write: bool,
        delete: bool,
        remove_after: bool,
    ) -> Result<Self> {
        let mut volumes = Self::open_parts(
            VolumeKind::Rar,
            stamps.iter().map(|p| p.path.clone()).collect(),
            write,
            false,
            write && delete,
            remove_after,
        )?;
        volumes.explicit_paths = true;
        Ok(volumes)
    }

    pub fn reopen_safe(recorded: &Manifest, first: &Path) -> Result<Self> {
        if recorded.explicit_paths {
            Self::open_reviewed_rar(&recorded.parts, false, false, false)
        } else {
            Self::open(first)?.context("The original archive volume set is missing")
        }
    }

    pub fn for_extract(
        path: &Path,
        max: bool,
        delete_consumed: bool,
        rar_split: bool,
        remove_after: bool,
    ) -> Result<Option<Self>> {
        let Some((kind, ordered)) = discover(path)? else {
            return Ok(None);
        };
        let writable =
            max && cut_allowed(kind, ordered.len()) && (kind != VolumeKind::Rar || rar_split);
        Ok(Some(Self::open_parts(
            kind,
            ordered,
            writable,
            false,
            writable && delete_consumed,
            remove_after,
        )?))
    }

    pub fn reopen_cut(
        recorded: &Manifest,
        first: &Path,
        write: bool,
        delete_consumed: bool,
        retained: u64,
        remove_after: bool,
    ) -> Result<Self> {
        ensure!(
            cut_allowed(recorded.kind, recorded.parts.len()),
            cut_disabled()
        );
        if delete_consumed {
            let mut base = 0u64;
            let mut ordered = Vec::new();
            let mut missing = false;
            for (index, part) in recorded.parts.iter().enumerate() {
                if fsops::metadata(&part.path)?.is_some() {
                    ensure!(
                        !missing,
                        "Archive part exists beyond a missing part: {}",
                        part.path.display()
                    );
                    ordered.push(part.path.clone());
                } else {
                    ensure!(
                        index != 0 && base >= retained,
                        "Archive part missing without a recorded cut: {}",
                        part.path.display()
                    );
                    missing = true;
                }
                base += part.length;
            }
            // An automatically discovered RAR set must still be unambiguous
            // before resuming release. Only the recorded suffix may be gone.
            // Explicit sets use exactly the paths chosen across directories.
            if write && recorded.kind == VolumeKind::Rar && !recorded.explicit_paths {
                let matches = match discover(first)? {
                    Some((VolumeKind::Rar, paths)) => paths == ordered,
                    // A lone legacy or parenthesized first part looks standalone.
                    None => ordered.len() == 1,
                    _ => false,
                };
                ensure!(matches, "The discovered RAR volume set has changed");
            }
            let mut volumes = Self::open_parts(
                recorded.kind,
                ordered,
                write,
                true,
                delete_consumed,
                remove_after,
            )?;
            volumes.explicit_paths = recorded.explicit_paths;
            return Ok(volumes);
        }
        let (kind, ordered) =
            discover(first)?.context("The original archive part set is missing")?;
        ensure!(
            kind == recorded.kind && ordered.iter().eq(recorded.parts.iter().map(|p| &p.path)),
            "The original archive part set has changed"
        );
        Self::open_parts(kind, ordered, write, true, false, remove_after)
    }

    fn open_parts(
        kind: VolumeKind,
        ordered: Vec<PathBuf>,
        write: bool,
        retained: bool,
        delete_consumed: bool,
        remove_after: bool,
    ) -> Result<Self> {
        let mut files = Vec::new();
        let mut parts = Vec::new();
        let mut bytes = 0u64;
        for (index, path) in ordered.into_iter().enumerate() {
            let file = if write {
                fsops::release_part(&path, remove_after || (delete_consumed && index != 0))
            } else {
                fsops::volume(&path)
            }
            .with_context(|| format!("Cannot open archive part {}", path.display()))?;
            let stamp = part_stamp(&file, path)?;
            ensure!(
                retained || stamp.length > 0,
                "Archive part is empty: {}",
                stamp.path.display()
            );
            bytes = bytes
                .checked_add(stamp.length)
                .context("Volume size overflow")?;
            files.push(file);
            parts.push(stamp);
        }
        Ok(Self {
            kind,
            parts,
            files,
            bytes,
            explicit_paths: false,
        })
    }

    #[cfg(windows)]
    pub(crate) fn live_parts(&self) -> impl DoubleEndedIterator<Item = (&File, &Path)> {
        self.files
            .iter()
            .zip(&self.parts)
            .map(|(file, part)| (file, part.path.as_path()))
    }

    pub(crate) fn is_rar(&self) -> bool {
        self.kind == VolumeKind::Rar
    }
    pub(crate) fn explicit_paths(&self) -> bool {
        self.explicit_paths
    }
    pub(crate) fn decode_rar(
        &self,
        entry: &arcsafe_formats::Entry,
        cut: &arcsafe_formats::RarCut,
        visit: impl FnOnce(&mut dyn Read) -> Result<()>,
    ) -> Result<()> {
        arcsafe_formats::decode_split_rar_range(&self.files, entry, cut, visit)
    }
    pub fn cut_candidate(&self) -> bool {
        cut_allowed(self.kind, self.parts.len())
    }

    pub fn inspect_cut(&mut self) -> Result<Inspection> {
        match arcsafe_formats::inspect_volumes_for_cut(self.kind, &mut self.files) {
            Ok(result) => {
                self.unchanged()?;
                Ok(result)
            }
            Err(error) if matches!(self.kind, VolumeKind::ZipDisks | VolumeKind::Rar) => {
                let mut result = self.inspect()?;
                result.max_refusal = Some(format!("{error:#}"));
                Ok(result)
            }
            Err(error) => Err(error),
        }
    }

    pub fn reader(&mut self) -> Result<arcsafe_formats::Joined<'_>> {
        arcsafe_formats::Joined::retained(&mut self.files)
    }

    pub fn allocation(&self) -> Result<u64> {
        self.files.iter().try_fold(0u64, |sum, file| {
            sum.checked_add(fsops::allocated_bytes(file)?.context("Missing NTFS allocation")?)
                .context("Part allocation overflow")
        })
    }

    #[cfg(windows)]
    pub(crate) fn fully_allocated(&self, unit: u64) -> Result<bool> {
        for (file, part) in self.files.iter().zip(&self.parts) {
            let required = part
                .length
                .div_ceil(unit)
                .checked_mul(unit)
                .context("Volume allocation overflow")?;
            if fsops::allocated_bytes(file)?.is_none_or(|bytes| bytes < required) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub fn check_cut_paths(&self, output: &Path, journal: &Path, sync: bool) -> Result<()> {
        for (file, part) in self.files.iter().zip(&self.parts) {
            if sync {
                file.sync_all()?;
            }
            fsops::max_reason(file, &part.path, output, journal)?;
            #[cfg(windows)]
            if sync && self.explicit_paths {
                let parent = part.path.parent().context("Missing RAR volume directory")?;
                fsops::flush_dir(file, parent)?;
                if let Some(parent) = parent.parent() {
                    fsops::flush_dir(file, parent)?;
                }
            }
        }
        Ok(())
    }

    pub(crate) fn check_sparse_paths(&self, output: &Path, journal: &Path) -> Result<()> {
        #[cfg(windows)]
        {
            for (file, part) in self.files.iter().zip(&self.parts) {
                fsops::max_reason_sparse(file, &part.path, output, journal, true)?;
            }
            Ok(())
        }
        #[cfg(not(windows))]
        {
            let _ = (output, journal);
            anyhow::bail!("Solid sparse release requires Windows NTFS")
        }
    }

    pub(crate) fn verify_sparse_layout(
        &self,
        manifest: &Manifest,
        ids: &[NtfsPartId],
    ) -> Result<()> {
        ensure!(
            self.files.len() == manifest.parts.len() && self.files.len() == ids.len(),
            "Solid volume count changed"
        );
        self.check_ids(ids)?;
        for (file, part) in self.files.iter().zip(&manifest.parts) {
            fsops::identity_matches(file, &part.path)?;
            ensure!(
                file.metadata()?.len() == part.length,
                "Solid volume length changed"
            );
        }
        Ok(())
    }

    #[cfg(windows)]
    pub(crate) fn sparse_range(
        &self,
        manifest: &Manifest,
        start: u64,
        end: u64,
        mut release: impl FnMut(&File, &Path, u64, u64) -> Result<()>,
    ) -> Result<()> {
        let mut base = 0;
        for (file, part) in self.files.iter().zip(&manifest.parts) {
            let limit = base + part.length;
            if start >= base && start < end && end <= limit {
                fsops::identity_matches(file, &part.path)?;
                fsops::single_link(file)?;
                return release(file, &part.path, start - base, end - base);
            }
            base = limit;
        }
        anyhow::bail!("Sparse range crosses a physical volume boundary")
    }

    pub fn ids(&self) -> Result<Vec<NtfsPartId>> {
        #[cfg(windows)]
        return self.files.iter().map(fsops::ntfs_id).collect();
        #[cfg(not(windows))]
        anyhow::bail!("ZIP part release requires local NTFS");
    }

    pub fn check_ids(&self, recorded: &[NtfsPartId]) -> Result<()> {
        ensure!(
            recorded.starts_with(&self.ids()?),
            "NTFS archive part identity changed"
        );
        Ok(())
    }

    // Only a contiguous prefix can survive a cut, including retained empty parts.
    pub fn retained_length(&self, manifest: &Manifest) -> Result<u64> {
        let mut total = 0u64;
        let mut shortened = false;
        for (file, original) in self.files.iter().zip(&manifest.parts) {
            let length = file.metadata()?.len();
            ensure!(
                length <= original.length && (!shortened || length == 0),
                "Archive parts do not form a contiguous retained prefix"
            );
            total += length;
            shortened |= length != original.length;
        }
        Ok(total)
    }

    #[cfg(windows)]
    pub fn prune(
        &mut self,
        manifest: &Manifest,
        retained: u64,
        source: &File,
        mut deleted: impl FnMut() -> Result<()>,
    ) -> Result<()> {
        let ends: Vec<_> = manifest.part_ends().collect();
        while self.files.len() > 1 && retained <= ends[self.files.len() - 2] {
            let file = self.files.last().context("Missing part handle")?;
            let part = self.parts.last().context("Missing part name")?;
            fsops::identity_matches(file, &part.path)?;
            fsops::single_link(file)?;
            ensure!(
                file.metadata()?.len() == 0 && fsops::allocated_bytes(file)? == Some(0),
                "Refusing to delete an archive part that still has data or allocation: {}",
                part.path.display()
            );
            arcsafe_ntfs::unlink_empty_part(file)
                .with_context(|| format!("Cannot delete consumed part {}", part.path.display()))?;
            let part = self.parts.pop().expect("part name checked above");
            drop(self.files.pop());
            fsops::flush_dir(source, part.path.parent().context("Missing part parent")?)?;
            ensure!(
                fsops::metadata(&part.path)?.is_none(),
                "Consumed part name still exists: {}",
                part.path.display()
            );
            deleted()?;
        }
        Ok(())
    }

    #[cfg(windows)]
    pub fn cut_parts(
        &self,
        manifest: &Manifest,
        prev: u64,
        end: u64,
        mut release: impl FnMut(&File, &Path, u64, bool) -> Result<()>,
    ) -> Result<()> {
        let ends: Vec<_> = manifest.part_ends().collect();
        // Work from the last live part backward, so a crash can only leave
        // the old length, a part boundary, or the intended new length.
        let mut first = true;
        for index in (0..ends.len()).rev() {
            let base = index.checked_sub(1).map_or(0, |i| ends[i]);
            if base < prev && ends[index] > end {
                let part = &manifest.parts[index];
                let keep = end.saturating_sub(base);
                release(&self.files[index], &part.path, keep, first)?;
                first = false;
            }
        }
        Ok(())
    }

    pub fn first(&self) -> &Path {
        &self.parts[0].path
    }
    pub fn first_file(&self) -> Result<File> {
        Ok(self.files[0].try_clone()?)
    }
    pub fn bytes(&self) -> u64 {
        self.bytes
    }
    pub fn stamps(&self) -> &[PartStamp] {
        &self.parts
    }

    pub fn validate_paths(
        &self,
        output: &Path,
        journal: &Path,
        archive_parent: bool,
    ) -> Result<()> {
        ensure!(
            !self
                .parts
                .iter()
                .any(|part| (!archive_parent && part.path.starts_with(output))
                    || part.path == journal),
            "An archive part overlaps the output or journal path"
        );
        Ok(())
    }

    pub fn unchanged(&self) -> Result<()> {
        for (file, part) in self.files.iter().zip(&self.parts) {
            fsops::identity_matches(file, &part.path)?;
            ensure!(
                part_stamp(file, part.path.clone())? == *part,
                "Archive part changed: {}",
                part.path.display()
            );
        }
        Ok(())
    }

    pub(crate) fn verify_source_checks(&mut self, checks: &crate::checksum::Checks) -> Result<()> {
        ensure!(
            checks.len() == self.parts.len(),
            "Archive volume set changed since checksum review"
        );
        for (file, part) in self.files.iter_mut().zip(&self.parts) {
            checks
                .verify(&part.path, file)
                .with_context(|| format!("Checking {}", part.path.display()))?;
        }
        self.unchanged()
    }

    pub fn fingerprint(&mut self) -> Result<Manifest> {
        let mut digests = Vec::with_capacity(self.files.len());
        for (file, stamp) in self.files.iter_mut().zip(&self.parts) {
            file.rewind()?;
            let (digest, len) = hash_reader(&mut file.take(stamp.length.saturating_add(1)))?;
            ensure!(
                len == stamp.length,
                "Archive part length changed: {}",
                stamp.path.display()
            );
            digests.push(digest);
        }
        self.unchanged()?;
        Ok(Manifest {
            kind: self.kind,
            parts: self.parts.clone(),
            digests,
            explicit_paths: self.explicit_paths,
        })
    }

    pub fn verify(&mut self, recorded: &Manifest) -> Result<()> {
        ensure!(
            self.kind == recorded.kind && self.parts == recorded.parts,
            "Archive volume set differs from the journal (missing, replaced or changed part)"
        );
        let current = self.fingerprint()?;
        if let Some((part, _)) = self
            .parts
            .iter()
            .zip(current.digests.iter().zip(&recorded.digests))
            .find(|(_, (current, recorded))| current != recorded)
        {
            anyhow::bail!("Archive part fingerprint differs: {}", part.path.display());
        }
        Ok(())
    }

    pub fn inspect(&mut self) -> Result<Inspection> {
        self.inspect_with_password(None)
    }

    pub fn inspect_with_password(&mut self, password: Option<&[u8]>) -> Result<Inspection> {
        let info =
            arcsafe_formats::inspect_volumes_with_password(self.kind, &mut self.files, password)?;
        self.unchanged()?;
        Ok(info)
    }

    pub fn stream(
        &mut self,
        password: Option<&[u8]>,
        selected: Option<&BTreeSet<usize>>,
        threads: u32,
        visit: impl FnMut(usize, &mut dyn Read) -> Result<()>,
    ) -> Result<()> {
        arcsafe_formats::stream_volumes_with_threads(
            self.kind,
            &mut self.files,
            password,
            selected,
            threads,
            visit,
        )
    }

    pub fn integrity(
        &mut self,
        info: &Inspection,
        password: Option<&[u8]>,
    ) -> Result<arcsafe_formats::DataCheck> {
        arcsafe_formats::verify_volume_data(self.kind, &mut self.files, info, password)
    }
}

fn part_stamp(file: &File, path: PathBuf) -> Result<PartStamp> {
    let metadata = file.metadata()?;
    Ok(PartStamp {
        path,
        length: metadata.len(),
        modified: metadata.modified()?,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Naming {
    ZipChunks,
    SevenChunks,
    ZipDisks,
    RarParts,
    RarParenthesized,
    RarLegacy,
}

impl Naming {
    fn kind(self) -> VolumeKind {
        match self {
            Self::ZipChunks => VolumeKind::ZipChunks,
            Self::SevenChunks => VolumeKind::SevenChunks,
            Self::ZipDisks => VolumeKind::ZipDisks,
            Self::RarParts | Self::RarParenthesized | Self::RarLegacy => VolumeKind::Rar,
        }
    }
}

fn same_stem(a: &str, b: &str) -> bool {
    a == b || (cfg!(windows) && a.eq_ignore_ascii_case(b))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Position {
    Number(usize),
    ZipTail,
}

fn discover(path: &Path) -> Result<Option<(VolumeKind, Vec<PathBuf>)>> {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return Ok(None);
    };
    let Some((family, stem, chosen)) = parse(name) else {
        return Ok(None);
    };
    let parent = path.parent().context("Archive part has no parent")?;
    let mut numbered = BTreeMap::new();
    let mut tail = None;
    let directory = match fs::read_dir(parent) {
        Ok(directory) => directory,
        Err(e)
            if e.kind() == std::io::ErrorKind::PermissionDenied
                && matches!(
                    (family, chosen),
                    (Naming::ZipDisks, Position::ZipTail)
                        | (Naming::RarLegacy, Position::Number(1))
                ) =>
        {
            return Ok(None);
        }
        Err(e) => return Err(e).context("Cannot discover neighboring archive parts"),
    };
    for item in directory {
        let item = item?;
        let file = item.file_name();
        let Some((candidate, other_stem, position)) = file.to_str().and_then(parse) else {
            continue;
        };
        if candidate != family || !same_stem(stem, other_stem) {
            continue;
        }
        let path = parent.join(file);
        match position {
            Position::Number(index) => {
                ensure!(index > 0, "Archive volume numbering must start at 1");
                ensure!(
                    numbered.insert(index, path).is_none(),
                    "Ambiguous archive parts at volume {index}"
                );
            }
            Position::ZipTail => {
                ensure!(tail.replace(path).is_none(), "Ambiguous final ZIP volume")
            }
        }
        ensure!(
            numbered.len() <= MAX_VOLUMES,
            "Archive exceeds the volume limit"
        );
    }
    if (family == Naming::ZipDisks && numbered.is_empty() && chosen == Position::ZipTail)
        || (family == Naming::RarLegacy && numbered.len() == 1 && chosen == Position::Number(1))
        || (family == Naming::RarParenthesized && numbered.len() == 1)
    {
        return Ok(None);
    }
    fsops::metadata(path)?
        .with_context(|| format!("Selected archive part is missing: {}", path.display()))?;
    let last = numbered.last_key_value().map_or(0, |(&last, _)| last);
    ensure!(
        last > 0 && last + usize::from(family == Naming::ZipDisks) <= MAX_VOLUMES,
        "Archive exceeds the volume limit or has an invalid first volume"
    );
    let mut paths = Vec::new();
    for index in 1..=last {
        paths.push(
            numbered
                .remove(&index)
                .with_context(|| format!("Missing archive part {index} for {stem:?}"))?,
        );
    }
    if family == Naming::ZipDisks {
        paths.push(tail.with_context(|| format!("Missing final ZIP part {stem}.zip"))?);
    }
    Ok(Some((family.kind(), paths)))
}

pub(crate) fn first_path(path: PathBuf) -> Result<PathBuf> {
    Ok(discover(&path)?.map_or(path, |(_, mut paths)| paths.remove(0)))
}

/// Read-only discovery for a file picker. Preflight still validates the complete
/// archive and its contents independently before extraction.
pub fn archive_volumes(path: &Path) -> Result<Option<(String, Vec<PathBuf>)>> {
    let path = crate::plan::input_path(path)?;
    let Some((_, parts)) = discover(&path)? else {
        return Ok(None);
    };
    let (_, stem, _) = path
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(parse)
        .context("Unrecognized archive part")?;
    Ok(Some((stem.to_owned(), parts)))
}

fn parse(name: &str) -> Option<(Naming, &str, Position)> {
    let (base, extension) = name.rsplit_once('.')?;
    let lower = extension.to_ascii_lowercase();
    let number = |s: &str| {
        (!s.is_empty() && s.len() <= 5 && s.bytes().all(|c| c.is_ascii_digit()))
            .then(|| s.parse::<usize>().ok())
            .flatten()
    };
    if lower == "zip" {
        return Some((Naming::ZipDisks, base, Position::ZipTail));
    }
    if lower == "rar" {
        if let Some((stem, suffix)) = base.rsplit_once(" (")
            && !stem.is_empty()
            && let Some(index) = suffix.strip_suffix(')').and_then(number)
            && index > 0
        {
            return Some((Naming::RarParenthesized, stem, Position::Number(index)));
        }
        if let Some((stem, marker)) = base.rsplit_once('.')
            && marker.len() > 4
            && marker
                .get(..4)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("part"))
            && let Some(index) = number(&marker[4..])
        {
            return Some((Naming::RarParts, stem, Position::Number(index)));
        }
        return Some((Naming::RarLegacy, base, Position::Number(1)));
    }
    if let Some(index) = lower.strip_prefix('z').and_then(number) {
        return Some((Naming::ZipDisks, base, Position::Number(index)));
    }
    if lower.len() == 3
        && let Some(letter) = lower
            .as_bytes()
            .first()
            .filter(|&&letter| (b'r'..=b'z').contains(&letter))
        && let Some(index) = lower.get(1..).and_then(number)
    {
        return Some((
            Naming::RarLegacy,
            base,
            Position::Number(2 + usize::from(*letter - b'r') * 100 + index),
        ));
    }
    if extension.len() >= 3
        && let Some(index) = number(extension)
    {
        let (stem, kind) = base.rsplit_once('.')?;
        if kind.eq_ignore_ascii_case("zip") {
            return Some((Naming::ZipChunks, stem, Position::Number(index)));
        }
        if kind.eq_ignore_ascii_case("7z") {
            return Some((Naming::SevenChunks, stem, Position::Number(index)));
        }
    }
    None
}
