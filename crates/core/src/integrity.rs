use crate::{FailureKind, JobFailure, fsops, plan, split::Volumes};
use anyhow::{Result, ensure};
use arcsafe_formats::DataCheck;
use std::{
    fs::File,
    path::{Path, PathBuf},
    time::SystemTime,
};

#[derive(Debug, PartialEq, Eq)]
pub enum IntegrityReport {
    Healthy { entries: usize },
    Corrupt { reason: String },
    Unverified { reason: String },
}

pub fn check_integrity(path: &Path, password: Option<&[u8]>) -> IntegrityReport {
    check_integrity_with_rar_parts(path, password, &[])
}

pub fn check_integrity_with_rar_parts(
    path: &Path,
    password: Option<&[u8]>,
    parts: &[PathBuf],
) -> IntegrityReport {
    match verify_integrity_with_rar_parts(path, password, parts) {
        Ok(entries) => IntegrityReport::Healthy { entries },
        Err(error) if FailureKind::classify(&error) == FailureKind::Corrupt => {
            IntegrityReport::Corrupt {
                reason: format!("{error:#}"),
            }
        }
        Err(error) => IntegrityReport::Unverified {
            reason: format!("{error:#}"),
        },
    }
}

pub fn verify_integrity(path: &Path, password: Option<&[u8]>) -> Result<usize> {
    verify_integrity_with_rar_parts(path, password, &[])
}

pub fn verify_integrity_with_rar_parts(
    path: &Path,
    password: Option<&[u8]>,
    parts: &[PathBuf],
) -> Result<usize> {
    require_checksums(check(path, password, parts)??)
}

pub(crate) fn require_checksums(check: DataCheck) -> Result<usize> {
    match check {
        DataCheck::Verified(entries) => Ok(entries),
        DataCheck::MissingChecksums => Err(JobFailure {
            kind: FailureKind::Unavailable,
            detail: "Independent checksums could not cover all archive payload data".into(),
        }
        .into()),
    }
}

fn check(path: &Path, password: Option<&[u8]>, parts: &[PathBuf]) -> Result<Result<DataCheck>> {
    let archive = plan::input_path(path)?;
    let volumes = if parts.is_empty() {
        Volumes::open(&archive)?
    } else {
        Some(Volumes::open_explicit_rar(&archive, parts)?)
    };
    if let Some(mut volumes) = volumes {
        let info = volumes.inspect_with_password(password)?;
        let result = volumes.integrity(&info, password);
        volumes.unchanged()?;
        return Ok(result);
    }
    let mut file = fsops::archive(&archive, false)?;
    let before = source_stamp(&file)?;
    let result = plan::inspect_open_with_password(&archive, &mut file, password)
        .and_then(|info| arcsafe_formats::verify_data(&mut file, &info, password));
    fsops::identity_matches(&file, &archive)?;
    let named = std::fs::metadata(archive)?;
    ensure!(
        source_stamp(&file)? == before && (named.len(), named.modified()?) == before,
        "Archive changed during verification"
    );
    Ok(result)
}

fn source_stamp(file: &File) -> Result<(u64, SystemTime)> {
    let metadata = file.metadata()?;
    Ok((metadata.len(), metadata.modified()?))
}
