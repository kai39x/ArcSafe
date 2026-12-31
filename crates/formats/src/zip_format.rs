use super::*;
use std::io::Take;
mod encrypted_cut;
use encrypted_cut::AesMember;
pub use encrypted_cut::{ZIP_AES_METHOD, ZipAesCut};

const LZMA_DICTIONARY_MAX: u32 = 64 * 1024 * 1024;
const ZSTD_WINDOW_LOG_MAX: u32 = 27;

pub fn zip_cut_method(method: u16) -> bool {
    matches!(method, 0 | 8) || (cfg!(windows) && matches!(method, 9 | 12 | 14 | 93 | 95))
}

struct Header {
    local: u64,
    data: u64,
    central: u64,
    compressed: u64,
    method: u16,
    raw_name: Vec<u8>,
    encrypted: bool,
}

pub fn index(file: &mut File, info: &mut Inspection) -> Result<()> {
    // Disk numbers live in the end record even when parsing the central directory fails.
    if split_end_record(file)? {
        info.split = true;
        info.safe_refusal = Some(
            "ZIP needs its complete set of numbered .z01, .z02, … parts next to the final .zip"
                .into(),
        );
        info.max_refusal = Some("ZIP directory points to multiple volumes".into());
        return Ok(());
    }

    index_for_cut(file.try_clone()?, info)
}

pub(crate) fn index_for_cut(reader: impl Read + Seek, info: &mut Inspection) -> Result<()> {
    index_cut_layout(reader, info, false)
}

pub(crate) fn index_disk_zip_for_cut(
    reader: impl Read + Seek,
    info: &mut Inspection,
) -> Result<()> {
    index_cut_layout(reader, info, true)
}

fn index_cut_layout(
    mut reader: impl Read + Seek,
    info: &mut Inspection,
    disk_zip: bool,
) -> Result<()> {
    if split_end_record(&mut reader)? {
        info.max_refusal = Some("ZIP directory points to multiple disks".into());
        info.safe_refusal = info.max_refusal.clone();
        return Ok(());
    }
    let headers = index_entries(&mut reader, info)?;
    if info.split && headers.iter().any(|header| header.method == 95) {
        info.max_refusal =
            Some("Split ZIP/XZ requires Safe mode until its release paths are qualified".into());
        return Ok(());
    }
    let encrypted = info.encrypted == Some(true);
    let mut aes = std::collections::BTreeMap::new();
    let proof = if encrypted && disk_zip {
        Err(anyhow::anyhow!(
            "Encrypted PKWARE disk ZIP requires Safe mode"
        ))
    } else {
        prove_layout(
            &mut reader,
            &headers,
            &info.entries,
            disk_zip,
            encrypted,
            &mut aes,
        )
    };
    info.max_refusal = match proof {
        Ok(first) => {
            if let Some(first) = first {
                // Preserve the split signature at the first release boundary.
                info.entries[first].extent.as_mut().unwrap().header = 0;
            }
            if encrypted {
                for entry in &mut info.entries {
                    if let Some(member) = aes.get(&entry.ordinal) {
                        entry.extent.as_mut().unwrap().method = ZIP_AES_METHOD;
                        if !entry.directory {
                            entry.check = member.check();
                        }
                    }
                }
                let cut = ZipAesCut { members: aes };
                match cut.validate(&info.entries) {
                    Ok(()) => {
                        info.zip_aes = Some(cut);
                        Some("Encrypted ZIP requires Safe mode or explicit authenticated AES Max-Space opt-in".into())
                    }
                    Err(error) => Some(format!("Encrypted ZIP requires Safe mode: {error:#}")),
                }
            } else {
                None
            }
        }
        Err(error) => Some(if encrypted {
            format!("Encrypted ZIP requires Safe mode: {error:#}")
        } else {
            format!("{error:#}")
        }),
    };
    Ok(())
}

