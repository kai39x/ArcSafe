use super::{Candidate, SalvageState};
use anyhow::{Context, Result, bail, ensure};
use arcsafe_formats::{Check, Entry, Extent, MAX_ENTRIES, MAX_NAME};
use flate2::{Decompress, FlushDecompress, Status};
use std::{
    fs::File,
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
};

const MAX_INDEX_BYTES: u64 = 32 * 1024 * 1024;
const MAX_UNKNOWN_DECODED: u64 = 8 * 1024 * 1024 * 1024;

fn word(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(bytes[at..at + 2].try_into().unwrap())
}
fn dword(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}
fn qword(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

struct Local {
    flags: u16,
    method: u16,
    crc: u32,
    packed: u64,
    size: u64,
    zip64: bool,
    name: Vec<u8>,
    data: u64,
}

fn local(file: &mut File, at: u64, limit: u64) -> Result<Local> {
    file.seek(SeekFrom::Start(at))?;
    let mut header = [0; 30];
    file.read_exact(&mut header)
        .context("Incomplete local ZIP header")?;
    ensure!(&header[..4] == b"PK\x03\x04", "Invalid local ZIP header");
    let n = usize::from(word(&header, 26));
    let x = usize::from(word(&header, 28));
    let data = at
        .checked_add(30 + n as u64 + x as u64)
        .context("Local header overflow")?;
    ensure!(
        n != 0 && n <= MAX_NAME * 4 && data <= limit,
        "Incomplete or oversized local ZIP name/extra"
    );
    let mut name = vec![0; n];
    let mut extra = vec![0; x];
    file.read_exact(&mut name)?;
    file.read_exact(&mut extra)?;
    let mut packed = u64::from(dword(&header, 18));
    let mut size = u64::from(dword(&header, 22));
    let needs_zip64 = packed == u64::from(u32::MAX) || size == u64::from(u32::MAX);
    let mut zip64 = false;
    let mut pos = 0;
    while pos + 4 <= extra.len() {
        let id = word(&extra, pos);
        let len = usize::from(word(&extra, pos + 2));
        pos += 4;
        ensure!(pos + len <= extra.len(), "Invalid ZIP extra field");
        if id == 1 {
            ensure!(!zip64, "Duplicate ZIP64 local extra");
            zip64 = true;
            let field = &extra[pos..pos + len];
            let mut from = 0;
            if size == u64::from(u32::MAX) {
                ensure!(field.len() >= 8, "Missing ZIP64 size");
                size = qword(field, 0);
                from = 8;
            }
            if packed == u64::from(u32::MAX) {
                ensure!(field.len() >= from + 8, "Missing ZIP64 packed size");
                packed = qword(field, from);
            }
        }
        pos += len;
    }
    ensure!(!needs_zip64 || zip64, "ZIP64 local sizes unavailable");
    Ok(Local {
        flags: word(&header, 6),
        method: word(&header, 8),
        crc: dword(&header, 14),
        packed,
        size,
        zip64,
        name,
        data,
    })
}

fn eligible(flags: u16, method: u16) -> bool {
    flags & !0x080e == 0
        && matches!(method, 0 | 8 | 9 | 12 | 14 | 93 | 95)
        && (method != 14 || flags & 2 != 0)
}

fn entry(name: String, ordinal: usize, directory: bool, h: &Local, at: u64) -> Entry {
    Entry {
        path: name,
        ordinal,
        directory,
        size: h.size,
        check: Check::Crc32(h.crc),
        extent: Some(Extent {
            header: at,
            data: h.data,
            packed: h.packed,
            method: h.method,
        }),
    }
}

/// The directory reader is used only when an EOCD with a bounded, single
/// volume directory is present. On a missing/damaged index, local scanning
/// never searches for signatures inside unknown compressed data.
fn directory_hint(file: &mut File, length: u64) -> Result<Option<(u64, u64, u64)>> {
    let span = length.min(65_557 + 20);
    file.seek(SeekFrom::Start(length - span))?;
    let mut tail = vec![0; span as usize];
    file.read_exact(&mut tail)?;
    let Some((at, _)) = tail.windows(22).enumerate().rev().find(|(i, w)| {
        w.starts_with(b"PK\x05\x06") && i + 22 + usize::from(word(w, 20)) == tail.len()
    }) else {
        return Ok(None);
    };
    let e = &tail[at..];
    ensure!(
        word(e, 4) == 0 && word(e, 6) == 0 && word(e, 8) == word(e, 10),
        "Split ZIP is outside single-file salvage"
    );
    let (count, size, start) = if at >= 20 && tail[at - 20..at].starts_with(b"PK\x06\x07") {
        let locator = &tail[at - 20..at];
        ensure!(
            dword(locator, 4) == 0 && dword(locator, 16) == 1,
            "Split ZIP64 is outside single-file salvage"
        );
        let offset = qword(locator, 8);
        if offset.checked_add(56).is_none_or(|n| n > length) {
            return Ok(None);
        }
        file.seek(SeekFrom::Start(offset))?;
        let mut z = [0; 56];
        file.read_exact(&mut z)?;
        if !z.starts_with(b"PK\x06\x06") {
            return Ok(None);
        }
        ensure!(
            dword(&z, 16) == 0 && dword(&z, 20) == 0 && qword(&z, 24) == qword(&z, 32),
            "Split ZIP64 is outside single-file salvage"
        );
        (qword(&z, 32), qword(&z, 40), qword(&z, 48))
    } else {
        (
            u64::from(word(e, 10)),
            u64::from(dword(e, 12)),
            u64::from(dword(e, 16)),
        )
    };
    ensure!(
        count <= MAX_ENTRIES as u64 && size <= MAX_INDEX_BYTES,
        "ZIP directory exceeds salvage index limits"
    );
    Ok((start.checked_add(size).is_some_and(|n| n <= length)).then_some((count, size, start)))
}

fn central(file: &mut File, count: u64, start: u64) -> Result<Option<Vec<Candidate>>> {
    let Ok(zip) = zip::ZipArchive::new(file.try_clone()?) else {
        return Ok(None);
    };
    if zip.has_duplicate_names()
        || zip.len() as u64 != count
        || zip.central_directory_start() != start
        || zip.offset() != 0
    {
        return Ok(None);
    }
    let mut result = Vec::new();
    for ordinal in 0..zip.len() {
        let item = zip.by_index_data(ordinal)?;
        let name = item
            .name()
            .map(|s| s.into_owned())
            .unwrap_or_else(|_| String::from_utf8_lossy(item.name_raw()).into_owned());
        let mut candidate = Candidate::new(
            name.clone(),
            Some(item.size()),
            item.is_dir(),
            item.header_start(),
        );
        let flags = item.flags().as_u16();
        let method = match item.compression() {
            zip::CompressionMethod::Stored => 0,
            zip::CompressionMethod::Deflated => 8,
            zip::CompressionMethod::Deflate64 => 9,
            zip::CompressionMethod::Bzip2 => 12,
            zip::CompressionMethod::Lzma => 14,
            zip::CompressionMethod::Zstd => 93,
            zip::CompressionMethod::Xz => 95,
            _ => u16::MAX,
        };
        let mode = item.unix_mode().unwrap_or(0) & 0o170000;
        if item.is_symlink()
            || !matches!(mode, 0 | 0o100000 | 0o040000)
            || (mode == 0o040000) != item.is_dir() && mode != 0
        {
            candidate.fail(SalvageState::Unsafe, "Unsupported archive entry type");
        } else if !eligible(flags, method) || item.encrypted() {
            candidate.fail(
                SalvageState::Unsupported,
                "Encrypted or unsupported ZIP member",
            );
        } else if item.name().is_err() {
            candidate.fail(SalvageState::Unsupported, "Invalid filename encoding");
        } else {
            match local(file, item.header_start(), start) {
                Ok(mut h) => {
                    if h.flags != flags
                        || h.method != method
                        || h.name != item.name_raw()
                        || (flags & 8 == 0
                            && (h.crc != item.crc32()
                                || h.packed != item.compressed_size()
                                || h.size != item.size()))
                    {
                        candidate.fail(
                            SalvageState::Corrupt,
                            "Local header disagrees with central directory",
                        );
                    } else {
                        h.crc = item.crc32();
                        h.packed = item.compressed_size();
                        h.size = item.size();
                        if h.data.checked_add(h.packed).is_none_or(|n| n > start) {
                            candidate.fail(
                                SalvageState::Missing,
                                "Packed member extends beyond available data",
                            );
                        } else {
                            if flags & 8 != 0 {
                                let at = h.data + h.packed;
                                file.seek(SeekFrom::Start(at))?;
                                if let Err(error) =
                                    descriptor_length(&mut (&mut *file).take(start - at), &h)
                                {
                                    candidate.report.descriptor_warning = Some(format!(
                                        "Data descriptor could not be verified against the central directory: {error:#}"
                                    ));
                                }
                            }
                            candidate.entry =
                                Some(entry(name, ordinal, item.is_dir(), &h, item.header_start()));
                        }
                    }
                }
                Err(error) => candidate.fail(SalvageState::Corrupt, &format!("{error:#}")),
            }
        }
        result.push(candidate);
    }
    Ok(Some(result))
}

struct Decoded {
    packed: u64,
    size: u64,
    crc: u32,
    hash: String,
}

fn decode_deflate(reader: &mut impl BufRead, max_size: u64, unknown: bool) -> Result<Decoded> {
    let mut decoder = Decompress::new(false);
    let mut block = [0; 64 * 1024];
    let mut crc = crc32fast::Hasher::new();
    let mut hash = blake3::Hasher::new();
    loop {
        let input = reader.fill_buf()?;
        let empty = input.is_empty();
        let (before_in, before_out) = (decoder.total_in(), decoder.total_out());
        let status = decoder
            .decompress(input, &mut block, FlushDecompress::None)
            .context(arcsafe_formats::Damage("Invalid Deflate stream"))?;
        let consumed = (decoder.total_in() - before_in) as usize;
        let produced = (decoder.total_out() - before_out) as usize;
        reader.consume(consumed);
        crc.update(&block[..produced]);
        hash.update(&block[..produced]);
        if decoder.total_out() > max_size {
            if unknown {
                bail!(arcsafe_formats::Unsupported(
                    "Unknown-size Deflate payload exceeds salvage limit".into()
                ));
            }
            bail!(arcsafe_formats::Damage(
                "Deflate output exceeds declared size"
            ));
        }
        if status == Status::StreamEnd {
            break;
        }
        if consumed == 0 && produced == 0 {
            if empty {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "Incomplete Deflate stream",
                )
                .into());
            }
            bail!(arcsafe_formats::Damage("Deflate decoder stalled"));
        }
    }
    Ok(Decoded {
        packed: decoder.total_in(),
        size: decoder.total_out(),
        crc: crc.finalize(),
        hash: hash.finalize().to_hex().to_string(),
    })
}

