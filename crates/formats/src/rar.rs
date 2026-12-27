use super::*;
use std::io::{SeekFrom, Write};
use std::ops::Range;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
mod split_cut;
pub use split_cut::decode_split_rar_range;

fn open_bounded(
    file: &mut File,
    header_budget: u64,
    password: Option<&[u8]>,
) -> Result<rars::Archive> {
    file.rewind()?;
    let options = password_options(password)
        .with_max_header_count((MAX_ENTRIES + 64) as u64)
        .with_max_header_bytes(header_budget);
    Ok(rars::ArchiveReader::read_reader_with_options(
        file.try_clone()?,
        options,
    )?)
}

fn options() -> rars::ArchiveReadOptions<'static> {
    password_options(None)
}

fn password_options(password: Option<&[u8]>) -> rars::ArchiveReadOptions<'_> {
    rars::ArchiveReadOptions::with_optional_password(password)
        .with_rar50_dictionary_size_limit(RAR_DICTIONARY_LIMIT)
        .with_rar50_decode_workers(1)
}

pub fn index(file: &mut File, info: &mut Inspection, password: Option<&[u8]>) -> Result<()> {
    info.max_refusal = Some("No verified independent RAR cut boundaries; use Safe mode".into());
    let archive =
        open_bounded(file, 32 * 1024 * 1024, password).context("Cannot index RAR headers")?;
    info.split = archive.is_volume();
    index_members(archive.members(), info)?;
    if encrypted_headers(&archive) {
        info.encrypted = Some(true);
    }
    if info.encrypted == Some(true) {
        info.max_refusal = Some(
            "Encrypted RAR requires Safe mode until authenticated independent release is verified"
                .into(),
        );
        return Ok(());
    }
    if info.split {
        info.safe_refusal = Some("Choose a complete, named RAR volume set".into());
    }
    if cfg!(windows) && info.safe_refusal.is_none() {
        if archive.is_solid() {
            info.solid = Some(true);
        }
        match prove_cut(file, &archive, &mut info.entries) {
            Ok(cut) => {
                info.rar_cut = Some(cut);
                info.max_refusal = None;
            }
            Err(error) => info.max_refusal = Some(format!("{error:#}")),
        }
    }
    Ok(())
}

pub const RAR_MEMBER_METHOD: u16 = 0x100;
const RAR_DICTIONARY_LIMIT: u64 = 256 * 1024 * 1024;
const MAX_RAR_CUT_HEADER: u64 = 256 * 1024;
const MAX_RAR_CUT_FOOTER: usize = 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RarCut {
    prefix_len: u64,
    pub member_end: u64,
    footer: Vec<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    split: Option<split_cut::SplitCut>,
}

impl RarCut {
    pub fn validate(&self, original: u64) -> Result<()> {
        ensure!(
            (8..=MAX_RAR_CUT_HEADER).contains(&self.prefix_len)
                && (1..=MAX_RAR_CUT_FOOTER).contains(&self.footer.len())
                && self.prefix_len < self.member_end
                && self.member_end <= original.saturating_sub(self.footer.len() as u64),
            "Invalid RAR journal framing"
        );
        Ok(())
    }

    /// An independent end record can terminate a retained single-volume prefix.
    /// Quick Open and other stripped auxiliary regions are excluded.
    pub fn native_footer(&self, original: u64) -> Option<&[u8]> {
        (self.split.is_none()
            && self.member_end.checked_add(self.footer.len() as u64) == Some(original))
        .then_some(self.footer.as_slice())
    }

    pub fn first_member_offset(&self) -> u64 {
        self.prefix_len
    }

    pub fn journal_bytes(&self) -> u64 {
        self.footer.len() as u64 * 4
            + 128
            + self
                .split
                .as_ref()
                .map_or(0, split_cut::SplitCut::journal_bytes)
    }

    pub fn is_split(&self) -> bool {
        self.split.is_some()
    }

