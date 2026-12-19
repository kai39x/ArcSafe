use crate::{Refusal, RefusalKind};
#[cfg(not(windows))]
use anyhow::bail;
use anyhow::{Context, Result, ensure};
use std::{
    fs::{self, File, Metadata, OpenOptions},
    io,
    path::{Component, Path, PathBuf},
};

pub fn target(path: &Path) -> Result<PathBuf> {
    ensure!(
        !matches!(
            path.components().next_back(),
            Some(Component::ParentDir | Component::CurDir)
        ),
        "Path must name a child of an existing directory"
    );
    let leaf = path
        .file_name()
        .context("Path must name a file or directory")?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent = parent
        .canonicalize()
        .with_context(|| format!("Cannot resolve {}", parent.display()))?;
    ensure!(parent.is_dir(), "Target parent is not a directory");
    Ok(parent.join(leaf))
}

pub fn metadata(path: &Path) -> Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            ensure!(
                !meta.file_type().is_symlink(),
                "Symlink is not allowed at {}",
                path.display()
            );
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                ensure!(
                    meta.file_attributes() & 0x400 == 0,
                    "Reparse point is not allowed at {}",
                    path.display()
                );
            }
            Ok(Some(meta))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("Cannot inspect {}", path.display())),
    }
}

#[cfg(windows)]
const WINDOWS_MAX_REFUSAL: &str = "Windows NTFS Max-Space is disabled in this build. Choose Safe.";

pub fn archive(path: &Path, write: bool) -> Result<File> {
    open_archive(path, write, false, false)
}

pub fn volume(path: &Path) -> Result<File> {
    open_archive(path, false, true, false)
}

pub fn release_part(path: &Path, deletable: bool) -> Result<File> {
    open_archive(path, true, false, deletable)
}

fn open_archive(path: &Path, write: bool, stable_read: bool, deletable: bool) -> Result<File> {
    #[cfg(windows)]
    ensure!(
        !write || cfg!(feature = "windows-ntfs"),
        Refusal::new(RefusalKind::UnsupportedPlatform, WINDOWS_MAX_REFUSAL)
    );
    ensure!(
        metadata(path)?.context("Archive is missing")?.is_file(),
        "Archive must be a regular file"
    );
    let mut options = OpenOptions::new();
    options.read(true).write(write);
    #[cfg(windows)]
    if write || stable_read {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(1).custom_flags(0x0020_0000); // FILE_SHARE_READ, OPEN_REPARSE_POINT
        if deletable {
            // GENERIC_READ | GENERIC_WRITE | DELETE on the original handle.
            options.access_mode(0xc001_0000);
        }
    }
    #[cfg(not(windows))]
    let _ = (stable_read, deletable);
    let file = options
        .open(path)
        .with_context(|| format!("Cannot open {}", path.display()))?;
    ensure!(file.metadata()?.is_file(), "Archive is not a regular file");
    let lock = if write {
        fs2::FileExt::try_lock_exclusive(&file)
    } else {
        fs2::FileExt::try_lock_shared(&file)
    };
    lock.context("Archive is locked by another operation")?;
    Ok(file)
}

