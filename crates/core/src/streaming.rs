//! Deflate restart index. A point is the compressed byte count, unused high
//! bits of its preceding byte, and the decoded byte count at a block boundary.
//! The dictionary is recovered from the verified durable output prefix.
use crate::profile::{self, Stage};
use anyhow::{Context, Result, ensure};
use arcsafe_deflate::Decoder;
use arcsafe_formats::{Check, Damage, Entry, Extent, Format, RarCut};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::ops::Range;

pub const MIB: u64 = 1024 * 1024;

pub(crate) fn batch_target(requested: u32, usable: u64, member: u64) -> u64 {
    if requested != 0 {
        return u64::from(requested) * MIB;
    }
    let target = (usable / 4).min(member / 2);
    preferred_batch(target)
}

fn preferred_batch(target: u64) -> u64 {
    [256, 128, 64, 32, 16]
        .into_iter()
        .map(|mib| mib * MIB)
        .find(|&bytes| bytes <= target)
        .unwrap_or(16 * MIB)
}

/// Coalesce verified micro-checkpoints using the current free-space budget.
/// The last checkpoint is reserved for the ordinary final publication protocol.
#[cfg(any(windows, test))]
pub(crate) fn adaptive_batch_end(
    chunks: &[Chunk],
    start: usize,
    usable: u64,
    peak_room: u64,
) -> usize {
    if start + 1 == chunks.len() {
        return chunks.len();
    }
    let prior = start.checked_sub(1).map_or(0, |i| chunks[i].output);
    let budget = preferred_batch(usable / 4).min(usable).min(peak_room);
    let mut end = start + 1;
    while end < chunks.len() - 1 && chunks[end].output - prior <= budget {
        end += 1;
    }
    end
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Chunk {
    pub input: u64,
    pub output: u64,
    pub bits: u8,
    pub hash: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DeflateProof {
    extent: Extent,
    size: u64,
    check: Check,
    target: u64,
    packed_hash: String,
}

impl DeflateProof {
    pub(crate) fn matches(
        &self,
        source: &mut (impl Read + Seek),
        entry: &Entry,
        target: u64,
    ) -> Result<bool> {
        if entry.extent.as_ref() != Some(&self.extent)
            || entry.size != self.size
            || entry.check != self.check
            || target != self.target
        {
            return Ok(false);
        }
        let mut timing = profile::span(Stage::RestartIndexProof);
        let mut source = profile::Reader(source);
        source.seek(SeekFrom::Start(self.extent.data))?;
        let (hash, bytes) = arcsafe_formats::hash_reader(&mut source.take(self.extent.packed))?;
        timing.add_bytes(bytes);
        Ok(bytes == self.extent.packed && hash == self.packed_hash)
    }
}

pub(crate) fn split_stored_ranges(
    cut: &RarCut,
    entry: &Entry,
    adaptive: bool,
) -> Result<Vec<Range<u64>>> {
    let mut ranges = Vec::new();
    let batch = if adaptive { 16 * MIB } else { 64 * MIB };
    let alignment = crate::plan::HOLE_ALIGNMENT;
    for (base, fragment) in cut.split_stored_ranges(entry.ordinal)? {
        let mut start = fragment.start;
        while start < fragment.end {
            let next = start.saturating_add(batch).min(fragment.end);
            let end = if adaptive && next < fragment.end {
                base + (next - base) / alignment * alignment
            } else {
                next
            };
            ranges.push(start..end);
            ensure!(
                ranges.len() <= 1_000_000,
                "Too many RAR streaming checkpoints"
            );
            start = end;
        }
    }
    Ok(ranges)
}

pub(crate) fn validate_split_stored(cut: &RarCut, entry: &Entry, chunks: &[Chunk]) -> Result<()> {
    ensure!(
        (2..=1_000_000).contains(&chunks.len()),
        "Invalid RAR streaming index"
    );
    let mut remaining = chunks.iter().enumerate();
    for (_, fragment) in cut.split_stored_ranges(entry.ordinal)? {
        let mut next = fragment.start;
        while next < fragment.end {
            let (index, chunk) = remaining.next().context("Incomplete RAR staging index")?;
            let range = split_chunk_range(chunks, index)?;
            ensure!(
                range.start == next
                    && range.end > next
                    && range.end <= fragment.end
                    && range.end - next <= 64 * MIB
                    && chunk.bits == 0
                    && blake3::Hash::from_hex(&chunk.hash).is_ok(),
                "RAR checkpoint differs from its Stored fragment"
            );
            next = range.end;
        }
    }
    ensure!(
        remaining.next().is_none() && chunks.last().unwrap().output == entry.size,
        "Incomplete RAR staging index"
    );
    Ok(())
}

pub(crate) fn index_split_stored(
    source: &mut (impl Read + Seek),
    entry: &Entry,
    ranges: &[Range<u64>],
) -> Result<Vec<Chunk>> {
    let mut timing = profile::span(Stage::RestartIndex);
    let mut source = profile::Reader(source);
    let mut chunks = Vec::with_capacity(ranges.len());
    let mut buffer = vec![0; 128 * 1024];
    let mut output = 0u64;
    let mut crc = crc32fast::Hasher::new();
    for range in ranges {
        source.seek(SeekFrom::Start(range.start))?;
        let mut left = range.end - range.start;
        let mut hash = blake3::Hasher::new();
        while left > 0 {
            let n = left.min(buffer.len() as u64) as usize;
            source.read_exact(&mut buffer[..n])?;
            crc.update(&buffer[..n]);
            hash.update(&buffer[..n]);
            left -= n as u64;
        }
        output += range.end - range.start;
        timing.add_bytes(range.end - range.start);
        chunks.push(Chunk {
            input: range.end,
            output,
            bits: 0,
            hash: hash.finalize().to_hex().to_string(),
        });
    }
    ensure!(
        output == entry.size
            && matches!(entry.check, Check::Crc32(expected) if expected == crc.finalize()),
        Damage("Split Stored RAR payload checksum differs")
    );
    Ok(chunks)
}

pub(crate) fn split_chunk_range(chunks: &[Chunk], index: usize) -> Result<Range<u64>> {
    let chunk = &chunks[index];
    let prior = index.checked_sub(1).map_or(0, |i| chunks[i].output);
    let size = chunk
        .output
        .checked_sub(prior)
        .context("Invalid RAR checkpoint size")?;
    let start = chunk
        .input
        .checked_sub(size)
        .context("Invalid RAR checkpoint offset")?;
    Ok(start..chunk.input)
}

#[cfg(any(windows, test))]
pub(crate) fn decode_stored(
    source: &mut (impl Read + Seek),
    range: Range<u64>,
    expected: &str,
    mut write: impl FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
    source.seek(SeekFrom::Start(range.start))?;
    let mut left = range.end - range.start;
    let mut buffer = vec![0; 128 * 1024];
    let mut hash = blake3::Hasher::new();
    while left > 0 {
        let n = left.min(buffer.len() as u64) as usize;
        source.read_exact(&mut buffer[..n])?;
        hash.update(&buffer[..n]);
        write(&buffer[..n])?;
        left -= n as u64;
    }
    ensure!(
        hash.finalize().to_hex().as_str() == expected,
        Damage("Stored stream checkpoint digest differs")
    );
    Ok(())
}

/// Scan the original member before any destructive permission is recorded.
pub(crate) fn index(
    source: &mut (impl Read + Seek),
    entry: &Entry,
    target: u64,
) -> Result<Vec<Chunk>> {
    Ok(index_with_proof(source, entry, target, false)?.0)
}

pub(crate) fn index_with_proof(
    source: &mut (impl Read + Seek),
    entry: &Entry,
    target: u64,
    prove: bool,
) -> Result<(Vec<Chunk>, Option<DeflateProof>)> {
    let mut timing = profile::span(Stage::RestartIndex);
    let extent = entry.extent.as_ref().context("Missing Deflate extent")?;
    let mut source = profile::Reader(source);
    let mut packed_hash = (prove && extent.method == 8).then(blake3::Hasher::new);
    let chunks = if let Some(format) = Format::from_single_method(extent.method) {
        index_single(&mut source, entry, format)
    } else if extent.method == 0 {
        index_stored(&mut source, entry, target)
    } else {
        index_deflate(&mut source, entry, extent, target, packed_hash.as_mut())
    }?;
    timing.add_bytes(extent.packed);
    Ok((
        chunks,
        packed_hash.map(|hash| DeflateProof {
            extent: extent.clone(),
            size: entry.size,
            check: entry.check.clone(),
            target,
            packed_hash: hash.finalize().to_hex().to_string(),
        }),
    ))
}

fn index_deflate(
    source: &mut (impl Read + Seek),
    entry: &Entry,
    extent: &Extent,
    target: u64,
    mut packed_hash: Option<&mut blake3::Hasher>,
) -> Result<Vec<Chunk>> {
    ensure!(extent.method == 8 && target > 0, "Invalid streaming member");
    source.seek(SeekFrom::Start(extent.data))?;
    let mut reader = BufReader::with_capacity(128 * 1024, source.take(extent.packed));
    let mut decoder = Decoder::new(&[], 0, 0)?;
    let mut buffer = vec![0; 128 * 1024];
    let mut chunks = Vec::new();
    let mut input = 0u64;
    let mut output = 0u64;
    let mut last_output = 0;
    let mut crc = crc32fast::Hasher::new();
    let mut hash = blake3::Hasher::new();
    let mut stalled = false;
    loop {
        let input_bytes = reader.fill_buf()?;
        let step = profile::measure(Stage::DecoderRead, || {
            decoder.step(input_bytes, &mut buffer)
        })?;
        if let Some(hash) = &mut packed_hash {
            hash.update(&input_bytes[..step.consumed]);
        }
        reader.consume(step.consumed);
        input += step.consumed as u64;
        output += step.produced as u64;
        ensure!(
            output <= entry.size && input <= extent.packed,
            Damage("Deflate exceeded planned bounds")
        );
        let bytes = &buffer[..step.produced];
        crc.update(bytes);
        hash.update(bytes);
        if step.finished || (step.boundary && output - last_output >= target) {
            ensure!(
                step.finished || step.unused_bits <= 7,
                Damage("Invalid Deflate block restart bits")
            );
            chunks.push(Chunk {
                input,
                output,
                bits: if step.finished { 0 } else { step.unused_bits },
                hash: hash.finalize().to_hex().to_string(),
            });
            last_output = output;
            hash = blake3::Hasher::new();
            ensure!(chunks.len() <= 1_000_000, "Too many streaming checkpoints");
        }
        if step.finished {
            break;
        }
        let idle = step.consumed == 0 && step.produced == 0;
        ensure!(!idle || !stalled, Damage("Incomplete Deflate stream"));
        stalled = idle;
    }
    ensure!(
        input == extent.packed && output == entry.size,
        Damage("Deflate stream length differs")
    );
    ensure!(
        matches!(entry.check, Check::Crc32(expected) if expected == crc.finalize()),
        Damage("Archive payload CRC mismatch")
    );
    Ok(chunks)
}

fn index_single(
    source: &mut (impl Read + Seek),
    entry: &Entry,
    format: Format,
) -> Result<Vec<Chunk>> {
    let extent = entry.extent.as_ref().context("Missing compressed extent")?;
    let units = arcsafe_formats::compressed_tar::units(source, format)?;
    let mut chunks = Vec::new();
    let mut input = 0u64;
    let mut output = 0u64;
    let mut total = blake3::Hasher::new();
    let mut buffer = vec![0; 128 * 1024];
    for unit in units {
        // Keep empty or very small units with a following interval, so each
        // intermediate authorization advances the output and releases clusters.
        if unit.end != extent.packed
            && (unit.decoded_end == output || unit.end / MIB == input / MIB)
        {
            continue;
        }
        let mut hash = blake3::Hasher::new();
        let mut decoded = 0u64;
        arcsafe_formats::compressed_tar::decode_single(
            source,
            format,
            input,
            unit.end,
            |reader| {
                loop {
                    let n = reader.read(&mut buffer)?;
                    if n == 0 {
                        break;
                    }
                    decoded = decoded
                        .checked_add(n as u64)
                        .context("Compressed payload length overflow")?;
                    ensure!(
                        decoded <= unit.decoded_end - output,
                        Damage("Compressed unit exceeded planned output")
                    );
                    hash.update(&buffer[..n]);
                    total.update(&buffer[..n]);
                }
                Ok(())
            },
        )?;
        ensure!(
            decoded == unit.decoded_end - output,
            Damage("Invalid compressed unit length")
        );
        chunks.push(Chunk {
            input: unit.end,
            output: unit.decoded_end,
            bits: 0,
            hash: hash.finalize().to_hex().to_string(),
        });
        input = unit.end;
        output = unit.decoded_end;
    }
    ensure!(
        input == extent.packed
            && output == entry.size
            && matches!(&entry.check, Check::Blake3(expected) if expected == total.finalize().to_hex().as_str()),
        Damage("Compressed file restart index differs from the Safe inventory")
    );
    ensure!(
        extent.packed >= MIB,
        "Compressed file has no aligned release range"
    );
    validate(entry, &chunks)?;
    Ok(chunks)
}

fn index_stored(source: &mut (impl Read + Seek), entry: &Entry, target: u64) -> Result<Vec<Chunk>> {
    let extent = entry.extent.as_ref().context("Missing stored extent")?;
    ensure!(
        extent.packed == entry.size && target > 0,
        "Invalid stored stream extent"
    );
    source.seek(SeekFrom::Start(extent.data))?;
    let mut output = 0u64;
    let mut chunks = Vec::new();
    let mut total = blake3::Hasher::new();
    let mut crc = crc32fast::Hasher::new();
    let mut buffer = vec![0; 128 * 1024];
    loop {
        let end = output.saturating_add(target).min(entry.size);
        let mut hash = blake3::Hasher::new();
        while output < end {
            let n = (end - output).min(buffer.len() as u64) as usize;
            source.read_exact(&mut buffer[..n])?;
            hash.update(&buffer[..n]);
            match entry.check {
                Check::Crc32(_) => crc.update(&buffer[..n]),
                Check::Blake3(_) => {
                    total.update(&buffer[..n]);
                }
                _ => anyhow::bail!("Missing Stored payload checksum"),
            }
            output += n as u64;
        }
        chunks.push(Chunk {
            input: output,
            output,
            bits: 0,
            hash: hash.finalize().to_hex().to_string(),
        });
        if output == entry.size {
            break;
        }
        ensure!(chunks.len() <= 1_000_000, "Too many streaming checkpoints");
    }
    ensure!(
        match &entry.check {
            Check::Crc32(expected) => *expected == crc.finalize(),
            Check::Blake3(expected) => expected == total.finalize().to_hex().as_str(),
            _ => false,
        },
        Damage("Stored payload checksum differs")
    );
    Ok(chunks)
}

/// Decode only the next indexed interval; prior compressed bytes are unnecessary.
#[cfg(any(windows, test))]
pub(crate) fn decode(
    source: &mut (impl Read + Seek),
    entry: &Entry,
    chunks: &[Chunk],
    index: usize,
    dictionary: &[u8],
    mut write: impl FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
    let mut source = profile::Reader(source);
    let extent = entry.extent.as_ref().context("Missing Deflate extent")?;
    let previous = index.checked_sub(1).map(|i| &chunks[i]);
    let start_in = previous.map_or(0, |p| p.input);
    let start_out = previous.map_or(0, |p| p.output);
    let bits = previous.map_or(0, |p| p.bits);
    if let Some(format) = Format::from_single_method(extent.method) {
        let target = &chunks[index];
        let mut size = 0u64;
        let mut hash = blake3::Hasher::new();
        let mut buffer = vec![0; 128 * 1024];
        arcsafe_formats::compressed_tar::decode_single(
            &mut source,
            format,
            start_in,
            target.input,
            |reader| {
                loop {
                    let n = profile::measure(Stage::DecoderRead, || reader.read(&mut buffer))?;
                    if n == 0 {
                        break;
                    }
                    size = size
                        .checked_add(n as u64)
                        .context("Compressed checkpoint overflow")?;
                    ensure!(
                        size <= target.output - start_out,
                        Damage("Compressed checkpoint output exceeded")
                    );
                    hash.update(&buffer[..n]);
                    write(&buffer[..n])?;
                }
                Ok(())
            },
        )?;
        ensure!(
            size == target.output - start_out && hash.finalize().to_hex().as_str() == target.hash,
            Damage("Compressed checkpoint digest differs")
        );
        return Ok(());
    }
    if extent.method == 0 {
        let target = &chunks[index];
        return decode_stored(
            &mut source,
            extent.data + start_in..extent.data + target.input,
            &target.hash,
            write,
        );
    }
    ensure!(
        dictionary.len() as u64 == start_out.min(32768),
        "Incorrect Deflate restart dictionary size"
    );
    let preceding = if bits != 0 {
        source.seek(SeekFrom::Start(extent.data + start_in - 1))?;
        let mut byte = [0];
        source.read_exact(&mut byte)?;
        byte[0]
    } else {
        0
    };
    let target = &chunks[index];
    let final_chunk = index + 1 == chunks.len();
    source.seek(SeekFrom::Start(extent.data + start_in))?;
    let mut reader = BufReader::with_capacity(128 * 1024, source.take(target.input - start_in));
    let mut decoder = Decoder::new(dictionary, bits, preceding)?;
    let mut buffer = vec![0; 128 * 1024];
    let mut input = start_in;
    let mut output = start_out;
    let mut hash = blake3::Hasher::new();
    let mut stalled = false;
    loop {
        let input_bytes = reader.fill_buf()?;
        let step = profile::measure(Stage::DecoderRead, || {
            decoder.step(input_bytes, &mut buffer)
        })?;
        reader.consume(step.consumed);
        input += step.consumed as u64;
        output += step.produced as u64;
        ensure!(
            input <= target.input && output <= target.output,
            Damage("Deflate checkpoint bounds exceeded")
        );
        let bytes = &buffer[..step.produced];
        profile::measure(Stage::VerifyPayload, || hash.update(bytes));
        write(bytes)?;
        if final_chunk && step.finished
            || !final_chunk
                && step.boundary
                && input == target.input
                && output == target.output
                && step.unused_bits == target.bits
        {
            break;
        }
        ensure!(!step.finished, Damage("Deflate ended before checkpoint"));
        let idle = step.consumed == 0 && step.produced == 0;
        ensure!(
            !idle || !stalled,
            Damage("Deflate checkpoint cannot be reached")
        );
        stalled = idle;
    }
    ensure!(
        input == target.input
            && output == target.output
            && hash.finalize().to_hex().as_str() == target.hash,
        Damage("Deflate checkpoint digest differs")
    );
    Ok(())
}

pub(crate) fn validate(entry: &Entry, chunks: &[Chunk]) -> Result<()> {
    let extent = entry.extent.as_ref().context("Missing Deflate extent")?;
    ensure!(
        (matches!(extent.method, 0 | 8) || Format::from_single_method(extent.method).is_some())
            && !chunks.is_empty(),
        "Invalid streaming index"
    );
    let mut input = 0;
    let mut output = 0;
    let mut previous_bit = 0u128;
    for (i, c) in chunks.iter().enumerate() {
        let final_chunk = i + 1 == chunks.len();
        ensure!(
            c.input >= input
                && c.input <= extent.packed
                && c.output >= output
                && c.output <= entry.size
                && c.bits <= 7
                && (c.bits == 0 || c.input > 0)
                && (final_chunk || c.output > output)
                && blake3::Hash::from_hex(&c.hash).is_ok(),
            "Invalid Deflate chunk checkpoint"
        );
        ensure!(
            extent.method != 0 || (c.input == c.output && c.bits == 0),
            "Invalid stored checkpoint"
        );
        ensure!(
            Format::from_single_method(extent.method).is_none() || (c.input > input && c.bits == 0),
            "Invalid independent compressed unit checkpoint"
        );
        let bit_position = u128::from(c.input) * 8 - u128::from(c.bits);
        ensure!(
            bit_position >= previous_bit,
            "Out-of-order Deflate bit checkpoint"
        );
        previous_bit = bit_position;
        input = c.input;
        output = c.output;
    }
    ensure!(
        input == extent.packed && output == entry.size && chunks.last().unwrap().bits == 0,
        "Incomplete Deflate checkpoint index"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;

    #[test]
    fn adaptive_batch_respects_available_headroom_and_member_size() {
        assert_eq!(batch_target(0, 64 * MIB, 1024 * MIB), 16 * MIB);
        assert_eq!(batch_target(0, 128 * MIB, 1024 * MIB), 32 * MIB);
        assert_eq!(batch_target(0, 2048 * MIB, 300 * MIB), 128 * MIB);
        assert_eq!(batch_target(0, 2048 * MIB, 600 * MIB), 256 * MIB);
        assert_eq!(batch_target(128, 100 * MIB, 80 * MIB), 128 * MIB);
    }

    #[test]
    fn adaptive_groups_verified_points_as_space_changes() {
        let chunks: Vec<_> = (1..=25)
            .map(|i| Chunk {
                input: i * 16 * MIB,
                output: i * 16 * MIB,
                bits: 0,
                hash: String::new(),
            })
            .collect();
        assert_eq!(adaptive_batch_end(&chunks, 0, 48 * MIB, u64::MAX), 1);
        assert_eq!(adaptive_batch_end(&chunks, 0, 128 * MIB, u64::MAX), 2);
        assert_eq!(adaptive_batch_end(&chunks, 0, 300 * MIB, u64::MAX), 4);
        assert_eq!(adaptive_batch_end(&chunks, 0, 1024 * MIB, u64::MAX), 16);
        assert_eq!(adaptive_batch_end(&chunks, 0, 1024 * MIB, 24 * MIB), 1);
        assert_eq!(adaptive_batch_end(&chunks, 0, 1024 * MIB, 48 * MIB), 3);
        assert_eq!(adaptive_batch_end(&chunks, 23, 1024 * MIB, u64::MAX), 24);
        assert_eq!(adaptive_batch_end(&chunks, 24, 1024 * MIB, 0), 25);
    }

    #[test]
    fn restarts_deflate_at_bit_boundaries_with_dictionary() -> Result<()> {
        let root = tempfile::tempdir()?;
        let archive = root.path().join("data.zip");
        let mut payload = Vec::new();
        let mut seed = 13u64;
        for _ in 0..64 {
            let block: Vec<u8> = (0..24000)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    seed as u8
                })
                .collect();
            payload.extend(&block);
            payload.extend(&block);
            payload.extend(b"restart dictionary test");
        }
        arcsafe_testsupport::zip(&archive, &[("data.bin", &payload)], true, false, None)?;
        let mut file = File::open(archive)?;
        let entry = arcsafe_formats::inspect(&mut file, false)?
            .entries
            .remove(0);
        let chunks = index(&mut file, &entry, 128 * 1024)?;
        assert!(chunks.len() > 3);
        assert!(chunks.iter().any(|c| c.bits != 0));
        validate(&entry, &chunks)?;
        let mut output = Vec::new();
        for i in 0..chunks.len() {
            let start = output.len().saturating_sub(32768);
            let dictionary = output[start..].to_vec();
            decode(&mut file, &entry, &chunks, i, &dictionary, |data| {
                output.extend_from_slice(data);
                Ok(())
            })?;
        }
        assert_eq!(output, payload);
        Ok(())
    }
}
