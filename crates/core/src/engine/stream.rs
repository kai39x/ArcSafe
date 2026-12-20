//! Durable partial output for independently restartable Deflate checkpoints.
use super::*;
use std::io::Seek;
#[cfg(windows)]
use std::io::SeekFrom;

pub(super) fn checkpoint_bytes(journal: &Journal) -> Result<u64> {
    let count = journal.state.authorized_stream_count();
    if count == 0 {
        return Ok(0);
    }
    Ok(journal
        .plan
        .stream_chunks
        .get(&journal.state.count)
        .and_then(|chunks| chunks.get(count - 1))
        .context("Missing streaming checkpoint")?
        .output)
}

fn verify_prefix(file: &mut File, chunks: &[crate::streaming::Chunk], count: usize) -> Result<()> {
    file.rewind()?;
    let mut previous = 0;
    for chunk in chunks.iter().take(count) {
        let (hash, bytes) = arcsafe_formats::hash_reader(&mut file.take(chunk.output - previous))?;
        ensure!(
            bytes == chunk.output - previous && hash == chunk.hash,
            "Streamed staging bytes changed"
        );
        previous = chunk.output;
    }
    Ok(())
}

pub(super) fn validate_stage(journal: &Journal) -> Result<()> {
    let index = journal.state.count;
    let count = journal.state.authorized_stream_count();
    if count == 0 {
        return Ok(());
    }
    let plan = &journal.plan;
    if let Some(pending) = &journal.state.pending {
        if pending.phase == Phase::Published {
            return Ok(());
        }
        let entry = &plan.entries[index];
        let final_path = output_path(plan, entry)?;
        let path = if fsops::metadata(&final_path)?.is_some() {
            final_path
        } else {
            stage_file(plan)
        };
        return verify_file(&path, entry.size, &pending.hash);
    }
    let path = stage_file(plan);
    let mut file = fsops::volume(&path).context("Streamed staging is required for resume")?;
    fsops::identity_matches(&file, &path)?;
    fsops::single_link(&file)?;
    verify_prefix(&mut file, &plan.stream_chunks[&index], count)
}

#[cfg(not(windows))]
pub(super) fn run_member(
    _: &mut File,
    _: &mut Journal,
    _: Observer<'_>,
    _: Hook<'_>,
) -> Result<()> {
    bail!("Streaming sparse release requires Windows NTFS")
}

#[cfg(windows)]
pub(super) fn run_member(
    source: &mut File,
    journal: &mut Journal,
    observer: Observer<'_>,
    hook: Hook<'_>,
) -> Result<()> {
    let index = journal.state.count;
    let entry = journal.plan.entries[index].clone();
    let chunks = journal.plan.stream_chunks[&index].clone();
    let path = stage_file(&journal.plan);
    let checkpoint = checkpoint_bytes(journal)?;
    if journal.state.stream_count == 0 && !journal.state.stream_pending {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
    }
    // Hold the staged file against other writers and deletes for the entire member.
    let mut staged = fsops::archive(&path, true)?;
    fsops::identity_matches(&staged, &path)?;
    fsops::single_link(&staged)?;
    fsops::same_device(source, &path)?;
    verify_prefix(
        &mut staged,
        &chunks,
        journal.state.authorized_stream_count(),
    )?;
    ensure!(
        staged.metadata()?.len() >= checkpoint,
        "Streamed staging is shorter than its checkpoint"
    );
    staged.set_len(checkpoint)?;
    staged.sync_all()?;
    observe_file(journal, &entry, observer)?;
    if checkpoint != 0 {
        observer(Event::Written(checkpoint))?;
    }
    if journal.state.stream_pending {
        release_chunk(source, &mut staged, journal, &chunks, true, observer, hook)?;
    }
    while journal.state.stream_count < chunks.len() {
        let first = journal.state.stream_count;
        let previous = first.checked_sub(1).map_or(0, |i| chunks[i].output);
        let available = fs2::available_space(&journal.plan.output)?;
        let adaptive = journal.plan.options.adaptive;
        let end = if adaptive {
            crate::streaming::adaptive_batch_end(
                &chunks,
                first,
                available.saturating_sub(journal.plan.options.reserve()),
            )
        } else {
            first + 1
        };
        let bytes = chunks[end - 1].output - previous;
        let required = bytes
            .checked_add(journal.plan.options.reserve())
            .context("Streaming batch size overflow")?;
        ensure!(
            available >= required,
            Refusal::new(
                RefusalKind::OutputSpace {
                    available,
                    required
                },
                format!(
                    "Insufficient space for the next streaming batch: {available} available, {required} required"
                )
            )
        );
        if adaptive {
            observer(Event::AdaptiveBatch {
                bytes,
                checkpoints: end - first,
            })?;
        }
        let expected = stamp(source)?;
        let mut written = 0u64;
        let mut writing_checkpoint = false;
        for chunk in first..end {
            let previous = chunk.checked_sub(1).map_or(0, |i| chunks[i].output);
            let mut dictionary = vec![0; previous.min(32768) as usize];
            staged.seek(SeekFrom::Start(previous - dictionary.len() as u64))?;
            staged.read_exact(&mut dictionary)?;
            staged.seek(SeekFrom::Start(previous))?;
            crate::streaming::decode(source, &entry, &chunks, chunk, &dictionary, |data| {
                journal.plan.options.check_keep_free(
                    &journal.plan.output,
                    data.len() as u64,
                    false,
                )?;
                staged.write_all(data)?;
                written += data.len() as u64;
                observer(Event::Written(data.len() as u64))?;
                if !writing_checkpoint && written >= crate::streaming::MIB {
                    writing_checkpoint = true;
                    hook(Boundary::StreamBatchWriting)?;
                }
                Ok(())
            })?;
        }
        ensure!(
            stamp(source)? == expected,
            "Archive changed during streaming decode"
        );
        staged.flush()?;
        staged.sync_all()?;
        ensure!(
            staged.metadata()?.len() == chunks[end - 1].output,
            "Unexpected streamed staging size"
        );
        for chunk in first..end {
            verify_chunk(&mut staged, &chunks, chunk)?;
        }
        if end == chunks.len() {
            break;
        }
        sync_publication(source, &journal.plan, &path, false)?;
        if adaptive {
            journal.append_with_checkpoint(Record::AdaptiveBatchReady { index, end }, hook)?;
        } else {
            journal.append_with_checkpoint(
                Record::ChunkReady {
                    index,
                    chunk: first,
                },
                hook,
            )?;
        }
        hook(Boundary::StreamChunkReady)?;
        release_chunk(source, &mut staged, journal, &chunks, false, observer, hook)?;
    }
    staged.rewind()?;
    let hash = copy_payload(&entry, &mut staged, |_| Ok(()))?;
    drop(staged);
    hook(Boundary::StageSynced)?;
    record_staged(journal, index, hash, hook)?;
    publish_staged(journal, Some(source), observer, hook)?;
    let expected = stamp(source)?;
    cut(source, None, journal, expected, false, observer, hook)
}