pub fn sync_dir(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        File::open(path)?
            .sync_all()
            .with_context(|| format!("Cannot sync directory {}", path.display()))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

pub fn create_dir(path: &Path) -> Result<()> {
    let builder = &mut fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(path)
        .with_context(|| format!("Cannot create directory {}", path.display()))?;
    sync_dir(path.parent().context("Directory has no parent")?)?;
    sync_dir(path)?;
    Ok(())
}

pub fn ensure_dir(path: &Path) -> Result<()> {
    match metadata(path)? {
        Some(meta) => ensure!(meta.is_dir(), "Expected directory at {}", path.display()),
        None => create_dir(path)?,
    }
    Ok(())
}

pub fn publish(from: &Path, to: &Path) -> Result<()> {
    #[cfg(target_os = "linux")]
    rustix::fs::renameat_with(
        rustix::fs::CWD,
        from,
        rustix::fs::CWD,
        to,
        rustix::fs::RenameFlags::NOREPLACE,
    )
    .with_context(|| format!("Atomic publication failed for {}", to.display()))?;
    #[cfg(windows)]
    {
        // Use a same-volume no-replace move, as for journal publication.
        // The journal owns the staged payload across failures and retries.
        let mut staged = tempfile::TempPath::try_from_path(from)?;
        staged.disable_cleanup(true);
        staged
            .persist_noclobber(to)
            .map_err(|e| e.error)
            .with_context(|| format!("Atomic publication failed for {}", to.display()))?;
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        fs::hard_link(from, to)
            .with_context(|| format!("Atomic publication failed for {}", to.display()))?;
        fs::remove_file(from)?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
pub fn max_reason(
    file: &File,
    archive: &Path,
    output_parent: &Path,
    journal_parent: &Path,
) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let dev = file.metadata()?.dev();
    single_link(file)?;
    ensure!(
        output_parent.metadata()?.dev() == dev
            && journal_parent.metadata()?.dev() == dev
            && archive
                .parent()
                .context("Missing source parent")?
                .metadata()?
                .dev()
                == dev,
        Refusal::new(
            RefusalKind::SameVolume,
            "Archive, output and journal must be on the same filesystem"
        )
    );
    let kind = rustix::fs::fstatfs(file)?.f_type as u64;
    // Native local filesystems with directory fsync and exclusive rename.
    ensure!(
        matches!(kind, 0xef53 | 0x5846_5342 | 0x9123_683e),
        Refusal::new(
            RefusalKind::Filesystem,
            "Max-Space requires a supported local Linux filesystem (ext family, XFS or Btrfs)"
        )
    );
    Ok(())
}

#[cfg(windows)]
pub fn max_reason(file: &File, archive: &Path, out: &Path, journal: &Path) -> Result<()> {
    max_reason_sparse(file, archive, out, journal, false)
}

#[cfg(windows)]
pub fn max_reason_sparse(
    file: &File,
    archive: &Path,
    out: &Path,
    journal: &Path,
    allow_sparse: bool,
) -> Result<()> {
    use std::os::windows::fs::MetadataExt;
    ensure!(
        cfg!(feature = "windows-ntfs"),
        Refusal::new(RefusalKind::UnsupportedPlatform, WINDOWS_MAX_REFUSAL)
    );
    let attrs = file.metadata()?.file_attributes();
    ensure!(
        attrs & 1 == 0,
        Refusal::new(
            RefusalKind::ReadOnlySource,
            "Max-Space requires a writable archive"
        )
    );
    ensure!(
        attrs & (0x400 | 0x800 | 0x4000) == 0 && (allow_sparse || attrs & 0x200 == 0),
        Refusal::new(
            RefusalKind::SourceAttributes,
            "Max-Space requires a regular, uncompressed, non-sparse, non-EFS archive"
        )
    );
    ensure!(
        arcsafe_ntfs::is_ntfs(file)?,
        Refusal::new(RefusalKind::Filesystem, "Max-Space requires local NTFS")
    );
    single_link(file)?;
    for path in [archive, out, journal] {
        ensure!(
            path.components()
                .all(|c| !matches!(c, Component::Normal(s) if s.to_string_lossy().contains(':'))),
            Refusal::new(
                RefusalKind::SourcePath,
                "Alternate data streams are unsupported"
            )
        );
        same_device(file, path)?;
    }
    ensure!(
        ntfs_id(file)? == ntfs_id(&open_named(archive, false)?)?,
        Refusal::new(RefusalKind::SourcePath, "Archive path identity changed")
    );
    Ok(())
}

#[cfg(windows)]
fn open_named(path: &Path, write: bool) -> Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    let mut opts = OpenOptions::new();
    if write {
        opts.write(true);
    } else {
        opts.access_mode(0x80);
    } // FILE_READ_ATTRIBUTES
    opts.custom_flags(0x0200_0000 | 0x0020_0000)
        .open(path)
        .with_context(|| format!("Cannot open NTFS path {}", path.display()))
}

#[cfg(windows)]
pub fn flush_dir(source: &File, path: &Path) -> Result<()> {
    let dir = open_named(path, true)?;
    let info = arcsafe_ntfs::file_info(&dir)?;
    ensure!(
        info.dwFileAttributes & (0x400 | 0x10) == 0x10,
        "Expected a plain NTFS directory at {}",
        path.display()
    );
    ensure!(
        arcsafe_ntfs::local_volume(source)? == arcsafe_ntfs::local_volume(&dir)?,
        "Directory crosses NTFS volumes"
    );
    dir.sync_all()
        .with_context(|| format!("Cannot synchronize NTFS directory {}", path.display()))
}

#[cfg(windows)]
pub fn ntfs_id(file: &File) -> Result<(String, u64)> {
    let info = arcsafe_ntfs::file_info(file)?;
    Ok((
        arcsafe_ntfs::local_volume(file)?,
        (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
    ))
}

#[cfg(not(any(target_os = "linux", windows)))]
pub fn max_reason(
    _file: &File,
    _archive: &Path,
    _output_parent: &Path,
    _journal_parent: &Path,
) -> Result<()> {
    bail!(Refusal::new(
        RefusalKind::UnsupportedPlatform,
        "Max-Space is disabled on this platform until its power-loss durability protocol is validated"
    ));
}

pub fn single_link(file: &File) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            file.metadata()?.nlink() == 1,
            Refusal::new(RefusalKind::HardLinks, "Archive has multiple hard links")
        );
    }
    #[cfg(windows)]
    ensure!(
        arcsafe_ntfs::file_info(file)?.nNumberOfLinks == 1,
        Refusal::new(RefusalKind::HardLinks, "Archive has multiple hard links")
    );
    #[cfg(not(any(unix, windows)))]
    let _ = file;
    Ok(())
}

