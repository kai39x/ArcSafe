use crate::{fsops, plan, split::Volumes};
use anyhow::{Result, ensure};
use arcsafe_formats::DataCheck;
use std::{fs::File, path::Path, time::SystemTime};

#[derive(Debug, PartialEq, Eq)]
pub enum IntegrityReport {
    Healthy { entries: usize },
    Corrupt { reason: String },
    Unverified { reason: String },
}

pub fn check_integrity(path: &Path, password: Option<&[u8]>) -> IntegrityReport {
    match check(path, password) {
        Ok(Ok(DataCheck::Verified(entries))) => IntegrityReport::Healthy { entries },
        Ok(Ok(DataCheck::MissingChecksums)) => IntegrityReport::Unverified {
            reason: "The archive was readable, but independent checksums could not cover all payload data".into(),
        },
        Ok(Err(error)) if arcsafe_formats::is_damage(&error) => IntegrityReport::Corrupt { reason: format!("{error:#}") },
        Ok(Err(error)) | Err(error) => IntegrityReport::Unverified { reason: format!("{error:#}") },
    }
}

fn check(path: &Path, password: Option<&[u8]>) -> Result<Result<DataCheck>> {
    let archive = plan::input_path(path)?;
    if let Some(mut volumes) = Volumes::open(&archive)? {
        let info = volumes.inspect()?;
        let result = volumes.integrity(&info, password);
        volumes.unchanged()?;
        return Ok(result);
    }
    let mut file = fsops::archive(&archive, false)?;
    let before = source_stamp(&file)?;
    let result = plan::inspect_open(&archive, &mut file)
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
