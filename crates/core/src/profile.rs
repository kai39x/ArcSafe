//! Opt-in timings for a synchronous extraction command. No paths or payloads are retained.

use serde::Serialize;
use std::{
    cell::RefCell,
    collections::BTreeMap,
    io::{self, Read, Seek, SeekFrom},
    time::{Duration, Instant},
};

thread_local! {
    static ACTIVE: RefCell<Option<Measurement>> = const { RefCell::new(None) };
}

#[derive(Clone, Copy, Debug, Ord, PartialOrd, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    InitialPreflight,
    ExecutionPreflight,
    RestartIndex,
    RestartIndexProof,
    Prepare,
    SourceFingerprint,
    VerifySource,
    ResumeValidation,
    Run,
    SourceRead,
    DecoderRead,
    ParallelBatch,
    ParallelSpawn,
    ParallelJoin,
    Staging,
    StageOpen,
    OutputPath,
    EnsureParents,
    CreateDirectory,
    PublishMove,
    StageWrite,
    StageSync,
    VerifyPayload,
    VerifyOutput,
    Publication,
    DirectorySync,
    JournalCreate,
    JournalRead,
    JournalAppend,
    JournalWrite,
    JournalSync,
    ReleaseProtocol,
    SourceMutation,
    SourceSync,
    SpaceCheck,
    SpaceSample,
    Progress,
    CheckpointCallback,
}

#[derive(Default, Serialize)]
struct Timing {
    calls: u64,
    bytes: u64,
    elapsed_ns: u128,
    exclusive_ns: u128,
}

struct Measurement {
    start: Instant,
    accounted_ns: u128,
    stages: BTreeMap<Stage, Timing>,
    counters: BTreeMap<&'static str, u64>,
    batch_widths: BTreeMap<usize, u64>,
    worker_decode_ns: u128,
    first_publish_ns: Option<u128>,
}

#[derive(Serialize)]
pub struct Report {
    schema: u32,
    wall_ns: u128,
    stages: BTreeMap<Stage, Timing>,
    counters: BTreeMap<&'static str, u64>,
    batch_widths: BTreeMap<usize, u64>,
    worker_decode_ns: u128,
    first_publish_ns: Option<u128>,
}

struct Reset;

impl Drop for Reset {
    fn drop(&mut self) {
        ACTIVE.with(|active| active.replace(None));
    }
}

/// Collect on the calling thread. Parallel decode contributes its existing worker durations
/// separately. Nested calls contribute to the outer measurement.
pub fn collect<T>(operation: impl FnOnce() -> T) -> (T, Option<Report>) {
    if enabled() {
        return (operation(), None);
    }
    ACTIVE.with(|active| {
        active.replace(Some(Measurement {
            start: Instant::now(),
            accounted_ns: 0,
            stages: BTreeMap::new(),
            counters: BTreeMap::new(),
            batch_widths: BTreeMap::new(),
            worker_decode_ns: 0,
            first_publish_ns: None,
        }));
    });
    let _reset = Reset;
    let result = operation();
    let measurement = ACTIVE
        .with(|active| active.take())
        .expect("active measurement");
    let report = Report {
        schema: 1,
        wall_ns: measurement.start.elapsed().as_nanos(),
        stages: measurement.stages,
        counters: measurement.counters,
        batch_widths: measurement.batch_widths,
        worker_decode_ns: measurement.worker_decode_ns,
        first_publish_ns: measurement.first_publish_ns,
    };
    (result, Some(report))
}

pub(crate) fn enabled() -> bool {
    ACTIVE.with(|active| active.borrow().is_some())
}

#[must_use]
pub(crate) struct Span {
    stage: Stage,
    start: Option<(Instant, u128)>,
    bytes: u64,
}

pub(crate) fn span(stage: Stage) -> Span {
    Span {
        stage,
        start: ACTIVE.with(|active| {
            active
                .borrow()
                .as_ref()
                .map(|m| (Instant::now(), m.accounted_ns))
        }),
        bytes: 0,
    }
}

impl Span {
    pub(crate) fn add_bytes(&mut self, bytes: u64) {
        self.bytes += bytes;
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        let Some((start, accounted)) = self.start else {
            return;
        };
        let elapsed_ns = start.elapsed().as_nanos();
        update(|measurement| {
            let exclusive_ns = elapsed_ns.saturating_sub(measurement.accounted_ns - accounted);
            let timing = measurement.stages.entry(self.stage).or_default();
            timing.calls += 1;
            timing.bytes += self.bytes;
            timing.elapsed_ns += elapsed_ns;
            timing.exclusive_ns += exclusive_ns;
            measurement.accounted_ns += exclusive_ns;
        });
    }
}

fn update(record: impl FnOnce(&mut Measurement)) {
    ACTIVE.with(|active| {
        if let Some(measurement) = active.borrow_mut().as_mut() {
            record(measurement);
        }
    });
}

pub fn measure<T>(stage: Stage, operation: impl FnOnce() -> T) -> T {
    let _span = span(stage);
    operation()
}

pub(crate) fn count(counter: &'static str, value: u64) {
    update(|measurement| *measurement.counters.entry(counter).or_default() += value);
}

pub(crate) fn record_max(counter: &'static str, value: u64) {
    update(|measurement| {
        let previous = measurement.counters.entry(counter).or_default();
        *previous = (*previous).max(value);
    });
}

pub(crate) fn worker_time(duration: Duration) {
    update(|measurement| measurement.worker_decode_ns += duration.as_nanos());
}

// The parallel scheduler already times the source read for its feedback loop.
// Record that sample after the scheduler's clock has stopped.
pub(crate) fn parallel_read(duration: Duration, bytes: u64) {
    update(|measurement| {
        let ns = duration.as_nanos();
        let timing = measurement.stages.entry(Stage::SourceRead).or_default();
        timing.calls += 1;
        timing.bytes += bytes;
        timing.elapsed_ns += ns;
        timing.exclusive_ns += ns;
        measurement.accounted_ns += ns;
    });
}

pub(crate) fn observe(event: &crate::Event) {
    match event {
        crate::Event::DecodingBatch(width) => {
            update(|m| *m.batch_widths.entry(*width).or_default() += 1);
        }
        crate::Event::AdaptiveBatch { checkpoints, .. } => {
            count("adaptive_batch_checkpoints", *checkpoints as u64);
        }
        crate::Event::Published(_) => update(|m| {
            *m.counters.entry("published_entries").or_default() += 1;
            m.first_publish_ns
                .get_or_insert_with(|| m.start.elapsed().as_nanos());
        }),
        crate::Event::Released { step, .. } => count("released_source_bytes", *step),
        _ => {}
    }
}

pub(crate) fn checkpoint(point: crate::Boundary) {
    use crate::Boundary::*;
    match point {
        JournalAfterSync => count("durable_appends", 1),
        CutSynced | HoleSynced | StreamHoleSynced | SolidSynced => count("synced_releases", 1),
        _ => {}
    }
}

pub(crate) struct Reader<R>(pub R);

impl<R: Read> Read for Reader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let mut timing = span(Stage::SourceRead);
        let read = self.0.read(buffer)?;
        timing.add_bytes(read as u64);
        Ok(read)
    }
}

impl<R: Seek> Seek for Reader<R> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        measure(Stage::SourceRead, || self.0.seek(position))
    }
}
