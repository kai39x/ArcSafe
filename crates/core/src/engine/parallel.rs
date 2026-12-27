use super::*;
use arcsafe_formats::{Extent, Format, SevenCut, ZipMembers};
use std::{
    io::{Cursor, Seek, SeekFrom},
    ops::Range,
    thread,
    time::{Duration, Instant},
};

// The byte budget covers packed and decoded buffers. 7z also keeps a
// dictionary per active block, so its independent worker count is capped at two.
pub(crate) const BUFFER_BUDGET: u64 = 64 * 1024 * 1024;
pub(crate) const MIN_BATCH_BYTES: u64 = 256 * 1024;

struct Job {
    entries: Range<usize>,
    extent: Extent,
}

struct DecodedJob {
    entries: Range<usize>,
    decode_time: Duration,
    members: Result<Vec<Vec<u8>>>,
}

fn pending(journal: &Journal, index: usize) -> bool {
    journal.plan.includes(index) && journal.state.completed[index].is_none()
}

fn jobs(journal: &Journal, start: usize, worker_limit: u32) -> Result<Vec<Job>> {
    let plan = &journal.plan;
    let limit = if plan.format == Format::SevenZip {
        worker_limit.min(2)
    } else {
        worker_limit
    };
    let mut jobs = Vec::new();
    let mut next = start;
    let mut budget = BUFFER_BUDGET;
    let mut decoded = 0;
    while jobs.len() < limit as usize {
        let Some(entry) = plan.entries.get(next) else {
            break;
        };
        let Some(extent) = entry.extent.as_ref() else {
            break;
        };
        if entry.directory || !matches!(extent.method, 7 | 8) || extent.packed == 0 {
            break;
        }
        let group = if extent.method == 7 {
            plan.seven_group(next)
        } else {
            next..next + 1
        };
        if group.start != next || !group.clone().all(|index| pending(journal, index)) {
            break;
        }
        let bytes = plan.entries[group.clone()]
            .iter()
            .try_fold(0u64, |sum, entry| {
                sum.checked_add(entry.size)
                    .and_then(|sum| sum.checked_add(1))
                    .context("Parallel decode size overflow")
            })?;
        let Some(remaining) = budget
            .checked_sub(extent.packed)
            .and_then(|n| n.checked_sub(bytes))
        else {
            break;
        };
        budget = remaining;
        decoded += bytes;
        next = group.end;
        jobs.push(Job {
            entries: group,
            extent: extent.clone(),
        });
    }
    if jobs.len() < 2 || decoded < MIN_BATCH_BYTES {
        jobs.clear();
    }
    Ok(jobs)
}

fn collect_member(input: &mut dyn Read, entry: &Entry) -> Result<Vec<u8>> {
    let limit = entry.size + 1; // admitted by the batch budget
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(limit as usize)?;
    input.take(limit).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 == entry.size,
        "Decoded length differs for {:?}",
        entry.path
    );
    Ok(bytes)
}

fn decode(
    packed: &[u8],
    job: &Job,
    entries: &[Entry],
    seven: Option<&SevenCut>,
) -> Result<Vec<Vec<u8>>> {
    let mut decoded = Vec::with_capacity(entries.len());
    if job.extent.method == 7 {
        seven.context("Missing 7z decoder")?.decode_packed_block(
            packed,
            entries,
            |index, input| {
                decoded.push(collect_member(input, &entries[index])?);
                Ok(())
            },
        )?;
    } else {
        let mut extent = job.extent.clone();
        extent.data = 0;
        arcsafe_formats::direct(&mut Cursor::new(packed), &extent, |input| {
            decoded.push(collect_member(input, &entries[0])?);
            Ok(())
        })?;
    }
    Ok(decoded)
}

fn batch(
    source: &mut File,
    plan: &Plan,
    jobs: Vec<Job>,
    seven: Option<&SevenCut>,
    observer: Observer<'_>,
    worker_limit: &mut u32,
) -> Result<Vec<DecodedJob>> {
    observer(Event::DecodingBatch(jobs.len()))?;
    thread::scope(|scope| {
        let mut workers = Vec::with_capacity(jobs.len());
        let mut read_time = Duration::ZERO;
        let started: Result<()> = (|| {
            for job in jobs {
                let mut packed = Vec::new();
                packed.try_reserve_exact(job.extent.packed as usize)?;
                packed.resize(job.extent.packed as usize, 0);
                let start = Instant::now();
                source.seek(SeekFrom::Start(job.extent.data))?;
                source.read_exact(&mut packed)?;
                read_time += start.elapsed();
                let entries = &plan.entries[job.entries.clone()];
                workers.push(thread::Builder::new().spawn_scoped(scope, move || {
                    let start = Instant::now();
                    let members = decode(&packed, &job, entries, seven);
                    DecodedJob {
                        members,
                        decode_time: start.elapsed(),
                        entries: job.entries,
                    }
                })?);
            }
            Ok(())
        })();
        let completed = workers
            .into_iter()
            .map(|worker| {
                worker
                    .join()
                    .map_err(|_| anyhow::anyhow!("Parallel decoder panicked"))
            })
            .collect::<Vec<_>>();
        started?;
        let decoded = completed.into_iter().collect::<Result<Vec<_>>>()?;
        // A single reader feeds independent decoders. With slow reads, fewer
        // speculative members save RAM. Re-evaluate after each eligible batch.
        let decode_time: Duration = decoded.iter().map(|job| job.decode_time).sum();
        *worker_limit = next_limit(read_time, decode_time, plan.options.workers);
        Ok(decoded)
    })
}

