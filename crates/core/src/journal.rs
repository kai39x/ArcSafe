use crate::{
    fsops,
    plan::{Mode, Plan},
    profile::{self, Stage},
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs::{File, OpenOptions},
    io::{BufReader, Read, Seek, SeekFrom, Write},
    path::Path,
};

const MAGIC: &[u8; 9] = b"ARCSAFE\x01\n";
const SELECTIVE_MAGIC: &[u8; 9] = b"ARCSAFE\x02\n";
const VOLUMES_MAGIC: &[u8; 9] = b"ARCSAFE\x03\n";
const SPLIT_CUT_MAGIC: &[u8; 9] = b"ARCSAFE\x04\n";
const OPTIONS_MAGIC: &[u8; 9] = b"ARCSAFE\x05\n";
const SOLID_SEVEN_MAGIC: &[u8; 9] = b"ARCSAFE\x06\n";
const DESTINATION_MAGIC: &[u8; 9] = b"ARCSAFE\x07\n";
const DELETED_PARTS_MAGIC: &[u8; 9] = b"ARCSAFE\x08\n";
const RAR_MAGIC: &[u8; 9] = b"ARCSAFE\x09\n";
const HOLE_MAGIC: &[u8; 9] = b"ARCSAFE\x0a\n";
const STREAM_MAGIC: &[u8; 9] = b"ARCSAFE\x0b\n";
const SOLID_STREAM_MAGIC: &[u8; 9] = b"ARCSAFE\x0c\n";
const ADVANCED_RAR_MAGIC: &[u8; 9] = b"ARCSAFE\x0e\n";
const AES_CUT_MAGIC: &[u8; 9] = b"ARCSAFE\x10\n";
const COMPRESSED_TAR_MAGIC: &[u8; 9] = b"ARCSAFE\x11\n";
const SINGLE_COMPRESSED_MAGIC: &[u8; 9] = b"ARCSAFE\x12\n";
const EXTENDED_FORMAT_MAGIC: &[u8; 9] = b"ARCSAFE\x13\n";
const WINDOWS_VOLUME_MAGIC: &[u8; 9] = b"ARCSAFE\x14\n";
const SPLIT_RAR_STREAM_MAGIC: &[u8; 9] = b"ARCSAFE\x15\n";
const ENCRYPTED_MAGIC: &[u8; 9] = b"ARCSAFE\x0f\n";
const ADAPTIVE_MAGIC: &[u8; 9] = b"ARCSAFE\x0d\n";
const MAX_FRAME: usize = 192 * 1024 * 1024;
const FRAME_DIGEST: usize = 32;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Record {
    Staged {
        index: usize,
        hash: String,
    },
    Published {
        index: usize,
    },
    Retry {
        index: usize,
    },
    Cut {
        index: usize,
        end: u64,
        allocated: Option<u64>,
    },
    Hole {
        index: usize,
        start: u64,
        end: u64,
        allocated: u64,
    },
    ChunkReady {
        index: usize,
        chunk: usize,
    },
    ChunkReleased {
        index: usize,
        chunk: usize,
        allocated: u64,
    },
    AdaptiveBatchReady {
        index: usize,
        end: usize,
    },
    AdaptiveBatchReleased {
        index: usize,
        end: usize,
        allocated: u64,
    },
    SolidReady {
        segment: usize,
    },
    SolidReleased {
        segment: usize,
        allocated: u64,
    },
    Done,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Staged,
    Published,
}

#[derive(Debug)]
pub struct Pending {
    pub index: usize,
    pub hash: String,
    pub phase: Phase,
}

#[derive(Debug)]
pub struct State {
    pub pending: Option<Pending>,
    pub completed: Vec<Option<String>>,
    pub done: bool,
    pub length: u64,
    pub allocated: Option<u64>,
    pub hole_bytes: u64,
    pub count: usize,
    pub stream_count: usize,
    pub stream_pending: bool,
    pub stream_pending_end: Option<usize>,
    pub solid_count: usize,
    pub solid_pending: bool,
}
impl State {
    fn new(plan: &Plan) -> Self {
        Self {
            pending: None,
            completed: vec![None; plan.entries.len()],
            done: false,
            length: plan.original,
            allocated: plan.original_allocated,
            hole_bytes: 0,
            count: 0,
            stream_count: 0,
            stream_pending: false,
            stream_pending_end: None,
            solid_count: 0,
            solid_pending: false,
        }
    }

