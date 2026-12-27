use super::copy_range;
use anyhow::{Context, Result, ensure};
use arcsafe_formats::{Check, Entry};
use std::io::{Read, Seek, SeekFrom, Write};

fn u16le(out: &mut Vec<u8>, value: u16) {
    out.extend(value.to_le_bytes());
}
fn u32le(out: &mut Vec<u8>, value: u32) {
    out.extend(value.to_le_bytes());
}
fn u64le(out: &mut Vec<u8>, value: u64) {
    out.extend(value.to_le_bytes());
}

/// Use the journal's authoritative sizes and CRC, even when the original
/// local header used a data descriptor. Rebuild only metadata; copy every
/// compressed payload byte without going through a compression encoder.
pub(super) fn write(
    source: &mut (impl Read + Seek),
    output: &mut (impl Write + Seek),
    entries: &[&Entry],
    force_zip64: bool,
) -> Result<()> {
    let mut central = Vec::new();
    let mut any_zip64 = false;
    for entry in entries {
        let extent = entry.extent.as_ref().context("Missing ZIP extent")?;
        ensure!(
            matches!(extent.method, 0 | 8 | 9 | 12 | 14 | 93 | 95),
            "Unsupported ZIP restore codec"
        );
        let crc = match entry.check {
            Check::Crc32(value) => value,
            Check::Directory if entry.directory => 0,
            _ => anyhow::bail!("Missing ZIP CRC"),
        };
        let mut local = [0u8; 30];
        source.seek(SeekFrom::Start(extent.header))?;
        source.read_exact(&mut local)?;
        // PKWARE split ZIP may retain the split signature at offset zero.
        let local_offset = if extent.header == 0 && local.starts_with(b"PK\x07\x08") {
            source.seek(SeekFrom::Start(4))?;
            source.read_exact(&mut local)?;
            4
        } else {
            extent.header
        };
        let field = |offset| u16::from_le_bytes([local[offset], local[offset + 1]]);
        ensure!(
            local.starts_with(b"PK\x03\x04")
                && field(8) == extent.method
                && field(6) & !0x080e == 0
                && local_offset.checked_add(30 + u64::from(field(26)) + u64::from(field(28)))
                    == Some(extent.data),
            "Retained ZIP local header differs from recorded extent"
        );
        let original_zip64 = local[18..22] == [0xff; 4] || local[22..26] == [0xff; 4];
        let offset = output.stream_position()?;
        let large = force_zip64
            || original_zip64
            || [entry.size, extent.packed, offset]
                .iter()
                .any(|&n| n >= u64::from(u32::MAX));
        any_zip64 |= large;
        let codec_version = match extent.method {
            0 => 10,
            8 => 20,
            9 => 21,
            12 => 46,
            14 | 93 | 95 => 63,
            _ => unreachable!(),
        };
        let version = field(4).max(codec_version).max(if large { 45 } else { 10 });
        let flags = (field(6) & 6) | 0x0800; // Retain codec flags; UTF-8, known sizes.
        let mut name = entry.path.as_bytes().to_vec();
        if entry.directory {
            name.push(b'/');
        }
        let name_len = u16::try_from(name.len())?;
        let packed = if large {
            u32::MAX
        } else {
            extent.packed as u32
        };
        let size = if large { u32::MAX } else { entry.size as u32 };
        let mut common = Vec::with_capacity(24);
        for value in [version, flags, extent.method, field(10), field(12)] {
            u16le(&mut common, value);
        }
        for value in [crc, packed, size] {
            u32le(&mut common, value);
        }
        u16le(&mut common, name_len);

        let mut header = Vec::new();
        u32le(&mut header, 0x04034b50);
        header.extend(&common);
        u16le(&mut header, if large { 20 } else { 0 });
        header.extend(&name);
        if large {
            u16le(&mut header, 1);
            u16le(&mut header, 16);
            u64le(&mut header, entry.size);
            u64le(&mut header, extent.packed);
        }
        output.write_all(&header)?;
        copy_range(source, output, extent.data, extent.packed)?;

        u32le(&mut central, 0x02014b50);
        u16le(&mut central, 0x0300 | version.min(255)); // Unix mode fields.
        central.extend(&common);
        u16le(&mut central, if large { 28 } else { 0 });
        for value in [0, 0, 0] {
            u16le(&mut central, value);
        } // comment, disk, internal attrs
        u32le(
            &mut central,
            if entry.directory {
                0o40755 << 16 | 0x10
            } else {
                0o100644 << 16
            },
        );
        u32le(&mut central, if large { u32::MAX } else { offset as u32 });
        central.extend(&name);
        if large {
            u16le(&mut central, 1);
            u16le(&mut central, 24);
            for value in [entry.size, extent.packed, offset] {
                u64le(&mut central, value);
            }
        }
    }
    let central_start = output.stream_position()?;
    let central_size = central.len() as u64;
    output.write_all(&central)?;
    let count = entries.len() as u64;
    let large = any_zip64
        || count >= u64::from(u16::MAX)
        || central_start >= u64::from(u32::MAX)
        || central_size >= u64::from(u32::MAX);
    let mut end = Vec::new();
    if large {
        let zip64_start = output.stream_position()?;
        u32le(&mut end, 0x06064b50);
        u64le(&mut end, 44);
        u16le(&mut end, 45);
        u16le(&mut end, 45);
        u32le(&mut end, 0);
        u32le(&mut end, 0);
        for value in [count, count, central_size, central_start] {
            u64le(&mut end, value);
        }
        u32le(&mut end, 0x07064b50);
        u32le(&mut end, 0);
        u64le(&mut end, zip64_start);
        u32le(&mut end, 1);
    }
    u32le(&mut end, 0x06054b50);
    u16le(&mut end, 0);
    u16le(&mut end, 0);
    let count16 = if large { u16::MAX } else { count as u16 };
    u16le(&mut end, count16);
    u16le(&mut end, count16);
    u32le(&mut end, if large { u32::MAX } else { central_size as u32 });
    u32le(
        &mut end,
        if large {
            u32::MAX
        } else {
            central_start as u32
        },
    );
    u16le(&mut end, 0);
    output.write_all(&end)?;
    Ok(())
}