    pub fn validate_split(&self, entries: &[Entry], lengths: &[u64]) -> Result<()> {
        self.split
            .as_ref()
            .context("Missing RAR split framing")?
            .validate(entries, lengths, self)
    }
}

struct Framing {
    start: usize,
    end: usize,
    cursor: usize,
    quick_open: bool,
    members: Vec<(Extent, Option<u32>)>,
}

impl Framing {
    fn new(start: usize, end: usize) -> Self {
        Self {
            start,
            end,
            cursor: start,
            quick_open: false,
            members: Vec::new(),
        }
    }

    fn member(
        &mut self,
        header: usize,
        data: &Range<usize>,
        crc: Option<u32>,
        stored: bool,
    ) -> Result<()> {
        ensure!(
            !self.quick_open
                && self.cursor == header
                && header < data.start
                && (data.start - header) as u64 <= MAX_RAR_CUT_HEADER
                && data.start <= data.end
                && data.end <= self.end,
            "RAR Max-Space requires contiguous member records with independent byte ranges"
        );
        self.members.push((
            Extent {
                header: header as u64,
                data: data.start as u64,
                packed: (data.end - data.start) as u64,
                method: if stored { 0 } else { RAR_MEMBER_METHOD },
            },
            crc,
        ));
        self.cursor = data.end;
        Ok(())
    }

    fn quick_open(&mut self, service: &rars::rar50::FileHeader) -> Result<()> {
        ensure!(
            !self.quick_open
                && !self.members.is_empty()
                && service.name == b"QO"
                && !service.encrypted
                && !service.is_split_before()
                && !service.is_split_after()
                && service.block.offset == self.cursor
                && service.block.data_range.end == self.end,
            "RAR5/7 auxiliary blocks require Safe mode"
        );
        self.quick_open = true;
        Ok(())
    }

    fn finish(self, file: &mut File, entries: &mut [Entry]) -> Result<RarCut> {
        ensure!(
            (self.cursor == self.end || self.quick_open)
                && self.members.len() == entries.len()
                && !entries.is_empty(),
            "RAR directory does not cover the complete member area"
        );
        let length = file.metadata()?.len();
        let end = self.end as u64;
        let footer_size = length
            .checked_sub(end)
            .context("RAR footer lies outside the archive")?;
        ensure!(
            (1..=MAX_RAR_CUT_FOOTER as u64).contains(&footer_size),
            "Invalid RAR footer length"
        );
        file.seek(SeekFrom::Start(end))?;
        let mut footer = vec![0; footer_size as usize];
        file.read_exact(&mut footer)?;
        let cut = RarCut {
            prefix_len: self.start as u64,
            member_end: self.cursor as u64,
            footer,
            split: None,
        };
        cut.validate(length)?;
        let mut ranges = Vec::with_capacity(entries.len());
        for ((extent, crc), entry) in self.members.into_iter().zip(entries.iter()) {
            let check = if entry.directory {
                ensure!(extent.packed == 0, "RAR directory contains packed data");
                Check::Directory
            } else {
                Check::Crc32(crc.context("RAR Max-Space requires a CRC32 for every file")?)
            };
            ranges.push((extent, check));
        }
        for (entry, (extent, check)) in entries.iter_mut().zip(ranges) {
            entry.extent = Some(extent);
            entry.check = check;
        }
        Ok(cut)
    }
}

