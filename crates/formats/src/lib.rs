#![forbid(unsafe_code)]

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};

pub mod compressed_tar;
mod extended;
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

pub const MAX_ENTRIES: usize = 250_000;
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
    Gzip,
    Xz,
    Bzip2,
    Zstd,
    Iso,
    Udf,
    Ar,
    Deb,
    Rpm,
    Lz4,
    Brotli,
}
impl Format {
    pub fn extended(self) -> bool {
        matches!(
            self,
            Self::Iso | Self::Udf | Self::Ar | Self::Deb | Self::Rpm | Self::Lz4 | Self::Brotli
        )
    }
    pub fn compressed_tar(self) -> bool {
        matches!(
            self,
            Self::TarGzip | Self::TarBzip2 | Self::TarXz | Self::TarZstd
        )
    }

    pub fn single_compressed(self) -> bool {
        matches!(self, Self::Gzip | Self::Xz | Self::Bzip2 | Self::Zstd)
    }

    // These identifiers are internal to single-stream plans, not ZIP methods.
    pub fn single_method(self) -> Option<u16> {
        Some(match self {
            Self::Gzip => 0xfe01,
            Self::Xz => 0xfe02,
            Self::Bzip2 => 0xfe03,
            Self::Zstd => 0xfe04,
            _ => return None,
        })
    }

    pub fn from_single_method(method: u16) -> Option<Self> {
        Some(match method {
            0xfe01 => Self::Gzip,
            0xfe02 => Self::Xz,
            0xfe03 => Self::Bzip2,
            0xfe04 => Self::Zstd,
            _ => return None,
        })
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
            Self::Gzip => "GZ",
            Self::Xz => "XZ",
            Self::Bzip2 => "BZ2",
            Self::Zstd => "ZST",
            Self::Iso => "ISO 9660",
            Self::Udf => "UDF",
            Self::Ar => "AR",
            Self::Deb => "DEB",
            Self::Rpm => "RPM",
            Self::Lz4 => "LZ4",
            Self::Brotli => "Brotli",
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
    inspect_named_with_password(file, split_hint, password, None)
}

/// Bare compression suffixes describe a single payload; explicit TAR suffixes
/// keep the existing TAR reader. The payload name comes from the selected file,
/// never from an untrusted gzip header.
pub fn inspect_named_with_password(
    file: &mut File,
    split_hint: bool,
    password: Option<&[u8]>,
    name: Option<&str>,
) -> Result<Inspection> {
    let (format, split) = match detect(file) {
        Ok(result) => result,
        Err(error)
            if error.is::<Unsupported>()
                && name.is_some_and(|name| name.to_ascii_lowercase().ends_with(".br")) =>
        {
            (Format::Brotli, false)
        }
        Err(error) => return Err(error),
    };
    let mut single = name.and_then(|name| {
        let (stem, suffix) = name.rsplit_once('.')?;
        if stem.to_ascii_lowercase().ends_with(".tar") {
            return None;
        }
        let single = match (format, suffix.to_ascii_lowercase().as_str()) {
            (Format::TarGzip, "gz") => Format::Gzip,
            (Format::TarXz, "xz") => Format::Xz,
            (Format::TarBzip2, "bz2") => Format::Bzip2,
            (Format::TarZstd, "zst") => Format::Zstd,
            _ => return None,
        };
        Some((single, stem))
    });
    if single.is_some() {
        // Preserve older archives that were named simply ".gz", ".xz", etc.
        // An all-zero prefix alone is ambiguous (disk images often begin
        // with zeros), so require a real checksummed USTAR header here.
        let mut probe = Vec::new();
        tar_reader(file, format)?
            .take(BLOCK)
            .read_to_end(&mut probe)?;
        if probe.len() == BLOCK as usize && probe.get(257..262) == Some(b"ustar") {
            let checksum: u32 = probe
                .iter()
                .enumerate()
                .map(|(i, byte)| {
                    if (148..156).contains(&i) {
                        32
                    } else {
                        u32::from(*byte)
                    }
                })
                .sum();
            if tar::Header::from_byte_slice(&probe).cksum().ok() == Some(checksum) {
                single = None;
            }
        }
        file.rewind()?;
    }
    let format = single.map_or(format, |(format, _)| format);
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
        f if f.extended() => extended::index(file, &mut info, name)?,
        f if f.single_compressed() => {
            let (_, name) = single.context("Missing single compressed file name")?;
            ensure!(
                !name.is_empty() && name.len() <= MAX_NAME,
                "Invalid compressed payload name"
            );
            let packed = file.metadata()?.len();
            let (hash, size) = hash_reader(&mut *tar_reader(file, f)?)?;
            info.entries.push(Entry {
                path: name.to_owned(),
                ordinal: 0,
                size,
                directory: false,
                check: Check::Blake3(hash),
                extent: Some(Extent {
                    header: 0,
                    data: 0,
                    packed,
                    method: f.single_method().unwrap(),
                }),
            });
            info.encrypted = Some(false);
            info.solid = Some(false);
            info.max_refusal = Some(
                "Single compressed files require experimental --hole-punch on local Windows NTFS"
                    .into(),
            );
        }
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
    } else if probe.starts_with(b"!<arch>\n") {
        (extended::ar_format(&probe), false)
    } else if probe.starts_with(b"\xED\xAB\xEE\xDB") {
        (Format::Rpm, false)
    } else if probe.starts_with(b"\x04\x22\x4D\x18") {
        (Format::Lz4, false)
    } else if probe.starts_with(b"MZ") && zip::ZipArchive::new(file.try_clone()?).is_ok() {
        (Format::Zip, false)
    } else if let Some(format) = extended::disc_format(file)? {
        (format, false)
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

fn tar_reader(file: &mut (impl Read + Seek), format: Format) -> Result<Box<dyn Read + '_>> {
    file.rewind()?;
    tar_decoder(file, format)
}

fn tar_decoder<'a>(file: impl Read + 'a, format: Format) -> Result<Box<dyn Read + 'a>> {
    Ok(match format {
        Format::Tar => Box::new(BufReader::new(file)),
        Format::TarGzip | Format::Gzip => Box::new(flate2::read::MultiGzDecoder::new(file)),
        Format::TarXz | Format::Xz => {
            let stream = xz2::stream::Stream::new_stream_decoder(
                256 * 1024 * 1024,
                xz2::stream::CONCATENATED,
            )?;
            Box::new(xz2::read::XzDecoder::new_stream(file, stream))
        }
        Format::TarBzip2 | Format::Bzip2 => Box::new(bzip2::read::MultiBzDecoder::new(file)),
        Format::TarZstd | Format::Zstd => {
            let mut decoder = zstd::stream::read::Decoder::new(file)?;
            decoder.window_log_max(27)?;
            Box::new(decoder)
        }
        _ => bail!("Expected a TAR stream"),
    })
}