    pub(crate) fn authorized_stream_count(&self) -> usize {
        self.stream_pending_end
            .unwrap_or(self.stream_count + usize::from(self.stream_pending))
    }

    fn apply(&mut self, record: Record, plan: &Plan) -> Result<()> {
        ensure!(!self.done, "Journal contains a record after completion");
        match record {
            Record::Staged { index, hash } => {
                ensure!(
                    self.pending.is_none()
                        && !self.solid_pending
                        && self.completed.get(index).is_some_and(Option::is_none)
                        && plan.includes(index),
                    "Invalid staging record"
                );
                ensure!(
                    plan.mode != Mode::MaxSpace || index == self.count,
                    "File staged out of cut order"
                );
                ensure!(
                    blake3::Hash::from_hex(&hash).is_ok(),
                    "Invalid staging digest"
                );
                ensure!(
                    !self.stream_pending
                        && plan
                            .stream_chunks
                            .get(&index)
                            .is_none_or(|chunks| self.stream_count + 1 == chunks.len()),
                    "Incomplete streamed file staged"
                );
                self.pending = Some(Pending {
                    index,
                    hash,
                    phase: Phase::Staged,
                });
            }
            Record::Published { index } => {
                let pending = self
                    .pending
                    .as_mut()
                    .context("Publication without staging")?;
                ensure!(
                    pending.index == index && pending.phase == Phase::Staged,
                    "Invalid publication record"
                );
                if plan.mode == Mode::Safe
                    || plan.grouped_sparse()
                    || plan.cut_extent(index).is_none()
                {
                    self.complete()?;
                } else {
                    pending.phase = Phase::Published;
                }
            }
            Record::Retry { index } => {
                let pending = self.pending.as_ref().context("Retry without staging")?;
                ensure!(
                    pending.index == index
                        && pending.phase == Phase::Staged
                        && self.stream_count == 0,
                    "Invalid retry record"
                );
                self.pending = None;
            }
            Record::Cut {
                index,
                end,
                allocated,
            } => {
                let pending = self.pending.as_ref().context("Cut without publication")?;
                ensure!(
                    plan.mode == Mode::MaxSpace
                        && !plan.options.hole_punch
                        && pending.index == index
                        && pending.phase == Phase::Published
                        && end < self.length
                        && plan.cut_extent(index).is_some_and(|e| e.header == end),
                    "Invalid cut record"
                );
                self.length = end;
                self.allocated = allocated;
                if plan.split_rar_stream() {
                    self.hole_bytes = 0;
                }
                self.complete()?;
            }
            Record::Hole {
                index,
                start,
                end,
                allocated,
            } => {
                let pending = self.pending.as_ref().context("Hole without publication")?;
                let extent = plan.cut_extent(index).context("Missing hole checkpoint")?;
                ensure!(
                    plan.options.hole_punch
                        && !plan.grouped_sparse()
                        && pending.index == index
                        && pending.phase == Phase::Published
                        && extent.header < self.length
                        && plan.release_range(index)? == (start, end),
                    "Invalid hole record"
                );
                self.hole_bytes = self
                    .hole_bytes
                    .checked_add(end - start)
                    .context("Released range total overflow")?;
                self.length = extent.header;
                self.allocated = Some(allocated);
                self.complete()?;
            }
            Record::ChunkReady { index, chunk } => {
                let chunks = plan
                    .stream_chunks
                    .get(&index)
                    .context("Missing streamed member")?;
                ensure!(
                    self.pending.is_none()
                        && !self.stream_pending
                        && index == self.count
                        && chunk == self.stream_count
                        && chunk + 1 < chunks.len(),
                    "Invalid streaming authorization"
                );
                self.stream_pending = true;
            }
            Record::ChunkReleased {
                index,
                chunk,
                allocated,
            } => {
                let chunks = plan
                    .stream_chunks
                    .get(&index)
                    .context("Missing streamed member")?;
                ensure!(
                    self.pending.is_none()
                        && self.stream_pending
                        && self.stream_pending_end.is_none()
                        && index == self.count
                        && chunk == self.stream_count
                        && chunk + 1 < chunks.len(),
                    "Invalid streamed range release"
                );
                let (start, end) = plan.stream_hole(index, chunk)?;
                self.hole_bytes = self
                    .hole_bytes
                    .checked_add(end - start)
                    .context("Released range total overflow")?;
                self.stream_count += 1;
                self.stream_pending = false;
                self.allocated = Some(allocated);
            }
            Record::AdaptiveBatchReady { index, end } => {
                let chunks = plan
                    .stream_chunks
                    .get(&index)
                    .context("Missing adaptive member")?;
                ensure!(
                    plan.options.adaptive
                        && self.pending.is_none()
                        && !self.stream_pending
                        && index == self.count
                        && end > self.stream_count
                        && end < chunks.len(),
                    "Invalid adaptive batch authorization"
                );
                self.stream_pending = true;
                self.stream_pending_end = Some(end);
            }
            Record::AdaptiveBatchReleased {
                index,
                end,
                allocated,
            } => {
                let chunks = plan
                    .stream_chunks
                    .get(&index)
                    .context("Missing adaptive member")?;
                ensure!(
                    plan.options.adaptive
                        && self.pending.is_none()
                        && self.stream_pending
                        && self.stream_pending_end == Some(end)
                        && index == self.count
                        && end > self.stream_count
                        && end < chunks.len(),
                    "Invalid adaptive batch release"
                );
                for chunk in self.stream_count..end {
                    let (start, stop) = plan.stream_hole(index, chunk)?;
                    self.hole_bytes = self
                        .hole_bytes
                        .checked_add(stop - start)
                        .context("Adaptive release total overflow")?;
                }
                self.stream_count = end;
                self.stream_pending = false;
                self.stream_pending_end = None;
                self.allocated = Some(allocated);
            }
            Record::SolidReady { segment } => {
                let current = plan
                    .solid_segments
                    .get(segment)
                    .context("Missing solid segment")?;
                ensure!(
                    plan.grouped_sparse()
                        && segment == self.solid_count
                        && !self.solid_pending
                        && self.pending.is_none()
                        && self.count == current.last,
                    "Invalid grouped sparse release authorization"
                );
                self.solid_pending = true;
            }
            Record::SolidReleased { segment, allocated } => {
                let current = plan
                    .solid_segments
                    .get(segment)
                    .context("Missing solid segment")?;
                ensure!(
                    plan.grouped_sparse()
                        && segment == self.solid_count
                        && self.solid_pending
                        && self.pending.is_none()
                        && self.count == current.last,
                    "Invalid grouped sparse release record"
                );
                for &(start, end) in &current.holes {
                    self.hole_bytes = self
                        .hole_bytes
                        .checked_add(end - start)
                        .context("Solid release total overflow")?;
                }
                if plan.solid_stream() {
                    self.length = plan.entries[current.first]
                        .extent
                        .as_ref()
                        .context("Missing solid block")?
                        .header;
                }
                self.allocated = Some(allocated);
                self.solid_count += 1;
                self.solid_pending = false;
            }
            Record::Done => {
                ensure!(
                    self.pending.is_none()
                        && self.count == plan.entry_count()
                        && self.solid_count == plan.solid_segments.len()
                        && !self.solid_pending,
                    "Incomplete journal marked finished"
                );
                self.done = true;
            }
        }
        Ok(())
    }

