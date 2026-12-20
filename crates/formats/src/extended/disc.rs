use super::*;

const SECTOR: u64 = 2048;
const MAX_DEPTH: usize = 64;
type Range = (u64, u64);

fn le16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(b[at..at + 2].try_into().unwrap())
}
fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}
fn le64(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

pub(crate) fn disc_format(file: &mut File) -> Result<Option<Format>> {
    let length = file.metadata()?.len();
    let mut iso = false;
    for sector in 16..128 {
        if (sector + 1) * SECTOR > length {
            break;
        }
        let mut header = [0; 7];
        file.seek(SeekFrom::Start(sector * SECTOR))?;
        file.read_exact(&mut header)?;
        match &header[1..6] {
            b"CD001" => iso = true,
            b"NSR02" | b"NSR03" => return Ok(Some(Format::Udf)),
            b"BEA01" | b"TEA01" | b"BOOT2" => {}
            _ => break,
        }
    }
    Ok(iso.then_some(Format::Iso))
}

fn block(file: &mut File, sector: u64) -> Result<[u8; 2048]> {
    let mut buffer = [0; 2048];
    file.seek(SeekFrom::Start(
        sector.checked_mul(SECTOR).context("Disc block overflow")?,
    ))?;
    file.read_exact(&mut buffer)?;
    Ok(buffer)
}

fn path(parent: &str, name: &str) -> Result<String> {
    ensure!(
        !name.is_empty()
            && name != "."
            && name != ".."
            && !name.contains(['/', '\\', '\0'])
            && !name.chars().any(char::is_control),
        "Invalid disc filename"
    );
    let path = if parent.is_empty() {
        name.to_owned()
    } else {
        format!("{parent}/{name}")
    };
    ensure!(path.len() <= MAX_NAME, "Disc filename exceeds limit");
    Ok(path)
}

fn unicode16(bytes: &[u8]) -> Result<String> {
    ensure!(
        bytes.len().is_multiple_of(2),
        "Invalid UTF-16BE filename length"
    );
    Ok(String::from_utf16(
        &bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| u16::from_be_bytes(*b))
            .collect::<Vec<_>>(),
    )?)
}

fn range_read(file: &mut File, range: Range, limit: u64) -> Result<Vec<u8>> {
    let file_size = file.metadata()?.len();
    ensure!(
        range.1 <= limit
            && range
                .0
                .checked_add(range.1)
                .is_some_and(|end| end <= file_size),
        "Disc metadata range exceeds bounds"
    );
    let mut bytes = vec![0; range.1 as usize];
    file.seek(SeekFrom::Start(range.0))?;
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

struct Disc<'a> {
    file: &'a mut File,
    limit: u64,
    seen: HashSet<u64>,
    count: usize,
    metadata: u64,
}

impl Disc<'_> {
    fn directory(&mut self, location: u64, size: u64, depth: usize) -> Result<()> {
        ensure!(
            depth < MAX_DEPTH && self.seen.insert(location),
            "Disc directory cycle or depth limit"
        );
        self.metadata = self
            .metadata
            .checked_add(size)
            .context("Disc metadata overflow")?;
        ensure!(
            self.metadata <= MAX_METADATA,
            "Disc directory metadata exceeds limit"
        );
        Ok(())
    }
    fn bounds(&self, range: Range) -> Result<()> {
        ensure!(
            range
                .0
                .checked_add(range.1)
                .is_some_and(|end| end <= self.limit),
            Damage("Disc extent exceeds image")
        );
        Ok(())
    }
    fn emit(
        &mut self,
        path: String,
        directory: bool,
        ranges: &[Range],
        visit: &mut Visitor<'_>,
    ) -> Result<()> {
        self.count += 1;
        ensure!(self.count <= MAX_ENTRIES, "Disc exceeds entry limit");
        if directory {
            return visit(path, 0, true, &mut io::empty());
        }
        let size = ranges.iter().try_fold(0u64, |total, &range| {
            self.bounds(range)?;
            total
                .checked_add(range.1)
                .context("Disc extent size overflow")
        })?;
        let mut input = Ranges {
            file: self.file,
            ranges: ranges.iter(),
            offset: 0,
            left: 0,
        };
        visit(path, size, false, &mut input)?;
        ensure!(
            input.read(&mut [0])? == 0,
            Damage("Incomplete disc payload")
        );
        Ok(())
    }
}