pub(crate) fn index_joined(reader: impl Read + Seek, info: &mut Inspection) -> Result<()> {
    index_entries(reader, info)?;
    Ok(())
}

fn index_entries(reader: impl Read + Seek, info: &mut Inspection) -> Result<Vec<Header>> {
    let mut zip = zip::ZipArchive::new(reader).context("Invalid ZIP central directory")?;
    ensure!(zip.len() <= MAX_ENTRIES, "ZIP exceeds the entry limit");
    let mut headers = Vec::with_capacity(zip.len());
    for ordinal in 0..zip.len() {
        let item = zip.by_index_raw(ordinal)?;
        let directory = item.is_dir();
        let raw_name = item.name_raw().to_vec();
        let name = item.name()?.into_owned();
        ensure!(name.len() <= MAX_NAME, "ZIP path exceeds the name limit");
        if let Some(mode) = item.unix_mode() {
            let kind = mode & 0o170000;
            ensure!(
                kind == 0 || kind == if directory { 0o040000 } else { 0o100000 },
                "Unsupported ZIP entry type at index {ordinal}"
            );
        }
        ensure!(
            !directory || item.size() == 0,
            "ZIP directory contains data"
        );
        let method = match item.compression() {
            zip::CompressionMethod::Stored => 0,
            zip::CompressionMethod::Deflated => 8,
            zip::CompressionMethod::Deflate64 => 9,
            zip::CompressionMethod::Bzip2 => 12,
            zip::CompressionMethod::Lzma => 14,
            zip::CompressionMethod::Zstd => 93,
            zip::CompressionMethod::Xz => 95,
            zip::CompressionMethod::Ppmd => 98,
            _ => u16::MAX,
        };
        let encrypted = item.encrypted();
        let extent = Extent {
            header: item.header_start(),
            data: item.data_start().context("Missing ZIP data offset")?,
            packed: item.compressed_size(),
            method,
        };
        let crc = item.crc32();
        info.entries.push(Entry {
            path: name,
            ordinal,
            size: item.size(),
            directory,
            check: if directory {
                Check::Directory
            } else if encrypted && crc == 0 {
                Check::Decoder
            } else {
                Check::Crc32(crc)
            },
            extent: Some(extent.clone()),
        });
        headers.push(Header {
            local: extent.header,
            data: extent.data,
            central: item.central_header_start(),
            compressed: extent.packed,
            method,
            raw_name,
            encrypted,
        });
    }
    info.encrypted = Some(headers.iter().any(|h| h.encrypted));
    info.solid = Some(false);
    Ok(headers)
}

