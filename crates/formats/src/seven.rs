use super::*;
use sevenz_rust2::{Archive, ArchiveReader, BlockDecoder, Error, Password};
use std::collections::HashMap;

const SIGNATURE: u64 = 32;
const MAX_HEADER: u64 = 8 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SevenTail {
    pub start: u64,
    pub bytes: Vec<u8>,
}

pub struct SevenCut {
    archive: Archive,
}

fn check_header(file: &mut (impl Read + Seek)) -> Result<()> {
    let len = file.seek(SeekFrom::End(0))?;
    file.rewind()?;
    let mut header = [0u8; SIGNATURE as usize];
    file.read_exact(&mut header)?;
    let offset = u64::from_le_bytes(header[12..20].try_into()?);
    let size = u64::from_le_bytes(header[20..28].try_into()?);
    ensure!(
        size <= MAX_HEADER
            && SIGNATURE
                .checked_add(offset)
                .and_then(|n| n.checked_add(size))
                .is_some_and(|n| n <= len),
        "7z directory is oversized or lies outside the source"
    );
    file.rewind()?;
    Ok(())
}

pub fn index(file: &mut (impl Read + Seek), info: &mut Inspection) -> Result<()> {
    if let Some(archive) = index_members(file, info)?
        && info.max_refusal.is_none()
        && !archive.files.is_empty()
    {
        match prove_cut(file, &archive, &mut info.entries) {
            Ok(tail) => info.seven_tail = tail,
            Err(err) => info.max_refusal = Some(format!("{err:#}")),
        }
    }
    Ok(())
}

pub(crate) fn index_joined(file: &mut (impl Read + Seek), info: &mut Inspection) -> Result<()> {
    index_members(file, info)?;
    Ok(())
}

fn index_members(file: &mut (impl Read + Seek), info: &mut Inspection) -> Result<Option<Archive>> {
    check_header(file)?;
    let archive = match Archive::read(file, &Password::empty()) {
        Ok(archive) => archive,
        Err(Error::PasswordRequired) => {
            info.encrypted = Some(true);
            info.safe_refusal =
                Some("Encrypted 7z directories are unsupported in this build".into());
            info.max_refusal = info.safe_refusal.clone();
            return Ok(None);
        }
        Err(err) => return Err(err.into()),
    };
    info.encrypted = Some(
        archive
            .blocks
            .iter()
            .flat_map(|b| &b.coders)
            .any(|coder| coder.encoder_method_id() == [0x06, 0xf1, 0x07, 0x01]),
    );
    ensure!(
        archive.files.len() <= MAX_ENTRIES,
        "7z exceeds the entry limit"
    );
    let mut counts = vec![0u32; archive.blocks.len()];
    for block in archive.stream_map.file_block_index.iter().flatten() {
        *counts
            .get_mut(*block)
            .context("Invalid 7z block reference")? += 1;
    }
    info.solid = Some(archive.is_solid || counts.iter().any(|&count| count > 1));
    for (ordinal, entry) in archive.files.iter().enumerate() {
        let unix_mode = (entry.windows_attributes >> 16) & 0o170000;
        ensure!(
            !entry.is_anti_item
                && (!entry.has_windows_attributes
                    || entry.windows_attributes & 0x400 == 0
                        && matches!(unix_mode, 0 | 0o100000 | 0o040000)),
            "Unsupported 7z entry type at index {ordinal}"
        );
        ensure!(
            !entry.is_directory || entry.size == 0,
            "7z directory contains data"
        );
        ensure!(
            entry.name.len() <= MAX_NAME,
            "7z path exceeds the name limit"
        );
        let check = if entry.is_directory {
            Check::Directory
        } else if entry.has_crc {
            Check::Crc32(u32::try_from(entry.crc)?)
        } else if !entry.has_stream && entry.size == 0 {
            Check::Crc32(0)
        } else {
            Check::Decoder
        };
        info.entries.push(Entry {
            ordinal,
            path: entry.name.replace('\\', "/"),
            directory: entry.is_directory,
            size: entry.size,
            check,
            extent: None,
        });
    }
    if info.encrypted == Some(true) {
        info.safe_refusal = Some("Encrypted 7z payloads are unsupported in this build".into());
        info.max_refusal = info.safe_refusal.clone();
    }
    Ok(Some(archive))
}