struct Ranges<'a> {
    file: &'a mut File,
    ranges: std::slice::Iter<'a, Range>,
    offset: u64,
    left: u64,
}
impl Read for Ranges<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        while self.left == 0 {
            let Some(&(offset, size)) = self.ranges.next() else {
                return Ok(0);
            };
            self.offset = offset;
            self.left = size;
        }
        self.file.seek(SeekFrom::Start(self.offset))?;
        let count = self.left.min(buffer.len() as u64) as usize;
        let size = self.file.read(&mut buffer[..count])?;
        if size == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Truncated disc extent",
            ));
        }
        self.offset += size as u64;
        self.left -= size as u64;
        Ok(size)
    }
}

fn both32(bytes: &[u8], at: usize) -> Result<u64> {
    let value = le32(bytes, at);
    ensure!(
        value == u32::from_be_bytes(bytes[at + 4..at + 8].try_into()?),
        Damage("Inconsistent ISO extent")
    );
    Ok(u64::from(value))
}

fn iso_record(record: &[u8]) -> Result<(Range, bool, &[u8], Option<String>)> {
    ensure!(
        record.len() >= 34
            && record[1] == 0
            && record[25] & 0x80 == 0
            && record[26] == 0
            && record[27] == 0,
        "Unsupported ISO multi-extent, interleaved or extended-attribute entry"
    );
    ensure!(
        le16(record, 28) == 1 && record[30..32] == [0, 1],
        "ISO references another volume"
    );
    let range = (both32(record, 2)? * SECTOR, both32(record, 10)?);
    let name_size = record[32] as usize;
    let name = record
        .get(33..33 + name_size)
        .context("Invalid ISO directory name")?;
    let mut system = record
        .get(33 + name_size + usize::from(name_size.is_multiple_of(2))..)
        .unwrap_or(&[]);
    let mut alternate = None;
    while system.len() >= 4 && system[2] >= 4 {
        let len = system[2] as usize;
        let item = system
            .get(..len)
            .context("Truncated ISO System Use record")?;
        match &item[..2] {
            b"SL" | b"CL" | b"PL" | b"RE" => {
                bail!("Unsupported Rock Ridge link or relocated directory")
            }
            b"CE" => bail!("Rock Ridge continuation areas require Safe reader support"),
            b"PX" if len >= 12 => ensure!(
                matches!(le32(item, 4) & 0o170000, 0o040000 | 0o100000),
                "Unsupported Rock Ridge entry type"
            ),
            b"NM" if len >= 5 && item[4] == 0 => {
                ensure!(
                    alternate.is_none(),
                    "Unsupported fragmented Rock Ridge name"
                );
                alternate = Some(std::str::from_utf8(&item[5..])?.to_owned());
            }
            b"NM" => bail!("Unsupported Rock Ridge name flags"),
            b"ST" => break,
            _ => {}
        }
        system = &system[len..];
    }
    Ok((range, record[25] & 2 != 0, name, alternate))
}

