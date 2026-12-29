//! Forward sparse release groups for compressed TAR. The compression unit
//! index and independent replay are both checked against the Safe inventory.
use crate::profile::{self, Stage};
use crate::solid::{Segment, holes};
use anyhow::{Result, ensure};
use arcsafe_formats::{Check, Entry, Format, compressed_tar};
use std::io::{Read, Seek};

fn digest(entry: &Entry) -> Result<String> {
    match &entry.check {
        Check::Blake3(hash) if !entry.directory && blake3::Hash::from_hex(hash).is_ok() => {
            Ok(hash.clone())
        }
        Check::Directory if entry.directory && entry.size == 0 => {
            Ok(blake3::hash(b"").to_hex().to_string())
        }
        _ => anyhow::bail!("Invalid compressed TAR payload digest"),
    }
}

pub(crate) fn preflight(
    file: &mut (impl Read + Seek),
    format: Format,
    entries: &[Entry],
    original: u64,
) -> Result<Vec<Segment>> {
    let _timing = profile::span(Stage::RestartIndex);
    ensure!(
        !entries.is_empty(),
        "Empty compressed TAR has no releasable members"
    );
    let mut logical = 0;
    let mut ends = Vec::with_capacity(entries.len());
    for entry in entries {
        logical = compressed_tar::entry_end(logical, entry.size)?;
        ends.push(logical);
    }
    let units = compressed_tar::units(file, format)?;
    ensure!(
        units.last().is_some_and(|unit| unit.end == original
            && logical
                .checked_add(1024)
                .is_some_and(|end| unit.decoded_end >= end)),
        "Incomplete compressed TAR stream"
    );
    let mut segments = Vec::new();
    let mut first = 0;
    let mut start = 0;
    for unit in units {
        let last = if unit.end == original {
            entries.len()
        } else if let Ok(index) = ends.binary_search(&unit.decoded_end) {
            // The last group must include the real TAR end markers.
            if index + 1 >= entries.len() || index < first {
                continue;
            }
            index + 1
        } else {
            continue;
        };
        let ranges = holes(start, unit.end, &[original])?;
        if ranges.is_empty() && unit.end != original {
            continue;
        }
        let hashes = entries[first..last]
            .iter()
            .map(digest)
            .collect::<Result<Vec<_>>>()?;
        compressed_tar::decode(
            file,
            format,
            start,
            unit.end,
            &entries[first..last],
            last == entries.len(),
            |offset, input| {
                let (hash, size) = arcsafe_formats::hash_reader(input)?;
                ensure!(
                    hash == hashes[offset] && size == entries[first + offset].size,
                    "Compressed TAR restart differs from original payload"
                );
                Ok(())
            },
        )?;
        segments.push(Segment {
            first,
            last,
            start,
            end: unit.end,
            hashes,
            holes: ranges,
        });
        first = last;
        start = unit.end;
    }
    validate(entries, &segments, original)?;
    Ok(segments)
}

pub(crate) fn validate(entries: &[Entry], segments: &[Segment], original: u64) -> Result<()> {
    let mut next = 0;
    let mut start = 0;
    let mut has_hole = false;
    for segment in segments {
        ensure!(
            segment.first == next
                && segment.first < segment.last
                && segment.last <= entries.len()
                && segment.start == start
                && segment.end > start
                && segment.end <= original,
            "Invalid compressed TAR restart index"
        );
        ensure!(
            segment.holes == holes(start, segment.end, &[original])?,
            "Invalid compressed TAR sparse ranges"
        );
        has_hole |= !segment.holes.is_empty();
        let members = &entries[next..segment.last];
        ensure!(
            members
                .iter()
                .enumerate()
                .all(|(offset, e)| e.ordinal == next + offset && e.extent.is_none()),
            "Invalid compressed TAR member order"
        );
        let hashes = members.iter().map(digest).collect::<Result<Vec<_>>>()?;
        ensure!(
            segment.hashes == hashes,
            "Compressed TAR restart digests differ"
        );
        next = segment.last;
        start = segment.end;
    }
    ensure!(
        next == entries.len() && start == original && has_hole,
        "Compressed TAR has no verified aligned release range"
    );
    Ok(())
}
