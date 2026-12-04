use super::*;
use std::io::Write;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};

fn open(file: &mut File) -> Result<rars::Archive> {
    open_bounded(file, 32 * 1024 * 1024)
}

fn open_bounded(file: &mut File, header_budget: u64) -> Result<rars::Archive> {
    file.rewind()?;
    let options = options()
        .with_max_header_count((MAX_ENTRIES + 64) as u64)
        .with_max_header_bytes(header_budget);
    Ok(rars::ArchiveReader::read_reader_with_options(
        file.try_clone()?,
        options,
    )?)
}

fn options() -> rars::ArchiveReadOptions<'static> {
    rars::ArchiveReadOptions::default()
        .with_rar50_dictionary_size_limit(256 * 1024 * 1024)
        .with_rar50_decode_workers(1)
}

pub fn index(file: &mut File, info: &mut Inspection) -> Result<()> {
    info.max_refusal = Some("No verified independent RAR cut boundaries; use Safe mode".into());
    let archive = open(file)
        .context("Cannot index RAR headers; encrypted header directories are unsupported")?;
    info.split = archive.is_volume();
    index_members(archive.members(), info)?;
    if info.split {
        info.safe_refusal = Some("Choose a complete, named RAR volume set".into());
    }
    Ok(())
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
    if info.encrypted == Some(true) {
        info.safe_refusal = Some("Encrypted RAR archives are unsupported in this build".into());
    }
    Ok(())
}

fn open_volumes(files: &mut [File]) -> Result<Vec<rars::Archive>> {
    let mut volumes = Vec::with_capacity(files.len());
    let mut entries = 0usize;
    let count = files.len();
    let header_budget = (32 * 1024 * 1024) / count.max(1) as u64;
    for (index, file) in files.iter_mut().enumerate() {
        let archive = open_bounded(file, header_budget)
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

pub(crate) fn index_volumes(files: &mut [File], info: &mut Inspection) -> Result<()> {
    let volumes = open_volumes(files)?;
    let members = rars::volume_members(&volumes)?;
    ensure!(
        members.iter().all(|member| !member.meta.is_split_after),
        "The final RAR member is missing a continuation"
    );
    index_members(members, info)
}

pub(crate) fn stream_volumes(
    files: &mut [File],
    mut visit: impl FnMut(usize, &mut dyn Read) -> Result<()>,
) -> Result<()> {
    let volumes = open_volumes(files)?;
    let members = rars::volume_members(&volumes)?;
    std::thread::scope(|scope| {
        let (send, recv) = sync_channel(0);
        let worker = scope.spawn(move || -> Result<()> {
            let mut previous = None;
            let mut index = 0;
            rars::extract_volumes_to_with_options(&volumes, options(), |meta| {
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
    mut visit: impl FnMut(usize, &mut dyn Read) -> Result<()>,
) -> Result<()> {
    let archive = open(file)?;
    for (ordinal, entry) in archive.members().enumerate() {
        if entry.meta.is_directory {
            visit(ordinal, &mut io::empty())?;
        } else {
            visit(ordinal, &mut archive.open_member(ordinal, options())?)?;
        }
    }
    Ok(())
}