pub(super) fn iso(file: &mut File, visit: &mut Visitor<'_>) -> Result<()> {
    let mut primary = None;
    let mut joliet = None;
    let mut terminated = false;
    for sector in 16..128 {
        let descriptor = block(file, sector)?;
        ensure!(
            &descriptor[1..6] == b"CD001" && descriptor[6] == 1,
            Damage("Invalid ISO volume descriptor")
        );
        match descriptor[0] {
            1 => primary = Some(descriptor),
            2 if matches!(&descriptor[88..91], b"%/@" | b"%/C" | b"%/E") => {
                joliet = Some(descriptor)
            }
            255 => {
                terminated = true;
                break;
            }
            _ => {}
        }
    }
    ensure!(
        terminated && primary.is_some(),
        Damage("Incomplete ISO volume descriptor sequence")
    );
    let unicode = joliet.is_some();
    let descriptor = joliet.or(primary).unwrap();
    ensure!(
        le16(&descriptor, 128) == 2048
            && descriptor[130..132] == [8, 0]
            && le16(&descriptor, 120) == 1
            && le16(&descriptor, 124) == 1,
        "Unsupported ISO volume or logical block size"
    );
    let limit = both32(&descriptor, 80)? * SECTOR;
    ensure!(
        limit <= file.metadata()?.len(),
        Damage("Truncated ISO image")
    );
    let (root, directory, _, _) = iso_record(&descriptor[156..190])?;
    ensure!(directory, Damage("Invalid ISO root directory"));
    let mut disc = Disc {
        file,
        limit,
        seen: HashSet::new(),
        count: 0,
        metadata: 0,
    };
    iso_directory(&mut disc, root, "", unicode, 0, visit)
}

fn iso_directory(
    disc: &mut Disc<'_>,
    range: Range,
    parent: &str,
    unicode: bool,
    depth: usize,
    visit: &mut Visitor<'_>,
) -> Result<()> {
    disc.bounds(range)?;
    disc.directory(range.0, range.1, depth)?;
    let bytes = range_read(disc.file, range, MAX_METADATA)?;
    for sector in bytes.chunks(SECTOR as usize) {
        let mut offset = 0;
        while offset < sector.len() && sector[offset] != 0 {
            let len = sector[offset] as usize;
            let record = sector
                .get(offset..offset + len)
                .context("ISO directory record crosses a sector")?;
            offset += len;
            let (child, directory, raw, alternate) = iso_record(record)?;
            if raw == [0] || raw == [1] {
                continue;
            }
            disc.bounds(child)?;
            let name = if let Some(name) = alternate {
                name
            } else {
                let mut name = if unicode {
                    unicode16(raw)?
                } else {
                    std::str::from_utf8(raw)?.to_owned()
                };
                if !directory
                    && let Some((stem, version)) = name.rsplit_once(';')
                    && !version.is_empty()
                    && version.bytes().all(|b| b.is_ascii_digit())
                {
                    name = stem.trim_end_matches('.').to_owned();
                }
                name
            };
            let path = path(parent, &name)?;
            disc.emit(path.clone(), directory, &[child], visit)?;
            if directory {
                iso_directory(disc, child, &path, unicode, depth + 1, visit)?;
            }
        }
        ensure!(
            sector[offset..].iter().all(|&b| b == 0),
            Damage("Nonzero ISO directory sector padding")
        );
    }
    Ok(())
}

fn tag(bytes: &[u8], id: u16) -> Result<()> {
    ensure!(
        bytes.len() >= 16 && le16(bytes, 0) == id && matches!(le16(bytes, 2), 2 | 3),
        Damage("Invalid UDF descriptor tag")
    );
    let checksum = bytes[..16]
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != 4)
        .fold(0u8, |sum, (_, byte)| sum.wrapping_add(*byte));
    ensure!(
        checksum == bytes[4],
        Damage("UDF descriptor checksum mismatch")
    );
    let crc_len = le16(bytes, 10) as usize;
    let data = bytes
        .get(16..16 + crc_len)
        .context("Truncated UDF descriptor CRC extent")?;
    let mut crc = 0u16;
    for &byte in data {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    ensure!(crc == le16(bytes, 8), Damage("UDF descriptor CRC mismatch"));
    Ok(())
}

