use crate::fsops;
use anyhow::{Context, Result, bail, ensure};
use arcsafe_formats::{Check, Entry, Extent, Inspection};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fmt,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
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
    pub refusal: Option<String>,
    pub warnings: Vec<String>,
    pub(crate) mtime: SystemTime,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Plan {
    pub id: uuid::Uuid,
    pub archive: PathBuf,
    pub output: PathBuf,
    pub journal: PathBuf,
    pub mode: Mode,
    pub format: arcsafe_formats::Format,
    pub entries: Vec<Entry>,
    pub original: u64,
    pub original_allocated: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ntfs_source: Option<(String, u64)>,
    pub mtime: SystemTime,
    pub seven_tail: Option<arcsafe_formats::SevenTail>,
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
    let archive = input_path(&req.archive)?;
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
    ensure!(
        archive != output
            && archive != journal
            && output != journal
            && !journal.starts_with(&output)
            && !archive.starts_with(&output),
        "Archive, journal and output paths overlap"
    );
    ensure!(
        journal != fsops::archive_lock_path(&archive)?,
        "Journal path is reserved for the archive lock"
    );
    Ok((archive, output, journal))
}

pub fn inspect(path: &Path) -> Result<Inspection> {
    let path = input_path(path)?;
    let mut file = fsops::archive(&path, false)?;
    inspect_open(&path, &mut file)
}

fn inspect_open(path: &Path, file: &mut File) -> Result<Inspection> {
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
    let paths = paths(req)?;
    let mut source = fsops::archive(&paths.0, false)?;
    preflight(&mut source, paths, req.mode)
}

