//! Read-only archive browsing, verified copies for edits, and staged expansion.
use crate::{Format, fsops, plan, split::Volumes};
use anyhow::{Context, Result, ensure};
use arcsafe_formats::{Check, Entry, MAX_ENTRIES};
use chrono::TimeZone;
use serde::Serialize;
use std::{
    collections::BTreeSet,
    fs::File,
    io::{BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use zip::{ExtraField, ZipArchive};

mod edit;
mod unpack;
pub use edit::{EditRequest, edit_zip};
pub use unpack::{UnpackReport, unpack};

pub const PREVIEW_LIMIT: u64 = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Kind {
    File,
    Directory,
    Symlink,
    HardLink,
    Special,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sort {
    #[default]
    Name,
    Size,
    Date,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Member {
    pub name: String,
    pub kind: Kind,
    pub size: u64,
    pub modified_unix: Option<i64>,
    pub mode: Option<u32>,
    pub comment: Option<String>,
    pub link_target: Option<String>,
    #[serde(skip)]
    data: Data,
    #[serde(skip)]
    times: Times,
    #[serde(skip)]
    read_only: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Data {
    Zip(usize, Option<u32>),
    Tar(u64),
    Shared(usize, Check),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Times {
    modified: Option<SystemTime>,
    accessed: Option<SystemTime>,
    created: Option<SystemTime>,
}

#[derive(Debug)]
pub struct Catalogue {
    pub format: Format,
    pub members: Vec<Member>,
    path: PathBuf,
    stamp: (u64, SystemTime),
    split: bool,
}

impl Catalogue {
    pub fn search(&self, query: &str, sort: Sort, descending: bool) -> Vec<usize> {
        let query = query.to_lowercase();
        let mut matches = self
            .members
            .iter()
            .enumerate()
            .filter_map(|(index, member)| {
                member.name.to_lowercase().contains(&query).then_some(index)
            })
            .collect::<Vec<_>>();
        matches.sort_by(|&left, &right| {
            let (a, b) = (&self.members[left], &self.members[right]);
            let key = match sort {
                Sort::Name => a.name.cmp(&b.name),
                Sort::Size => a.size.cmp(&b.size),
                Sort::Date => a.modified_unix.cmp(&b.modified_unix),
            }
            .then_with(|| a.name.cmp(&b.name));
            if descending { key.reverse() } else { key }
        });
        matches
    }

    pub fn edit_supported(&self) -> bool {
        self.format == Format::Zip && !self.split
    }

    pub fn unpack_supported(&self) -> bool {
        !self.split && matches!(self.format, Format::Zip | Format::Tar)
    }

    fn open(&self) -> Result<File> {
        let file = fsops::volume(&self.path)?;
        ensure!(
            stamp(&file)? == self.stamp,
            "Archive changed since it was opened"
        );
        Ok(file)
    }
}

pub fn catalogue(path: &Path, password: Option<&[u8]>) -> Result<Catalogue> {
    let path = plan::input_path(path)?;
    let volumes = Volumes::open(&path)?;
    let split = volumes.is_some();
    let path = volumes
        .as_ref()
        .map_or(path.clone(), |v| v.first().to_owned());
    drop(volumes);
    let mut file = fsops::volume(&path)?;
    let initial = stamp(&file)?;
    let detected = arcsafe_formats::detect(&mut file)
        .ok()
        .map(|(format, _)| format);
    let (format, members) = match (detected, split) {
        (Some(Format::Zip), false) => (
            Format::Zip,
            zip_members(&mut ZipArchive::new(BufReader::new(&mut file))?)?,
        ),
        (Some(Format::Tar), false) => (Format::Tar, tar_members(&mut file)?),
        _ => {
            // The established format readers handle credentials, split volumes
            // and formats whose metadata this manager does not interpret.
            drop(file);
            let preview = plan::preview_with_credentials(&path, &[], password)?;
            let members = preview
                .entries()
                .iter()
                .map(|entry| Member {
                    name: entry.path.clone(),
                    kind: if entry.directory {
                        Kind::Directory
                    } else {
                        Kind::File
                    },
                    size: entry.size,
                    modified_unix: None,
                    mode: None,
                    comment: None,
                    link_target: None,
                    data: Data::Shared(entry.ordinal, entry.check.clone()),
                    times: Times::default(),
                    read_only: false,
                })
                .collect::<Vec<_>>();
            ensure!(
                stamp(&fsops::volume(&path)?)? == initial,
                "Archive changed while listing contents"
            );
            return Ok(Catalogue {
                format: preview.format(),
                members,
                path,
                stamp: initial,
                split,
            });
        }
    };
    ensure!(
        stamp(&file)? == initial,
        "Archive changed while listing contents"
    );
    fsops::identity_matches(&file, &path)?;
    Ok(Catalogue {
        format,
        members,
        path,
        stamp: initial,
        split,
    })
}

pub fn preview(archive: &Catalogue, index: usize, password: Option<&[u8]>) -> Result<Vec<u8>> {
    let member = archive
        .members
        .get(index)
        .context("Select a member to open")?;
    let mut result = Vec::new();
    if member.kind == Kind::File {
        let mut file = archive.open()?;
        ensure!(
            member.size <= PREVIEW_LIMIT,
            "In-app preview is limited to 1 MiB"
        );
        read_member(archive, &mut file, member, password, &mut result)?;
        ensure!(
            stamp(&file)? == archive.stamp,
            "Archive changed during preview"
        );
    } else if let Some(target) = &member.link_target {
        result.extend_from_slice(target.as_bytes());
    } else if member.kind == Kind::Symlink && matches!(member.data, Data::Zip(..)) {
        ensure!(member.size <= 4096, "Symbolic link target is too long");
        let mut file = archive.open()?;
        read_member(archive, &mut file, member, password, &mut result)?;
    } else {
        anyhow::bail!("This member has no supported file preview");
    }
    Ok(result)
}

fn zip_members<R: Read + Seek>(zip: &mut ZipArchive<R>) -> Result<Vec<Member>> {
    ensure!(zip.len() <= MAX_ENTRIES, "Archive exceeds the entry limit");
    ensure!(
        !zip.has_overlapping_entries()?,
        "Overlapping ZIP entries are unsupported in Manager"
    );
    let mut members = Vec::with_capacity(zip.len());
    let mut metadata_size = 0usize;
    for index in 0..zip.len() {
        let item = zip.by_index_raw(index)?;
        let name = item.name()?.into_owned();
        metadata_size += name.len() + item.comment().len();
        ensure!(
            metadata_size <= 16 * 1024 * 1024,
            "ZIP metadata exceeds the Manager budget"
        );
        let kind = if item.is_symlink() {
            Kind::Symlink
        } else {
            match item.unix_mode().unwrap_or(0) & 0o170000 {
                0 => {
                    if item.is_dir() {
                        Kind::Directory
                    } else {
                        Kind::File
                    }
                }
                0o040000 if item.is_dir() => Kind::Directory,
                0o100000 if !item.is_dir() => Kind::File,
                _ => Kind::Special,
            }
        };
        let times = zip_times(&item);
        members.push(Member {
            name,
            kind,
            size: item.size(),
            modified_unix: display_time(times.modified),
            mode: item.unix_mode(),
            comment: (!item.comment().is_empty()).then(|| item.comment().to_owned()),
            link_target: None,
            data: Data::Zip(index, (!item.encrypted()).then(|| item.crc32())),
            times,
            read_only: item.is_read_only() || item.external_attributes() & 1 != 0,
        });
    }
    normalize_members(&mut members)?;
    Ok(members)
}

fn tar_members(file: &mut File) -> Result<Vec<Member>> {
    let length = file.metadata()?.len();
    file.rewind()?;
    let mut tar = tar::Archive::new(BufReader::new(file));
    let mut members = Vec::new();
    for item in tar.entries_with_seek()? {
        let mut item = item?;
        ensure!(
            members.len() < MAX_ENTRIES,
            "Archive exceeds the entry limit"
        );
        let ty = item.header().entry_type();
        let kind = if ty.is_file() {
            Kind::File
        } else if ty.is_dir() {
            Kind::Directory
        } else if ty.is_symlink() {
            Kind::Symlink
        } else if ty.is_hard_link() {
            Kind::HardLink
        } else {
            Kind::Special
        };
        let name = String::from_utf8(item.path_bytes().into_owned())?;
        if kind == Kind::Directory && matches!(name.as_str(), "." | "./") {
            continue;
        }
        if kind == Kind::File {
            ensure!(
                item.raw_file_position()
                    .checked_add(item.size())
                    .is_some_and(|end| end <= length),
                "Truncated TAR member"
            );
            if let Some(extensions) = item.pax_extensions()? {
                for field in extensions {
                    ensure!(
                        !field?.key_bytes().starts_with(b"GNU.sparse."),
                        "Sparse TAR members are unsupported in Manager"
                    );
                }
            }
        }
        let times = Times {
            modified: item.header().mtime().ok().and_then(unix_time),
            ..Times::default()
        };
        members.push(Member {
            name,
            kind,
            size: item.size(),
            mode: item.header().mode().ok(),
            modified_unix: display_time(times.modified),
            comment: None,
            link_target: item
                .link_name_bytes()
                .map(|target| String::from_utf8(target.into_owned()))
                .transpose()?,
            data: Data::Tar(item.raw_file_position()),
            times,
            read_only: false,
        });
    }
    normalize_members(&mut members)?;
    Ok(members)
}

fn normalize_members(members: &mut [Member]) -> Result<()> {
    ensure!(
        members
            .iter()
            .all(|member| member.link_target.as_ref().is_none_or(|s| s.len() <= 4096)),
        "Oversized link target"
    );
    let mut entries = members
        .iter()
        .enumerate()
        .map(|(ordinal, member)| Entry {
            path: member.name.clone(),
            ordinal,
            size: member.size,
            directory: member.kind == Kind::Directory,
            check: Check::Directory,
            extent: None,
        })
        .collect::<Vec<_>>();
    plan::normalize_entries(&mut entries)?;
    for (member, entry) in members.iter_mut().zip(entries) {
        member.name = entry.path;
    }
    Ok(())
}

fn read_member(
    catalogue: &Catalogue,
    file: &mut File,
    member: &Member,
    password: Option<&[u8]>,
    output: &mut dyn Write,
) -> Result<()> {
    match &member.data {
        Data::Zip(index, crc) => {
            file.rewind()?;
            let mut zip = ZipArchive::new(BufReader::new(file))?;
            read_zip_member(&mut zip, *index, *crc, member, password, output)?;
        }
        Data::Tar(offset) => {
            file.seek(SeekFrom::Start(*offset))?;
            let mut input = file.take(member.size);
            transfer(&mut input, output, member.size, None)?;
        }
        Data::Shared(index, check) => {
            let mut found = false;
            let visit = |ordinal, input: &mut dyn Read| -> Result<()> {
                if ordinal == *index {
                    ensure!(!found, "Repeated member in decoder");
                    transfer(input, output, member.size, Some(check))?;
                    found = true;
                }
                Ok(())
            };
            if catalogue.split {
                let mut volumes =
                    Volumes::open(&catalogue.path)?.context("Archive parts changed")?;
                let selected = BTreeSet::from([*index]);
                volumes.stream(password, Some(&selected), 1, visit)?;
                volumes.unchanged()?;
            } else {
                arcsafe_formats::stream(file, catalogue.format, password, visit)?;
            }
            ensure!(found, "The archive member could not be opened");
        }
    }
    Ok(())
}

pub fn preview_content(bytes: &[u8]) -> (String, bool) {
    if let Ok(text) = std::str::from_utf8(bytes)
        && !text.chars().any(|c| {
            (c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
                || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
    {
        return (text.to_owned(), false);
    }
    use std::fmt::Write as _;
    let mut hex = String::new();
    for (index, row) in bytes[..bytes.len().min(4096)].chunks(16).enumerate() {
        let _ = write!(hex, "{:08x}  ", index * 16);
        for byte in row {
            let _ = write!(hex, "{byte:02x} ");
        }
        hex.push('\n');
    }
    (hex, bytes.len() > 4096)
}

fn read_zip_member<R: Read + Seek>(
    zip: &mut ZipArchive<R>,
    index: usize,
    crc: Option<u32>,
    member: &Member,
    password: Option<&[u8]>,
    output: &mut dyn Write,
) -> Result<String> {
    let mut input = if let Some(secret) = password {
        zip.by_index_decrypt(index, secret)?
    } else {
        zip.by_index(index)?
    };
    ensure!(
        plan::normalized_name(&input.name()?, input.is_dir())? == member.name
            && input.size() == member.size,
        "ZIP member changed"
    );
    transfer(
        &mut input,
        output,
        member.size,
        crc.map(Check::Crc32).as_ref(),
    )
}

fn transfer(
    input: &mut dyn Read,
    output: &mut dyn Write,
    size: u64,
    check: Option<&Check>,
) -> Result<String> {
    let mut input = input.take(size.saturating_add(1));
    let mut crc = crc32fast::Hasher::new();
    let mut hash = blake3::Hasher::new();
    let mut bytes = 0u64;
    let mut buffer = [0; 64 * 1024];
    loop {
        let n = input.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        bytes += n as u64;
        ensure!(bytes <= size, "Archive member exceeds its recorded size");
        let block = &buffer[..n];
        output.write_all(block)?;
        crc.update(block);
        hash.update(block);
    }
    let digest = hash.finalize().to_hex().to_string();
    ensure!(bytes == size, "Truncated archive member");
    match check {
        Some(Check::Crc32(expected)) => {
            ensure!(crc.finalize() == *expected, "Archive member CRC mismatch")
        }
        Some(Check::Blake3(expected)) => {
            ensure!(digest == *expected, "Archive member fingerprint mismatch")
        }
        _ => {}
    }
    Ok(digest)
}

fn stamp(file: &File) -> Result<(u64, SystemTime)> {
    let metadata = file.metadata()?;
    Ok((metadata.len(), metadata.modified()?))
}

fn unix_time(seconds: u64) -> Option<SystemTime> {
    UNIX_EPOCH.checked_add(Duration::from_secs(seconds))
}

fn display_time(time: Option<SystemTime>) -> Option<i64> {
    time.and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .and_then(|d| i64::try_from(d.as_secs()).ok())
}

pub fn display_date(seconds: i64) -> Option<String> {
    chrono::DateTime::from_timestamp(seconds, 0)
        .map(|date| date.format("%Y-%m-%d %H:%M UTC").to_string())
}

const WINDOWS_EPOCH_TICKS: u64 = 116_444_736_000_000_000;

fn filetime(ticks: u64) -> Option<SystemTime> {
    if ticks == 0 {
        return None;
    }
    let difference = ticks.abs_diff(WINDOWS_EPOCH_TICKS);
    let duration = Duration::new(
        difference / 10_000_000,
        (difference % 10_000_000) as u32 * 100,
    );
    if ticks >= WINDOWS_EPOCH_TICKS {
        UNIX_EPOCH.checked_add(duration)
    } else {
        UNIX_EPOCH.checked_sub(duration)
    }
}

fn zip_times<R: Read>(item: &zip::read::ZipFile<'_, R>) -> Times {
    let mut result = Times::default();
    if let Some(ExtraField::ExtendedTimestamp(time)) = item
        .extra_data_fields()
        .find(|e| matches!(e, ExtraField::ExtendedTimestamp(_)))
    {
        result = Times {
            modified: time.mod_time().and_then(|v| unix_time(v.into())),
            accessed: time.ac_time().and_then(|v| unix_time(v.into())),
            created: time.cr_time().and_then(|v| unix_time(v.into())),
        };
    }
    if let Some(ExtraField::Ntfs(time)) = item
        .extra_data_fields()
        .find(|e| matches!(e, ExtraField::Ntfs(_)))
    {
        result.modified = filetime(time.mtime()).or(result.modified);
        result.accessed = filetime(time.atime()).or(result.accessed);
        result.created = filetime(time.ctime()).or(result.created);
    }
    if result.modified.is_none() {
        result.modified = item.last_modified().and_then(|time| {
            let date = chrono::NaiveDate::from_ymd_opt(
                time.year().into(),
                time.month().into(),
                time.day().into(),
            )?;
            let local = date.and_hms_opt(
                time.hour().into(),
                time.minute().into(),
                time.second().into(),
            )?;
            let timestamp = chrono::Local
                .from_local_datetime(&local)
                .earliest()?
                .timestamp();
            unix_time(timestamp.try_into().ok()?)
        });
    }
    result
}
