use crate::{Format, Inspection, rar, seven, zip_format};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum VolumeKind {
    ZipChunks,
    SevenChunks,
    ZipDisks,
    Rar,
}

impl VolumeKind {
    pub fn format(self) -> Format {
        match self {
            Self::ZipChunks | Self::ZipDisks => Format::Zip,
            Self::SevenChunks => Format::SevenZip,
            Self::Rar => Format::Rar,
        }
    }
}

pub fn inspect(kind: VolumeKind, files: &mut [File]) -> Result<Inspection> {
    inspect_with_password(kind, files, None)
}

pub fn inspect_with_password(
    kind: VolumeKind,
    files: &mut [File],
    password: Option<&[u8]>,
) -> Result<Inspection> {
    let mut info = Inspection::new(kind.format(), true);
    info.volume_count = Some(files.len());
    match kind {
        VolumeKind::ZipChunks => zip_format::index_joined(Joined::new(files)?, &mut info),
        VolumeKind::ZipDisks => zip_format::index_joined(DiskZip::new(files, false)?, &mut info),
        VolumeKind::SevenChunks => {
            seven::index_joined(&mut Joined::new(files)?, &mut info, password)
        }
        VolumeKind::Rar => rar::index_volumes(files, &mut info, password),
    }
    .context("Cannot read the complete volume set. A final part may be missing or damaged")?;
    info.max_refusal = Some("Max-Space is unavailable for this split layout or build".into());
    Ok(info)
}

pub fn inspect_volumes_for_cut(kind: VolumeKind, files: &mut [File]) -> Result<Inspection> {
    let mut info = Inspection::new(kind.format(), true);
    info.volume_count = Some(files.len());
    match kind {
        VolumeKind::ZipChunks => zip_format::index_for_cut(Joined::new(files)?, &mut info)?,
        VolumeKind::ZipDisks => {
            zip_format::index_disk_zip_for_cut(DiskZip::new(files, true)?, &mut info)?
        }
        VolumeKind::SevenChunks => seven::index(&mut Joined::new(files)?, &mut info, None)?,
        VolumeKind::Rar => rar::index_volumes_for_cut(files, &mut info)?,
    }
    Ok(info)
}

pub fn stream(
    kind: VolumeKind,
    files: &mut [File],
    password: Option<&[u8]>,
    selected: Option<&std::collections::BTreeSet<usize>>,
    visit: impl FnMut(usize, &mut dyn Read) -> Result<()>,
) -> Result<()> {
    stream_with_threads(kind, files, password, selected, 1, visit)
}

pub fn stream_with_threads(
    kind: VolumeKind,
    files: &mut [File],
    password: Option<&[u8]>,
    selected: Option<&std::collections::BTreeSet<usize>>,
    threads: u32,
    visit: impl FnMut(usize, &mut dyn Read) -> Result<()>,
) -> Result<()> {
    match kind {
        VolumeKind::ZipChunks => zip_format::stream(Joined::new(files)?, password, selected, visit),
        VolumeKind::ZipDisks => {
            zip_format::stream(DiskZip::new(files, false)?, password, selected, visit)
        }
        VolumeKind::SevenChunks => {
            seven::stream(&mut Joined::new(files)?, password, threads, visit)
        }
        VolumeKind::Rar => rar::stream_volumes(files, password, visit),
    }
}

pub struct Joined<'a> {
    files: &'a mut [File],
    offsets: Vec<u64>,
    pos: u64,
}

impl<'a> Joined<'a> {
    fn new(files: &'a mut [File]) -> Result<Self> {
        Self::open(files, false)
    }

    /// A validated retained prefix may end in empty volumes.
    pub fn retained(files: &'a mut [File]) -> Result<Self> {
        Self::open(files, true)
    }

    fn open(files: &'a mut [File], allow_empty: bool) -> Result<Self> {
        let mut offsets = vec![0u64];
        for file in files.iter() {
            let len = file.metadata()?.len();
            ensure!(allow_empty || len > 0, "Archive volume is empty");
            offsets.push(
                offsets
                    .last()
                    .unwrap()
                    .checked_add(len)
                    .context("Volume size overflow")?,
            );
        }
        Ok(Self {
            files,
            offsets,
            pos: 0,
        })
    }

    fn len(&self) -> u64 {
        *self.offsets.last().unwrap()
    }

    fn offset(&self, disk: usize, relative: u64) -> Result<u64> {
        let base = *self
            .offsets
            .get(disk)
            .context("ZIP refers to a missing disk")?;
        let end = *self
            .offsets
            .get(disk + 1)
            .context("ZIP refers to a missing disk")?;
        ensure!(
            relative < end - base,
            "ZIP record offset exceeds its volume"
        );
        Ok(base + relative)
    }
}