    fn complete(&mut self) -> Result<()> {
        let pending = self.pending.take().context("Missing pending file")?;
        self.completed[pending.index] = Some(pending.hash);
        self.count += 1;
        self.stream_count = 0;
        self.stream_pending = false;
        self.stream_pending_end = None;
        Ok(())
    }
}

pub struct Journal {
    magic: &'static [u8; 9],
    pub(crate) entry_count: usize,
    file: File,
    previous: [u8; FRAME_DIGEST],
    valid_end: u64,
    pub plan: Plan,
    pub state: State,
}

impl Journal {
    pub(crate) fn trailing_bytes(&self) -> Result<u64> {
        self.file
            .metadata()?
            .len()
            .checked_sub(self.valid_end)
            .context("Journal changed while reading")
    }

    pub(crate) fn prefix_end(&self) -> u64 {
        self.valid_end
    }

    pub(crate) fn prefix_digest(&self) -> [u8; FRAME_DIGEST] {
        self.previous
    }

    pub(crate) fn backup_and_trim(&mut self, backup: &Path) -> Result<u64> {
        let size = self.trailing_bytes()?;
        ensure!(size != 0, "There is no incomplete journal tail to repair");
        let parent = backup.parent().context("Missing journal backup parent")?;
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        let before = self.file.metadata()?;
        fsops::identity_matches(&self.file, &self.plan.journal)?;
        self.file.rewind()?;
        let copied = std::io::copy(&mut self.file, &mut temp)?;
        ensure!(
            copied == before.len(),
            "Journal changed while making its backup"
        );
        temp.as_file().sync_all()?;
        temp.persist_noclobber(backup)
            .map_err(|error| error.error)
            .context("Cannot publish journal backup")?;
        fsops::sync_dir(parent)?;
        fsops::identity_matches(&self.file, &self.plan.journal)?;
        let after = self.file.metadata()?;
        ensure!(
            after.len() == before.len() && after.modified()? == before.modified()?,
            "Journal changed while making its backup"
        );
        self.file.set_len(self.valid_end)?;
        self.sync_all()?;
        Ok(size)
    }

