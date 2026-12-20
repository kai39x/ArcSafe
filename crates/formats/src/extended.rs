//! Container readers with conservative, independently bounded AR release layouts.
use super::*;
use std::collections::HashSet;

mod disc;
pub(super) use disc::disc_format;

const MAX_METADATA: u64 = 64 * 1024 * 1024;

pub(super) fn ar_format(probe: &[u8]) -> Format {
    if probe.get(8..24).is_some_and(|name| {
        name.starts_with(b"debian-binary ") || name.starts_with(b"debian-binary/")
    }) {
        Format::Deb
    } else {
        Format::Ar
    }
}

pub(super) fn index(file: &mut File, info: &mut Inspection, name: Option<&str>) -> Result<()> {
    info.encrypted = Some(false);
    info.solid = Some(info.format == Format::Rpm);
    info.max_refusal = Some(format!(
        "{} requires Safe mode: durable independent release boundaries have not been qualified",
        info.format
    ));
    let mut add = |path: String, size, directory, extent, input: &mut dyn Read| {
        ensure!(
            info.entries.len() < MAX_ENTRIES && path.len() <= MAX_NAME,
            "Container exceeds entry or name limit"
        );
        let (hash, actual) = hash_reader(input)?;
        ensure!(size == actual, Damage("Truncated container member"));
        info.entries.push(Entry {
            path,
            size,
            directory,
            ordinal: info.entries.len(),
            check: if directory {
                Check::Directory
            } else {
                Check::Blake3(hash)
            },
            extent,
        });
        Ok(())
    };
    if matches!(info.format, Format::Lz4 | Format::Brotli) {
        let suffix = if info.format == Format::Lz4 {
            "lz4"
        } else {
            "br"
        };
        let (name, extension) = name
            .and_then(|name| name.rsplit_once('.'))
            .context("Compressed payload needs a filename")?;
        ensure!(
            !name.is_empty() && name.len() <= MAX_NAME && extension.eq_ignore_ascii_case(suffix),
            "Compressed payload needs its standard filename suffix"
        );
        let (hash, size) = compressed(file, info.format, hash_reader)?;
        info.entries.push(Entry {
            path: name.to_owned(),
            ordinal: 0,
            size,
            directory: false,
            check: Check::Blake3(hash),
            extent: None,
        });
    } else if info.format == Format::Ar {
        ar(file, info.format, &mut add)?;
        let mut next = 8;
        let independent = info.entries.iter().all(|entry| {
            let Some(extent) = &entry.extent else {
                return false;
            };
            if extent.header != next {
                return false;
            }
            let Some(end) = extent
                .data
                .checked_add(extent.packed)
                .and_then(|n| n.checked_add(extent.packed % 2))
            else {
                return false;
            };
            next = end;
            true
        });
        if cfg!(windows)
            && independent
            && !info.entries.is_empty()
            && next == file.metadata()?.len()
        {
            info.max_refusal = None;
        }
    } else {
        walk(file, info.format, |path, size, directory, input| {
            add(path, size, directory, None, input)
        })?;
    }
    Ok(())
}

pub(super) fn stream(
    file: &mut File,
    format: Format,
    mut visit: impl FnMut(usize, &mut dyn Read) -> Result<()>,
) -> Result<()> {
    if matches!(format, Format::Lz4 | Format::Brotli) {
        return compressed(file, format, |reader| visit(0, reader));
    }
    let mut ordinal = 0;
    walk(file, format, |_, _, _, input| {
        ensure!(ordinal < MAX_ENTRIES, "Container exceeds entry limit");
        visit(ordinal, input)?;
        ordinal += 1;
        Ok(())
    })
}

