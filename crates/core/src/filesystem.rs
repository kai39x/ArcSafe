//! Filesystem capabilities and the separately qualified release protocols.
use std::{fs::File, io, path::Path};

pub const FAT32_FILE_LIMIT: u64 = u32::MAX as u64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilesystemCapabilities {
    pub name: String,
    pub max_file_bytes: Option<u64>,
    pub sparse_files: Option<bool>,
    pub hard_links: Option<bool>,
    pub truncation: bool,
    pub hole_punching: bool,
    pub(crate) allocation_credit: bool,
}

impl FilesystemCapabilities {
    pub(crate) fn unknown(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            max_file_bytes: None,
            sparse_files: None,
            hard_links: None,
            truncation: false,
            hole_punching: false,
            allocation_credit: false,
        }
    }

    pub(crate) fn accepts_file(&self, length: u64) -> bool {
        self.max_file_bytes.is_none_or(|limit| length <= limit)
    }
}

#[cfg(windows)]
pub(crate) fn inspect(file: &File) -> io::Result<FilesystemCapabilities> {
    let features = arcsafe_ntfs::volume_features(file)?;
    let fixed_local = arcsafe_ntfs::local_volume(file).is_ok();
    let ntfs = features.name.eq_ignore_ascii_case("NTFS");
    let refs = cfg!(feature = "windows-refs") && features.name.eq_ignore_ascii_case("ReFS");
    let fat_lab =
        cfg!(feature = "lab-fat-release") && matches!(features.name.as_str(), "FAT32" | "exFAT");
    let truncation = fixed_local
        && !features.read_only
        && ((cfg!(feature = "windows-ntfs") && ntfs || refs)
            && features.file_ids
            && features.hard_links
            || fat_lab);
    Ok(FilesystemCapabilities {
        max_file_bytes: features
            .name
            .eq_ignore_ascii_case("FAT32")
            .then_some(FAT32_FILE_LIMIT),
        sparse_files: Some(features.sparse_files),
        hard_links: Some(features.hard_links),
        name: features.name,
        truncation,
        hole_punching: ntfs && truncation && features.sparse_files,
        allocation_credit: ntfs && truncation,
    })
}

#[cfg(target_os = "linux")]
pub(crate) fn inspect(file: &File) -> io::Result<FilesystemCapabilities> {
    let kind = rustix::fs::fstatfs(file)?.f_type as u64;
    Ok(linux_capabilities(kind))
}

#[cfg(any(target_os = "linux", test))]
fn linux_capabilities(kind: u64) -> FilesystemCapabilities {
    let name = match kind {
        0xef53 => "ext family",
        0x5846_5342 => "XFS",
        0x9123_683e => "Btrfs",
        0x4d44 => "FAT",
        0x2011_bab0 => "exFAT",
        0xf2f5_2010 => "F2FS",
        0x1021_1994 => "tmpfs",
        0x794c_7630 => "OverlayFS",
        0x6969 => "NFS",
        0xff53_4d42 | 0xfe53_4d42 => "SMB",
        0x6573_5546 => "FUSE",
        _ => return FilesystemCapabilities::unknown(format!("Linux filesystem 0x{kind:x}")),
    };
    let mut caps = FilesystemCapabilities::unknown(name);
    match kind {
        0x4d44 | 0x2011_bab0 => {
            caps.max_file_bytes = (kind == 0x4d44).then_some(FAT32_FILE_LIMIT);
            caps.sparse_files = Some(false);
            caps.hard_links = Some(false);
        }
        0xef53 | 0x5846_5342 | 0x9123_683e => {
            caps.truncation = true;
            caps.sparse_files = Some(true);
            caps.hard_links = Some(true);
            // Conservative credit follows the previously qualified ext profile.
            caps.allocation_credit = kind == 0xef53;
        }
        _ => {}
    }
    caps
}

#[cfg(target_os = "macos")]
pub(crate) fn inspect(file: &File) -> io::Result<FilesystemCapabilities> {
    let stats = rustix::fs::fstatfs(file)?;
    let name: Vec<u8> = stats
        .f_fstypename
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as u8)
        .collect();
    Ok(macos_capabilities(
        String::from_utf8_lossy(&name).into_owned(),
    ))
}

#[cfg(any(target_os = "macos", test))]
fn macos_capabilities(name: String) -> FilesystemCapabilities {
    let mut caps = FilesystemCapabilities::unknown(name);
    match caps.name.as_str() {
        "apfs" => {
            caps.sparse_files = Some(true);
            caps.hard_links = Some(true);
        }
        "msdos" => {
            caps.max_file_bytes = Some(FAT32_FILE_LIMIT);
            caps.hard_links = Some(false);
            caps.sparse_files = Some(false);
        }
        "exfat" => {
            caps.hard_links = Some(false);
            caps.sparse_files = Some(false);
        }
        _ => {}
    }
    caps
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub(crate) fn inspect(_file: &File) -> io::Result<FilesystemCapabilities> {
    Ok(FilesystemCapabilities::unknown(std::env::consts::OS))
}

pub(crate) fn at_path(path: &Path) -> anyhow::Result<FilesystemCapabilities> {
    #[cfg(windows)]
    let file = crate::fsops::open_named(path, false)?;
    #[cfg(not(windows))]
    let file = File::open(path)?;
    Ok(inspect(&file)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apfs_features_do_not_qualify_source_release() {
        let caps = macos_capabilities("apfs".into());
        assert_eq!(caps.sparse_files, Some(true));
        assert_eq!(caps.hard_links, Some(true));
        assert!(!caps.truncation && !caps.hole_punching && !caps.allocation_credit);
    }

    #[test]
    fn fat_limit_and_release_qualification_are_independent() {
        let fat = linux_capabilities(0x4d44);
        assert!(fat.accepts_file(FAT32_FILE_LIMIT));
        assert!(!fat.accepts_file(FAT32_FILE_LIMIT + 1));
        assert!(!fat.truncation && !fat.hole_punching);
        let exfat = linux_capabilities(0x2011_bab0);
        assert!(exfat.accepts_file(FAT32_FILE_LIMIT + 1));
        assert!(!exfat.truncation);
        for kind in [0xef53, 0x5846_5342, 0x9123_683e] {
            assert!(linux_capabilities(kind).truncation);
            assert!(!linux_capabilities(kind).hole_punching);
        }
        for kind in [0xf2f5_2010, 0x794c_7630, 0x6969, 0x6573_5546] {
            assert!(!linux_capabilities(kind).truncation);
        }
    }
}
