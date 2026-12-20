//! Locate independently checksummed gzip members, bzip2 streams, XZ streams
//! and Zstandard frames. TAR groups restart at complete entries; single files
//! can restart at the end of any verified complete compression unit.
use super::{Check, Entry, Format, MAX_ENTRIES, tar_decoder};
use anyhow::{Context, Result, ensure};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};

#[derive(Debug)]
pub struct Unit {
    pub end: u64,
    pub decoded_end: u64,
}

pub fn units(file: &mut (impl Read + Seek), format: Format) -> Result<Vec<Unit>> {
    ensure!(
        format.compressed_tar() || format.single_compressed(),
        "Expected compressed stream"
    );
    let length = file.seek(SeekFrom::End(0))?;
    let mut input = BufReader::with_capacity(128 * 1024, file);
    let mut start = 0;
    let mut decoded_end = 0u64;
    let mut result = Vec::new();
    while start < length {
        ensure!(result.len() < MAX_ENTRIES, "Too many compression units");
        input.seek(SeekFrom::Start(start))?;
        let header = input.fill_buf()?;
        let size = match format {
            Format::TarGzip | Format::Gzip => {
                ensure!(
                    header.starts_with(b"\x1f\x8b\x08"),
                    "Invalid gzip member boundary"
                );
                io::copy(
                    &mut flate2::bufread::GzDecoder::new(&mut input),
                    &mut io::sink(),
                )?
            }
            Format::TarBzip2 | Format::Bzip2 => {
                ensure!(header.starts_with(b"BZh"), "Invalid bzip2 stream boundary");
                io::copy(
                    &mut bzip2::bufread::BzDecoder::new(&mut input),
                    &mut io::sink(),
                )?
            }
            Format::TarXz | Format::Xz => {
                ensure!(
                    header.starts_with(b"\xfd7zXZ\0")
                        && header.get(7).is_some_and(|b| matches!(b, 1 | 4 | 10)),
                    "XZ release requires a checksummed stream without inter-stream padding"
                );
                xz_unit(&mut input)?
            }
            Format::TarZstd | Format::Zstd => {
                ensure!(
                    header.starts_with(b"\x28\xb5\x2f\xfd")
                        && header.get(4).is_some_and(|b| b & 4 != 0),
                    "Zstandard release requires a content checksum on every frame"
                );
                let mut decoder =
                    zstd::stream::read::Decoder::with_buffer(&mut input)?.single_frame();
                decoder.window_log_max(27)?;
                io::copy(&mut decoder, &mut io::sink())?
            }
            _ => unreachable!(),
        };
        let end = input.stream_position()?;
        ensure!(
            end > start && end <= length,
            "Invalid compression unit extent"
        );
        decoded_end = decoded_end
            .checked_add(size)
            .context("Decoded compression unit length overflow")?;
        result.push(Unit { end, decoded_end });
        start = end;
    }
    Ok(result)
}

/// Replay complete independent compression units, bounded by the original
/// compressed byte offsets. No decoder state is required from earlier units.
pub fn decode_single(
    file: &mut (impl Read + Seek),
    format: Format,
    start: u64,
    end: u64,
    visit: impl FnOnce(&mut dyn Read) -> Result<()>,
) -> Result<()> {
    ensure!(
        format.single_compressed() && start < end,
        "Invalid compressed file interval"
    );
    file.seek(SeekFrom::Start(start))?;
    let mut bounded = file.take(end - start);
    {
        let mut decoder = tar_decoder(&mut bounded, format)?;
        visit(&mut decoder)?;
        ensure!(
            io::copy(&mut decoder, &mut io::sink())? == 0,
            "Incomplete compressed interval"
        );
    }
    ensure!(
        bounded.limit() == 0,
        "Compressed interval was not fully consumed"
    );
    Ok(())
}

