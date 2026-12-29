use super::*;
use crate::FailureKind;
use std::time::Duration;

/// Display only. Resolve the current parent on every sample, including after
/// replacement or retry. Never feed an observation into a capacity check.
pub(super) fn sample_available(parent: &Path) -> Option<u64> {
    #[cfg(windows)]
    if let Some(bytes) = sample_from_directory(parent) {
        return Some(bytes);
    }
    fs2::available_space(parent).ok()
}

#[cfg(windows)]
fn sample_from_directory(parent: &Path) -> Option<u64> {
    use std::os::windows::fs::OpenOptionsExt;

    // Follow the path as the display query does, without changing the
    // stricter no-reparse rules used by publication and release.
    let dir = OpenOptions::new()
        .access_mode(0x80) // FILE_READ_ATTRIBUTES
        .custom_flags(0x0200_0000) // FILE_FLAG_BACKUP_SEMANTICS
        .open(parent)
        .ok()?;
    let volume = arcsafe_ntfs::VolumeSpaceQuery::new(&dir).ok()?;
    Some(volume.query().ok()?.0)
}

// Resolve each directory afresh. A journal can live on a different volume
// from its output. Only discovery may fall back, never a failed live query.
pub(super) fn entry_capacity(path: &Path, mode: Mode) -> io::Result<(u64, u64)> {
    #[cfg(windows)]
    if mode == Mode::Safe
        && let Some(volume) = plain_directory_volume(path)
    {
        return volume.query();
    }
    #[cfg(not(windows))]
    let _ = mode;
    let stats = fs2::statvfs(path)?;
    Ok((stats.available_space(), stats.allocation_granularity()))
}

#[cfg(windows)]
fn plain_directory_volume(path: &Path) -> Option<arcsafe_ntfs::VolumeSpaceQuery> {
    use std::os::windows::fs::MetadataExt;

    let dir = fsops::open_named(path, false).ok()?;
    let meta = dir.metadata().ok()?;
    if !meta.is_dir() || meta.file_attributes() & 0x400 != 0 {
        return None;
    }
    arcsafe_ntfs::VolumeSpaceQuery::new(&dir).ok()
}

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

#[cfg(all(test, windows))]
#[test]
fn sampling_follows_the_current_directory_instead_of_reusing_an_old_handle() -> Result<()> {
    let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
    let parent = root.path().join("destination");
    fs::create_dir(&parent)?;
    assert!(sample_from_directory(&parent).is_some());
    fs::rename(&parent, root.path().join("previous"))?;
    assert!(sample_from_directory(&parent).is_none());
    assert_eq!(
        sample_available(&parent).is_some(),
        fs2::available_space(&parent).is_ok()
    );
    fs::create_dir(&parent)?;
    assert!(sample_from_directory(&parent).is_some());
    Ok(())
}

#[cfg(all(test, windows))]
#[test]
fn safe_entry_capacity_resolves_the_current_directory() -> Result<()> {
    let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
    let path = root.path().join("out");
    fs::create_dir(&path)?;
    let expected = fs2::statvfs(&path)?.allocation_granularity();
    assert!(plain_directory_volume(&path).is_some());
    for mode in [Mode::Safe, Mode::MaxSpace] {
        assert_eq!(entry_capacity(&path, mode)?.1, expected);
    }
    fs::rename(&path, root.path().join("previous"))?;
    assert!(plain_directory_volume(&path).is_none());
    assert_eq!(
        entry_capacity(&path, Mode::Safe).is_ok(),
        fs2::statvfs(&path).is_ok()
    );
    fs::write(&path, b"file")?;
    assert!(plain_directory_volume(&path).is_none());
    fs::remove_file(&path)?;
    fs::create_dir(&path)?;
    assert!(plain_directory_volume(&path).is_some());
    Ok(())
}