pub(super) fn verify_deflate(file: &mut File, entry: &Entry) -> Result<String> {
    let extent = entry.extent.as_ref().context("Missing salvage extent")?;
    file.seek(SeekFrom::Start(extent.data))?;
    let mut reader = BufReader::new(file.take(extent.packed));
    let decoded = decode_deflate(&mut reader, entry.size, false)?;
    ensure!(
        decoded.packed == extent.packed
            && decoded.size == entry.size
            && entry.check == Check::Crc32(decoded.crc),
        arcsafe_formats::Damage("Deflate member size or CRC differs")
    );
    Ok(decoded.hash)
}

/// Consume an unknown-length Deflate stream to StreamEnd, calculating the
/// descriptor values independently. No uncompressed data is retained.
fn deflate_descriptor(file: &mut File, h: &mut Local, length: u64) -> Result<u64> {
    file.seek(SeekFrom::Start(h.data))?;
    let mut reader = BufReader::new(file.take(length - h.data));
    let decoded = decode_deflate(&mut reader, MAX_UNKNOWN_DECODED, true)?;
    h.packed = decoded.packed;
    h.size = decoded.size;
    h.crc = decoded.crc;
    let at = h
        .data
        .checked_add(h.packed)
        .context("Descriptor offset overflow")?;
    Ok(at + descriptor_length(&mut reader, h)? as u64)
}

