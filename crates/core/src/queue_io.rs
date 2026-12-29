//! Payload bandwidth for an isolated Safe queue worker.
use std::{
    cell::RefCell,
    io::{self, Read, Seek, SeekFrom},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Default)]
pub struct QueueBandwidth {
    pub read_bytes_per_second: u64,
    pub write_bytes_per_second: u64,
}

thread_local! {
    static LIMITS: RefCell<Option<QueueBandwidth>> = const { RefCell::new(None) };
}

/// Applies to Safe extraction on the calling worker thread. Preflight, journal
/// metadata and independent verification reads use the existing I/O protocol.
pub fn with_queue_bandwidth<T>(limits: QueueBandwidth, run: impl FnOnce() -> T) -> T {
    struct Restore(Option<QueueBandwidth>);
    impl Drop for Restore {
        fn drop(&mut self) {
            LIMITS.with(|cell| cell.replace(self.0));
        }
    }
    let _restore = Restore(LIMITS.with(|cell| cell.replace(Some(limits))));
    run()
}

pub(crate) fn limits() -> QueueBandwidth {
    LIMITS.with(|value| value.borrow().unwrap_or_default())
}

#[cfg(windows)]
pub(crate) fn active() -> bool {
    LIMITS.with(|value| value.borrow().is_some())
}

pub(crate) fn validate(
    mode: crate::Mode,
    format: crate::Format,
    split: bool,
) -> anyhow::Result<()> {
    let limits = limits();
    anyhow::ensure!(
        mode == crate::Mode::Safe
            || (limits.read_bytes_per_second == 0 && limits.write_bytes_per_second == 0),
        "Queue bandwidth limits require Safe mode"
    );
    anyhow::ensure!(
        limits.read_bytes_per_second == 0
            || (!split && arcsafe_formats::supports_metered_read(format)),
        "Read bandwidth control requires a single-volume ZIP, TAR or 7z archive"
    );
    Ok(())
}

pub(crate) struct Pacer {
    rate: u64,
    next: Instant,
}

impl Pacer {
    pub(crate) fn new(rate: u64) -> Self {
        Self {
            rate,
            next: Instant::now(),
        }
    }

    pub(crate) fn wait(&mut self, count: usize) {
        if self.rate == 0 || count == 0 {
            return;
        }
        let now = Instant::now();
        let elapsed = Duration::from_secs_f64(count as f64 / self.rate as f64);
        self.next = self.next.max(now) + elapsed;
        std::thread::sleep(self.next.saturating_duration_since(now));
    }
}

pub(crate) struct Reader<T>(pub T, pub Pacer);

impl<T: Read> Read for Reader<T> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let length = buffer.len().min(64 * 1024);
        let n = self.0.read(&mut buffer[..length])?;
        self.1.wait(n);
        Ok(n)
    }
}

impl<T: Seek> Seek for Reader<T> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.0.seek(position)
    }
}