fn prove_layout(
    file: &mut (impl Read + Seek),
    headers: &[Header],
    entries: &[Entry],
    disk_zip: bool,
    encrypted: bool,
    aes: &mut std::collections::BTreeMap<usize, AesMember>,
) -> Result<Option<usize>> {
    // For a destructive ZIP64 plan, validate the actual end record as well
    // as its locator. Disk numbers there must agree with single-volume input.
    let len = file.seek(SeekFrom::End(0))?;
    let span = len.min(65_557 + 20);
    file.seek(SeekFrom::Start(len - span))?;
    let mut suffix = vec![0; span as usize];
    file.read_exact(&mut suffix)?;
    let (end, _) = suffix
        .windows(22)
        .enumerate()
        .rev()
        .find(|(i, w)| {
            w.starts_with(b"PK\x05\x06") && i + 22 + usize::from(word(w, 20)) == suffix.len()
        })
        .context("Invalid ZIP end record")?;
    if end >= 20 && suffix[end - 20..].starts_with(b"PK\x06\x07") {
        let locator = &suffix[end - 20..end];
        ensure!(
            dword(locator, 4) == 0 && dword(locator, 16) == 1,
            "Split ZIP64 locator"
        );
        let offset = u64::from_le_bytes(locator[8..16].try_into()?);
        file.seek(SeekFrom::Start(offset))?;
        let mut record = [0u8; 56];
        file.read_exact(&mut record)?;
        ensure!(
            record.starts_with(b"PK\x06\x06")
                && dword(&record, 16) == 0
                && dword(&record, 20) == 0
                && record[24..32] == record[32..40],
            "Invalid or split ZIP64 end record"
        );
    }
    if headers.is_empty() {
        return Ok(None);
    }
    let mut order: Vec<usize> = (0..headers.len()).collect();
    order.sort_unstable_by_key(|&i| headers[i].local);
    let first = order[0];
    let marker = disk_zip && headers[first].local == 4;
    if marker {
        file.rewind()?;
        let mut bytes = [0; 4];
        file.read_exact(&mut bytes)?;
        ensure!(&bytes == b"PK\x07\x08", "Invalid ZIP split signature");
    }
    ensure!(
        headers[first].local == if marker { 4 } else { 0 },
        "ZIP has a leading region outside the indexed entries"
    );
    let central = headers
        .iter()
        .map(|h| h.central)
        .min()
        .context("Missing central directory")?;
    // Local records and the central directory are two distant streams on disk.
    // Keep a bounded window of central bytes while walking local headers.
    let mut central_window = vec![0; (headers.len().saturating_mul(46)).clamp(46, 64 * 1024)];
    let mut cached = 0..0;
    let mut previous_end = 0;
    for idx in order {
        let h = &headers[idx];
        ensure!(
            if h.encrypted {
                matches!(h.method, 0 | 8)
            } else {
                zip_cut_method(h.method) && (!encrypted || entries[idx].directory)
            },
            "ZIP member compression or encryption requires Safe mode"
        );
        // The central directory gives authoritative sizes including ZIP64 and
        // descriptor entries. Verify the local name, flags and entire byte range.
        let end = h
            .data
            .checked_add(h.compressed)
            .context("ZIP extent overflow")?;
        ensure!(
            h.local >= previous_end && h.local < h.data && end <= central,
            "ZIP entry extents overlap or cross the central directory"
        );
        let central_end = h
            .central
            .checked_add(46)
            .context("ZIP central offset overflow")?;
        ensure!(central_end <= len, "Truncated ZIP central header");
        if h.central < cached.start || central_end > cached.end {
            let count = (len - h.central).min(central_window.len() as u64);
            file.seek(SeekFrom::Start(h.central))?;
            file.read_exact(&mut central_window[..count as usize])?;
            cached = h.central..h.central + count;
        }
        let offset = (h.central - cached.start) as usize;
        let c = &central_window[offset..offset + 46];
        ensure!(
            &c[..4] == b"PK\x01\x02" && word(c, 34) == 0,
            "ZIP entry has an unsupported central directory record"
        );
        file.seek(SeekFrom::Start(h.local))?;
        let mut l = [0u8; 30];
        file.read_exact(&mut l)?;
        let flags = word(&l, 6);
        ensure!(
            &l[..4] == b"PK\x03\x04"
                && flags == word(c, 8)
                && flags & !(if h.encrypted { 0x080f } else { 0x080e }) == 0
                && (flags & 1 != 0) == h.encrypted
                && word(&l, 8)
                    == if h.encrypted {
                        ZIP_AES_METHOD
                    } else {
                        h.method
                    }
                && word(c, 10)
                    == if h.encrypted {
                        ZIP_AES_METHOD
                    } else {
                        h.method
                    },
            "ZIP central and local header fields disagree or use unsupported flags"
        );
        let n = usize::from(word(&l, 26));
        ensure!(
            n == h.raw_name.len()
                && n == usize::from(word(c, 28))
                && h.local.checked_add(30 + n as u64 + u64::from(word(&l, 28))) == Some(h.data),
            "ZIP local name or data offset disagrees with the central directory"
        );
        let mut name = vec![0; n];
        file.read_exact(&mut name)?;
        ensure!(name == h.raw_name, "ZIP local and central names disagree");
        if flags & 8 == 0 {
            let crc = dword(&l, 14);
            let packed = dword(&l, 18);
            let size = dword(&l, 22);
            ensure!(
                crc == dword(c, 16)
                    && (packed == u32::MAX || u64::from(packed) == h.compressed)
                    && (size == u32::MAX || u64::from(size) == entries[idx].size),
                "ZIP local and central sizes or checksums disagree"
            );
        }
        if h.encrypted {
            let mut local_extra = vec![0; usize::from(word(&l, 28))];
            file.read_exact(&mut local_extra)?;
            let mut central_extra = vec![0; usize::from(word(c, 30))];
            file.seek(SeekFrom::Start(h.central + 46 + n as u64))?;
            file.read_exact(&mut central_extra)?;
            let member = AesMember::new(
                &h.raw_name,
                flags,
                dword(c, 16),
                &local_extra,
                &central_extra,
            )?;
            aes.insert(idx, member);
        } else if h.method == 0 {
            ensure!(
                h.compressed == entries[idx].size,
                "Stored ZIP entry has unequal sizes"
            );
        }
        if h.method == 14 {
            ensure!(
                flags & 2 != 0,
                "ZIP LZMA without an end-of-stream marker requires Safe mode"
            );
            file.seek(SeekFrom::Start(h.data))?;
            lzma_properties(&mut file.take(h.compressed))?;
        }
        previous_end = end;
    }
    Ok(marker.then_some(first))
}