#[derive(Clone, Copy)]
struct Partition {
    start: u64,
    blocks: u64,
}
impl Partition {
    fn range(self, sector: u64, size: u64) -> Result<Range> {
        ensure!(
            sector
                .checked_add(size.div_ceil(SECTOR))
                .is_some_and(|end| end <= self.blocks),
            Damage("UDF extent outside partition")
        );
        Ok(((self.start + sector) * SECTOR, size))
    }
    fn icb(self, bytes: &[u8]) -> Result<u64> {
        ensure!(
            bytes.len() >= 16 && le32(bytes, 0) == SECTOR as u32 && le16(bytes, 8) == 0,
            "Unsupported UDF ICB reference"
        );
        let sector = u64::from(le32(bytes, 4));
        self.range(sector, SECTOR)?;
        Ok(sector)
    }
}

pub(super) fn udf(file: &mut File, visit: &mut Visitor<'_>) -> Result<()> {
    let limit = file.metadata()?.len();
    let anchor = block(file, 256)?;
    tag(&anchor, 2)?;
    ensure!(
        le32(&anchor, 12) == 256,
        Damage("Invalid UDF anchor location")
    );
    let count = u64::from(le32(&anchor, 16));
    let start = u64::from(le32(&anchor, 20));
    ensure!(
        count > 0
            && count <= MAX_METADATA
            && count.is_multiple_of(SECTOR)
            && (start + count / SECTOR) * SECTOR <= limit,
        "Invalid UDF main descriptor extent"
    );
    let mut partition = None;
    let mut logical = None;
    let mut terminated = false;
    for sector in start..start + count / SECTOR {
        let record = block(file, sector)?;
        let id = le16(&record, 0);
        tag(&record, id)?;
        ensure!(
            u64::from(le32(&record, 12)) == sector,
            Damage("Invalid UDF volume descriptor location")
        );
        match id {
            5 => {
                ensure!(partition.is_none(), "Multiple UDF partitions unsupported");
                partition = Some((
                    le16(&record, 22),
                    Partition {
                        start: u64::from(le32(&record, 188)),
                        blocks: u64::from(le32(&record, 192)),
                    },
                ));
            }
            6 => {
                ensure!(
                    logical.is_none(),
                    "Multiple UDF logical volumes unsupported"
                );
                logical = Some(record);
            }
            8 => {
                terminated = true;
                break;
            }
            1 | 4 | 7 => {}
            _ => bail!("Unsupported UDF volume descriptor {id}"),
        }
    }
    ensure!(terminated, Damage("Missing UDF descriptor terminator"));
    let (number, partition) = partition.context("Missing UDF partition")?;
    let logical = logical.context("Missing UDF logical volume")?;
    ensure!(
        (partition.start + partition.blocks) * SECTOR <= limit
            && le32(&logical, 212) == 2048
            && le32(&logical, 264) == 6
            && le32(&logical, 268) == 1
            && logical[440..442] == [1, 6]
            && le16(&logical, 444) == number,
        "Unsupported UDF partition map or logical block size"
    );
    let fsd_reference = &logical[248..264];
    let fsd_length = u64::from(le32(fsd_reference, 0));
    let fsd_sector = u64::from(le32(fsd_reference, 4));
    ensure!(
        (SECTOR..=MAX_METADATA).contains(&fsd_length) && le16(fsd_reference, 8) == 0,
        "Unsupported UDF file set extent"
    );
    partition.range(fsd_sector, fsd_length)?;
    let fsd = block(file, partition.start + fsd_sector)?;
    tag(&fsd, 256)?;
    ensure!(
        u64::from(le32(&fsd, 12)) == fsd_sector && fsd[448..480].iter().all(|&b| b == 0),
        "Unsupported UDF additional file set or system stream directory"
    );
    if fsd_length > SECTOR {
        let terminator = block(file, partition.start + fsd_sector + 1)?;
        tag(&terminator, 8)?;
    }
    let root = partition.icb(&fsd[400..416])?;
    let mut disc = Disc {
        file,
        limit,
        seen: HashSet::new(),
        count: 0,
        metadata: 0,
    };
    udf_node(&mut disc, partition, root, "", true, 0, visit)
}

