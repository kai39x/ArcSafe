#![forbid(unsafe_code)]

use anyhow::Result;
use std::{
    fs::{self, File},
    io::{Cursor, Write},
    path::Path,
};

pub fn zip(
    path: &Path,
    entries: &[(&str, &[u8])],
    deflate: bool,
    zip64: bool,
    password: Option<&str>,
) -> Result<()> {
    let mut writer = zip::ZipWriter::new(File::create(path)?);
    for &(name, bytes) in entries {
        let opts = zip::write::SimpleFileOptions::default()
            .large_file(zip64)
            .compression_method(if deflate {
                zip::CompressionMethod::Deflated
            } else {
                zip::CompressionMethod::Stored
            });
        let opts = if let Some(password) = password {
            opts.with_aes_encryption(zip::AesMode::Aes256, password)
        } else {
            opts
        };
        if name.ends_with('/') {
            writer.add_directory(name, opts)?;
        } else {
            writer.start_file(name, opts)?;
            writer.write_all(bytes)?;
        }
    }
    writer.finish()?.sync_all()?;
    Ok(())
}

pub fn tar(path: &Path, entries: &[(&str, &[u8])]) -> Result<()> {
    let mut writer = tar::Builder::new(File::create(path)?);
    for &(name, bytes) in entries {
        let mut header = tar::Header::new_ustar();
        header.set_mode(0o644);
        header.set_size(bytes.len() as u64);
        if name.ends_with('/') {
            header.set_entry_type(tar::EntryType::Directory);
        }
        writer.append_data(&mut header, name, bytes)?;
    }
    writer.into_inner()?.sync_all()?;
    Ok(())
}

pub fn gzip(source: &Path, dest: &Path) -> Result<()> {
    let mut writer =
        flate2::write::GzEncoder::new(File::create(dest)?, flate2::Compression::default());
    std::io::copy(&mut File::open(source)?, &mut writer)?;
    writer.finish()?.sync_all()?;
    Ok(())
}

pub fn xz(source: &Path, dest: &Path) -> Result<()> {
    let mut writer = xz2::write::XzEncoder::new(File::create(dest)?, 3);
    std::io::copy(&mut File::open(source)?, &mut writer)?;
    writer.finish()?.sync_all()?;
    Ok(())
}

pub fn zstd(source: &Path, dest: &Path) -> Result<()> {
    let mut writer = zstd::stream::write::Encoder::new(File::create(dest)?, 1)?;
    std::io::copy(&mut File::open(source)?, &mut writer)?;
    writer.finish()?.sync_all()?;
    Ok(())
}

/// Compress consecutive slices of generated data into independent units.
pub fn compressed_tar_units(
    path: &Path,
    codec: &str,
    units: &[&[u8]],
    checksum: bool,
) -> Result<()> {
    let mut file = File::create(path)?;
    for data in units {
        let bytes = match codec {
            "gz" => {
                let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
                e.write_all(data)?;
                e.finish()?
            }
            "bz2" => {
                let mut e = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
                e.write_all(data)?;
                e.finish()?
            }
            "xz" => {
                let check = if checksum {
                    xz2::stream::Check::Crc64
                } else {
                    xz2::stream::Check::None
                };
                let stream = xz2::stream::Stream::new_easy_encoder(1, check)?;
                let mut e = xz2::write::XzEncoder::new_stream(Vec::new(), stream);
                e.write_all(data)?;
                e.finish()?
            }
            "zst" => {
                let mut e = zstd::stream::write::Encoder::new(Vec::new(), 1)?;
                e.include_checksum(checksum)?;
                e.write_all(data)?;
                e.finish()?
            }
            _ => anyhow::bail!("Unsupported fixture codec"),
        };
        file.write_all(&bytes)?;
    }
    file.sync_all()?;
    Ok(())
}

pub fn seven_zip(path: &Path, entries: &[(&str, &[u8])], solid: bool) -> Result<()> {
    if solid {
        return seven_zip_blocks(path, &[entries]);
    }
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter};
    let mut writer = ArchiveWriter::create(path)?;
    for &(name, bytes) in entries {
        if name.ends_with('/') {
            writer.push_archive_entry(ArchiveEntry::new_directory(name), None::<Cursor<&[u8]>>)?;
        } else {
            writer.push_archive_entry(ArchiveEntry::new_file(name), Some(Cursor::new(bytes)))?;
        }
    }
    writer.finish()?.sync_all()?;
    Ok(())
}

