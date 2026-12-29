use anyhow::{Context, Result, ensure};
use arcsafe_formats::Damage;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{Read, Seek},
    path::{Path, PathBuf},
};

/// Expected checksums for the physical archive files, supplied by the caller.
#[derive(Clone, Debug)]
pub enum SourceChecksum {
    Sha256(String),
    File(PathBuf),
}

#[cfg(windows)]
type QueueStamp = ((u64, [u8; 16]), String);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Checks {
    Manifest(BTreeMap<PathBuf, Expected>),
    #[cfg(windows)]
    Queue(BTreeMap<PathBuf, QueueStamp>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Expected {
    Sha256([u8; 32]),
    Crc32(u32),
}

fn hex(value: &str, digits: usize) -> Result<()> {
    ensure!(
        value.len() == digits && value.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid {digits}-digit checksum"
    );
    Ok(())
}

fn sha256(value: &str) -> Result<Expected> {
    hex(value, 64)?;
    let mut bytes = [0; 32];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[index * 2..index * 2 + 2], 16)?;
    }
    Ok(Expected::Sha256(bytes))
}

impl SourceChecksum {
    pub(crate) fn resolve(&self, sources: &[PathBuf]) -> Result<Checks> {
        if let Self::Sha256(value) = self {
            ensure!(
                sources.len() == 1,
                "Use a checksum file listing every physical archive part"
            );
            return Ok(Checks::Manifest(BTreeMap::from([(
                sources[0].clone(),
                sha256(value)?,
            )])));
        }
        let Self::File(manifest) = self else {
            unreachable!()
        };
        let mut bytes = Vec::new();
        const MAX_MANIFEST: u64 = 1024 * 1024;
        crate::fsops::volume(manifest)?
            .take(MAX_MANIFEST + 1)
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 <= MAX_MANIFEST,
            "Checksum file exceeds 1 MiB"
        );
        let contents = std::str::from_utf8(&bytes)
            .context("Checksum file must be UTF-8")?
            .trim_start_matches('\u{feff}');
        let sfv = manifest
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("sfv"));
        let mut expected = BTreeMap::new();
        for (index, line) in contents.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with([';', '#']) {
                continue;
            }
            let parsed = (|| -> Result<_> {
                if sfv {
                    let (name, value) = line
                        .rsplit_once(char::is_whitespace)
                        .context("Expected SFV filename and CRC32")?;
                    hex(value, 8)?;
                    Ok((
                        name.trim_end(),
                        Expected::Crc32(u32::from_str_radix(value, 16)?),
                    ))
                } else {
                    let (value, name) = line
                        .split_once(char::is_whitespace)
                        .context("Expected SHA-256 and filename")?;
                    let name = name.trim_start();
                    Ok((name.strip_prefix('*').unwrap_or(name), sha256(value)?))
                }
            })()
            .with_context(|| format!("Invalid checksum file at line {}", index + 1))?;
            let (name, digest) = parsed;
            let name = name
                .strip_prefix("./")
                .or_else(|| name.strip_prefix(".\\"))
                .unwrap_or(name);
            ensure!(!name.is_empty(), "Empty checksum filename");
            for source in sources
                .iter()
                .filter(|path| path.file_name().is_some_and(|leaf| leaf == name))
            {
                ensure!(
                    expected.insert(source.clone(), digest.clone()).is_none(),
                    "Duplicate checksum for {}",
                    source.display()
                );
            }
        }
        for source in sources {
            ensure!(
                expected.contains_key(source),
                "Missing checksum for {}",
                source.display()
            );
        }
        Ok(Checks::Manifest(expected))
    }
}

impl Checks {
    /// Bind a queue review to each physical file, including identical replacements.
    #[cfg(windows)]
    pub(crate) fn capture(paths: &[PathBuf]) -> Result<Self> {
        let mut checks = BTreeMap::new();
        for path in paths {
            let mut file = crate::fsops::volume(path)?;
            let id = arcsafe_ntfs::file_id_128(&file)?;
            let (digest, _) = arcsafe_formats::hash_reader(&mut file)?;
            checks.insert(path.clone(), (id, digest));
        }
        Ok(Self::Queue(checks))
    }

    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Manifest(checks) => checks.len(),
            #[cfg(windows)]
            Self::Queue(checks) => checks.len(),
        }
    }

    pub(crate) fn verify(&self, path: &Path, file: &mut File) -> Result<()> {
        let expected = match self {
            Self::Manifest(checks) => checks
                .get(path)
                .context("Archive changed since checksum review")?,
            #[cfg(windows)]
            Self::Queue(checks) => {
                let (id, digest) = checks
                    .get(path)
                    .context("Archive part changed since queue review")?;
                file.rewind()?;
                ensure!(
                    arcsafe_ntfs::file_id_128(file)? == *id
                        && arcsafe_formats::hash_reader(file)?.0 == *digest,
                    "Archive identity or contents changed after queue review"
                );
                file.rewind()?;
                return Ok(());
            }
        };
        let before = file.metadata()?;
        file.rewind()?;
        let mut buffer = vec![0u8; 128 * 1024];
        let mut sha = Sha256::new();
        let mut crc = crc32fast::Hasher::new();
        let mut count = 0;
        loop {
            let n = file.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            count += n as u64;
            ensure!(
                count <= before.len(),
                "Archive grew during checksum verification"
            );
            match expected {
                Expected::Sha256(_) => sha.update(&buffer[..n]),
                Expected::Crc32(_) => crc.update(&buffer[..n]),
            }
        }
        let after = file.metadata()?;
        ensure!(
            count == before.len()
                && before.len() == after.len()
                && before.modified()? == after.modified()?,
            "Archive changed during checksum verification"
        );
        let matches = match expected {
            Expected::Sha256(value) => &sha.finalize()[..] == value,
            Expected::Crc32(value) => crc.finalize() == *value,
        };
        ensure!(matches, Damage("Source checksum mismatch"));
        file.rewind()?;
        Ok(())
    }
}