fn prove_cut(file: &mut File, archive: &rars::Archive, entries: &mut [Entry]) -> Result<RarCut> {
    ensure!(
        !archive.is_volume() && !archive.is_solid(),
        "RAR Max-Space requires a non-solid, single-volume archive"
    );
    ensure!(
        archive.truncation().is_none()
            && archive.header_damage().is_empty()
            && archive.skipped_blocks().is_empty(),
        "RAR has truncated, damaged or skipped headers"
    );
    let len = file.metadata()?.len();
    let framing = match archive {
        rars::Archive::Rar15To40(archive) => {
            use rars::rar15_40::Block;
            let Some((Block::End(end), blocks)) = archive.blocks.split_last() else {
                bail!("RAR Max-Space requires a complete end record");
            };
            ensure!(
                archive.sfx_offset == 0
                    && !archive.main.has_encrypted_headers()
                    && !archive.main.has_recovery_record()
                    && end.data_crc.is_none()
                    && end.volume_number.is_none()
                    && !end.has_next_volume()
                    && (end.block.offset as u64).checked_add(u64::from(end.block.head_size))
                        == Some(len),
                "RAR4 framing requires Safe mode"
            );
            let mut framing =
                Framing::new(7 + usize::from(archive.main.head_size), end.block.offset);
            for block in blocks {
                let Block::File(member) = block else {
                    bail!("RAR4 auxiliary blocks require Safe mode");
                };
                ensure!(
                    !member.is_solid()
                        && !member.is_encrypted()
                        && !member.is_split_before()
                        && !member.is_split_after(),
                    "RAR member is not independent and unencrypted"
                );
                ensure!(
                    (0x30..=0x35).contains(&member.method)
                        && (member.is_stored() || matches!(member.unp_ver, 29 | 36)),
                    "RAR4 compression version requires Safe mode"
                );
                ensure!(
                    member
                        .block
                        .offset
                        .checked_add(usize::from(member.block.head_size))
                        == Some(member.packed_range.start)
                        && member.packed_range.len() as u64 == member.pack_size
                        && (!member.is_stored() || member.pack_size == member.unp_size),
                    "RAR4 header and packed range disagree"
                );
                framing.member(
                    member.block.offset,
                    &member.packed_range,
                    Some(member.file_crc),
                    member.is_stored(),
                )?;
            }
            framing
        }
        rars::Archive::Rar50Plus(archive) => {
            use rars::rar50::Block;
            let Some((Block::End(end), blocks)) = archive.blocks.split_last() else {
                bail!("RAR Max-Space requires a complete end record");
            };
            ensure!(
                archive.sfx_offset == 0
                    && !archive.main.encrypted_headers
                    && !archive.main.has_recovery_record()
                    && archive.main.block.data_range.is_empty()
                    && !end.has_next_volume()
                    && end.block.data_range.is_empty()
                    && end.block.data_range.end as u64 == len,
                "RAR5/7 framing requires Safe mode"
            );
            let mut framing = Framing::new(archive.main.block.data_range.end, end.block.offset);
            for block in blocks {
                let member = match block {
                    Block::File(member) => member,
                    Block::Service(service) => {
                        framing.quick_open(service)?;
                        continue;
                    }
                    _ => bail!("RAR5/7 auxiliary blocks require Safe mode"),
                };
                ensure!(
                    !member.encrypted
                        && !member.is_split_before()
                        && !member.is_split_after()
                        && !member.is_redirection()
                        && member.compression_info & 0x40 == 0
                        && member.file_flags & 8 == 0,
                    "RAR member is not independent and unencrypted"
                );
                ensure!(
                    member.block.data_range.len() as u64 == member.packed_size()
                        && (!member.is_stored() || member.packed_size() == member.unpacked_size),
                    "RAR5 header and packed range disagree"
                );
                let compression = member.decoded_compression_info()?;
                ensure!(
                    compression.method <= 5,
                    "Unsupported RAR compression method"
                );
                ensure!(
                    member.is_stored() || compression.dictionary_size <= RAR_DICTIONARY_LIMIT,
                    "RAR dictionary exceeds the supported 256 MiB limit"
                );
                framing.member(
                    member.block.offset,
                    &member.block.data_range,
                    member.data_crc32,
                    member.is_stored(),
                )?;
            }
            framing
        }
        _ => bail!("This RAR version requires Safe mode"),
    };
    framing.finish(file, entries)
}