// The XZ streaming API reports StreamEnd explicitly, even if more streams
// are buffered. Keep precisely the unconsumed bytes for the next stream.
fn xz_unit(input: &mut impl BufRead) -> Result<u64> {
    use xz2::stream::{Action, Status, Stream, TELL_NO_CHECK, TELL_UNSUPPORTED_CHECK};
    let mut stream =
        Stream::new_stream_decoder(256 * 1024 * 1024, TELL_NO_CHECK | TELL_UNSUPPORTED_CHECK)?;
    let mut output = vec![0u8; 128 * 1024];
    loop {
        let before = (stream.total_in(), stream.total_out());
        let data = input.fill_buf()?;
        let action = if data.is_empty() {
            Action::Finish
        } else {
            Action::Run
        };
        let status = stream.process(data, &mut output, action)?;
        let used = (stream.total_in() - before.0) as usize;
        input.consume(used);
        if status == Status::StreamEnd {
            return Ok(stream.total_out());
        }
        ensure!(
            used != 0 || stream.total_out() != before.1,
            "Incomplete XZ stream"
        );
    }
}

pub fn entry_end(start: u64, size: u64) -> Result<u64> {
    let padded = size.checked_add(511).context("TAR size overflow")? / 512 * 512;
    start
        .checked_add(512)
        .and_then(|n| n.checked_add(padded))
        .context("TAR entry extent overflow")
}

/// Decode an independently bounded group of complete, contiguous TAR entries.
/// The last group also verifies both end markers and all trailing padding.
pub fn decode(
    file: &mut (impl Read + Seek),
    format: Format,
    start: u64,
    end: u64,
    entries: &[Entry],
    final_group: bool,
    mut visit: impl FnMut(usize, &mut dyn Read) -> Result<()>,
) -> Result<()> {
    ensure!(
        start < end && !entries.is_empty(),
        "Empty compressed TAR interval"
    );
    file.seek(SeekFrom::Start(start))?;
    let mut bounded = file.take(end - start);
    let mut input = tar_decoder(&mut bounded, format)?;
    let mut block = [0u8; 512];
    for (offset, entry) in entries.iter().enumerate() {
        input.read_exact(&mut block)?;
        let header = tar::Header::from_byte_slice(&block);
        let checksum: u32 = block
            .iter()
            .enumerate()
            .map(|(i, b)| {
                if (148..156).contains(&i) {
                    32
                } else {
                    u32::from(*b)
                }
            })
            .sum();
        let kind = header.entry_type();
        let name = header.path_bytes();
        let name = std::str::from_utf8(&name)?;
        let name = if entry.directory {
            name.trim_end_matches('/')
        } else {
            name
        };
        let name = if entry.directory && name == "." {
            ""
        } else {
            name.strip_prefix("./").unwrap_or(name)
        };
        ensure!(
            checksum == header.cksum()?
                && (kind.is_file() || kind.is_dir())
                && kind.is_dir() == entry.directory
                && header.entry_size()? == entry.size
                && entry.path == name
                && matches!(
                    (&entry.check, entry.directory),
                    (Check::Directory, true) | (Check::Blake3(_), false)
                ),
            "Compressed TAR entry differs from the verified contiguous layout"
        );
        let mut payload = (&mut input).take(entry.size);
        visit(offset, &mut payload)?;
        ensure!(payload.limit() == 0, "Incomplete compressed TAR member");
        let padding = ((512 - entry.size % 512) % 512) as usize;
        input.read_exact(&mut block[..padding])?;
        ensure!(
            block[..padding].iter().all(|&b| b == 0),
            "Nonzero TAR padding"
        );
    }
    if final_group {
        for _ in 0..2 {
            input.read_exact(&mut block)?;
            ensure!(block.iter().all(|&b| b == 0), "Missing TAR end marker");
        }
        loop {
            let n = input.read(&mut block)?;
            if n == 0 {
                break;
            }
            ensure!(
                block[..n].iter().all(|&b| b == 0),
                "Unexpected data after TAR end markers"
            );
        }
    } else {
        ensure!(
            input.read(&mut block[..1])? == 0,
            "Compression boundary crosses a TAR member"
        );
    }
    drop(input);
    ensure!(
        bounded.limit() == 0,
        "Compressed TAR interval was not consumed exactly"
    );
    Ok(())
}