impl Read for Joined<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() || self.pos >= self.len() {
            return Ok(0);
        }
        let disk = self.offsets.partition_point(|&start| start <= self.pos) - 1;
        let n = (self.offsets[disk + 1] - self.pos).min(buffer.len() as u64) as usize;
        let file = &mut self.files[disk];
        file.seek(SeekFrom::Start(self.pos - self.offsets[disk]))?;
        let count = file.read(&mut buffer[..n])?;
        if count == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.pos += count as u64;
        Ok(count)
    }
}

impl Seek for Joined<'_> {
    fn seek(&mut self, seek: SeekFrom) -> io::Result<u64> {
        self.pos = match seek {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::Current(n) => self.pos.checked_add_signed(n),
            SeekFrom::End(n) => self.len().checked_add_signed(n),
        }
        .ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.pos)
    }
}

// PKWARE disk offsets are relative to each numbered disk. Present the decoder with
// normalized central metadata in memory, leaving the payload and every part untouched.
struct DiskZip<'a> {
    joined: Joined<'a>,
    central: u64,
    directory: Vec<u8>,
}

impl<'a> DiskZip<'a> {
    fn new(files: &'a mut [File], for_cut: bool) -> Result<Self> {
        const DIRECTORY_LIMIT: u64 = 32 * 1024 * 1024;
        let mut joined = Joined::new(files)?;
        let last = joined.files.len() - 1;
        let scan = (joined.len() - joined.offsets[last]).min(65_557);
        joined.seek(SeekFrom::End(-(scan as i64)))?;
        let mut tail = vec![0; scan as usize];
        joined.read_exact(&mut tail)?;
        let end = tail
            .windows(22)
            .enumerate()
            .rev()
            .find(|(index, record)| {
                record.starts_with(b"PK\x05\x06")
                    && index + 22 + usize::from(word(record, 20)) == tail.len()
            })
            .map(|(index, _)| index)
            .context("Missing final ZIP directory record")?;
        let footer = &tail[end..];
        let end_pos = joined.len() - scan + end as u64;
        let (central_disk, relative, size, count, footer_pos) =
            disk_directory(&mut joined, last, end_pos, footer, for_cut)?;
        ensure!(
            count <= crate::MAX_ENTRIES as u64,
            "ZIP exceeds the entry limit"
        );
        let central = if size == 0 {
            footer_pos
        } else {
            joined.offset(central_disk, relative)?
        };
        ensure!(
            size <= DIRECTORY_LIMIT && central.checked_add(size) == Some(footer_pos),
            "Unsupported or incomplete split ZIP central directory"
        );
        joined.seek(SeekFrom::Start(central))?;
        let mut original_directory = vec![0; size as usize];
        joined.read_exact(&mut original_directory)?;
        let mut directory = Vec::with_capacity(size as usize);
        let mut offset = 0;
        for _ in 0..count {
            let header = original_directory
                .get(offset..offset + 46)
                .context("Truncated split ZIP central header")?;
            ensure!(
                header.starts_with(b"PK\x01\x02"),
                "Invalid split ZIP central header"
            );
            let name_end = offset + 46 + usize::from(word(header, 28));
            let extra_end = name_end + usize::from(word(header, 30));
            let record_end = extra_end + usize::from(word(header, 32));
            ensure!(
                record_end <= original_directory.len(),
                "Truncated split ZIP central record"
            );
            let extra = &original_directory[name_end..extra_end];
            let (header, new_extra) = rebase_header(&joined, central, header, extra)?;
            directory.extend(header);
            directory.extend_from_slice(&original_directory[offset + 46..name_end]);
            directory.extend_from_slice(&new_extra);
            directory.extend_from_slice(&original_directory[extra_end..record_end]);
            offset = record_end;
        }
        ensure!(
            offset == original_directory.len(),
            "Split ZIP central directory record count differs from its size"
        );
        let size = directory.len() as u64;
        ensure!(
            size <= DIRECTORY_LIMIT,
            "Normalized ZIP directory exceeds the buffer limit"
        );
        append_directory_end(&mut directory, central, size, count, footer)?;
        joined.rewind()?;
        Ok(Self {
            joined,
            central,
            directory,
        })
    }
}

impl Read for DiskZip<'_> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        let pos = self.joined.pos;
        if pos < self.central {
            let count = (self.central - pos).min(output.len() as u64) as usize;
            return self.joined.read(&mut output[..count]);
        }
        let offset = usize::try_from(pos - self.central).unwrap_or(usize::MAX);
        let n = self
            .directory
            .get(offset..)
            .unwrap_or_default()
            .read(output)?;
        self.joined.pos += n as u64;
        Ok(n)
    }
}