#[cfg(unix)]
pub fn allocated_bytes(file: &File) -> Result<Option<u64>> {
    use std::os::unix::fs::MetadataExt;
    Ok(Some(file.metadata()?.blocks().saturating_mul(512)))
}

#[cfg(windows)]
pub fn allocated_bytes(file: &File) -> Result<Option<u64>> {
    Ok(Some(fs2::FileExt::allocated_size(file)?))
}

#[cfg(not(any(unix, windows)))]
pub fn allocated_bytes(_file: &File) -> Result<Option<u64>> {
    Ok(None)
}

pub fn same_device(file: &File, path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            file.metadata()?.dev() == path.metadata()?.dev(),
            "Filesystem changed at {}",
            path.display()
        );
    }
    #[cfg(windows)]
    {
        let named = open_named(path, false)?;
        ensure!(
            arcsafe_ntfs::file_info(&named)?.dwFileAttributes & 0x400 == 0
                && arcsafe_ntfs::local_volume(file)? == arcsafe_ntfs::local_volume(&named)?,
            Refusal::new(
                RefusalKind::SameVolume,
                format!(
                    "Max-Space requires one local fixed NTFS volume at {}",
                    path.display()
                )
            )
        );
    }
    #[cfg(not(any(unix, windows)))]
    let _ = (file, path);
    Ok(())
}

pub fn identity_matches(file: &File, path: &Path) -> Result<()> {
    let named = metadata(path)?.context("Archive path disappeared")?;
    ensure!(
        named.is_file(),
        "Archive path no longer names a regular file"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let open = file.metadata()?;
        if (open.dev(), open.ino()) != (named.dev(), named.ino()) {
            bail!("Archive was replaced while it was open");
        }
    }
    #[cfg(not(unix))]
    let _ = file;
    Ok(())
}

pub fn archive_lock_path(archive: &Path) -> Result<PathBuf> {
    let parent = archive.parent().context("Archive has no parent")?;
    let leaf = archive.file_name().context("Archive has no name")?;
    let digest = blake3::hash(leaf.as_encoded_bytes()).to_hex();
    Ok(parent.join(format!(".arcsafe-lock-{digest}")))
}

pub fn lock_sidecar(path: &Path) -> Result<File> {
    if let Some(meta) = metadata(path)? {
        ensure!(meta.is_file(), "Archive lock is not a regular file");
    }
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    fs2::FileExt::try_lock_exclusive(&file).context("Another process holds the archive lock")?;
    Ok(file)
}

pub fn doctor(path: &Path) -> Result<String> {
    let path = path.canonicalize()?;
    ensure!(path.is_dir(), "Doctor expects a directory");
    let stats = fs2::statvfs(&path)?;
    let sync = sync_dir(&path);
    let dir_sync = if cfg!(unix) {
        sync.map_or_else(|err| format!("{err:#}"), |()| "available".into())
    } else {
        "unvalidated on this platform".into()
    };
    Ok(format!(
        "Platform: {}\nDirectory: {}\nFree bytes: {}\nAllocation unit: {} bytes\nDirectory sync: {}",
        std::env::consts::OS,
        path.display(),
        stats.available_space(),
        stats.allocation_granularity(),
        dir_sync
    ))
}