    pub fn create(plan: Plan) -> Result<Self> {
        let _timing = profile::span(Stage::JournalCreate);
        plan.validate()?;
        let parent = plan.journal.parent().context("Missing journal parent")?;
        let magic = journal_magic(&plan);
        let initial = encode_frame(&plan)?;
        plan.options.check_keep_free(
            parent,
            magic.len() as u64 + frame_size(initial.len() - 4),
            true,
        )?;
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        fs2::FileExt::try_lock_exclusive(temp.as_file())?;
        temp.write_all(magic)?;
        let previous = profile::measure(Stage::JournalWrite, || {
            write_frame(&mut temp, magic, &[0; FRAME_DIGEST], initial, || Ok(()))
        })?;
        profile::measure(Stage::JournalSync, || temp.as_file().sync_all())?;
        let valid_end = temp.stream_position()?;
        let file = temp
            .persist_noclobber(&plan.journal)
            .map_err(|e| e.error)
            .context("Cannot publish new journal. A journal may already exist")?;
        fsops::sync_dir(parent)?;
        let state = State::new(&plan);
        Ok(Self {
            magic,
            entry_count: plan.entry_count(),
            file,
            previous,
            valid_end,
            plan,
            state,
        })
    }

    pub fn open(path: &Path, writable: bool) -> Result<Self> {
        let _timing = profile::span(Stage::JournalRead);
        ensure!(
            fsops::metadata(path)?
                .context("Journal is missing")?
                .is_file(),
            "Journal must be a regular file"
        );
        let mut file = OpenOptions::new().read(true).write(writable).open(path)?;
        if writable {
            fs2::FileExt::try_lock_exclusive(&file)?;
        } else {
            fs2::FileExt::try_lock_shared(&file)?;
        }
        let mut magic = [0; MAGIC.len()];
        file.read_exact(&mut magic)?;
        ensure!(
            &magic == MAGIC
                || &magic == SELECTIVE_MAGIC
                || &magic == VOLUMES_MAGIC
                || &magic == SPLIT_CUT_MAGIC
                || &magic == OPTIONS_MAGIC
                || &magic == SOLID_SEVEN_MAGIC
                || &magic == DESTINATION_MAGIC
                || &magic == DELETED_PARTS_MAGIC
                || &magic == RAR_MAGIC
                || &magic == HOLE_MAGIC
                || &magic == STREAM_MAGIC
                || &magic == SOLID_STREAM_MAGIC
                || &magic == ADAPTIVE_MAGIC
                || &magic == ADVANCED_RAR_MAGIC
                || &magic == ENCRYPTED_MAGIC
                || &magic == AES_CUT_MAGIC
                || &magic == COMPRESSED_TAR_MAGIC
                || &magic == SINGLE_COMPRESSED_MAGIC
                || &magic == EXTENDED_FORMAT_MAGIC
                || &magic == WINDOWS_VOLUME_MAGIC
                || &magic == SPLIT_RAR_STREAM_MAGIC,
            "Unknown journal format"
        );
        let file_len = file.metadata()?.len();
        let mut previous = [0u8; FRAME_DIGEST];
        let mut reader = BufReader::with_capacity(64 * 1024, &mut file);
        let mut valid_end = magic.len() as u64;
        let bytes = read_frame(&mut reader, &magic, file_len - valid_end, &mut previous)?
            .context("Journal plan is incomplete")?;
        valid_end += frame_size(bytes.len());
        let plan: Plan = serde_json::from_slice(&bytes)?;
        drop(bytes);
        let expected_magic = journal_magic(&plan);
        ensure!(
            &magic == expected_magic,
            "Journal plan does not match its format version"
        );
        ensure!(
            path == plan.journal,
            "Journal is at a different path than recorded"
        );
        plan.validate()?;
        let mut state = State::new(&plan);
        while let Some(bytes) =
            read_frame(&mut reader, &magic, file_len - valid_end, &mut previous)?
        {
            state.apply(serde_json::from_slice(&bytes)?, &plan)?;
            valid_end += frame_size(bytes.len());
        }
        Ok(Self {
            magic: expected_magic,
            entry_count: plan.entry_count(),
            file,
            previous,
            valid_end,
            plan,
            state,
        })
    }

