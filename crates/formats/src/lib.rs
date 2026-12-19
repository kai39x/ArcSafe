#![forbid(unsafe_code)]

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};

pub mod compressed_tar;
mod integrity;
mod rar;
mod volumes;
mod zip_format;
pub use integrity::{
    ArchivePassword, Damage, DataCheck, Unsupported, ZipPassword, is_damage, is_password_error,
    verify_data, verify_volume_data,
};
pub use rar::{RAR_MEMBER_METHOD, RarCut, decode_rar_range, decode_split_rar_range};
pub use seven::{SevenCut, SevenTail};
pub use volumes::{
    Joined, VolumeKind, inspect as inspect_volumes, inspect_volumes_for_cut,
    inspect_with_password as inspect_volumes_with_password, stream as stream_volumes,
    stream_with_threads as stream_volumes_with_threads,
};
pub use zip_format::{
    ZIP_AES_METHOD, ZipAesCut, ZipMembers, stream_selected as stream_selected_zip, zip_cut_method,
};

pub const MAX_ENTRIES: usize = 100_000;
pub const MAX_NAME: usize = 1024;
const BLOCK: u64 = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Format {
    Zip,
    Tar,
    TarGzip,
    TarXz,
    TarBzip2,
    TarZstd,
    SevenZip,
    Rar,
}
impl Format {
    pub fn compressed_tar(self) -> bool {
        matches!(
            self,
            Self::TarGzip | Self::TarBzip2 | Self::TarXz | Self::TarZstd
        )
    }
}
impl std::fmt::Display for Format {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Zip => "ZIP",
            Self::Tar => "tar",
            Self::TarGzip => "tar.gz",
            Self::TarXz => "tar.xz",
            Self::TarBzip2 => "tar.bz2",
            Self::TarZstd => "tar.zst",
            Self::SevenZip => "7z",
            Self::Rar => "RAR",
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Check {
    Crc32(u32),
    Blake3(String),
    Decoder,
    Directory,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub path: String,
    pub ordinal: usize,
    pub size: u64,
    pub directory: bool,
    pub check: Check,
    pub extent: Option<Extent>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Extent {
    pub header: u64,
    pub data: u64,
    pub packed: u64,
    pub method: u16,
}

#[derive(Clone, Debug)]
pub struct Inspection {
    pub format: Format,
    pub encrypted: Option<bool>,
    pub solid: Option<bool>,
    pub split: bool,
    pub volume_count: Option<usize>,
    pub safe_refusal: Option<String>,
    pub max_refusal: Option<String>,
    pub entries: Vec<Entry>,
    pub seven_tail: Option<SevenTail>,
    pub rar_cut: Option<RarCut>,
    pub zip_aes: Option<ZipAesCut>,
    pub(crate) rar_missing_checksums: bool,
}

impl Inspection {
    fn new(format: Format, split: bool) -> Self {
        Self {
            format,
            split,
            encrypted: None,
            solid: None,
            volume_count: None,
            safe_refusal: None,
            max_refusal: None,
            entries: Vec::new(),
            seven_tail: None,
            rar_cut: None,
            zip_aes: None,
            rar_missing_checksums: false,
        }
    }
}

pub fn inspect(file: &mut File, split_hint: bool) -> Result<Inspection> {
    inspect_with_password(file, split_hint, None)
}

pub fn inspect_with_password(
    file: &mut File,
    split_hint: bool,
    password: Option<&[u8]>,
) -> Result<Inspection> {
    let (format, split) = detect(file)?;
    let mut info = Inspection::new(format, split || split_hint);
    if info.split {
        info.safe_refusal = Some("Multi-volume reading is unavailable in this build".into());
        info.max_refusal = Some("Volume boundaries and dependencies cannot be proven".into());
        return Ok(info);
    }
    match format {
        Format::Zip => zip_format::index(file, &mut info)?,
        Format::Rar => rar::index(file, &mut info, password)?,
        Format::SevenZip => seven::index(file, &mut info, password)?,
        _ => index_tar(file, &mut info)?,
    }
    Ok(info)
}

pub fn detect(file: &mut File) -> Result<(Format, bool)> {
    file.rewind()?;
    let mut probe = Vec::with_capacity(1024);
    (&mut *file).take(1024).read_to_end(&mut probe)?;
    let result = if probe.starts_with(b"PK\x07\x08") {
        (Format::Zip, true)
    } else if probe.starts_with(b"PK\x03\x04")
        || probe.starts_with(b"PK\x05\x06")
        || probe.starts_with(b"PK\x06\x06")
    {
        (Format::Zip, false)
    } else if probe.starts_with(b"7z\xBC\xAF\x27\x1C") {
        (Format::SevenZip, false)
    } else if probe.starts_with(b"Rar!\x1A\x07\x00") || probe.starts_with(b"Rar!\x1A\x07\x01\x00") {
        (Format::Rar, false)
    } else if probe.starts_with(&[0x1f, 0x8b, 8]) {
        (Format::TarGzip, false)
    } else if probe.starts_with(b"BZh") && probe.get(3).is_some_and(|b| (b'1'..=b'9').contains(b)) {
        (Format::TarBzip2, false)
    } else if probe.starts_with(b"\xFD7zXZ\x00") {
        (Format::TarXz, false)
    } else if probe.starts_with(b"\x28\xB5\x2F\xFD") {
        (Format::TarZstd, false)
    } else if recognizable_tar(&probe) {
        (Format::Tar, false)
    } else {
        bail!(Unsupported("Unrecognized archive signature".into()));
    };
    file.rewind()?;
    Ok(result)
}

fn recognizable_tar(data: &[u8]) -> bool {
    data.get(257..262) == Some(b"ustar")
        || (data.len() >= 1024 && data[..1024].iter().all(|&b| b == 0))
}

fn tar_reader(file: &mut File, format: Format) -> Result<Box<dyn Read + '_>> {
    file.rewind()?;
    tar_decoder(file, format)
}

fn tar_decoder<'a>(file: impl Read + 'a, format: Format) -> Result<Box<dyn Read + 'a>> {
    Ok(match format {
        Format::Tar => Box::new(BufReader::new(file)),
        Format::TarGzip => Box::new(flate2::read::MultiGzDecoder::new(file)),
        Format::TarXz => {
            let stream = xz2::stream::Stream::new_stream_decoder(
                256 * 1024 * 1024,
                xz2::stream::CONCATENATED,
            )?;
            Box::new(xz2::read::XzDecoder::new_stream(file, stream))
        }
        Format::TarBzip2 => Box::new(bzip2::read::MultiBzDecoder::new(file)),
        Format::TarZstd => {
            let mut decoder = zstd::stream::read::Decoder::new(file)?;
            decoder.window_log_max(27)?;
            Box::new(decoder)
        }
        _ => bail!("Expected a TAR stream"),
    })
}