impl Seek for DiskZip<'_> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        if let SeekFrom::End(offset) = pos {
            let end = self
                .central
                .checked_add(self.directory.len() as u64)
                .ok_or(io::ErrorKind::InvalidInput)?;
            self.joined.seek(SeekFrom::Start(
                end.checked_add_signed(offset)
                    .ok_or(io::ErrorKind::InvalidInput)?,
            ))
        } else {
            self.joined.seek(pos)
        }
    }
}

type DirectoryLocation = (usize, u64, u64, u64, u64);

fn disk_directory(
    joined: &mut Joined<'_>,
    last: usize,
    end: u64,
    footer: &[u8],
    for_cut: bool,
) -> Result<DirectoryLocation> {
    let mut locator = [0; 20];
    if let Some(start) = end.checked_sub(20) {
        joined.seek(SeekFrom::Start(start))?;
        joined.read_exact(&mut locator)?;
    }
    if locator.starts_with(b"PK\x06\x07") {
        let disk = dword(&locator, 4) as usize;
        ensure!(
            dword(&locator, 16) as usize == last + 1,
            "ZIP64 volume count differs from the files found"
        );
        let record_at = joined.offset(disk, qword(&locator, 8))?;
        joined.seek(SeekFrom::Start(record_at))?;
        let mut record = [0; 56];
        joined.read_exact(&mut record)?;
        let record_size = qword(&record, 4);
        ensure!(
            record.starts_with(b"PK\x06\x06")
                && record_size >= 44
                && record_at
                    .checked_add(12)
                    .and_then(|n| n.checked_add(record_size))
                    == end.checked_sub(20)
                && dword(&record, 16) as usize == disk,
            "Invalid split ZIP64 end record"
        );
        if for_cut {
            let classic_or_wide = |classic, sentinel, wide| classic == sentinel || classic == wide;
            ensure!(
                disk == last
                    && dword(&record, 20) as usize == last
                    && record_size == 44
                    && qword(&record, 24) == qword(&record, 32)
                    && classic_or_wide(
                        u64::from(word(footer, 4)),
                        u64::from(u16::MAX),
                        last as u64
                    )
                    && classic_or_wide(
                        u64::from(word(footer, 6)),
                        u64::from(u16::MAX),
                        last as u64
                    )
                    && classic_or_wide(
                        u64::from(word(footer, 8)),
                        u64::from(u16::MAX),
                        qword(&record, 24)
                    )
                    && classic_or_wide(
                        u64::from(word(footer, 10)),
                        u64::from(u16::MAX),
                        qword(&record, 32)
                    )
                    && classic_or_wide(
                        u64::from(dword(footer, 12)),
                        u64::from(u32::MAX),
                        qword(&record, 40)
                    )
                    && classic_or_wide(
                        u64::from(dword(footer, 16)),
                        u64::from(u32::MAX),
                        qword(&record, 48)
                    ),
                "Max-Space requires consistent ZIP64 directory records entirely on the final disk"
            );
        }
        Ok((
            dword(&record, 20) as usize,
            qword(&record, 48),
            qword(&record, 40),
            qword(&record, 32),
            record_at,
        ))
    } else {
        ensure!(
            usize::from(word(footer, 4)) == last,
            "ZIP directory disk count differs from the files found; a volume may be missing"
        );
        ensure!(
            word(footer, 10) != u16::MAX
                && dword(footer, 12) != u32::MAX
                && dword(footer, 16) != u32::MAX,
            "Missing ZIP64 directory locator"
        );
        if for_cut {
            ensure!(
                usize::from(word(footer, 6)) == last && word(footer, 8) == word(footer, 10),
                "Max-Space requires the ZIP central directory entirely on the final disk"
            );
        }
        Ok((
            usize::from(word(footer, 6)),
            u64::from(dword(footer, 16)),
            u64::from(dword(footer, 12)),
            u64::from(word(footer, 10)),
            end,
        ))
    }
}

