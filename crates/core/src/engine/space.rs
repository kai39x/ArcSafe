use super::*;
use crate::FailureKind;
use std::time::Duration;

pub(super) fn is_space(error: &anyhow::Error) -> bool {
    FailureKind::classify(error) == FailureKind::Space
}

/// Wait only on a relevant volume. Known refusals provide a byte threshold;
/// OS write/flush failures (including quotas) are retried periodically because
/// available-space queries do not always expose the underlying limit.
pub(super) fn wait(
    error: &anyhow::Error,
    output: &Path,
    journal: &Path,
    observer: Observer<'_>,
) -> Result<()> {
    let kind = error.downcast_ref::<Refusal>().map(|refusal| refusal.kind);
    let output_volume = if fsops::metadata(output)?.is_some_and(|metadata| metadata.is_dir()) {
        output
    } else {
        output.parent().context("Missing output parent")?
    };
    let (directory, required) = match kind {
        Some(RefusalKind::JournalSpace { required, .. }) => (
            journal.parent().context("Missing journal parent")?,
            Some(required),
        ),
        Some(RefusalKind::OutputSpace { required, .. }) => (output_volume, Some(required)),
        _ => {
            let out = output_volume;
            let log = journal.parent().context("Missing journal parent")?;
            let directory = if fs2::available_space(out)? <= fs2::available_space(log)? {
                out
            } else {
                log
            };
            (directory, None)
        }
    };
    let mut baseline = None;
    let mut polls = 0;
    loop {
        let stats = fs2::statvfs(directory)?;
        let available = stats.available_space();
        if let Some(required) = required {
            ensure!(
                required <= stats.total_space(),
                Refusal::new(
                    RefusalKind::OutputSpace {
                        available,
                        required
                    },
                    "The required space exceeds the capacity of this volume"
                )
            );
        }
        observer(Event::WaitingForSpace {
            directory: directory.to_owned(),
            available,
            required,
        })?;
        // Even if space has just become available, pause briefly so cancellation
        // remains observable and repeated OS failures cannot cause a busy loop.
        std::thread::sleep(Duration::from_millis(750));
        baseline.get_or_insert(available);
        polls += 1;
        let current = fs2::available_space(directory)?;
        if required.map_or_else(
            || current > baseline.unwrap_or(0) || polls >= 8,
            |bytes| current >= bytes,
        ) {
            break;
        }
    }
    observer(Event::SpaceAvailable)
}