fn prove_cut(
    file: &mut (impl Read + Seek),
    archive: &Archive,
    entries: &mut [Entry],
) -> Result<Option<SevenTail>> {
    let count = archive.blocks.len();
    if count == 0 {
        ensure!(
            entries.iter().all(|e| e.size == 0),
            "7z metadata-only index contains a data entry"
        );
        return Ok(None);
    }
    let sizes = archive.pack_sizes();
    let map = &archive.stream_map;
    let offsets = map.pack_stream_offsets();
    ensure!(
        count == sizes.len()
            && count == offsets.len()
            && map
                .block_first_pack_stream_index()
                .iter()
                .copied()
                .eq(0..count),
        "7z must have one isolated packed stream per block"
    );
    let base = SIGNATURE
        .checked_add(archive.pack_pos())
        .context("7z packed position overflow")?;
    let mut next = base;
    for (block, (&offset, &packed)) in offsets.iter().zip(sizes).enumerate() {
        let first = *map
            .block_first_file_index
            .get(block)
            .context("Missing 7z block members")?;
        let password = Password::empty();
        let decoder = BlockDecoder::new(1, block, archive, &password, &mut *file);
        let end = first
            .checked_add(decoder.entry_count())
            .context("7z block member index overflow")?;
        let members = entries
            .get_mut(first..end)
            .context("7z block exceeds the file index")?;
        let start = base
            .checked_add(offset)
            .context("7z packed offset overflow")?;
        ensure!(
            !members.is_empty() && start == next && packed > 0,
            "7z packed ranges must be contiguous and contain files"
        );
        let mut unpacked = 0u64;
        for entry in members {
            ensure!(
                map.file_block_index.get(entry.ordinal) == Some(&Some(block))
                    && archive.files[entry.ordinal].has_stream
                    && entry.extent.is_none()
                    && matches!(entry.check, Check::Crc32(_))
                    && !entry.directory,
                "7z block must map to contiguous checksummed regular files"
            );
            unpacked = unpacked
                .checked_add(entry.size)
                .context("7z block size overflow")?;
            entry.extent = Some(Extent {
                header: start,
                data: start,
                packed,
                method: 7,
            });
        }
        ensure!(
            unpacked == archive.blocks[block].get_unpack_size(),
            "7z member sizes differ from the block's unpacked size"
        );
        next = next
            .checked_add(packed)
            .context("7z packed extent overflow")?;
    }
    ensure!(
        entries.iter().all(|entry| entry.extent.is_some()
            || (entry.size == 0
                && !archive.files[entry.ordinal].has_stream
                && map.file_block_index.get(entry.ordinal) == Some(&None))),
        "Unmapped 7z data member"
    );
    let len = file.seek(SeekFrom::End(0))?;
    let count = len
        .checked_sub(next)
        .context("7z packed streams extend beyond source")?;
    ensure!(
        count > 0 && count <= MAX_HEADER,
        "7z header tail is missing or too large for the journal"
    );
    file.seek(SeekFrom::Start(next))?;
    let mut bytes = vec![0u8; count as usize];
    file.read_exact(&mut bytes)?;
    let tail = SevenTail { start: next, bytes };
    let reconstructed = Archive::read(
        &mut VirtualSource::new(file, base, &tail)?,
        &Password::empty(),
    )
    .context("7z directory depends on bytes inside the packed region")?;
    ensure!(
        reconstructed.files.len() == archive.files.len()
            && reconstructed.pack_sizes() == archive.pack_sizes(),
        "7z directory could not be reconstructed"
    );
    Ok(Some(tail))
}

pub fn stream(
    file: &mut (impl Read + Seek),
    threads: u32,
    mut visit: impl FnMut(usize, &mut dyn Read) -> Result<()>,
) -> Result<()> {
    file.rewind()?;
    let mut reader = ArchiveReader::new(file, Password::empty())?;
    reader.set_thread_count(threads);
    let mut names = HashMap::new();
    for (index, file) in reader.archive().files.iter().enumerate() {
        ensure!(
            names.insert(file.name.clone(), index).is_none(),
            "Duplicate 7z member name"
        );
    }
    let mut failure = None;
    reader
        .for_each_entries(|entry, input| {
            let Some(&index) = names.get(&entry.name) else {
                return Err(Error::Other("Unexpected 7z entry".into()));
            };
            if let Err(error) = visit(index, input) {
                failure = Some(error);
                return Err(Error::Other("Extraction stopped".into()));
            }
            Ok(failure.is_none())
        })
        .or_else(|err| if failure.is_some() { Ok(()) } else { Err(err) })?;
    if let Some(err) = failure {
        return Err(err);
    }
    Ok(())
}

impl SevenCut {
    pub fn new(file: &mut (impl Read + Seek), tail: &SevenTail) -> Result<Self> {
        let remaining = file.seek(SeekFrom::End(0))?;
        let archive = Archive::read(
            &mut VirtualSource::new(file, remaining, tail)?,
            &Password::empty(),
        )?;
        Ok(Self { archive })
    }