fn read_tar(
    file: &mut File,
    format: Format,
    mut visit: impl FnMut(usize, &mut tar::Entry<'_, &mut Box<dyn Read + '_>>) -> Result<()>,
) -> Result<()> {
    let mut input = BufReader::with_capacity(64 * 1024, tar_reader(file, format)?);
    ensure!(
        recognizable_tar(input.fill_buf()?),
        "Stream does not contain a supported TAR header"
    );
    // The archive borrows the reader so the framing and compression trailer can be checked.
    let mut erased: Box<dyn Read + '_> = Box::new(&mut input);
    let mut archive = tar::Archive::new(&mut erased);
    for (ordinal, item) in archive.entries()?.enumerate() {
        ensure!(ordinal < MAX_ENTRIES, "Archive exceeds the entry limit");
        visit(ordinal, &mut item.context("Invalid TAR entry")?)?;
    }
    let mut zero = [0; 512];
    erased
        .read_exact(&mut zero)
        .context("Missing second TAR end marker")?;
    ensure!(
        zero.iter().all(|&b| b == 0),
        integrity::Damage("Invalid TAR end marker")
    );
    loop {
        let n = erased.read(&mut zero)?;
        if n == 0 {
            break;
        }
        ensure!(
            zero[..n].iter().all(|&b| b == 0),
            integrity::Damage("Unexpected data after TAR end marker")
        );
    }
    Ok(())
}