fn lzma_properties(input: &mut impl Read) -> Result<(u8, u32)> {
    let mut header = [0; 9];
    input
        .read_exact(&mut header)
        .context("Truncated ZIP LZMA properties")?;
    ensure!(
        word(&header, 2) == 5,
        "ZIP LZMA properties must be five bytes"
    );
    let props = header[4];
    let dict = dword(&header, 5);
    ensure!(
        props < 225 && dict <= LZMA_DICTIONARY_MAX,
        "ZIP LZMA properties are invalid or exceed the 64 MiB dictionary limit"
    );
    Ok((props, dict))
}

pub(crate) fn decode_extent<R: Read>(
    packed: Take<R>,
    method: u16,
    visit: impl FnOnce(&mut dyn Read) -> Result<()>,
) -> Result<()> {
    let buffer = BufReader::new(packed);
    let buffer = match method {
        9 => {
            let mut decoder = StrictDeflate64 {
                input: buffer,
                inflater: Box::new(deflate64::InflaterManaged::new()),
            };
            visit(&mut decoder)?;
            ensure!(
                decoder.inflater.finished(),
                Damage("Deflate64 stream has no final block")
            );
            decoder.input
        }
        12 => {
            let mut decoder = bzip2::bufread::BzDecoder::new(buffer);
            visit(&mut decoder)?;
            decoder.into_inner()
        }
        14 => {
            let mut buffer = buffer;
            let (props, dict) = lzma_properties(&mut buffer)?;
            let mut decoder =
                lzma_rust2::LzmaReader::new_with_props(buffer, u64::MAX, props, dict, None)?;
            visit(&mut decoder)?;
            decoder.into_inner()
        }
        93 => {
            let mut decoder = zstd::Decoder::with_buffer(buffer)?.single_frame();
            decoder.window_log_max(ZSTD_WINDOW_LOG_MAX)?;
            visit(&mut decoder)?;
            decoder.finish()
        }
        95 => {
            let stream = xz2::stream::Stream::new_stream_decoder(256 * 1024 * 1024, 0)?;
            let mut decoder = xz2::bufread::XzDecoder::new_stream(buffer, stream);
            visit(&mut decoder)?;
            decoder.into_inner()
        }
        _ => bail!("No bounded decoder for ZIP method {method}"),
    };
    ensure!(
        buffer.buffer().is_empty() && buffer.get_ref().limit() == 0,
        Damage("ZIP decoder did not consume the exact indexed range")
    );
    Ok(())
}