// The frame decoder may return EOF for a missing block end marker. Validate
// all stored block boundaries and the complete single-frame envelope first.
fn lz4_frame(file: &mut File) -> Result<()> {
    file.rewind()?;
    let length = file.metadata()?.len();
    let mut header = [0; 6];
    file.read_exact(&mut header)?;
    let flags = header[4];
    let block = header[5];
    ensure!(
        header[..4] == [4, 0x22, 0x4d, 0x18] && flags & 0xc3 == 0x40 && block & 0x8f == 0,
        "Unsupported LZ4 frame flags or dictionary"
    );
    let maximum = match block >> 4 {
        4 => 64 * 1024,
        5 => 256 * 1024,
        6 => 1024 * 1024,
        7 => 4 * 1024 * 1024,
        _ => bail!("Invalid LZ4 block size"),
    };
    let header_size = if flags & 8 != 0 { 15 } else { 7 };
    file.seek(SeekFrom::Start(header_size))?;
    loop {
        let mut field = [0; 4];
        file.read_exact(&mut field)?;
        let packed = u32::from_le_bytes(field);
        if packed == 0 {
            let end = file.stream_position()? + if flags & 4 != 0 { 4 } else { 0 };
            ensure!(
                end == length,
                Damage("LZ4 frame is incomplete or has trailing data")
            );
            file.rewind()?;
            return Ok(());
        }
        let size = packed & 0x7fff_ffff;
        ensure!(
            size != 0 && size <= maximum,
            Damage("Invalid LZ4 block extent")
        );
        let end = file
            .stream_position()?
            .checked_add(u64::from(size) + if flags & 16 != 0 { 4 } else { 0 })
            .context("LZ4 offset overflow")?;
        ensure!(end <= length, Damage("Truncated LZ4 block"));
        file.seek(SeekFrom::Start(end))?;
    }
}

fn compressed<T>(
    file: &mut File,
    format: Format,
    visit: impl FnOnce(&mut dyn Read) -> Result<T>,
) -> Result<T> {
    file.rewind()?;
    let length = file.metadata()?.len();
    match format {
        Format::Lz4 => {
            lz4_frame(file)?;
            let mut decoder = lz4_flex::frame::FrameDecoder::new(file);
            let value = visit(&mut decoder)?;
            ensure!(
                decoder.read(&mut [0])? == 0 && decoder.into_inner().stream_position()? == length,
                Damage("Incomplete LZ4 payload")
            );
            Ok(value)
        }
        Format::Brotli => {
            let mut decoder = brotli::Decompressor::new(BufReader::new(file), 64 * 1024);
            let value = visit(&mut decoder)?;
            ensure!(
                decoder.read(&mut [0])? == 0
                    && decoder.read(&mut [0])? == 0
                    && decoder.into_inner().stream_position()? == length,
                Damage("Incomplete Brotli payload or trailing data")
            );
            Ok(value)
        }
        _ => bail!("Expected LZ4 or Brotli"),
    }
}

type Visitor<'a> = dyn FnMut(String, u64, bool, &mut dyn Read) -> Result<()> + 'a;

fn walk(
    file: &mut File,
    format: Format,
    mut visit: impl FnMut(String, u64, bool, &mut dyn Read) -> Result<()>,
) -> Result<()> {
    match format {
        Format::Ar | Format::Deb => ar(file, format, &mut |path, size, directory, _, input| {
            visit(path, size, directory, input)
        }),
        Format::Rpm => rpm(file, &mut visit),
        Format::Iso => disc::iso(file, &mut visit),
        Format::Udf => disc::udf(file, &mut visit),
        _ => bail!("Expected an extended format"),
    }
}

fn decimal(bytes: &[u8]) -> Result<u64> {
    Ok(std::str::from_utf8(bytes)?.trim().parse()?)
}

type ArVisitor<'a> = dyn FnMut(String, u64, bool, Option<Extent>, &mut dyn Read) -> Result<()> + 'a;