/// Give the decoder exactly one original header and packed range, with the archive framing around it.
pub fn decode_rar_range(
    file: &File,
    entry: &Entry,
    cut: &RarCut,
    visit: impl FnOnce(&mut dyn Read) -> Result<()>,
) -> Result<()> {
    let extent = entry.extent.as_ref().context("Missing RAR extent")?;
    let end = extent
        .data
        .checked_add(extent.packed)
        .context("RAR range overflow")?;
    ensure!(
        matches!(extent.method, 0 | RAR_MEMBER_METHOD)
            && cut.prefix_len <= extent.header
            && extent.header < extent.data
            && end <= file.metadata()?.len(),
        "Invalid retained RAR member range"
    );
    let archive = rars::ArchiveReader::read_reader_with_options(
        MemberSource {
            file: file.try_clone()?,
            prefix: cut.prefix_len,
            member: extent.header..end,
            footer: cut.footer.clone(),
            pos: 0,
        },
        options()
            .with_max_header_count(4)
            .with_max_header_bytes(2 * MAX_RAR_CUT_HEADER)
            .with_max_member_output_bytes(entry.size),
    )?;
    let mut members = archive.members();
    let member = members.next().context("RAR member view is empty")?;
    ensure!(
        members.next().is_none()
            && !archive.is_solid()
            && archive.truncation().is_none()
            && !member.meta.is_encrypted
            && !member.meta.is_split_before
            && !member.meta.is_split_after
            && member.meta.is_directory == entry.directory
            && member.meta.unpacked_size == entry.size
            && member.meta.packed_size == extent.packed
            && (extent.method != 0 || member.meta.is_stored),
        "Decoded RAR header differs from the journal"
    );
    if entry.directory {
        visit(&mut io::empty())
    } else {
        visit(&mut archive.open_member(0, options().with_max_member_output_bytes(entry.size))?)
    }
}

struct MemberSource {
    file: File,
    prefix: u64,
    member: Range<u64>,
    footer: Vec<u8>,
    pos: u64,
}

impl MemberSource {
    fn footer_start(&self) -> u64 {
        self.prefix + (self.member.end - self.member.start)
    }
}

impl Read for MemberSource {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let footer_start = self.footer_start();
        let n = if self.pos >= footer_start {
            let offset = usize::try_from(self.pos - footer_start).unwrap_or(usize::MAX);
            self.footer.get(offset..).unwrap_or_default().read(out)?
        } else {
            let (absolute, remaining) = if self.pos < self.prefix {
                (self.pos, self.prefix - self.pos)
            } else {
                (
                    self.member.start + (self.pos - self.prefix),
                    footer_start - self.pos,
                )
            };
            self.file.seek(SeekFrom::Start(absolute))?;
            let limit = remaining.min(out.len() as u64) as usize;
            self.file.read(&mut out[..limit])?
        };
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for MemberSource {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.pos = match position {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::Current(n) => self.pos.checked_add_signed(n),
            SeekFrom::End(n) => {
                (self.footer_start() + self.footer.len() as u64).checked_add_signed(n)
            }
        }
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Invalid RAR member seek"))?;
        Ok(self.pos)
    }
}

fn index_members(
    members: impl IntoIterator<Item = rars::ArchiveMember>,
    info: &mut Inspection,
) -> Result<()> {
    info.solid = Some(false);
    info.encrypted = Some(false);
    for (ordinal, entry) in members.into_iter().enumerate() {
        ensure!(ordinal < MAX_ENTRIES, "RAR exceeds the entry limit");
        let meta = &entry.meta;
        info.encrypted = Some(info.encrypted == Some(true) || meta.is_encrypted);
        info.solid = Some(info.solid == Some(true) || entry.is_solid());
        info.split |= meta.is_split_before || meta.is_split_after;
        let kind = meta.file_attr & 0o170000;
        ensure!(
            !meta.is_redirection
                && (!matches!(meta.attr_source(), rars::AttrSource::Unix)
                    || matches!(kind, 0 | 0o040000 | 0o100000)),
            "Unsupported RAR entry type at index {ordinal}"
        );
        let name = entry.decoded_name(None)?;
        let path = std::str::from_utf8(&name)?.replace('\\', "/");
        ensure!(path.len() <= MAX_NAME, "RAR path exceeds the name limit");
        let directory = meta.is_directory;
        if !directory
            && let rars::ArchiveMemberDetail::Rar50Plus { crc32, hash, .. } = &entry.detail
        {
            info.rar_missing_checksums |= crc32.is_none() && hash.is_none();
        }
        ensure!(
            !directory || meta.unpacked_size == 0,
            "RAR directory contains data"
        );
        info.entries.push(Entry {
            ordinal,
            path,
            directory,
            size: meta.unpacked_size,
            check: if directory {
                Check::Directory
            } else {
                Check::Decoder
            },
            extent: None,
        });
    }
    Ok(())
}