fn udf_node(
    disc: &mut Disc<'_>,
    partition: Partition,
    sector: u64,
    parent: &str,
    directory: bool,
    depth: usize,
    visit: &mut Visitor<'_>,
) -> Result<()> {
    ensure!(depth < MAX_DEPTH, "UDF directory depth exceeds limit");
    let entry = block(disc.file, partition.start + sector)?;
    let id = le16(&entry, 0);
    ensure!(matches!(id, 261 | 266), "Unsupported UDF ICB type");
    tag(&entry, id)?;
    ensure!(
        u64::from(le32(&entry, 12)) == sector,
        Damage("Invalid UDF file entry location")
    );
    ensure!(
        entry[27] == if directory { 4 } else { 5 },
        "Unsupported UDF symlink, special file or inconsistent type"
    );
    let size = le64(&entry, 56);
    let (ea, ad, base) = if id == 261 {
        (168, 172, 176)
    } else {
        (208, 212, 216)
    };
    let offset = base + le32(&entry, ea) as usize;
    let length = le32(&entry, ad) as usize;
    let data = entry
        .get(
            offset
                ..offset
                    .checked_add(length)
                    .context("UDF allocation overflow")?,
        )
        .context("Invalid UDF allocation descriptors")?;
    let mut ranges = Vec::new();
    match le16(&entry, 34) & 7 {
        3 => {
            ensure!(size == length as u64, "Invalid UDF inline payload size");
            ranges.push(((partition.start + sector) * SECTOR + offset as u64, size));
        }
        kind @ (0 | 1) => {
            let width = if kind == 0 { 8 } else { 16 };
            ensure!(
                length.is_multiple_of(width),
                "Invalid UDF allocation descriptor length"
            );
            let mut left = size;
            for ad in data.chunks_exact(width) {
                let packed = le32(ad, 0);
                ensure!(
                    packed >> 30 == 0 && (kind == 0 || le16(ad, 8) == 0),
                    "Unsupported UDF sparse, indirect or multi-partition extent"
                );
                let count = u64::from(packed & 0x3fff_ffff);
                if count == 0 {
                    ensure!(left == 0, "Empty recorded UDF extent");
                    continue;
                }
                ensure!(left > 0, "Unexpected UDF extent beyond logical file size");
                let range = partition.range(u64::from(le32(ad, 4)), count)?;
                let used = left.min(count);
                ranges.push((range.0, used));
                left -= used;
            }
            ensure!(left == 0, Damage("Incomplete UDF allocation"));
        }
        _ => bail!("Unsupported UDF allocation type"),
    }
    if !parent.is_empty() {
        disc.emit(parent.to_owned(), directory, &ranges, visit)?;
    }
    if !directory {
        return Ok(());
    }
    disc.directory(sector, size, depth)?;
    let mut bytes = Vec::with_capacity(size as usize);
    for range in ranges {
        disc.bounds(range)?;
        bytes.extend(range_read(disc.file, range, MAX_METADATA)?);
    }
    let mut cursor = 0;
    while cursor < bytes.len() {
        let remaining = &bytes[cursor..];
        ensure!(
            remaining.len() >= 38,
            Damage("Truncated UDF file identifier")
        );
        let name_len = remaining[19] as usize;
        let use_len = le16(remaining, 36) as usize;
        let length = (38 + use_len + name_len).next_multiple_of(4);
        let fid = remaining
            .get(..length)
            .context("Truncated UDF file identifier")?;
        tag(fid, 257)?;
        cursor += length;
        let flags = fid[18];
        if flags & (4 | 8) != 0 {
            continue;
        }
        let raw = &fid[38 + use_len..38 + use_len + name_len];
        let name = match raw.split_first() {
            Some((8, rest)) => rest.iter().map(|b| char::from(*b)).collect(),
            Some((16, rest)) => unicode16(rest)?,
            _ => bail!("Unsupported UDF compressed Unicode name"),
        };
        let path = path(parent, &name)?;
        udf_node(
            disc,
            partition,
            partition.icb(&fid[20..36])?,
            &path,
            flags & 2 != 0,
            depth + 1,
            visit,
        )?;
    }
    Ok(())
}