    pub fn decode_block(
        &self,
        file: &mut (impl Read + Seek),
        entries: &[Entry],
        mut visit: impl FnMut(usize, &mut dyn Read) -> Result<()>,
    ) -> Result<()> {
        let first = entries.first().context("7z block has no planned members")?;
        let block = self
            .archive
            .stream_map
            .file_block_index
            .get(first.ordinal)
            .copied()
            .flatten()
            .context("Missing 7z block")?;
        let extent = first.extent.as_ref().context("Missing 7z extent")?;
        let pack = *self
            .archive
            .stream_map
            .block_first_pack_stream_index()
            .get(block)
            .context("Missing 7z pack index")?;
        let offset = *self
            .archive
            .stream_map
            .pack_stream_offsets()
            .get(pack)
            .context("Missing 7z pack offset")?;
        let available = file.seek(SeekFrom::End(0))?;
        ensure!(
            SIGNATURE
                .checked_add(self.archive.pack_pos())
                .and_then(|n| n.checked_add(offset))
                == Some(extent.data)
                && self.archive.pack_sizes().get(pack) == Some(&extent.packed)
                && extent
                    .data
                    .checked_add(extent.packed)
                    .is_some_and(|n| n <= available),
            "7z block does not match the planned physical range"
        );
        let first_ordinal = self.archive.stream_map.block_first_file_index[block];
        let password = Password::empty();
        let decoder = BlockDecoder::new(1, block, &self.archive, &password, file);
        ensure!(
            decoder.entry_count() == entries.len()
                && entries.iter().enumerate().all(|(index, entry)| {
                    entry.ordinal == first_ordinal + index && entry.extent.as_ref() == Some(extent)
                }),
            "7z block members disagree with the extraction plan"
        );
        let mut next = 0;
        let mut result = Ok(());
        let complete = decoder.for_each_entries(&mut |member, input| {
            let entry = entries
                .get(next)
                .ok_or(Error::Other("Unexpected 7z member".into()))?;
            if member.size != entry.size
                || !member.has_crc
                || Check::Crc32(member.crc as u32) != entry.check
            {
                return Err(Error::Other(
                    "7z block metadata disagrees with the extraction plan".into(),
                ));
            }
            result = visit(next, input);
            next += 1;
            Ok(result.is_ok())
        })?;
        result?;
        ensure!(
            complete && next == entries.len(),
            "7z decoder omitted planned members"
        );
        Ok(())
    }

    pub fn decode_packed_block(
        &self,
        packed: &[u8],
        entries: &[Entry],
        visit: impl FnMut(usize, &mut dyn Read) -> Result<()>,
    ) -> Result<()> {
        let extent = entries
            .first()
            .and_then(|entry| entry.extent.as_ref())
            .context("Missing 7z extent")?;
        ensure!(
            packed.len() as u64 == extent.packed,
            "Incomplete 7z packed block"
        );
        self.decode_block(
            &mut PackedBlock {
                start: extent.data,
                bytes: io::Cursor::new(packed),
            },
            entries,
            visit,
        )
    }
}

// BlockDecoder seeks to physical offsets from the index even when the bytes are buffered.
struct PackedBlock<'a> {
    start: u64,
    bytes: io::Cursor<&'a [u8]>,
}

impl Read for PackedBlock<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.bytes.read(buffer)
    }
}

impl Seek for PackedBlock<'_> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        let relative = match position {
            SeekFrom::Start(absolute) => SeekFrom::Start(
                absolute
                    .checked_sub(self.start)
                    .ok_or_else(|| io::Error::other("Seek before the buffered 7z block"))?,
            ),
            other => other,
        };
        self.bytes
            .seek(relative)?
            .checked_add(self.start)
            .ok_or_else(|| io::Error::other("Buffered 7z offset overflow"))
    }
}

struct VirtualSource<'a, R> {
    file: &'a mut R,
    kept: u64,
    tail: &'a SevenTail,
    pos: u64,
    len: u64,
}

impl<'a, R> VirtualSource<'a, R> {
    fn new(file: &'a mut R, current: u64, tail: &'a SevenTail) -> Result<Self> {
        let len = tail
            .start
            .checked_add(tail.bytes.len() as u64)
            .context("7z virtual length overflow")?;
        ensure!(
            current >= SIGNATURE && current <= len,
            "Invalid 7z retained length"
        );
        Ok(Self {
            file,
            kept: current.min(tail.start),
            tail,
            pos: 0,
            len,
        })
    }
}

impl<R: Read + Seek> Read for VirtualSource<'_, R> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if bytes.is_empty() || self.pos >= self.len {
            return Ok(0);
        }
        let n = if self.pos < self.kept {
            let n = bytes
                .len()
                .min((self.kept - self.pos).min(usize::MAX as u64) as usize);
            self.file.seek(SeekFrom::Start(self.pos))?;
            self.file.read(&mut bytes[..n])?
        } else if self.pos >= self.tail.start {
            let data = &self.tail.bytes[(self.pos - self.tail.start) as usize..];
            let n = bytes.len().min(data.len());
            bytes[..n].copy_from_slice(&data[..n]);
            n
        } else {
            return Err(io::Error::other(
                "7z decoder tried to access a released packed range",
            ));
        };
        self.pos += n as u64;
        Ok(n)
    }
}
impl<R> Seek for VirtualSource<'_, R> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.pos = match position {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(n) => self.len.checked_add_signed(n),
            SeekFrom::Current(n) => self.pos.checked_add_signed(n),
        }
        .ok_or_else(|| io::Error::other("Invalid 7z seek"))?;
        Ok(self.pos)
    }
}