    pub fn sync_all(&self) -> Result<()> {
        profile::measure(Stage::JournalSync, || self.file.sync_all())
            .context("Cannot synchronize journal")
    }

    pub fn append(&mut self, record: Record) -> Result<()> {
        self.append_with_checkpoint(record, &mut |_| Ok(()))
    }

    pub(crate) fn append_with_checkpoint(
        &mut self,
        record: Record,
        checkpoint: &mut dyn FnMut(crate::engine::Boundary) -> Result<()>,
    ) -> Result<()> {
        use crate::engine::Boundary;
        let _timing = profile::span(Stage::JournalAppend);
        let bytes = encode_frame(&record)?;
        self.check_frame_space(bytes.len() - 4)?;
        let end = self.valid_end + frame_size(bytes.len() - 4);
        // Repair only a partial trailing frame. A complete bad digest is
        // treated as corruption, even for the last record.
        if self.file.metadata()?.len() != self.valid_end {
            self.file.set_len(self.valid_end)?;
            profile::measure(Stage::JournalSync, || self.file.sync_all())?;
        }
        self.file.seek(SeekFrom::Start(self.valid_end))?;
        checkpoint(Boundary::JournalBeforeWrite)?;
        let next_digest = profile::measure(Stage::JournalWrite, || {
            write_frame(&mut self.file, self.magic, &self.previous, bytes, || {
                checkpoint(Boundary::JournalMidWrite)
            })
        })?;
        checkpoint(Boundary::JournalBeforeSync)?;
        self.sync_all()?;
        checkpoint(Boundary::JournalAfterSync)?;
        self.valid_end = end;
        self.previous = next_digest;
        self.state.apply(record, &self.plan)
    }

    pub fn check_record_space(&self, record: &Record) -> Result<()> {
        if self.plan.options.extra_reserve_bytes == 0 {
            return Ok(());
        }
        self.check_frame_space(serde_json::to_vec(record)?.len())
    }

    fn check_frame_space(&self, bytes: usize) -> Result<()> {
        let parent = self
            .plan
            .journal
            .parent()
            .context("Missing journal parent")?;
        self.plan
            .options
            .check_keep_free(parent, frame_size(bytes), true)
    }
}

fn frame_size(payload: usize) -> u64 {
    (size_of::<u32>() + payload + FRAME_DIGEST) as u64
}