// The stock reader can report EOF even when the final block is missing.
struct StrictDeflate64<R> {
    input: R,
    inflater: Box<deflate64::InflaterManaged>,
}

impl<R: BufRead> Read for StrictDeflate64<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        while !self.inflater.finished() {
            let data = self.input.fill_buf()?;
            let result = self.inflater.inflate(data, out);
            self.input.consume(result.bytes_consumed);
            if result.data_error {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Invalid Deflate64 stream",
                ));
            }
            if result.bytes_written != 0 {
                return Ok(result.bytes_written);
            }
            if result.bytes_consumed == 0 && !self.inflater.finished() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "Incomplete Deflate64 stream",
                ));
            }
        }
        Ok(0)
    }
}

fn word(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}
fn dword(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("four bytes"))
}

fn split_end_record(file: &mut (impl Read + Seek)) -> Result<bool> {
    let len = file.seek(SeekFrom::End(0))?;
    let suffix = len.min(65_557);
    file.seek(SeekFrom::Start(len - suffix))?;
    let mut tail = vec![0; suffix as usize];
    file.read_exact(&mut tail)?;
    for (i, rest) in tail.windows(22).enumerate().rev() {
        if &rest[..4] != b"PK\x05\x06" || i + 22 + usize::from(word(rest, 20)) != tail.len() {
            continue;
        }
        if i >= 20 && &tail[i - 20..i - 16] == b"PK\x06\x07" {
            return Ok(dword(&tail, i - 16) != 0 || dword(&tail, i - 4) != 1);
        }
        return Ok(word(rest, 4) != 0 || word(rest, 6) != 0 || word(rest, 8) != word(rest, 10));
    }
    bail!(integrity::Damage(
        "ZIP end record is missing, truncated or followed by extra data"
    ))
}

// Damaged encrypted inputs can also fail the ZIP password check. Do not
// forward the decoder's definitive password diagnosis in that case.
fn zip_open_error(error: zip::result::ZipError) -> anyhow::Error {
    match error {
        zip::result::ZipError::InvalidPassword => ArchivePassword.into(),
        other => other.into(),
    }
}

pub fn stream(
    file: impl Read + Seek,
    password: Option<&[u8]>,
    selected: Option<&std::collections::BTreeSet<usize>>,
    mut visit: impl FnMut(usize, &mut dyn Read) -> Result<()>,
) -> Result<()> {
    let mut zip = zip::ZipArchive::new(file)?;
    for ordinal in 0..zip.len() {
        if selected.is_some_and(|ordinals| !ordinals.contains(&ordinal)) {
            continue;
        }
        let encrypted = zip.by_index_raw(ordinal)?.encrypted();
        let mut item = if encrypted {
            zip.by_index_decrypt(ordinal, password.context(crate::ZipPassword)?)
                .map_err(zip_open_error)?
        } else {
            zip.by_index(ordinal)?
        };
        visit(ordinal, &mut item).with_context(|| format!("ZIP entry {ordinal}"))?;
    }
    Ok(())
}

pub fn stream_selected(
    file: &mut File,
    password: Option<&[u8]>,
    selected: &std::collections::BTreeSet<usize>,
    visit: impl FnMut(usize, &mut dyn Read) -> Result<()>,
) -> Result<()> {
    stream(file, password, Some(selected), visit)
}

pub struct ZipMembers(zip::ZipArchive<File>);

impl ZipMembers {
    pub fn new(file: &File) -> Result<Self> {
        Ok(Self(zip::ZipArchive::new(file.try_clone()?)?))
    }

    pub fn read(
        &mut self,
        index: usize,
        visit: impl FnOnce(&mut dyn Read) -> Result<()>,
    ) -> Result<()> {
        visit(&mut self.0.by_index(index)?).with_context(|| format!("ZIP entry {index}"))
    }
}