fn descriptor_length(reader: &mut impl Read, h: &Local) -> Result<usize> {
    // Use an exact match, accepting signed and unsigned descriptors. The CRC
    // may itself equal the signature, so evaluate both layouts.
    let mut bytes = [0; 24];
    let mut got = 0;
    while got < bytes.len() {
        let n = reader.read(&mut bytes[got..])?;
        if n == 0 {
            break;
        }
        got += n;
    }
    let mut matches = Vec::new();
    for prefix in [0, 4] {
        if prefix == 4 && (got < 4 || &bytes[..4] != b"PK\x07\x08") {
            continue;
        }
        let wide = h.zip64 || h.size >= u64::from(u32::MAX) || h.packed >= u64::from(u32::MAX);
        let need = prefix + if wide { 20 } else { 12 };
        if got < need {
            continue;
        }
        let (packed, size) = if wide {
            (qword(&bytes, prefix + 4), qword(&bytes, prefix + 12))
        } else {
            (
                u64::from(dword(&bytes, prefix + 4)),
                u64::from(dword(&bytes, prefix + 8)),
            )
        };
        if dword(&bytes, prefix) == h.crc && packed == h.packed && size == h.size {
            matches.push(need);
        }
    }
    if matches.len() != 1 {
        let minimum = if h.zip64 || h.size >= u64::from(u32::MAX) || h.packed >= u64::from(u32::MAX)
        {
            20
        } else {
            12
        };
        if got < minimum || (bytes.starts_with(b"PK\x07\x08") && got < minimum + 4) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "Incomplete ZIP data descriptor",
            )
            .into());
        }
        bail!(arcsafe_formats::Damage(
            "ZIP data descriptor is ambiguous or inconsistent"
        ));
    }
    Ok(matches[0])
}