fn encrypted_headers(archive: &rars::Archive) -> bool {
    match archive {
        rars::Archive::Rar15To40(a) => a.main.has_encrypted_headers(),
        rars::Archive::Rar50Plus(a) => a.main.encrypted_headers,
        _ => false,
    }
}

fn open_volumes(files: &mut [File]) -> Result<Vec<rars::Archive>> {
    open_volumes_with_password(files, None)
}

fn open_volumes_with_password(
    files: &mut [File],
    password: Option<&[u8]>,
) -> Result<Vec<rars::Archive>> {
    let mut volumes = Vec::with_capacity(files.len());
    let mut entries = 0usize;
    let count = files.len();
    let header_budget = (32 * 1024 * 1024) / count.max(1) as u64;
    for (index, file) in files.iter_mut().enumerate() {
        let archive = open_bounded(file, header_budget, password)
            .with_context(|| format!("Cannot read RAR volume {}", index + 1))?;
        ensure!(
            archive.is_volume(),
            "RAR part {} is not marked as a volume",
            index + 1
        );
        ensure!(
            archive
                .is_first_volume()
                .is_none_or(|first| first == (index == 0)),
            "Unexpected first-volume flag on RAR part {}",
            index + 1
        );
        let next = match &archive {
            rars::Archive::Rar15To40(volume) => {
                volume.blocks.iter().find_map(|block| match block {
                    rars::rar15_40::Block::End(end) => Some(end.has_next_volume()),
                    _ => None,
                })
            }
            rars::Archive::Rar50Plus(volume) => {
                volume.blocks.iter().find_map(|block| match block {
                    rars::rar50::Block::End(end) => Some(end.has_next_volume()),
                    _ => None,
                })
            }
            _ => None,
        };
        let next =
            next.with_context(|| format!("Cannot verify the end of RAR volume {}", index + 1))?;
        ensure!(
            next == (index + 1 < count),
            "RAR volume count disagrees at part {} (missing or extra volume)",
            index + 1
        );
        entries += archive.member_refs().count();
        ensure!(
            entries <= MAX_ENTRIES,
            "RAR volume set exceeds the entry limit"
        );
        volumes.push(archive);
    }
    Ok(volumes)
}

pub(crate) fn index_volumes(
    files: &mut [File],
    info: &mut Inspection,
    password: Option<&[u8]>,
) -> Result<()> {
    let volumes = open_volumes_with_password(files, password)?;
    let members = rars::volume_members(&volumes)?;
    ensure!(
        members.iter().all(|member| !member.meta.is_split_after),
        "The final RAR member is missing a continuation"
    );
    index_members(members, info)?;
    if volumes.iter().any(encrypted_headers) {
        info.encrypted = Some(true);
    }
    Ok(())
}

pub(crate) fn index_volumes_for_cut(files: &mut [File], info: &mut Inspection) -> Result<()> {
    split_cut::index(files, info)
}

