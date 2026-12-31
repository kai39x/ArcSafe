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
    _: Option<&mut Volumes>,
    _: &mut Journal,
    _: Observer<'_>,
    _: Hook<'_>,
) -> Result<()> {
    bail!("Streaming sparse release requires Windows NTFS")
}

#[cfg(windows)]
pub(super) fn run_member(
    source: &mut File,
    mut volumes: Option<&mut Volumes>,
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
    let options = journal.plan.options;
    // The staged handle stays open for the member. Reuse its volume name, but
    // sample current caller-available space at every write guard.
    let volume_space = if volumes.is_none()
        && journal.plan.format == arcsafe_formats::Format::Zip
        && options.extra_reserve_bytes != 0
    {
        arcsafe_ntfs::VolumeSpaceQuery::new(&staged).ok()
    } else {
        None
    };
    // Build the whole-member digest from synchronized readbacks on this
    // writer-exclusive handle. Resume reconstructs it from the retained prefix.
    let mut whole = blake3::Hasher::new();
    let mut crc = crc32fast::Hasher::new();
    let mut buffer = vec![0u8; 256 * 1024];
    let mut readback = |staged: &mut File, index: usize| -> Result<()> {
        let mut timing = profile::span(Stage::VerifyOutput);
        let start = index.checked_sub(1).map_or(0, |i| chunks[i].output);
        let mut left = chunks[index]
            .output
            .checked_sub(start)
            .context("Invalid chunk range")?;
        staged.seek(SeekFrom::Start(start))?;
        let mut digest = blake3::Hasher::new();
        while left != 0 {
            let n = left.min(buffer.len() as u64) as usize;
            staged.read_exact(&mut buffer[..n])?;
            timing.add_bytes(n as u64);
            digest.update(&buffer[..n]);
            whole.update(&buffer[..n]);
            if matches!(entry.check, Check::Crc32(_)) {
                crc.update(&buffer[..n]);
            }
            left -= n as u64;
        }
        ensure!(
            digest.finalize().to_hex().as_str() == chunks[index].hash,
            "Streamed staging checksum differs"
        );
        Ok(())
    };
    for chunk in 0..journal.state.authorized_stream_count() {
        readback(&mut staged, chunk)?;
    }
    ensure!(
        staged.metadata()?.len() >= checkpoint,
        "Streamed staging is shorter than its checkpoint"
    );
    staged.set_len(checkpoint)?;
    profile::measure(Stage::StageSync, || staged.sync_all())?;
    observe_file(journal, &entry, observer)?;
    if checkpoint != 0 {
        observer(Event::Written(checkpoint))?;
    }
    if journal.state.stream_pending {
        release_chunk(
            source,
            volumes.as_deref_mut(),
            &mut staged,
            journal,
            true,
            observer,
            hook,
        )?;
    }
    while journal.state.stream_count < chunks.len() {
        let first = journal.state.stream_count;
        let previous = first.checked_sub(1).map_or(0, |i| chunks[i].output);
        let available = profile::measure(Stage::SpaceCheck, || {
            fs2::available_space(&journal.plan.output)
        })?;
        let adaptive = journal.plan.options.adaptive;
        let end = if adaptive {
            let peak_room = journal
                .plan
                .space_estimate
                .filter(|_| journal.plan.options.limit_streaming_peak)
                .and_then(|estimate| {
                    estimate
                        .peak_required_bytes
                        .map(|peak| (estimate.available_bytes, peak))
                })
                .map_or(u64::MAX, |(baseline, peak)| {
                    let growth = peak.saturating_sub(journal.plan.options.extra_reserve_bytes);
                    available.saturating_sub(baseline.saturating_sub(growth))
                });
            crate::streaming::adaptive_batch_end(
                &chunks,
                first,
                available.saturating_sub(journal.plan.options.reserve()),
                peak_room,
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
        let mut checked_through = 0;
        let mut writing_checkpoint = false;
        for chunk in first..end {
            let previous = chunk.checked_sub(1).map_or(0, |i| chunks[i].output);
            let mut dictionary = Vec::new();
            if volumes.is_none()
                && entry
                    .extent
                    .as_ref()
                    .is_some_and(|extent| extent.method == 8)
            {
                dictionary.resize(previous.min(32768) as usize, 0);
                staged.seek(SeekFrom::Start(previous - dictionary.len() as u64))?;
                let mut timing = profile::span(Stage::VerifyOutput);
                staged.read_exact(&mut dictionary)?;
                timing.add_bytes(dictionary.len() as u64);
            }
            staged.seek(SeekFrom::Start(previous))?;
            let write = |data: &[u8]| {
                if written + data.len() as u64 > checked_through {
                    let next = (bytes - written)
                        .min(crate::streaming::MIB)
                        .max(data.len() as u64);
                    if let Some(volume) = &volume_space {
                        options.check_keep_free_with(next, false, || volume.query())?;
                    } else {
                        options.check_keep_free(&journal.plan.output, next, false)?;
                    }
                    checked_through = written + next;
                }
                {
                    let mut timing = profile::span(Stage::StageWrite);
                    staged.write_all(data)?;
                    timing.add_bytes(data.len() as u64);
                }
                written += data.len() as u64;
                observer(Event::Written(data.len() as u64))?;
                if !writing_checkpoint && written >= crate::streaming::MIB {
                    writing_checkpoint = true;
                    hook(Boundary::StreamBatchWriting)?;
                }
                Ok(())
            };
            if let Some(parts) = volumes.as_deref_mut() {
                crate::streaming::decode_stored(
                    &mut profile::Reader(parts.reader()?),
                    crate::streaming::split_chunk_range(&chunks, chunk)?,
                    &chunks[chunk].hash,
                    write,
                )?;
            } else {
                crate::streaming::decode(source, &entry, &chunks, chunk, &dictionary, write)?;
            }
        }
        ensure!(
            stamp(source)? == expected,
            "Archive changed during streaming decode"
        );
        profile::measure(Stage::StageSync, || -> io::Result<()> {
            staged.flush()?;
            staged.sync_all()
        })?;
        ensure!(
            staged.metadata()?.len() == chunks[end - 1].output,
            "Unexpected streamed staging size"
        );
        for chunk in first..end {
            readback(&mut staged, chunk)?;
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
        release_chunk(
            source,
            volumes.as_deref_mut(),
            &mut staged,
            journal,
            false,
            observer,
            hook,
        )?;
    }
    ensure!(
        staged.metadata()?.len() == entry.size,
        "Unexpected final staging size"
    );
    let hash = finish_payload_hash(&entry, whole, crc)?;
    drop(staged);
    hook(Boundary::StageSynced)?;
    record_staged(journal, index, hash, hook)?;
    publish_staged(journal, Some(source), observer, hook)?;
    let expected = stamp(source)?;
    cut(source, volumes, journal, expected, false, observer, hook)
}

#[cfg(windows)]
fn verify_chunk(staged: &mut File, chunks: &[crate::streaming::Chunk], chunk: usize) -> Result<()> {
    let mut timing = profile::span(Stage::VerifyOutput);
    let start = chunk.checked_sub(1).map_or(0, |i| chunks[i].output);
    let expected = &chunks[chunk];
    ensure!(
        staged.metadata()?.len() >= expected.output,
        "Unexpected streamed staging size"
    );
    staged.seek(SeekFrom::Start(start))?;
    let (hash, bytes) = arcsafe_formats::hash_reader(&mut staged.take(expected.output - start))?;
    timing.add_bytes(bytes);
    ensure!(
        hash == expected.hash && bytes == expected.output - start,
        "Streamed staging checksum differs"
    );
    Ok(())
}

#[cfg(windows)]
fn release_chunk(
    source: &mut File,
    mut volumes: Option<&mut Volumes>,
    staged: &mut File,
    journal: &mut Journal,
    recovering: bool,
    observer: Observer<'_>,
    hook: Hook<'_>,
) -> Result<()> {
    let _timing = profile::span(Stage::ReleaseProtocol);
    let index = journal.state.count;
    let chunk = journal.state.stream_count;
    let through = journal.state.authorized_stream_count();
    let adaptive = journal.state.stream_pending_end.is_some();
    let plan = &journal.plan;
    let chunks = &plan.stream_chunks[&index];
    ensure!(
        journal.state.stream_pending,
        "Missing streamed range authorization"
    );
    let ranges = (chunk..through)
        .map(|i| plan.stream_hole(index, i))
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
            if let Some(parts) = volumes.as_deref_mut() {
                plan.verify_sparse_range(&mut parts.reader()?, start, end)?;
            } else {
                plan.verify_sparse_range(source, start, end)?;
            }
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
            && (volumes.is_some() || source.metadata()?.len() == plan.original)
            && stamp(source)? == expected,
        "Stream source changed before release"
    );
    let allocated = if let Some(parts) = volumes {
        let manifest = plan
            .volumes
            .as_ref()
            .context("Missing split RAR manifest")?;
        parts.check_ids(
            plan.split_cut_ids
                .as_deref()
                .context("Missing RAR part identities")?,
        )?;
        ensure!(
            parts.retained_length(manifest)? == journal.state.length,
            "RAR volume layout changed before streaming release"
        );
        for &(start, end) in ranges.iter().filter(|(start, end)| start < end) {
            parts.sparse_range(manifest, start, end, |file, _, start, end| {
                punch_ranges(file, &[(start, end)], hook)
            })?;
            plan::verify_zero_range(&mut parts.reader()?, start, end)?;
        }
        parts.allocation()?
    } else {
        punch_ranges(source, &ranges, hook)?;
        for &(start, end) in &ranges {
            plan::verify_zero_range(source, start, end)?;
        }
        fs2::FileExt::allocated_size(source)?
    };
    hook(Boundary::StreamHoleSynced)?;
    journal.append_with_checkpoint(record(allocated), hook)?;
    hook(Boundary::StreamChunkRecorded)?;
    observer(Event::Released {
        step: ranges.iter().map(|(start, end)| end - start).sum(),
        total: logical_release(journal),
        allocated: released_allocation(journal),
    })
}

#[cfg(windows)]
fn punch_ranges(file: &File, ranges: &[(u64, u64)], hook: Hook<'_>) -> Result<()> {
    let length = file.metadata()?.len();
    if ranges.iter().any(|(start, end)| start < end) {
        profile::measure(Stage::SourceMutation, || arcsafe_ntfs::mark_sparse(file))?;
        profile::measure(Stage::SourceSync, || file.sync_all())?;
        hook(Boundary::StreamSparseMarked)?;
        for &(start, end) in ranges.iter().filter(|(start, end)| start < end) {
            profile::measure(Stage::SourceMutation, || {
                arcsafe_ntfs::punch(file, start, end)
            })?;
            hook(Boundary::StreamHoleZeroed)?;
        }
    }
    profile::measure(Stage::SourceSync, || file.sync_all())?;
    ensure!(
        file.metadata()?.len() == length,
        "Sparse release changed EOF"
    );
    Ok(())
}