fn read_tar(
    file: &mut (impl Read + Seek),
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
        Format::Iso
        | Format::Udf
        | Format::Ar
        | Format::Deb
        | Format::Rpm
        | Format::Lz4
        | Format::Brotli => extended::stream(file, format, visit),
        Format::Gzip | Format::Xz | Format::Bzip2 | Format::Zstd => {
            let mut reader = tar_reader(file, format)?;
            visit(0, &mut reader)?;
            // Verify the compression trailer even when a consumer stops at the
            // expected output length.
            ensure!(
                io::copy(&mut reader, &mut io::sink())? == 0,
                Damage("Incomplete single compressed payload")
            );
            Ok(())
        }
    }
}

pub fn supports_metered_read(format: Format) -> bool {
    matches!(
        format,
        Format::Zip
            | Format::SevenZip
            | Format::Tar
            | Format::TarGzip
            | Format::TarXz
            | Format::TarZstd
            | Format::TarBzip2
    )
}

pub fn stream_metered(
    source: &mut (impl Read + Seek),
    format: Format,
    password: Option<&[u8]>,
    selection: Option<&std::collections::BTreeSet<usize>>,
    mut visit: impl FnMut(usize, &mut dyn Read) -> Result<()>,
) -> Result<()> {
    match format {
        Format::Zip => zip_format::stream(source, password, selection, visit),
        Format::SevenZip => seven::stream(source, password, 1, visit),
        Format::Tar | Format::TarGzip | Format::TarXz | Format::TarZstd | Format::TarBzip2 => {
            read_tar(source, format, |index, input| visit(index, input))
        }
        _ => bail!("Read bandwidth control is unavailable for this archive format"),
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
        9 | 12 | 14 | 93 | 95 => return zip_format::decode_extent(packed, extent.method, visit),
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
    // Small members need no heap buffer. For long verification passes, let
    // BufReader feed the hasher in full blocks even through a dyn Read/Take.
    const PROBE: u64 = 8192;
    let mut size = io::copy(&mut input.take(PROBE), &mut hash)?;
    if size == PROBE {
        let mut reader = BufReader::with_capacity(256 * 1024, input);
        size += io::copy(&mut reader, &mut hash)?;
    }
    Ok((hash.finalize().to_hex().to_string(), size))
}

mod seven;