fn locals(file: &mut File, length: u64) -> Result<(Vec<Candidate>, String)> {
    let mut result = Vec::new();
    let mut at = 0;
    let mut name_bytes = 0u64;
    let reason = loop {
        if at == length {
            break format!(
                "Central directory is unavailable; reached EOF at byte {at}. Later members may be missing."
            );
        }
        if result.len() >= MAX_ENTRIES || name_bytes > 16 * 1024 * 1024 {
            bail!("ZIP salvage index budget exceeded")
        }
        let mut h = match local(file, at, length) {
            Ok(h) => h,
            Err(e) => {
                break format!("Stopped at byte {at}: {e:#}. Later member names are unknown.");
            }
        };
        name_bytes += h.name.len() as u64;
        let name = String::from_utf8_lossy(&h.name).into_owned();
        let directory = name.ends_with('/');
        let descriptor = h.flags & 8 != 0;
        let mut candidate =
            Candidate::new(name.clone(), (!descriptor).then_some(h.size), directory, at);
        if descriptor {
            if h.method != 8 || !eligible(h.flags, h.method) {
                candidate.fail(
                    SalvageState::Unsupported,
                    "Unknown-size member needs a complete central directory",
                );
                result.push(candidate);
                break "Cannot determine the next local header safely; later member names are unknown.".into();
            }
            match deflate_descriptor(file, &mut h, length) {
                Ok(next) => {
                    candidate.report.size = Some(h.size);
                    if h.name.is_ascii()
                        || h.flags & 0x800 != 0 && std::str::from_utf8(&h.name).is_ok()
                    {
                        candidate.entry = Some(entry(name, result.len(), directory, &h, at));
                    } else {
                        candidate.fail(
                            SalvageState::Unsupported,
                            "Local filename encoding is ambiguous",
                        );
                    }
                    result.push(candidate);
                    at = next;
                    continue;
                }
                Err(e) => {
                    let state = if e.downcast_ref::<arcsafe_formats::Unsupported>().is_some() {
                        SalvageState::Unsupported
                    } else if e
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|error| error.kind() == std::io::ErrorKind::UnexpectedEof)
                    {
                        SalvageState::Missing
                    } else {
                        SalvageState::Corrupt
                    };
                    candidate.fail(
                        state,
                        &format!("Cannot verify complete Deflate member and descriptor: {e:#}"),
                    );
                    result.push(candidate);
                    break "Stopped at an incomplete or damaged streaming member; later member names are unknown.".into();
                }
            }
        }
        let Some(end) = h.data.checked_add(h.packed).filter(|&end| end <= length) else {
            candidate.fail(SalvageState::Missing, "Download ends inside this member");
            result.push(candidate);
            break "Later member names are unknown.".into();
        };
        if !eligible(h.flags, h.method) {
            candidate.fail(
                SalvageState::Unsupported,
                "Encrypted or unsupported ZIP member",
            );
        } else if !(h.name.is_ascii()
            || h.flags & 0x800 != 0 && std::str::from_utf8(&h.name).is_ok())
        {
            candidate.fail(
                SalvageState::Unsupported,
                "Local filename encoding is ambiguous",
            );
        } else {
            candidate.entry = Some(entry(name, result.len(), directory, &h, at));
        }
        result.push(candidate);
        at = end;
    };
    Ok((result, reason))
}

pub(super) fn scan(file: &mut File) -> Result<(Vec<Candidate>, Option<String>)> {
    let length = file.metadata()?.len();
    file.rewind()?;
    let mut signature = [0; 4];
    file.read_exact(&mut signature)
        .context("Source is too short to identify a ZIP")?;
    ensure!(
        &signature != b"PK\x07\x08",
        "Split ZIP is outside single-file salvage"
    );
    if let Some((count, _, start)) = directory_hint(file, length)?
        && let Some(entries) = central(file, count, start)?
    {
        return Ok((entries, None));
    }
    ensure!(
        matches!(&signature, b"PK\x03\x04" | b"PK\x05\x06" | b"PK\x06\x06"),
        "No valid ZIP central directory or initial local header was found"
    );
    let (entries, note) = locals(file, length)?;
    Ok((entries, Some(note)))
}