pub(crate) fn preflight(
    source: &mut File,
    paths: (PathBuf, PathBuf, PathBuf),
    mode: Mode,
) -> Result<Preflight> {
    let (archive, output, journal) = paths;
    let initial = source.metadata()?;
    let mtime = initial.modified()?;
    let original_bytes = initial.len();
    let mut inspection = inspect_open(&archive, source)?;
    let after = source.metadata()?;
    ensure!(
        after.modified()? == mtime && after.len() == original_bytes,
        "Archive changed during preflight"
    );
    let output_parent = output.parent().context("Missing output parent")?;
    let journal_parent = journal.parent().context("Missing journal parent")?;
    let fs = fs2::statvfs(output_parent)?;
    let mut refusal = if mode == Mode::MaxSpace {
        inspection
            .max_refusal
            .clone()
            .or_else(|| inspection.safe_refusal.clone())
            .or_else(|| {
                #[cfg(windows)]
                if inspection.format != arcsafe_formats::Format::Zip
                    || inspection.encrypted != Some(false)
                    || inspection.split
                {
                    return Some(
                        "Windows Max-Space requires a single, unencrypted ZIP or ZIP64 archive"
                            .into(),
                    );
                }
                fsops::max_reason(source, &archive, output_parent, journal_parent)
                    .err()
                    .map(|e| format!("{e:#}"))
            })
    } else {
        inspection.safe_refusal.clone()
    };
    if refusal.is_none() {
        if let Err(err) = normalize_entries(&mut inspection.entries) {
            refusal = Some(format!("{err:#}"));
        } else if fsops::metadata(&output)?.is_some() {
            refusal = Some(
                "Output directory already exists. Choose a new output or resume its journal".into(),
            );
        } else if fsops::metadata(&journal)?.is_some() {
            refusal = Some(
                "Journal already exists. Resume it or choose another journal and output".into(),
            );
        }
    }
    let mut warnings = Vec::new();
    if mode == Mode::MaxSpace {
        warnings.push(crate::SOLE_COPY_WARNING.into());
    }
    if inspection.format == arcsafe_formats::Format::Tar {
        warnings.push("TAR contains no payload checksum. ArcSafe compares against a BLAKE3 baseline from preflight; damage already present at preflight cannot be detected.".into());
    }
    let output_bytes = inspection
        .entries
        .iter()
        .try_fold(0u64, |sum, entry| sum.checked_add(entry.size))
        .context("Total output size overflow")?;
    let mut peak_extra_bytes = None;
    let mut estimated_reclaimed_bytes = 0;
    if refusal.is_none() {
        order(&mut inspection.entries, mode)?;
        let unit = fs.allocation_granularity().max(512);
        let index_bytes = if mode == Mode::MaxSpace {
            inspection
                .seven_tail
                .as_ref()
                .map_or(0, |t| t.bytes.len() as u64 * 4)
        } else {
            0
        };
        let journal_bytes = journal_budget(&inspection.entries, unit)?
            .checked_add(index_bytes)
            .context("Journal estimate overflow")?;
        let credit = {
            #[cfg(target_os = "linux")]
            if mode == Mode::MaxSpace {
                use std::os::unix::fs::MetadataExt;
                let fs_type = rustix::fs::fstatfs(&*source)?.f_type as u64;
                let meta = source.metadata()?;
                // Other allowed filesystems can share or compress extents. Give
                // credit only for allocated bytes on the ext family.
                fs_type == 0xef53 && meta.blocks().saturating_mul(512) >= original_bytes
            } else {
                false
            }
            #[cfg(windows)]
            {
                mode == Mode::MaxSpace && fs2::FileExt::allocated_size(source)? >= original_bytes
            }
            #[cfg(not(any(target_os = "linux", windows)))]
            false
        };
        let measurement = estimate(
            &inspection.entries,
            mode,
            original_bytes,
            unit,
            journal_bytes,
            credit,
        )?;
        peak_extra_bytes = Some(measurement.0);
        estimated_reclaimed_bytes = measurement.1;
        if mode == Mode::MaxSpace && !credit {
            warnings.push("The estimate gives no credit for released blocks on this filesystem or allocation layout.".into());
        }
        if fs.available_space() < measurement.0 {
            refusal = Some(format!(
                "Insufficient free space: {} bytes available, {} estimated required",
                fs.available_space(),
                measurement.0
            ));
        } else if mode == Mode::Safe && fs2::available_space(journal_parent)? < journal_bytes {
            refusal = Some(format!(
                "Journal volume requires {journal_bytes} bytes of free space"
            ));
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
        free_bytes: fs.available_space(),
        estimated_reclaimed_bytes,
        refusal,
        warnings,
        mtime,
    })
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

fn estimate(
    entries: &[Entry],
    mode: Mode,
    original: u64,
    unit: u64,
    budget: u64,
    credit: bool,
) -> Result<(u64, u64)> {
    let baseline = MARGIN
        .checked_add(budget)
        .context("Space estimate overflow")?;
    let mut allocated = baseline;
    let mut peak = baseline;
    let mut remaining = original;
    for entry in entries {
        allocated = allocated
            .checked_add(allocation(entry, unit)?)
            .context("Output allocation overflow")?;
        let reclaimed = round_up(original, unit)?.saturating_sub(round_up(remaining, unit)?);
        peak = peak.max(allocated.saturating_sub(if credit { reclaimed } else { 0 }));
        if mode == Mode::MaxSpace
            && let Some(extent) = &entry.extent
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
            let key: String = prefix.to_uppercase().to_lowercase().nfc().collect();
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

pub(crate) fn prepare(source: &mut File, report: Preflight) -> Result<Plan> {
    let meta = source.metadata()?;
    ensure!(
        meta.len() == report.original_bytes,
        "Archive length changed during planning"
    );
    let mtime = meta.modified()?;
    ensure!(
        mtime == report.mtime,
        "Archive was modified after preflight"
    );
    let mut ends = Vec::new();
    if report.mode == Mode::MaxSpace {
        ends.extend(
            report
                .inspection
                .entries
                .iter()
                .rev()
                .filter_map(|e| e.extent.as_ref().map(|x| x.header))
                .filter(|&offset| offset != 0),
        );
    }
    ends.push(meta.len());
    let (fingerprint, extents) = fingerprint(source, ends)?;
    ensure!(
        mtime == source.metadata()?.modified()? && meta.len() == source.metadata()?.len(),
        "Archive changed during preflight fingerprinting"
    );
    Ok(Plan {
        id: uuid::Uuid::new_v4(),
        archive: report.archive,
        output: report.output,
        journal: report.journal,
        mode: report.mode,
        format: report.inspection.format,
        entries: report.inspection.entries,
        original: meta.len(),
        original_allocated: if cfg!(windows) && report.mode == Mode::Safe {
            None
        } else {
            fsops::allocated_bytes(source)?
        },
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
    })
}

fn fingerprint(
    file: &mut File,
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

impl Plan {
    pub fn validate(&self) -> Result<()> {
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
        let mut remaining = self.original;
        if self.mode == Mode::MaxSpace {
            for entry in &self.entries {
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
                ensure!(
                    header <= data
                        && header < remaining
                        && data.checked_add(packed).is_some_and(|end| end <= remaining)
                        && ((matches!(method, 0 | 8) && (method != 0 || packed == entry.size))
                            || (method == 7
                                && self.format == arcsafe_formats::Format::SevenZip
                                && self.seven_tail.is_some()))
                        && matches!(
                            entry.check,
                            Check::Crc32(_) | Check::Blake3(_) | Check::Directory
                        ),
                    "Journal has an invalid cut extent"
                );
                remaining = header;
            }
        }
        let expected_ends = self
            .entries
            .iter()
            .rev()
            .filter_map(|e| e.extent.as_ref().map(|x| x.header))
            .filter(|&end| self.mode == Mode::MaxSpace && end != 0)
            .chain(std::iter::once(self.original));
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
        let (_, ranges) = {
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
            (all, ranges)
        };
        ensure!(
            ranges
                .iter()
                .zip(&self.extents)
                .all(|(got, expected)| got.hash == expected.hash),
            "Retained archive bytes changed"
        );
        let after = source.metadata()?;
        ensure!(
            after.len() == len && after.modified()? == meta.modified()?,
            "Archive changed while verifying"
        );
        Ok(())
    }

    pub fn verify_tail(&self, source: &mut File, len: u64, target: u64) -> Result<()> {
        let at = self
            .extents
            .binary_search_by_key(&len, |x| x.end)
            .ok()
            .context("Missing release fingerprint")?;
        let expected_start = at.checked_sub(1).map_or(0, |i| self.extents[i].end);
        if expected_start != target {
            bail!("Cut is not a verified release range");
        }
        source.seek(SeekFrom::Start(target))?;
        let (hash, size) = arcsafe_formats::hash_reader(&mut source.take(len - target))?;
        ensure!(
            size == len - target && hash == self.extents[at].hash,
            "Archive bytes scheduled for release changed"
        );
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
            let (peak, released) = estimate(&entries, Mode::MaxSpace, original, unit, budget, true).unwrap();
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
            let (without_credit, _) = estimate(&entries, Mode::MaxSpace, original, unit, budget, false).unwrap();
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