fn rebase_header<'a>(
    joined: &Joined<'_>,
    central: u64,
    header: &[u8],
    extra: &'a [u8],
) -> Result<([u8; 46], std::borrow::Cow<'a, [u8]>)> {
    let mut patched: [u8; 46] = header.try_into().unwrap();
    let has_offset64 = dword(header, 42) == u32::MAX;
    let has_disk64 = word(header, 34) == u16::MAX;
    let size_fields = 8
        * (usize::from(dword(header, 20) == u32::MAX) + usize::from(dword(header, 24) == u32::MAX));
    let mut old_zip64 = None;
    if has_offset64 || has_disk64 {
        old_zip64 = zip64_extra(extra)?;
        ensure!(
            old_zip64.as_ref().is_some_and(|(_, field)| field.len()
                >= size_fields + usize::from(has_offset64) * 8 + usize::from(has_disk64) * 4),
            "Missing ZIP64 disk or header offset"
        );
    }
    let field = old_zip64.as_ref().map_or(&[][..], |(_, field)| *field);
    let relative = if has_offset64 {
        qword(field, size_fields)
    } else {
        u64::from(dword(header, 42))
    };
    let disk = if has_disk64 {
        dword(field, size_fields + usize::from(has_offset64) * 8) as usize
    } else {
        usize::from(word(header, 34))
    };
    let local = joined.offset(disk, relative)?;
    ensure!(
        local < central,
        "ZIP local header overlaps the central directory"
    );
    patched[34..36].fill(0);
    let needs_offset64 = has_offset64 || local >= u64::from(u32::MAX);
    let offset = if needs_offset64 {
        u32::MAX
    } else {
        local as u32
    };
    patched[42..46].copy_from_slice(&offset.to_le_bytes());
    if !needs_offset64 && !has_disk64 {
        return Ok((patched, std::borrow::Cow::Borrowed(extra)));
    }
    let field = match old_zip64 {
        Some(found) => Some(found),
        None => zip64_extra(extra)?,
    };
    let (at, old) = field.unwrap_or((extra.len(), &[]));
    ensure!(old.len() >= size_fields, "ZIP64 entry sizes are missing");
    let mut normalized = extra[..at].to_vec();
    let new_size = size_fields + 8 * usize::from(needs_offset64);
    if new_size != 0 {
        normalized.extend(1u16.to_le_bytes());
        normalized.extend((new_size as u16).to_le_bytes());
        normalized.extend_from_slice(&old[..size_fields]);
        if needs_offset64 {
            normalized.extend(local.to_le_bytes());
        }
    }
    if field.is_some() {
        normalized.extend_from_slice(&extra[at + 4 + old.len()..]);
    }
    patched[30..32].copy_from_slice(
        &u16::try_from(normalized.len())
            .context("Normalized ZIP fields exceed the format limit")?
            .to_le_bytes(),
    );
    Ok((patched, std::borrow::Cow::Owned(normalized)))
}

fn zip64_extra(extra: &[u8]) -> Result<Option<(usize, &[u8])>> {
    let mut at = 0;
    while at < extra.len() {
        let header = extra.get(at..at + 4).context("Truncated ZIP extra field")?;
        let end = at + 4 + usize::from(word(header, 2));
        let data = extra
            .get(at + 4..end)
            .context("Truncated ZIP extra field payload")?;
        if word(header, 0) == 1 {
            return Ok(Some((at, data)));
        }
        at = end;
    }
    Ok(None)
}

fn append_directory_end(
    directory: &mut Vec<u8>,
    start: u64,
    size: u64,
    count: u64,
    footer: &[u8],
) -> Result<()> {
    if start >= u64::from(u32::MAX) || size >= u64::from(u32::MAX) || count >= u64::from(u16::MAX) {
        let end = start
            .checked_add(size)
            .context("Virtual ZIP64 footer offset overflow")?;
        directory.extend_from_slice(b"PK\x06\x06");
        directory.extend(44u64.to_le_bytes());
        directory.extend(45u16.to_le_bytes());
        directory.extend(45u16.to_le_bytes());
        directory.extend([0; 8]);
        for field in [count, count, size, start] {
            directory.extend(field.to_le_bytes());
        }
        directory.extend_from_slice(b"PK\x06\x07");
        directory.extend(0u32.to_le_bytes());
        directory.extend(end.to_le_bytes());
        directory.extend(1u32.to_le_bytes());
    }
    directory.extend_from_slice(b"PK\x05\x06");
    directory.extend([0; 4]);
    let count = u16::try_from(count).unwrap_or(u16::MAX).to_le_bytes();
    directory.extend(count);
    directory.extend(count);
    directory.extend(u32::try_from(size).unwrap_or(u32::MAX).to_le_bytes());
    directory.extend(u32::try_from(start).unwrap_or(u32::MAX).to_le_bytes());
    directory.extend_from_slice(&footer[20..]);
    Ok(())
}

fn word(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(bytes[at..at + 2].try_into().unwrap())
}
fn dword(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}
fn qword(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}
