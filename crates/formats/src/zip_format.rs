use super::*;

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
        info.safe_refusal = Some("Multi-volume ZIP reading is unavailable".into());
        info.max_refusal = Some("ZIP directory points to multiple volumes".into());
        return Ok(());
    }

    let mut zip =
        zip::ZipArchive::new(file.try_clone()?).context("Invalid ZIP central directory")?;
    ensure!(zip.len() <= MAX_ENTRIES, "ZIP exceeds the entry limit");
    let mut headers = Vec::with_capacity(zip.len());
    for ordinal in 0..zip.len() {
        let item = zip.by_index_raw(ordinal)?;
        let directory = item.is_dir();
        let raw_name = item.name_raw().to_vec();
        ensure!(
            item.name().len() <= MAX_NAME,
            "ZIP path exceeds the name limit"
        );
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
            path: item.name().to_owned(),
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
    info.max_refusal = if info.encrypted == Some(true) {
        Some("Encrypted ZIP requires Safe mode".into())
    } else {
        prove_layout(file, &headers, &info.entries)
            .err()
            .map(|e| format!("{e:#}"))
    };
    Ok(())
}

fn prove_layout(file: &mut File, headers: &[Header], entries: &[Entry]) -> Result<()> {
    // For a destructive ZIP64 plan, validate the actual end record as well
    // as its locator. Disk numbers there must agree with single-volume input.
    let len = file.metadata()?.len();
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
        return Ok(());
    }
    let mut order: Vec<usize> = (0..headers.len()).collect();
    order.sort_unstable_by_key(|&i| headers[i].local);
    ensure!(
        headers[order[0]].local == 0,
        "ZIP has a leading region outside the indexed entries"
    );
    let central = headers
        .iter()
        .map(|h| h.central)
        .min()
        .context("Missing central directory")?;
    let mut previous_end = 0;
    for idx in order {
        let h = &headers[idx];
        ensure!(
            h.method == 0 || h.method == 8,
            "ZIP compression method {} requires Safe mode",
            h.method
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
        file.seek(SeekFrom::Start(h.central))?;
        let mut c = [0u8; 46];
        file.read_exact(&mut c)?;
        ensure!(
            &c[..4] == b"PK\x01\x02" && word(&c, 34) == 0,
            "ZIP entry has an unsupported central directory record"
        );
        file.seek(SeekFrom::Start(h.local))?;
        let mut l = [0u8; 30];
        file.read_exact(&mut l)?;
        let flags = word(&l, 6);
        ensure!(
            &l[..4] == b"PK\x03\x04"
                && flags == word(&c, 8)
                && flags & !0x080e == 0
                && word(&l, 8) == h.method
                && word(&c, 10) == h.method,
            "ZIP central and local header fields disagree or use unsupported flags"
        );
        let n = usize::from(word(&l, 26));
        ensure!(
            n == h.raw_name.len()
                && n == usize::from(word(&c, 28))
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
                crc == dword(&c, 16)
                    && (packed == u32::MAX || u64::from(packed) == h.compressed)
                    && (size == u32::MAX || u64::from(size) == entries[idx].size),
                "ZIP local and central sizes or checksums disagree"
            );
        }
        if h.method == 0 {
            ensure!(
                h.compressed == entries[idx].size,
                "Stored ZIP entry has unequal sizes"
            );
        }
        previous_end = end;
    }
    Ok(())
}

fn word(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}
fn dword(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("four bytes"))
}

fn split_end_record(file: &mut File) -> Result<bool> {
    let len = file.metadata()?.len();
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
    bail!("ZIP end record is missing, truncated or followed by extra data")
}

pub fn stream(
    file: &mut File,
    password: Option<&[u8]>,
    mut visit: impl FnMut(usize, &mut dyn Read) -> Result<()>,
) -> Result<()> {
    let mut zip = zip::ZipArchive::new(file)?;
    for ordinal in 0..zip.len() {
        let encrypted = zip.by_index_raw(ordinal)?.encrypted();
        let mut item = if encrypted {
            zip.by_index_decrypt(
                ordinal,
                password.context("Encrypted ZIP requires a password")?,
            )?
        } else {
            zip.by_index(ordinal)?
        };
        visit(ordinal, &mut item).with_context(|| format!("ZIP entry {ordinal}"))?;
    }
    Ok(())
}
