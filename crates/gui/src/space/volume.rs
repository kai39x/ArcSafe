use std::{
    fs, io,
    path::{Path, PathBuf},
};

pub(crate) struct Volume {
    pub label: String,
    identity: String,
}

impl Volume {
    pub fn new(label: String, identity: String) -> Self {
        Self { label, identity }
    }

    fn same_as(&self, other: &Self) -> bool {
        self.identity == other.identity
    }
}

pub(crate) struct Reading {
    pub destination: Volume,
    pub source: Option<Volume>,
    pub free: u64,
    pub total: u64,
}

pub(crate) fn read(output: &Path, archive: Option<&Path>) -> io::Result<Reading> {
    let parent = existing_directory(output)?;
    let destination = native::volume(&parent)?;
    let (free, total) = native::space(&parent)?;
    let source = archive
        .and_then(|path| std::path::absolute(path).ok())
        .filter(|path| fs::metadata(path).is_ok_and(|metadata| metadata.is_file()))
        .and_then(|path| native::volume(&path).ok())
        .filter(|source| !source.same_as(&destination));
    Ok(Reading {
        destination,
        source,
        free,
        total,
    })
}

fn existing_directory(output: &Path) -> io::Result<PathBuf> {
    let absolute = std::path::absolute(output)?;
    for candidate in absolute.ancestors() {
        // If a link exists but its target cannot be reached, report that error.
        match fs::symlink_metadata(candidate) {
            Ok(_) if fs::metadata(candidate)?.is_dir() => return Ok(candidate.to_owned()),
            Ok(_) => return Err(io::Error::from(io::ErrorKind::NotADirectory)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::from(io::ErrorKind::NotFound))
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod native {
    use super::{Path, Volume, io};
    use std::{iter::once, os::windows::ffi::OsStrExt, ptr::null_mut};
    use windows_sys::Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, GetVolumeNameForVolumeMountPointW, GetVolumePathNameW,
    };

    fn wide_path(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain(once(0)).collect()
    }

    pub(super) fn volume(path: &Path) -> io::Result<Volume> {
        let path = wide_path(path);
        let mut root = vec![0; path.len().max(260)];
        // The input is NUL-terminated and the returned length is bounded by root.
        if unsafe { GetVolumePathNameW(path.as_ptr(), root.as_mut_ptr(), root.len() as u32) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut guid = [0; 50];
        // Both buffers are live and root contains the NUL-terminated mount point.
        let identified = unsafe {
            GetVolumeNameForVolumeMountPointW(root.as_ptr(), guid.as_mut_ptr(), guid.len() as u32)
        } != 0;
        let label = String::from_utf16_lossy(root.split(|&ch| ch == 0).next().unwrap_or_default());
        let label = label
            .strip_prefix(r"\\?\UNC\")
            .map(|unc| format!(r"\\{unc}"))
            .unwrap_or(label);
        let label = if let Some(path) = label.strip_prefix(r"\\?\")
            && matches!(path.as_bytes().get(1), Some(b':'))
        {
            path.to_owned()
        } else {
            label
        };
        let identity = if identified {
            String::from_utf16_lossy(guid.split(|&ch| ch == 0).next().unwrap_or_default())
        } else {
            label.clone()
        };
        Ok(Volume::new(label, identity.to_lowercase()))
    }

    pub(super) fn space(path: &Path) -> io::Result<(u64, u64)> {
        let mut path = wide_path(path);
        if !path.ends_with(&[b'\\' as u16, 0]) {
            path.pop();
            path.extend([b'\\' as u16, 0]);
        }
        let (mut free, mut total) = (0, 0);
        // The directory path is NUL-terminated and the two outputs are writable.
        if unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut free, &mut total, null_mut()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((free, total))
    }
}

#[cfg(unix)]
mod native {
    use super::{Path, Volume, fs, io};
    use std::os::unix::fs::MetadataExt;

    pub(super) fn volume(path: &Path) -> io::Result<Volume> {
        let path = path.canonicalize()?;
        let device = fs::metadata(&path)?.dev();
        let mut mount = path.as_path();
        while let Some(parent) = mount.parent() {
            if fs::metadata(parent)?.dev() != device {
                break;
            }
            mount = parent;
        }
        Ok(Volume::new(mount.display().to_string(), device.to_string()))
    }

    pub(super) fn space(path: &Path) -> io::Result<(u64, u64)> {
        fs2::statvfs(path).map(|stats| (stats.available_space(), stats.total_space()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_nearest_directory_without_creating_outputs() -> io::Result<()> {
        let folder = tempfile::tempdir()?;
        let archive = folder.path().join("archive.zip");
        fs::write(&archive, b"source fixture")?;
        let others = ["one/nested/out", "two/out"];
        let original = read(folder.path(), None)?;
        assert!(original.total > 0);
        for name in others {
            let output = folder.path().join(name);
            assert_eq!(existing_directory(&output)?, folder.path());
            let sample = read(&output, Some(&archive))?;
            assert!(sample.destination.same_as(&original.destination));
            assert_eq!(sample.total, original.total);
            assert!(sample.source.is_none());
            assert!(!output.exists());
        }
        for output in [&archive, &archive.join("not-a-directory")] {
            assert!(read(output, None).is_err());
        }
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires a second mounted volume at ARCSAFE_P04_SECOND_ROOT"]
    fn reads_second_volume() -> anyhow::Result<()> {
        let root = PathBuf::from(std::env::var_os("ARCSAFE_P04_SECOND_ROOT").unwrap());
        let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
        let folder = tempfile::tempdir_in(target.canonicalize()?)?;
        let archive = folder.path().join("archive.zip");
        fs::write(&archive, b"source fixture")?;
        let local = read(folder.path(), None)?;
        let relative = Path::new(folder.path().file_name().unwrap()).join("out");
        let output = root.join(&relative);
        let direct = read(&output, Some(&archive))?;
        assert!(!output.exists());
        assert!(!direct.destination.same_as(&local.destination));
        assert!(direct.source.unwrap().same_as(&local.destination));
        assert_eq!(direct.total, read(&root, None)?.total);
        println!(
            "Source {}, destination {}",
            local.destination.label, direct.destination.label
        );

        if let Some(junction) = std::env::var_os("ARCSAFE_P04_JUNCTION") {
            let linked = read(&PathBuf::from(junction).join(relative), Some(&archive))?;
            assert!(linked.destination.same_as(&direct.destination));
            assert_eq!(linked.total, direct.total);
            assert!(linked.source.unwrap().same_as(&local.destination));
            println!("Junction destination {}", linked.destination.label);
        }
        Ok(())
    }
}