fn next_limit(read: Duration, decode: Duration, cap: u32) -> u32 {
    let ratio = decode.as_nanos().div_ceil(read.as_nanos().max(1));
    ratio.clamp(2, u128::from(cap.max(2))) as u32
}

pub(super) fn run_max_batch(
    source: &mut File,
    journal: &mut Journal,
    seven: Option<&SevenCut>,
    expected: (u64, SystemTime),
    observer: Observer<'_>,
    hook: Hook<'_>,
    worker_limit: &mut u32,
) -> Result<bool> {
    let jobs = jobs(journal, journal.state.count, *worker_limit)?;
    if jobs.is_empty() {
        return Ok(false);
    }
    let decoded = batch(source, &journal.plan, jobs, seven, observer, worker_limit)?;
    ensure!(
        stamp(source)? == expected,
        "Archive changed during parallel decoding"
    );
    let mut expected = expected;
    for job in decoded {
        check_seven_space(journal, job.entries.clone())?;
        for (index, bytes) in job.entries.zip(job.members?) {
            publish_input(
                journal,
                index,
                &mut bytes.as_slice(),
                Some(source),
                observer,
                hook,
            )?;
        }
        cut(source, None, journal, expected, false, observer, hook)?;
        expected = stamp(source)?;
    }
    Ok(true)
}

pub(super) fn run_safe(
    source: &mut File,
    journal: &mut Journal,
    expected: (u64, SystemTime),
    observer: Observer<'_>,
    hook: Hook<'_>,
) -> Result<bool> {
    if journal.plan.options.workers <= 1
        || !matches!(journal.plan.format, Format::Zip | Format::SevenZip)
    {
        return Ok(false);
    }
    // Stored members cannot enter a parallel decode batch. Use the normal
    // streaming reader without rebuilding a ZIP index just to discover this.
    if journal.plan.format == Format::Zip
        && !journal.plan.entries.iter().any(|entry| {
            !entry.directory
                && entry
                    .extent
                    .as_ref()
                    .is_some_and(|extent| extent.method == 8)
        })
    {
        return Ok(false);
    }
    // Safe normally accepts more layouts than the independent extent reader.
    let inspection = plan::inspect_open(&journal.plan.archive, source)?;
    if inspection.max_refusal.is_some() || inspection.encrypted != Some(false) || inspection.split {
        return Ok(false);
    }
    let seven = inspection
        .seven_tail
        .as_ref()
        .map(|tail| SevenCut::new(source, tail))
        .transpose()?;
    drop(inspection);
    let mut worker_limit = journal.plan.options.workers;
    let mut zip = (journal.plan.format == Format::Zip)
        .then(|| ZipMembers::new(source))
        .transpose()?;
    let mut index = 0;
    while index < journal.plan.entries.len() {
        if !pending(journal, index) {
            index += 1;
            continue;
        }
        let jobs = jobs(journal, index, worker_limit)?;
        if !jobs.is_empty() {
            let decoded = batch(
                source,
                &journal.plan,
                jobs,
                seven.as_ref(),
                observer,
                &mut worker_limit,
            )?;
            ensure!(
                stamp(source)? == expected,
                "Archive changed during parallel decoding"
            );
            for job in decoded {
                index = job.entries.end;
                match job.members {
                    Ok(decoded) => {
                        for (index, bytes) in job.entries.zip(decoded) {
                            publish_input(
                                journal,
                                index,
                                &mut bytes.as_slice(),
                                None,
                                observer,
                                hook,
                            )?;
                        }
                    }
                    Err(_) if journal.plan.format == Format::Zip => {
                        // Some valid Safe streams cannot be decoded by the stricter extent reader.
                        safe_zip_member(zip.as_mut(), journal, job.entries.start, observer, hook)?;
                    }
                    Err(error) => return Err(error),
                }
            }
        } else if journal.plan.entries[index]
            .extent
            .as_ref()
            .is_some_and(|extent| extent.method == 7)
        {
            let group = journal.plan.seven_group(index);
            let entries = journal.plan.entries[group.clone()].to_vec();
            seven.as_ref().context("Missing 7z decoder")?.decode_block(
                source,
                &entries,
                |offset, input| {
                    let index = group.start + offset;
                    if pending(journal, index) {
                        publish_input(journal, index, input, None, observer, hook)
                    } else {
                        let size = io::copy(input, &mut io::sink())?;
                        ensure!(
                            size == entries[offset].size,
                            "Skipped 7z member changed length"
                        );
                        Ok(())
                    }
                },
            )?;
            index = group.end;
        } else {
            if journal.plan.format == Format::Zip {
                safe_zip_member(zip.as_mut(), journal, index, observer, hook)?;
            } else {
                publish_input(journal, index, &mut io::empty(), None, observer, hook)?;
            }
            index += 1;
        }
    }
    ensure!(
        stamp(source)? == expected,
        "Archive changed during extraction"
    );
    fsops::identity_matches(source, &journal.plan.archive)?;
    Ok(true)
}

fn safe_zip_member(
    zip: Option<&mut ZipMembers>,
    journal: &mut Journal,
    index: usize,
    observer: Observer<'_>,
    hook: Hook<'_>,
) -> Result<()> {
    zip.context("Missing ZIP reader")?.read(index, |input| {
        publish_input(journal, index, input, None, observer, hook)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_feedback_reduces_and_recovers_worker_width() {
        let read = Duration::from_millis(10);
        assert_eq!(next_limit(read, Duration::from_millis(1), 4), 2);
        assert_eq!(next_limit(read, Duration::from_millis(26), 4), 3);
        assert_eq!(next_limit(read, Duration::from_millis(80), 4), 4);
        assert_eq!(next_limit(Duration::ZERO, read, 2), 2);
    }
}