fn ar(file: &mut File, format: Format, visit: &mut ArVisitor<'_>) -> Result<()> {
    file.rewind()?;
    let length = file.metadata()?.len();
    let mut signature = [0; 8];
    file.read_exact(&mut signature)?;
    ensure!(&signature == b"!<arch>\n", Damage("Invalid AR signature"));
    let mut names = Vec::new();
    let mut deb_members = HashSet::new();
    let mut members = 0;
    while file.stream_position()? < length {
        members += 1;
        ensure!(members <= MAX_ENTRIES, "AR exceeds member limit");
        let mut header = [0; 60];
        file.read_exact(&mut header)?;
        ensure!(&header[58..] == b"`\n", Damage("Invalid AR member header"));
        let packed = decimal(&header[48..58])?;
        let start = file.stream_position()?;
        let end = start
            .checked_add(packed)
            .context("AR member offset overflow")?;
        ensure!(
            end.checked_add(packed % 2).is_some_and(|n| n <= length),
            Damage("Truncated AR member")
        );
        let raw = std::str::from_utf8(&header[..16])?.trim_end_matches(' ');
        if raw == "//" {
            ensure!(
                names.is_empty() && packed <= MAX_METADATA,
                "Unsupported AR name table"
            );
            names.resize(packed as usize, 0);
            file.read_exact(&mut names)?;
        } else if !matches!(raw, "/" | "/SYM64/" | "__.SYMDEF" | "__.SYMDEF SORTED") {
            let (name, size) = if let Some(count) = raw.strip_prefix("#1/") {
                let count: usize = count.parse()?;
                ensure!(
                    count <= MAX_NAME && count as u64 <= packed,
                    "Invalid BSD AR name length"
                );
                let mut bytes = vec![0; count];
                file.read_exact(&mut bytes)?;
                (
                    std::str::from_utf8(&bytes)?
                        .trim_end_matches('\0')
                        .to_owned(),
                    packed - count as u64,
                )
            } else if let Some(offset) = raw.strip_prefix('/') {
                let offset: usize = offset.parse()?;
                let tail = names.get(offset..).context("Invalid GNU AR name offset")?;
                ensure!(
                    offset == 0 || names.get(offset - 1) == Some(&b'\n'),
                    "Invalid GNU AR name boundary"
                );
                let stop = tail
                    .windows(2)
                    .position(|b| b == b"/\n")
                    .context("Unterminated GNU AR name")?;
                (std::str::from_utf8(&tail[..stop])?.to_owned(), packed)
            } else {
                (raw.trim_end_matches('/').to_owned(), packed)
            };
            if !matches!(name.as_str(), "__.SYMDEF" | "__.SYMDEF SORTED") {
                let mode = u32::from_str_radix(std::str::from_utf8(&header[40..48])?.trim(), 8)?;
                ensure!(
                    matches!(mode & 0o170000, 0 | 0o100000),
                    "Unsupported AR member type"
                );
                ensure!(
                    !name.is_empty() && name.len() <= MAX_NAME,
                    "Invalid AR member name"
                );
                if format == Format::Deb {
                    if name == "debian-binary" {
                        let mut version = [0; 4];
                        ensure!(members == 1 && size == 4, "Invalid DEB version member");
                        file.read_exact(&mut version)?;
                        ensure!(&version == b"2.0\n", "Unsupported DEB version");
                        file.seek(SeekFrom::Current(-4))?;
                    }
                    ensure!(deb_members.insert(name.clone()), "Duplicate DEB member");
                }
                let mut input = (&mut *file).take(size);
                let extent = (!raw.starts_with('/') && !raw.starts_with("#1/")).then_some(Extent {
                    header: start - 60,
                    data: start,
                    packed: size,
                    method: 0,
                });
                visit(name, size, false, extent, &mut input)?;
                ensure!(input.limit() == 0, Damage("Incomplete AR member"));
            }
        }
        file.seek(SeekFrom::Start(end))?;
        if packed % 2 != 0 {
            let mut pad = [0];
            file.read_exact(&mut pad)?;
            ensure!(pad == *b"\n", Damage("Invalid AR member padding"));
        }
    }
    if format == Format::Deb {
        ensure!(
            deb_members.contains("debian-binary")
                && deb_members
                    .iter()
                    .any(|n| n == "control.tar" || n.starts_with("control.tar."))
                && deb_members
                    .iter()
                    .any(|n| n == "data.tar" || n.starts_with("data.tar.")),
            "Incomplete DEB package"
        );
    }
    Ok(())
}

fn rpm_header(file: &mut File) -> Result<Vec<(u32, String)>> {
    let mut header = [0; 16];
    file.read_exact(&mut header)?;
    ensure!(
        header[..8] == [0x8e, 0xad, 0xe8, 1, 0, 0, 0, 0],
        Damage("Invalid RPM header")
    );
    let count = u32::from_be_bytes(header[8..12].try_into()?) as u64;
    let size = u32::from_be_bytes(header[12..16].try_into()?) as u64;
    ensure!(
        count * 16 + size <= MAX_METADATA,
        "RPM header exceeds metadata limit"
    );
    let mut index = vec![0; count as usize * 16];
    let mut data = vec![0; size as usize];
    file.read_exact(&mut index)?;
    file.read_exact(&mut data)?;
    let mut tags = Vec::new();
    for entry in index.as_chunks::<16>().0 {
        let tag = u32::from_be_bytes(entry[..4].try_into()?);
        if matches!(tag, 1124 | 1125) {
            ensure!(
                u32::from_be_bytes(entry[4..8].try_into()?) == 6
                    && u32::from_be_bytes(entry[12..16].try_into()?) == 1,
                "Invalid RPM payload tag"
            );
            let offset = u32::from_be_bytes(entry[8..12].try_into()?) as usize;
            let value = data.get(offset..).context("Invalid RPM tag offset")?;
            let end = value
                .iter()
                .position(|&b| b == 0)
                .context("Unterminated RPM tag")?;
            tags.push((tag, std::str::from_utf8(&value[..end])?.to_owned()));
        }
    }
    Ok(tags)
}