pub fn seven_zip_codec(path: &Path, entries: &[(&str, &[u8])], codec: &str) -> Result<()> {
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter, EncoderConfiguration, EncoderMethod};
    let method = match codec {
        "ppmd" => EncoderMethod::PPMD,
        "lz4" => EncoderMethod::LZ4,
        "brotli" => EncoderMethod::BROTLI,
        _ => anyhow::bail!("Unsupported fixture codec"),
    };
    let mut writer = ArchiveWriter::create(path)?;
    writer.set_content_methods(vec![EncoderConfiguration::new(method)]);
    for &(name, bytes) in entries {
        writer.push_archive_entry(ArchiveEntry::new_file(name), Some(Cursor::new(bytes)))?;
    }
    writer.finish()?.sync_all()?;
    Ok(())
}

pub fn seven_zip_blocks(path: &Path, blocks: &[&[(&str, &[u8])]]) -> Result<()> {
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter, SourceReader};
    let mut writer = ArchiveWriter::create(path)?;
    for entries in blocks {
        writer.push_archive_entries(
            entries
                .iter()
                .map(|(name, _)| ArchiveEntry::new_file(name))
                .collect(),
            entries
                .iter()
                .map(|(_, data)| SourceReader::new(Cursor::new(*data)))
                .collect(),
        )?;
    }
    writer.finish()?.sync_all()?;
    Ok(())
}

pub fn seven_zip_restarts(path: &Path, entries: &[(&str, &[u8])], chunk_size: u64) -> Result<()> {
    use sevenz_rust2::{
        ArchiveEntry, ArchiveWriter, EncoderConfiguration, SourceReader,
        encoder_options::Lzma2Options,
    };
    let mut options = Lzma2Options::from_level_mt(0, 2, chunk_size);
    options.set_dictionary_size(1024 * 1024);
    let mut writer = ArchiveWriter::create(path)?;
    writer.set_content_methods(vec![EncoderConfiguration::from(options)]);
    writer.push_archive_entries(
        entries
            .iter()
            .map(|(name, _)| ArchiveEntry::new_file(name))
            .collect(),
        entries
            .iter()
            .map(|(_, data)| SourceReader::new(Cursor::new(*data)))
            .collect(),
    )?;
    writer.finish()?.sync_all()?;
    Ok(())
}

pub fn mark_zip_split(path: &Path) -> Result<()> {
    let mut bytes = fs::read(path)?;
    let end = bytes.len() - 22;
    bytes[end + 4] = 1;
    fs::write(path, bytes)?;
    Ok(())
}

/// Minimal stored RAR4, with explicit archive, file and end header CRCs.
pub fn rar(path: &Path, name: &str, payload: &[u8]) -> Result<()> {
    fn header(output: &mut Vec<u8>, body: &[u8]) {
        output.extend_from_slice(&(crc32fast::hash(body) as u16).to_le_bytes());
        output.extend_from_slice(body);
    }
    let mut archive = b"Rar!\x1a\x07\x00".to_vec();
    header(&mut archive, &[0x73, 0, 0, 13, 0, 0, 0, 0, 0, 0, 0]);
    let mut member = vec![0x74, 0, 0x80];
    member.extend_from_slice(&(32 + u16::try_from(name.len())?).to_le_bytes());
    member.extend_from_slice(&u32::try_from(payload.len())?.to_le_bytes());
    member.extend_from_slice(&u32::try_from(payload.len())?.to_le_bytes());
    member.push(3);
    member.extend_from_slice(&crc32fast::hash(payload).to_le_bytes());
    member.extend_from_slice(&[0; 4]);
    member.extend_from_slice(&[20, 0x30]);
    member.extend_from_slice(&u16::try_from(name.len())?.to_le_bytes());
    member.extend_from_slice(&0o100644u32.to_le_bytes());
    member.extend_from_slice(name.as_bytes());
    header(&mut archive, &member);
    archive.extend_from_slice(payload);
    header(&mut archive, &[0x7b, 0, 0, 7, 0]);
    fs::write(path, archive)?;
    Ok(())
}

pub fn bzip2(source: &Path, dest: &Path) -> Result<()> {
    let mut writer =
        bzip2::write::BzEncoder::new(File::create(dest)?, bzip2::Compression::default());
    std::io::copy(&mut File::open(source)?, &mut writer)?;
    writer.finish()?.sync_all()?;
    Ok(())
}
