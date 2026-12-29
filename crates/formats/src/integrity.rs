use crate::{Check, Format, Inspection, VolumeKind, stream, stream_volumes};
use anyhow::{Context, Result, ensure};
use std::{
    error::Error,
    fmt,
    fs::File,
    io::{self, Read},
};

#[derive(Debug)]
pub struct Damage(pub &'static str);

impl fmt::Display for Damage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl Error for Damage {}

#[derive(Debug)]
pub struct Unsupported(pub String);

impl fmt::Display for Unsupported {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Error for Unsupported {}

#[derive(Debug)]
pub struct ZipPassword;

impl fmt::Display for ZipPassword {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("The encrypted ZIP requires a valid password")
    }
}

impl Error for ZipPassword {}

#[derive(Debug)]
pub struct ArchivePassword;

impl fmt::Display for ArchivePassword {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("A valid archive password is required, or the encrypted data is damaged")
    }
}
impl Error for ArchivePassword {}

pub fn is_password_error(error: &anyhow::Error) -> bool {
    error.chain().any(password_cause)
}

fn password_cause(cause: &(dyn Error + 'static)) -> bool {
    if cause.is::<ZipPassword>()
        || cause.is::<ArchivePassword>()
        || matches!(
            cause.downcast_ref::<zip::result::ZipError>(),
            Some(zip::result::ZipError::InvalidPassword)
        )
        || matches!(
            cause.downcast_ref::<sevenz_rust2::Error>(),
            Some(sevenz_rust2::Error::PasswordRequired | sevenz_rust2::Error::MaybeBadPassword(_))
        )
    {
        return true;
    }
    if let Some(error) = cause.downcast_ref::<rars::Error>() {
        return matches!(
            error.kind(),
            rars::ErrorKind::PasswordRequired | rars::ErrorKind::BadPassword
        );
    }
    cause
        .downcast_ref::<io::Error>()
        .and_then(io::Error::get_ref)
        .is_some_and(|inner| password_cause(inner))
}

pub enum DataCheck {
    Verified(usize),
    MissingChecksums,
}

pub fn verify_data(
    file: &mut File,
    info: &Inspection,
    password: Option<&[u8]>,
) -> Result<DataCheck> {
    if info.format.single_compressed() {
        let entry = info.entries.first().context("Missing compressed payload")?;
        let extent = entry.extent.as_ref().context("Missing compressed extent")?;
        crate::compressed_tar::decode_single(file, info.format, 0, extent.packed, |input| {
            let (hash, size) = crate::hash_reader(input)?;
            ensure!(
                size == entry.size
                    && matches!(&entry.check, Check::Blake3(expected) if expected == &hash),
                Damage("Single compressed payload differs from inspection")
            );
            Ok(())
        })?;
        return Ok(if crate::compressed_tar::units(file, info.format).is_ok() {
            DataCheck::Verified(1)
        } else {
            DataCheck::MissingChecksums
        });
    }
    verify_with(info, password, |visit| {
        stream(file, info.format, password, visit)
    })
}

pub fn verify_volume_data(
    kind: VolumeKind,
    files: &mut [File],
    info: &Inspection,
    password: Option<&[u8]>,
) -> Result<DataCheck> {
    verify_with(info, password, |visit| {
        stream_volumes(kind, files, password, None, visit)
    })
}

type Visitor<'a> = dyn FnMut(usize, &mut dyn Read) -> Result<()> + 'a;

fn verify_with(
    info: &Inspection,
    password: Option<&[u8]>,
    decode: impl FnOnce(&mut Visitor<'_>) -> Result<()>,
) -> Result<DataCheck> {
    if let Some(reason) = &info.safe_refusal {
        return Err(Unsupported(reason.clone()).into());
    }
    if info.encrypted == Some(true) {
        ensure!(password.is_some(), ArchivePassword);
    }
    let count = info.entries.len();
    match info.format {
        // Indexing TAR already consumes the entire decoded stream and checks framing.
        Format::TarGzip | Format::TarBzip2 => return Ok(DataCheck::Verified(count)),
        Format::Tar | Format::TarXz | Format::TarZstd => {
            return Ok(if info.entries.iter().any(|entry| entry.size > 0) {
                DataCheck::MissingChecksums
            } else {
                DataCheck::Verified(count)
            });
        }
        _ => {}
    }

    let mut seen = vec![false; count];
    let mut buffer = vec![0; 128 * 1024];
    let result = decode(&mut |index, reader| {
        let entry = info
            .entries
            .get(index)
            .context(Damage("Unexpected decoded entry"))?;
        ensure!(
            !seen[index],
            Damage("Archive decoder returned a duplicate entry")
        );
        seen[index] = true;
        let mut remaining = entry.size;
        let mut crc = crc32fast::Hasher::new();
        let mut hash = blake3::Hasher::new();
        loop {
            let n = reader
                .read(&mut buffer)
                .map_err(|err| {
                    // An encrypted 7z stream can fail inside LZMA2 before the
                    // checksum is available. Preserve actual OS read errors.
                    if info.format == Format::SevenZip
                        && info.encrypted == Some(true)
                        && err.raw_os_error().is_none()
                        && (err.kind() == io::ErrorKind::InvalidInput
                            || (err.kind() == io::ErrorKind::Other
                                && err.to_string() == "dist overflow"))
                    {
                        anyhow::Error::new(ArchivePassword)
                    } else {
                        err.into()
                    }
                })
                .with_context(|| format!("Cannot verify payload for {:?}", entry.path))?;
            if n == 0 {
                break;
            }
            remaining = remaining
                .checked_sub(n as u64)
                .with_context(|| format!("Decoded size does not match {:?}", entry.path))
                .context(Damage("Decoded size exceeds the archived size"))?;
            if matches!(entry.check, Check::Crc32(_)) {
                crc.update(&buffer[..n]);
            } else if matches!(entry.check, Check::Blake3(_)) {
                hash.update(&buffer[..n]);
            }
        }
        if remaining != 0
            || matches!(entry.check, Check::Crc32(expected) if crc.finalize() != expected)
            || matches!(&entry.check, Check::Blake3(expected) if hash.finalize().to_hex().as_str() != expected)
        {
            return Err(Damage("Payload size or CRC mismatch"))
                .with_context(|| format!("Integrity check failed for {:?}", entry.path));
        }
        Ok(())
    });
    if let Err(error) = result {
        if info.encrypted == Some(true) && is_damage(&error) {
            // Without authenticated password identification a wrong password can look like damage.
            return Err(anyhow::Error::new(ArchivePassword).context(format!(
                "Encrypted archive could not be verified: {error:#}"
            )));
        }
        return Err(error);
    }
    ensure!(
        seen.into_iter().all(|checked| checked),
        Damage("Archive decoder omitted entries")
    );
    Ok(
        if info.format.extended()
            || info.rar_missing_checksums
            || (info.format == Format::SevenZip
                && info
                    .entries
                    .iter()
                    .any(|entry| matches!(entry.check, Check::Decoder)))
        {
            DataCheck::MissingChecksums
        } else {
            DataCheck::Verified(count)
        },
    )
}

pub fn is_damage(error: &anyhow::Error) -> bool {
    error.chain().any(is_damage_cause)
}

fn is_damage_cause(error: &(dyn Error + 'static)) -> bool {
    use sevenz_rust2::Error as SevenError;
    if error.is::<Damage>()
        || matches!(
            error.downcast_ref::<zip::result::ZipError>(),
            Some(zip::result::ZipError::InvalidArchive(_))
        )
        || matches!(
            error.downcast_ref::<sevenz_rust2::Error>(),
            Some(
                SevenError::ChecksumVerificationFailed
                    | SevenError::NextHeaderCrcMismatch
                    | SevenError::BadTerminatedHeader(_)
            )
        )
    {
        return true;
    }
    if let Some(error) = error.downcast_ref::<rars::Error>() {
        return matches!(
            error.kind(),
            rars::ErrorKind::ChecksumMismatch | rars::ErrorKind::InvalidArchive
        );
    }
    if let Some(error) = error.downcast_ref::<io::Error>() {
        return error.get_ref().is_some_and(|inner| is_damage_cause(inner))
            || (error.raw_os_error().is_none()
                && matches!(
                    error.kind(),
                    io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
                ))
            || (error.raw_os_error().is_none()
                && matches!(
                    error.to_string().as_str(),
                    "archive header checksum mismatch"
                        | "corrupt gzip stream does not have a matching checksum"
                        | "corrupt deflate stream"
                ));
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypted_7z_decoder_failure_is_ambiguous_but_io_errors_are_not() {
        struct FailingReader(io::ErrorKind, &'static str);
        impl Read for FailingReader {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::new(self.0, self.1))
            }
        }
        for (encrypted, kind, message, ambiguous) in [
            (true, io::ErrorKind::InvalidInput, "invalid stream", true),
            (false, io::ErrorKind::InvalidInput, "invalid stream", false),
            (true, io::ErrorKind::PermissionDenied, "denied", false),
            (true, io::ErrorKind::Other, "dist overflow", true),
            (true, io::ErrorKind::Other, "unrelated", false),
        ] {
            let mut info = Inspection::new(Format::SevenZip, false);
            info.encrypted = Some(encrypted);
            info.entries.push(crate::Entry {
                path: "sample.bin".into(),
                ordinal: 0,
                size: 1,
                directory: false,
                check: Check::Crc32(0),
                extent: None,
            });
            let error = verify_with(&info, Some(b"fixture"), |visit| {
                visit(0, &mut FailingReader(kind, message))
            })
            .err()
            .expect("verification must fail");
            assert_eq!(is_password_error(&error), ambiguous);
            if !ambiguous {
                assert_eq!(error.downcast_ref::<io::Error>().unwrap().kind(), kind);
            }
        }
    }
}
