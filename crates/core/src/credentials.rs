use anyhow::Result;
use std::path::{Path, PathBuf};

#[cfg(windows)]
fn target(path: &Path, parts: &[PathBuf]) -> Result<String> {
    let path = crate::plan::input_path(path)?;
    let first = if parts.is_empty() {
        crate::split::first_path(path)?
    } else {
        crate::split::Volumes::open_explicit_rar(&path, parts)?
            .first()
            .to_owned()
    };
    first_target(&first)
}

#[cfg(windows)]
fn first_target(first: &Path) -> Result<String> {
    // Use the exact canonical path, including case-sensitive NTFS directories.
    let normalized = first.canonicalize()?;
    let digest = blake3::hash(normalized.as_os_str().as_encoded_bytes());
    Ok(format!("ArcSafe/Archive/{digest}"))
}

pub fn save_password(path: &Path, parts: &[PathBuf], password: &[u8]) -> Result<()> {
    #[cfg(windows)]
    return Ok(arcsafe_ntfs::credentials::save(
        &target(path, parts)?,
        password,
    )?);
    #[cfg(not(windows))]
    {
        let _ = (path, parts, password);
        anyhow::bail!("The system password store is available on Windows")
    }
}

pub fn load_password(path: &Path, parts: &[PathBuf]) -> Result<Option<Vec<u8>>> {
    #[cfg(windows)]
    return Ok(arcsafe_ntfs::credentials::load(&target(path, parts)?)?);
    #[cfg(not(windows))]
    {
        let _ = (path, parts);
        anyhow::bail!("The system password store is available on Windows")
    }
}

pub fn forget_password(path: &Path, parts: &[PathBuf]) -> Result<()> {
    #[cfg(windows)]
    return Ok(arcsafe_ntfs::credentials::forget(&target(path, parts)?)?);
    #[cfg(not(windows))]
    {
        let _ = (path, parts);
        anyhow::bail!("The system password store is available on Windows")
    }
}

pub fn load_journal_password(journal: &Path) -> Result<Option<Vec<u8>>> {
    #[cfg(windows)]
    return Ok(arcsafe_ntfs::credentials::load(&first_target(
        &crate::journal_status(journal)?.archive,
    )?)?);
    #[cfg(not(windows))]
    {
        let _ = journal;
        anyhow::bail!("The system password store is available on Windows")
    }
}

pub fn save_journal_password(journal: &Path, password: &[u8]) -> Result<()> {
    #[cfg(windows)]
    return Ok(arcsafe_ntfs::credentials::save(
        &first_target(&crate::journal_status(journal)?.archive)?,
        password,
    )?);
    #[cfg(not(windows))]
    {
        let _ = (journal, password);
        anyhow::bail!("The system password store is available on Windows")
    }
}

pub fn forget_journal_password(journal: &Path) -> Result<()> {
    #[cfg(windows)]
    return Ok(arcsafe_ntfs::credentials::forget(&first_target(
        &crate::journal_status(journal)?.archive,
    )?)?);
    #[cfg(not(windows))]
    {
        let _ = journal;
        anyhow::bail!("The system password store is available on Windows")
    }
}
