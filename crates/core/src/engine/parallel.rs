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

#[cfg(windows)]
const MAX_SAFE_ZIP_BUFFER_BUDGET: u64 = 96 * 1024 * 1024;

#[cfg(windows)]
fn safe_zip_budget(available: Option<u64>) -> u64 {
    // Leave most of the memory snapshot available for codecs and other work.
    available.map_or(BUFFER_BUDGET, |bytes| {
        (bytes / 8).min(MAX_SAFE_ZIP_BUFFER_BUDGET)
    })
}

#[cfg(windows)]
fn safe_batch_budget(format: Format) -> u64 {
    if format == Format::Zip && !crate::queue_io::active() {
        return safe_zip_budget(arcsafe_ntfs::available_memory().ok());
    }
    BUFFER_BUDGET
}

#[cfg(not(windows))]
fn safe_batch_budget(_: Format) -> u64 {
    BUFFER_BUDGET
}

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

fn jobs(
    journal: &Journal,
    start: usize,
    worker_limit: u32,
    buffer_budget: u64,
) -> Result<Vec<Job>> {
    let plan = &journal.plan;
    let limit = if plan.format == Format::SevenZip {
        worker_limit.min(2)
    } else {
        worker_limit
    };
    let mut jobs = Vec::new();
    let mut next = start;
    let mut budget = buffer_budget;
    let mut decoded = 0;
    let mut stop_reason = "parallel_fallback_worker_width";
    while jobs.len() < limit as usize {
        let Some(entry) = plan.entries.get(next) else {
            stop_reason = "parallel_fallback_end_of_archive";
            break;
        };
        let Some(extent) = entry.extent.as_ref() else {
            stop_reason = "parallel_fallback_no_extent";
            break;
        };
        if entry.directory || !matches!(extent.method, 7 | 8) || extent.packed == 0 {
            stop_reason = "parallel_fallback_member_method";
            break;
        }
        let group = if extent.method == 7 {
            plan.seven_group(next)
        } else {
            next..next + 1
        };
        if group.start != next || !group.clone().all(|index| pending(journal, index)) {
            stop_reason = "parallel_fallback_group_state";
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
            stop_reason = "parallel_fallback_buffer_budget";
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
        if jobs.len() >= 2 {
            stop_reason = "parallel_fallback_minimum_batch_bytes";
        }
        profile::count(stop_reason, 1);
        jobs.clear();
    } else {
        profile::record_max("parallel_peak_buffer_bytes", buffer_budget - budget);
        profile::count("parallel_buffered_entries", (next - start) as u64);
        if stop_reason == "parallel_fallback_buffer_budget" {
            profile::count("parallel_batch_limited_by_budget", 1);
        }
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
    decode_job: impl Fn(&[u8], &Job, &[Entry], Option<&SevenCut>) -> Result<Vec<Vec<u8>>> + Sync,
) -> Result<Vec<DecodedJob>> {
    let _timing = profile::span(Stage::ParallelBatch);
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
                let elapsed = start.elapsed();
                read_time += elapsed;
                profile::parallel_read(elapsed, job.extent.packed);
                let entries = &plan.entries[job.entries.clone()];
                let decode_job = &decode_job;
                let worker = profile::measure(Stage::ParallelSpawn, || {
                    thread::Builder::new().spawn_scoped(scope, move || {
                        let start = Instant::now();
                        let members = decode_job(&packed, &job, entries, seven);
                        DecodedJob {
                            members,
                            decode_time: start.elapsed(),
                            entries: job.entries,
                        }
                    })
                })?;
                workers.push(worker);
            }
            Ok(())
        })();
        let completed = profile::measure(Stage::ParallelJoin, || {
            workers
                .into_iter()
                .map(|worker| {
                    worker
                        .join()
                        .map_err(|_| anyhow::anyhow!("Parallel decoder panicked"))
                })
                .collect::<Vec<_>>()
        });
        started?;
        let decoded = completed.into_iter().collect::<Result<Vec<_>>>()?;
        // A single reader feeds independent decoders. With slow reads, fewer
        // speculative members save RAM. Re-evaluate after each eligible batch.
        let decode_time: Duration = decoded.iter().map(|job| job.decode_time).sum();
        profile::worker_time(decode_time);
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
    let jobs = jobs(journal, journal.state.count, *worker_limit, BUFFER_BUDGET)?;
    if jobs.is_empty() {
        return Ok(false);
    }
    let decoded = batch(
        source,
        &journal.plan,
        jobs,
        seven,
        observer,
        worker_limit,
        decode,
    )?;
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
    if journal.plan.options.workers <= 1 {
        profile::count("parallel_disabled_worker_limit", 1);
        return Ok(false);
    }
    if !matches!(journal.plan.format, Format::Zip | Format::SevenZip) {
        profile::count("parallel_disabled_format", 1);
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
        profile::count("parallel_disabled_no_deflate", 1);
        return Ok(false);
    }
    // Safe normally accepts more layouts than the independent extent reader.
    let inspection = plan::inspect_open(&journal.plan.archive, source)?;
    if inspection.max_refusal.is_some() || inspection.encrypted != Some(false) || inspection.split {
        profile::count("parallel_disabled_archive_layout", 1);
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
        let jobs = jobs(
            journal,
            index,
            worker_limit,
            safe_batch_budget(journal.plan.format),
        )?;
        if !jobs.is_empty() {
            let decoded = batch(
                source,
                &journal.plan,
                jobs,
                seven.as_ref(),
                observer,
                &mut worker_limit,
                decode,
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
                        profile::count("parallel_fallback_strict_zip_decode", 1);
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

    fn zip_journal(root: &Path) -> Result<(File, Journal)> {
        let request = Request {
            archive: root.join("sample.zip"),
            output: root.join("out"),
            journal: Some(root.join("job.journal")),
            mode: Mode::Safe,
        };
        let payload = vec![37; 256 * 1024];
        let entries = [("a.bin", payload.as_slice()), ("b.bin", payload.as_slice())];
        arcsafe_testsupport::zip(&request.archive, &entries, true, false, None)?;
        let report = plan::plan_with_options(
            &request,
            plan::ExtractionOptions {
                workers: 2,
                ..Default::default()
            },
        )?;
        let mut source = File::open(&request.archive)?;
        let journal = Journal::create(plan::prepare(&mut source, None, report)?)?;
        Ok((source, journal))
    }

    #[cfg(windows)]
    #[test]
    fn safe_zip_budget_limits_batches_under_pressure_and_in_queue_workers() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (_source, journal) = zip_journal(root.path())?;
        let mib = 1024 * 1024;
        assert_eq!(safe_zip_budget(None), 64 * mib);
        assert_eq!(safe_zip_budget(Some(512 * mib)), 64 * mib);
        assert_eq!(safe_zip_budget(Some(u64::MAX)), 96 * mib);
        assert!(jobs(&journal, 0, 2, safe_zip_budget(Some(3 * mib)))?.is_empty());
        assert_eq!(
            jobs(&journal, 0, 2, safe_zip_budget(Some(8 * mib)))?.len(),
            2
        );
        crate::with_queue_bandwidth(crate::QueueBandwidth::default(), || {
            assert_eq!(safe_batch_budget(Format::Zip), BUFFER_BUDGET);
        });
        assert_eq!(safe_batch_budget(Format::SevenZip), BUFFER_BUDGET);
        Ok(())
    }

    #[test]
    fn batch_returns_plan_order_when_second_worker_finishes_first() -> Result<()> {
        use std::sync::{Mutex, mpsc};

        let root = tempfile::tempdir()?;
        let (mut source, journal) = zip_journal(root.path())?;
        let jobs = jobs(&journal, 0, 2, BUFFER_BUDGET)?;
        assert_eq!(jobs.len(), 2);
        let (finished, wait) = mpsc::channel();
        let wait = Mutex::new(wait);
        let decoded = batch(
            &mut source,
            &journal.plan,
            jobs,
            None,
            &mut |_| Ok(()),
            &mut 2,
            |packed, job, entries, seven| {
                if job.entries.start == 0 {
                    wait.lock().unwrap().recv_timeout(Duration::from_secs(5))?;
                    bail!("Injected decoder failure");
                }
                let result = decode(packed, job, entries, seven);
                finished.send(())?;
                result
            },
        )?;
        assert_eq!(decoded[0].entries, 0..1);
        assert_eq!(
            decoded[0].members.as_ref().unwrap_err().to_string(),
            "Injected decoder failure"
        );
        assert_eq!(decoded[1].entries, 1..2);
        assert_eq!(decoded[1].members.as_ref().unwrap()[0].len(), 256 * 1024);
        Ok(())
    }

    #[test]
    fn batch_feedback_reduces_and_recovers_worker_width() {
        let read = Duration::from_millis(10);
        assert_eq!(next_limit(read, Duration::from_millis(1), 4), 2);
        assert_eq!(next_limit(read, Duration::from_millis(26), 4), 3);
        assert_eq!(next_limit(read, Duration::from_millis(80), 4), 4);
        assert_eq!(next_limit(Duration::ZERO, read, 2), 2);
    }
}