pub(crate) fn stream_volumes(
    files: &mut [File],
    password: Option<&[u8]>,
    mut visit: impl FnMut(usize, &mut dyn Read) -> Result<()>,
) -> Result<()> {
    let volumes = open_volumes_with_password(files, password)?;
    let members = rars::volume_members(&volumes)?;
    std::thread::scope(|scope| {
        let (send, recv) = sync_channel(0);
        let worker = scope.spawn(move || -> Result<()> {
            let mut previous = None;
            let mut index = 0;
            rars::extract_volumes_to_with_options(&volumes, password_options(password), |meta| {
                finish_member(previous.take())?;
                let member = members
                    .get(index)
                    .ok_or(rars::Error::InvalidArgument("Unexpected RAR output member"))?;
                if meta.name != member.meta.name || meta.is_directory != member.meta.is_directory {
                    return Err(rars::Error::InvalidArgument(
                        "RAR output order or member metadata changed",
                    ));
                }
                let (writer, reader) = sync_channel(1);
                send.send(reader)
                    .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
                previous = Some(writer.clone());
                index += 1;
                Ok(Box::new(MemberWriter(writer)))
            })?;
            finish_member(previous.take())?;
            ensure!(
                index == members.len(),
                "RAR decoder omitted archive members"
            );
            Ok(())
        });
        let result = recv
            .into_iter()
            .enumerate()
            .try_for_each(|(index, channel)| {
                visit(
                    index,
                    &mut MemberReader {
                        channel,
                        chunk: io::Cursor::new(Vec::new()),
                        eof: false,
                    },
                )
            });
        let decoded = worker
            .join()
            .map_err(|_| anyhow::anyhow!("RAR decoder worker panicked"))?;
        // Retain the codec error when it caused the incomplete stream; retain the consumer
        // error when it deliberately stopped and closed the pipe.
        match (result, decoded) {
            (Err(consumer), Err(codec))
                if consumer.chain().any(|cause| {
                    cause
                        .downcast_ref::<io::Error>()
                        .is_some_and(|io| io.kind() == io::ErrorKind::UnexpectedEof)
                }) =>
            {
                Err(codec)
            }
            (Err(consumer), _) => Err(consumer),
            (Ok(()), decoded) => decoded,
        }
    })
}

fn finish_member(sender: Option<SyncSender<Option<Vec<u8>>>>) -> io::Result<()> {
    if let Some(sender) = sender {
        sender
            .send(None)
            .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
    }
    Ok(())
}

struct MemberWriter(SyncSender<Option<Vec<u8>>>);

impl Write for MemberWriter {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let count = buffer.len().min(64 * 1024);
        if count != 0 {
            self.0
                .send(Some(buffer[..count].to_vec()))
                .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
        }
        Ok(count)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct MemberReader {
    channel: Receiver<Option<Vec<u8>>>,
    chunk: io::Cursor<Vec<u8>>,
    eof: bool,
}

impl Read for MemberReader {
    fn read(&mut self, target: &mut [u8]) -> io::Result<usize> {
        if target.is_empty() || self.eof {
            return Ok(0);
        }
        if self.chunk.position() == self.chunk.get_ref().len() as u64 {
            match self
                .channel
                .recv()
                .map_err(|_| io::Error::from(io::ErrorKind::UnexpectedEof))?
            {
                Some(chunk) => self.chunk = io::Cursor::new(chunk),
                None => {
                    self.eof = true;
                    return Ok(0);
                }
            }
        }
        self.chunk.read(target)
    }
}

pub fn stream(
    file: &mut File,
    password: Option<&[u8]>,
    mut visit: impl FnMut(usize, &mut dyn Read) -> Result<()>,
) -> Result<()> {
    let archive = open_bounded(file, 32 * 1024 * 1024, password)?;
    for (ordinal, entry) in archive.members().enumerate() {
        if entry.meta.is_directory {
            visit(ordinal, &mut io::empty())?;
        } else {
            visit(
                ordinal,
                &mut archive.open_member(ordinal, password_options(password))?,
            )?;
        }
    }
    Ok(())
}