#[cfg(windows)]
fn verify_chunk(staged: &mut File, chunks: &[crate::streaming::Chunk], chunk: usize) -> Result<()> {
    let start = chunk.checked_sub(1).map_or(0, |i| chunks[i].output);
    let expected = &chunks[chunk];
    ensure!(
        staged.metadata()?.len() >= expected.output,
        "Unexpected streamed staging size"
    );
    staged.seek(SeekFrom::Start(start))?;
    let (hash, bytes) = arcsafe_formats::hash_reader(&mut staged.take(expected.output - start))?;
    ensure!(
        hash == expected.hash && bytes == expected.output - start,
        "Streamed staging checksum differs"
    );
    Ok(())
}

#[cfg(windows)]
fn release_chunk(
    source: &mut File,
    staged: &mut File,
    journal: &mut Journal,
    chunks: &[crate::streaming::Chunk],
    recovering: bool,
    observer: Observer<'_>,
    hook: Hook<'_>,
) -> Result<()> {
    let index = journal.state.count;
    let chunk = journal.state.stream_count;
    let through = journal.state.authorized_stream_count();
    let adaptive = journal.state.stream_pending_end.is_some();
    let plan = &journal.plan;
    ensure!(
        journal.state.stream_pending,
        "Missing streamed range authorization"
    );
    let ranges = (chunk..through)
        .map(|i| plan::chunk_hole(&plan.entries[index], chunks, i))
        .collect::<Result<Vec<_>>>()?;
    let expected = stamp(source)?;
    let record = |allocated| {
        if adaptive {
            Record::AdaptiveBatchReleased {
                index,
                end: through,
                allocated,
            }
        } else {
            Record::ChunkReleased {
                index,
                chunk,
                allocated,
            }
        }
    };
    journal.check_record_space(&record(u64::MAX))?;
    if !recovering {
        for &(start, end) in &ranges {
            plan.verify_sparse_range(source, start, end)?;
        }
    }
    ensure!(
        staged.metadata()?.len() == chunks[through - 1].output,
        "Unexpected streamed staging size"
    );
    for i in chunk..through {
        verify_chunk(staged, chunks, i)?;
    }
    sync_publication(source, plan, &stage_file(plan), false)?;
    fsops::identity_matches(source, &plan.archive)?;
    fsops::identity_matches(staged, &stage_file(plan))?;
    fsops::single_link(source)?;
    fsops::single_link(staged)?;
    ensure!(
        plan.ntfs_source.as_ref() == Some(&fsops::ntfs_id(source)?)
            && source.metadata()?.len() == plan.original
            && stamp(source)? == expected,
        "Stream source changed before release"
    );
    if ranges.iter().any(|(start, end)| start < end) {
        arcsafe_ntfs::mark_sparse(source)?;
        source.sync_all()?;
        hook(Boundary::StreamSparseMarked)?;
        for &(start, end) in &ranges {
            if start < end {
                arcsafe_ntfs::punch(source, start, end)?;
                hook(Boundary::StreamHoleZeroed)?;
            }
        }
    }
    source.sync_all()?;
    ensure!(
        source.metadata()?.len() == plan.original,
        "Sparse release changed EOF"
    );
    for &(start, end) in &ranges {
        plan::verify_zero_range(source, start, end)?;
    }
    let allocated = fs2::FileExt::allocated_size(source)?;
    hook(Boundary::StreamHoleSynced)?;
    journal.append_with_checkpoint(record(allocated), hook)?;
    hook(Boundary::StreamChunkRecorded)?;
    observer(Event::Released {
        step: ranges.iter().map(|(start, end)| end - start).sum(),
        total: journal.state.hole_bytes,
        allocated: released_allocation(journal),
    })
}