fn journal_magic(plan: &Plan) -> &'static [u8; 9] {
    if plan.windows_source.is_some() {
        WINDOWS_VOLUME_MAGIC
    } else if plan.format.extended() {
        EXTENDED_FORMAT_MAGIC
    } else if plan.format.single_compressed() {
        SINGLE_COMPRESSED_MAGIC
    } else if plan.compressed_tar_sparse() {
        COMPRESSED_TAR_MAGIC
    } else if plan.zip_aes.is_some() {
        AES_CUT_MAGIC
    } else if plan.encrypted {
        ENCRYPTED_MAGIC
    } else if plan.split_rar_stream() {
        SPLIT_RAR_STREAM_MAGIC
    } else if plan.options.rar_split
        || plan.volumes.as_ref().is_some_and(|v| v.explicit_paths())
        || (plan.rar_cut.is_some()
            && plan
                .entries
                .iter()
                .any(|entry| entry.extent.as_ref().is_some_and(|e| e.method == 0)))
    {
        ADVANCED_RAR_MAGIC
    } else if plan.options.adaptive || plan.options.wait_for_space {
        ADAPTIVE_MAGIC
    } else if plan.solid_stream() {
        SOLID_STREAM_MAGIC
    } else if plan.options.stream_chunk_mib.is_some() {
        STREAM_MAGIC
    } else if plan.options.hole_punch {
        HOLE_MAGIC
    } else if plan.delete_consumed_split {
        DELETED_PARTS_MAGIC
    } else if plan.rar_cut.is_some() {
        RAR_MAGIC
    } else if plan.options.existing_files != crate::ExistingFiles::Refuse
        || plan.options.verify_first
    {
        DESTINATION_MAGIC
    } else if plan.solid_seven() {
        SOLID_SEVEN_MAGIC
    } else if !plan.options.is_default() {
        OPTIONS_MAGIC
    } else if plan.split_cut_ids.is_some() {
        SPLIT_CUT_MAGIC
    } else if plan.volumes.is_some() {
        VOLUMES_MAGIC
    } else if plan.selection.is_some() {
        SELECTIVE_MAGIC
    } else {
        MAGIC
    }
}

fn frame_hash(
    magic: &[u8; 9],
    previous: &[u8; FRAME_DIGEST],
    size: &[u8; 4],
    bytes: &[u8],
) -> [u8; FRAME_DIGEST] {
    let mut hash = blake3::Hasher::new();
    hash.update(magic);
    hash.update(previous);
    hash.update(size);
    hash.update(bytes);
    *hash.finalize().as_bytes()
}

fn encode_frame(value: &impl Serialize) -> Result<Vec<u8>> {
    let mut frame = vec![0; 4];
    serde_json::to_writer(&mut frame, value)?;
    let size = frame.len() - 4;
    ensure!(
        (1..=MAX_FRAME).contains(&size),
        "Journal record exceeds the size limit"
    );
    frame[..4].copy_from_slice(&(size as u32).to_le_bytes());
    Ok(frame)
}

fn write_frame(
    file: &mut impl Write,
    magic: &[u8; 9],
    previous: &[u8; FRAME_DIGEST],
    frame: Vec<u8>,
    mid_write: impl FnOnce() -> Result<()>,
) -> Result<[u8; FRAME_DIGEST]> {
    let (size, bytes) = frame
        .split_first_chunk::<4>()
        .context("Missing frame length")?;
    let hash = frame_hash(magic, previous, size, bytes);
    file.write_all(&frame)?;
    mid_write()?;
    file.write_all(&hash)?;
    Ok(hash)
}

fn read_frame(
    file: &mut impl Read,
    magic: &[u8; 9],
    available: u64,
    previous: &mut [u8; FRAME_DIGEST],
) -> Result<Option<Vec<u8>>> {
    if available < 4 {
        return Ok(None);
    }
    let mut raw = [0u8; 4];
    file.read_exact(&mut raw)?;
    let size = u32::from_le_bytes(raw) as usize;
    if size == 0 || size > MAX_FRAME {
        bail!("Invalid journal frame length");
    }
    if available < 4 + size as u64 + FRAME_DIGEST as u64 {
        return Ok(None);
    }
    let mut bytes = vec![0u8; size];
    file.read_exact(&mut bytes)?;
    let mut actual = [0u8; FRAME_DIGEST];
    file.read_exact(&mut actual)?;
    ensure!(
        actual == frame_hash(magic, previous, &raw, &bytes),
        "Journal frame checksum mismatch"
    );
    *previous = actual;
    Ok(Some(bytes))
}