fn index_tar(file: &mut File, info: &mut Inspection) -> Result<()> {
    info.encrypted = Some(false);
    info.solid = Some(info.format != Format::Tar);
    let mut next_header = 0u64;
    let mut contiguous = true;
    read_tar(file, info.format, |ordinal, item| {
        let entry_type = item.header().entry_type();
        let directory = entry_type.is_dir();
        ensure!(
            directory || entry_type.is_file(),
            "Unsupported TAR entry type at index {ordinal}"
        );
        let bytes = item.path_bytes();
        let path = std::str::from_utf8(&bytes)?.to_owned();
        ensure!(path.len() <= MAX_NAME, "TAR path exceeds the name limit");
        let size = item.size();
        ensure!(!directory || size == 0, "TAR directory contains data");
        let header = item.raw_header_position();
        let data = item.raw_file_position();
        let padded = size.checked_add(BLOCK - 1).context("TAR size overflow")? / BLOCK * BLOCK;
        contiguous &= header == next_header && header.checked_add(BLOCK) == Some(data);
        next_header = data.checked_add(padded).context("TAR offset overflow")?;
        let (hash, n) = hash_reader(item)?;
        ensure!(n == size, integrity::Damage("Truncated TAR payload"));
        info.entries.push(Entry {
            path,
            ordinal,
            size,
            directory,
            check: if directory {
                Check::Directory
            } else {
                Check::Blake3(hash)
            },
            extent: (info.format == Format::Tar).then_some(Extent {
                header,
                data,
                packed: size,
                method: 0,
            }),
        });
        Ok(())
    })?;
    if info.format != Format::Tar {
        info.max_refusal =
            Some("Compressed TAR has no verified boundaries for tail truncation; use Safe mode or experimental --hole-punch on local Windows NTFS".into());
    } else if !contiguous {
        info.max_refusal =
            Some("TAR contains extended headers outside the supported cut layout".into());
    }
    Ok(())
}

pub fn stream(
    file: &mut File,
    format: Format,
    password: Option<&[u8]>,
    visit: impl FnMut(usize, &mut dyn Read) -> Result<()>,
) -> Result<()> {
    stream_with_threads(file, format, password, 1, visit)
}

pub fn stream_with_threads(
    file: &mut File,
    format: Format,
    password: Option<&[u8]>,
    threads: u32,
    mut visit: impl FnMut(usize, &mut dyn Read) -> Result<()>,
) -> Result<()> {
    match format {
        Format::Zip => zip_format::stream(file, password, None, visit),
        Format::Tar | Format::TarGzip | Format::TarXz | Format::TarZstd | Format::TarBzip2 => {
            read_tar(file, format, |ordinal, item| visit(ordinal, item))
        }
        Format::SevenZip => seven::stream(file, password, threads, visit),
        Format::Rar => rar::stream(file, password, visit),
    }
}

pub fn direct(
    file: &mut (impl Read + Seek),
    extent: &Extent,
    visit: impl FnOnce(&mut dyn Read) -> Result<()>,
) -> Result<()> {
    file.seek(SeekFrom::Start(extent.data))?;
    let mut packed = file.take(extent.packed);
    match extent.method {
        0 => visit(&mut packed)?,
        8 => {
            let mut decoder = flate2::bufread::DeflateDecoder::new(BufReader::new(packed));
            visit(&mut decoder)?;
            ensure!(
                decoder.total_in() == extent.packed,
                Damage("Deflate stream does not match indexed extent")
            );
            return Ok(());
        }
        9 | 12 | 14 | 93 => return zip_format::decode_extent(packed, extent.method, visit),
        _ => bail!("Unsupported compression method for direct extraction"),
    }
    ensure!(
        packed.limit() == 0,
        Damage("Indexed extent is truncated or was not fully consumed")
    );
    Ok(())
}

pub fn hash_reader(input: &mut dyn Read) -> Result<(String, u64)> {
    let mut hash = blake3::Hasher::new();
    let size = io::copy(input, &mut hash)?;
    Ok((hash.finalize().to_hex().to_string(), size))
}

mod seven;
