//! Solid 7z restart intervals. Only full LZMA2 dictionary resets on a member
//! boundary qualify. A segment is independently decoded against the original
//! block decoder before it can authorize a sparse release.
use crate::profile::{self, Stage};
use anyhow::{Context, Result, ensure};
use arcsafe_formats::{Entry, SevenCut, SevenTail};
use serde::{Deserialize, Serialize};
use std::io::{Read, Seek};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Segment {
    pub first: usize,
    pub last: usize,
    pub start: u64,
    pub end: u64,
    pub hashes: Vec<String>,
    pub holes: Vec<(u64, u64)>,
}

pub(crate) fn holes(start: u64, end: u64, parts: &[u64]) -> Result<Vec<(u64, u64)>> {
    const UNIT: u64 = 1024 * 1024;
    let mut ranges = Vec::new();
    let mut base = 0u64;
    for &length in parts {
        let limit = base.checked_add(length).context("Volume range overflow")?;
        if start < limit && end > base {
            let low = start
                .saturating_sub(base)
                .div_ceil(UNIT)
                .checked_mul(UNIT)
                .context("Sparse range overflow")?;
            let high = (end.min(limit) - base) / UNIT * UNIT;
            if low < high {
                ranges.push((base + low, base + high));
            }
        }
        base = limit;
    }
    ensure!(start < end && end <= base, "Invalid solid sparse interval");
    Ok(ranges)
}

pub(crate) fn preflight(
    file: &mut (impl Read + Seek),
    entries: &[Entry],
    tail: &SevenTail,
    parts: &[u64],
) -> Result<Vec<Segment>> {
    let _timing = profile::span(Stage::RestartIndex);
    let decoder = SevenCut::new(file, tail)?;
    let mut segments = Vec::new();
    let mut first = 0;
    while first < entries.len() {
        let Some(extent) = &entries[first].extent else {
            first += 1;
            continue;
        };
        let mut last = first + 1;
        while last < entries.len() && entries[last].extent.as_ref() == Some(extent) {
            last += 1;
        }
        let block = &entries[first..last];
        let end = extent
            .data
            .checked_add(extent.packed)
            .context("Packed block overflow")?;
        let points = decoder.lzma2_restarts(file, block).unwrap_or_default();
        let fallback = || -> Result<Segment> {
            Ok(Segment {
                first,
                last,
                start: extent.data,
                end,
                hashes: Vec::new(),
                holes: holes(extent.data, end, parts)?,
            })
        };
        if points.is_empty() {
            segments.push(fallback()?);
        } else {
            let mut baseline = Vec::new();
            decoder.decode_block(file, block, |i, input| {
                let (hash, length) = arcsafe_formats::hash_reader(input)?;
                ensure!(length == block[i].size, "7z block baseline size differs");
                baseline.push(hash);
                Ok(())
            })?;
            let prove = (|| -> Result<Vec<Segment>> {
                let mut result = Vec::new();
                let mut member = 0;
                let mut start = extent.data;
                for (next, stop) in points
                    .into_iter()
                    .chain(std::iter::once((block.len(), end)))
                {
                    ensure!(member < next && start < stop, "Invalid LZMA2 restart order");
                    decoder.decode_lzma2_segment(
                        file,
                        &block[member..next],
                        start,
                        stop,
                        |i, input| {
                            let (hash, length) = arcsafe_formats::hash_reader(input)?;
                            ensure!(
                                length == block[member + i].size && hash == baseline[member + i],
                                "LZMA2 independent segment differs from block decoder"
                            );
                            Ok(())
                        },
                    )?;
                    result.push(Segment {
                        first: first + member,
                        last: first + next,
                        start,
                        end: stop,
                        hashes: baseline[member..next].to_vec(),
                        holes: holes(start, stop, parts)?,
                    });
                    member = next;
                    start = stop;
                }
                Ok(result)
            })();
            match prove {
                Ok(proven) => segments.extend(proven),
                Err(_) => segments.push(fallback()?),
            }
        }
        first = last;
    }
    Ok(segments)
}

pub(crate) fn validate(entries: &[Entry], segments: &[Segment], parts: &[u64]) -> Result<()> {
    let mut next = entries
        .iter()
        .position(|entry| entry.extent.is_some())
        .unwrap_or(entries.len());
    let mut packed = None;
    for segment in segments {
        ensure!(
            segment.first == next && segment.first < segment.last && segment.last <= entries.len(),
            "Invalid solid member interval"
        );
        let extent = entries[next]
            .extent
            .as_ref()
            .context("Missing solid block extent")?;
        let end = extent
            .data
            .checked_add(extent.packed)
            .context("Packed block overflow")?;
        ensure!(
            extent.method == 7
                && segment.start == packed.unwrap_or(extent.data)
                && segment.end > segment.start
                && segment.end <= end
                && entries[segment.first..segment.last]
                    .iter()
                    .all(|e| e.extent.as_ref() == Some(extent)),
            "Invalid solid packed interval"
        );
        ensure!(
            segment.holes == holes(segment.start, segment.end, parts)?,
            "Invalid solid sparse ranges"
        );
        if segment.hashes.is_empty() {
            ensure!(
                segment.start == extent.data && segment.end == end,
                "Fallback must cover the entire 7z block"
            );
        } else {
            ensure!(
                segment.hashes.len() == segment.last - segment.first
                    && segment
                        .hashes
                        .iter()
                        .all(|hash| blake3::Hash::from_hex(hash).is_ok()),
                "Invalid solid output digests"
            );
        }
        next = segment.last;
        let same_block = entries
            .get(next)
            .is_some_and(|entry| entry.extent.as_ref() == Some(extent));
        ensure!(
            same_block == (segment.end < end),
            "Solid segment does not cover its block"
        );
        packed = same_block.then_some(segment.end);
    }
    ensure!(
        next == entries.len() && packed.is_none(),
        "Incomplete solid segment index"
    );
    Ok(())
}