fn rpm(file: &mut File, visit: &mut Visitor<'_>) -> Result<()> {
    file.rewind()?;
    let mut lead = [0; 96];
    file.read_exact(&mut lead)?;
    ensure!(
        lead.starts_with(b"\xED\xAB\xEE\xDB") && lead[4] == 3,
        "Unsupported RPM lead"
    );
    rpm_header(file)?;
    let offset = file.stream_position()?;
    file.seek(SeekFrom::Start(offset.div_ceil(8) * 8))?;
    let tags = rpm_header(file)?;
    let tag = |id| {
        tags.iter()
            .find(|(key, _)| *key == id)
            .map(|(_, value)| value.as_str())
    };
    ensure!(tag(1124) == Some("cpio"), "Unsupported RPM payload format");
    let format = match tag(1125) {
        Some("gzip") => Format::TarGzip,
        Some("xz") => Format::TarXz,
        Some("bzip2") => Format::TarBzip2,
        Some("zstd") => Format::TarZstd,
        Some("none") => Format::Tar,
        _ => bail!("Unsupported RPM payload compressor"),
    };
    let mut input = tar_decoder(file, format)?;
    for _ in 0..=MAX_ENTRIES {
        let mut header = [0; 110];
        input.read_exact(&mut header)?;
        ensure!(
            header.starts_with(b"070701") || header.starts_with(b"070702"),
            Damage("Invalid RPM CPIO header")
        );
        let field = |n: usize| -> Result<u64> {
            Ok(u64::from_str_radix(
                std::str::from_utf8(&header[6 + n * 8..14 + n * 8])?,
                16,
            )?)
        };
        let size = field(6)?;
        let name_len = field(11)? as usize;
        ensure!(
            name_len > 0 && name_len <= MAX_NAME + 1,
            "Invalid CPIO name length"
        );
        let mut name = vec![0; name_len];
        input.read_exact(&mut name)?;
        ensure!(
            name.pop() == Some(0) && !name.contains(&0),
            "Invalid CPIO name"
        );
        let name = std::str::from_utf8(&name)?;
        padding(&mut input, (110 + name_len) as u64)?;
        if name == "TRAILER!!!" {
            ensure!(size == 0, Damage("Invalid CPIO trailer"));
            let mut buf = [0; 8192];
            loop {
                let n = input.read(&mut buf)?;
                if n == 0 {
                    return Ok(());
                }
                ensure!(
                    buf[..n].iter().all(|&byte| byte == 0),
                    Damage("Unexpected data after CPIO trailer")
                );
            }
        }
        let mode = field(1)? & 0o170000;
        let directory = mode == 0o040000;
        ensure!(
            directory && size == 0 || mode == 0o100000 && field(4)? == 1,
            "Unsupported RPM CPIO link or special member"
        );
        let name = name.strip_prefix("./").unwrap_or(name).to_owned();
        let mut payload = (&mut input).take(size);
        let mut checked = CpioReader {
            input: &mut payload,
            sum: 0,
        };
        visit(name, size, directory, &mut checked)?;
        ensure!(
            header.starts_with(b"070701") || checked.sum == field(12)? as u32,
            Damage("CPIO checksum mismatch")
        );
        ensure!(payload.limit() == 0, Damage("Truncated CPIO payload"));
        padding(&mut input, size)?;
    }
    bail!("RPM exceeds entry limit")
}

struct CpioReader<R> {
    input: R,
    sum: u32,
}
impl<R: Read> Read for CpioReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let n = self.input.read(buffer)?;
        for byte in &buffer[..n] {
            self.sum = self.sum.wrapping_add(u32::from(*byte));
        }
        Ok(n)
    }
}

fn padding(input: &mut dyn Read, length: u64) -> Result<()> {
    let mut buffer = [0; 3];
    let pad = ((4 - length % 4) % 4) as usize;
    input.read_exact(&mut buffer[..pad])?;
    ensure!(
        buffer.iter().all(|&byte| byte == 0),
        Damage("Invalid CPIO padding")
    );
    Ok(())
}
