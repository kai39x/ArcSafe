use anyhow::{Context, Result};
use arcsafe_core::{SalvageState, salvage, scan_salvage};
use std::{fs, io::Write, path::Path};

const ITEMS: &[(&str, &[u8])] = &[
    ("first.txt", b"first verified"),
    ("bad.txt", b"damaged content"),
    ("last.txt", b"last verified"),
];

fn positions(path: &Path) -> Result<Vec<(usize, usize)>> {
    let mut zip = zip::ZipArchive::new(fs::File::open(path)?)?;
    (0..zip.len())
        .map(|index| {
            let item = zip.by_index_raw(index)?;
            Ok((
                item.data_start().context("ZIP data offset")? as usize,
                item.compressed_size() as usize,
            ))
        })
        .collect()
}

#[test]
fn central_directory_descriptor_damage_warns_and_preserves_verified_payloads() -> Result<()> {
    for zip64 in [false, true] {
        let dir = tempfile::tempdir()?;
        let archive = dir.path().join("descriptor.zip");
        let mut zip = zip::ZipWriter::new_stream(fs::File::create(&archive)?);
        for (name, data) in ITEMS {
            zip.start_file(
                *name,
                zip::write::SimpleFileOptions::default()
                    .large_file(zip64)
                    .compression_method(zip::CompressionMethod::Deflated),
            )?;
            zip.write_all(data)?;
        }
        zip.finish()?;
        let healthy = scan_salvage(&archive)?;
        assert!(
            healthy
                .report()
                .entries
                .iter()
                .all(|entry| entry.descriptor_warning.is_none())
        );
        let offsets = positions(&archive)?;
        let mut bytes = fs::read(&archive)?;
        let descriptor = offsets[1].0 + offsets[1].1;
        assert_eq!(&bytes[descriptor..descriptor + 4], b"PK\x07\x08");
        bytes[descriptor + 4] ^= 0x80;
        fs::write(&archive, &bytes)?;
        let preview = scan_salvage(&archive)?;
        assert!(preview.report().inventory_complete);
        assert_eq!(preview.report().recoverable_count(), 3);
        assert!(!preview.report().requires_skip_confirmation());
        assert!(preview.report().entries[0].descriptor_warning.is_none());
        assert!(preview.report().entries[1].descriptor_warning.is_some());
        assert!(preview.report().entries[2].descriptor_warning.is_none());
        let output = dir.path().join("out");
        let report = salvage(&preview, &output, false)?;
        assert!(report.error.is_none());
        assert_eq!(report.entries[1].state, SalvageState::Recovered);
        assert_eq!(
            report.entries[1].descriptor_warning,
            preview.report().entries[1].descriptor_warning
        );
        for (name, data) in ITEMS {
            assert_eq!(fs::read(output.join(name))?, *data);
        }
        assert_eq!(fs::read(&archive)?, bytes);
        let saved: serde_json::Value =
            serde_json::from_slice(&fs::read(output.join(".arcsafe-salvage.json"))?)?;
        assert!(saved["entries"][1]["descriptor_warning"].is_string());
    }
    Ok(())
}

#[test]
fn salvage_corrupt_member_requires_consent_and_preserves_source() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let archive = dir.path().join("damaged.zip");
    arcsafe_testsupport::zip(&archive, ITEMS, false, false, None)?;
    let offsets = positions(&archive)?;
    let mut bytes = fs::read(&archive)?;
    bytes[offsets[1].0] ^= 0xff;
    fs::write(&archive, &bytes)?;
    let preview = scan_salvage(&archive)?;
    assert!(preview.report().inventory_complete);
    assert_eq!(preview.report().recoverable_count(), 2);
    assert_eq!(preview.report().entries[1].state, SalvageState::Corrupt);
    let output = dir.path().join("out");
    assert!(salvage(&preview, &output, false).is_err());
    assert!(!output.exists());
    let report = salvage(&preview, &output, true)?;
    assert!(report.error.is_none());
    assert_eq!(report.entries[1].state, SalvageState::Corrupt);
    assert_eq!(report.entries[0].state, SalvageState::Recovered);
    assert_eq!(report.entries[2].state, SalvageState::Recovered);
    assert_eq!(fs::read(output.join("first.txt"))?, ITEMS[0].1);
    assert_eq!(fs::read(output.join("last.txt"))?, ITEMS[2].1);
    assert!(!output.join("bad.txt").exists());
    assert_eq!(fs::read(&archive)?, bytes);
    let saved: serde_json::Value =
        serde_json::from_slice(&fs::read(output.join(".arcsafe-salvage.json"))?)?;
    assert_eq!(saved["entries"][1]["state"], "corrupt");
    assert!(salvage(&preview, &output, true).is_err());
    Ok(())
}

#[test]
fn incomplete_zip_zip64_and_streaming_descriptor_salvage() -> Result<()> {
    for zip64 in [false, true] {
        for streaming in [false, true] {
            let dir = tempfile::tempdir()?;
            let archive = dir.path().join("download.zip");
            if streaming {
                let mut zip = zip::ZipWriter::new_stream(fs::File::create(&archive)?);
                for (name, bytes) in ITEMS {
                    zip.start_file(
                        *name,
                        zip::write::SimpleFileOptions::default()
                            .large_file(zip64)
                            .compression_method(zip::CompressionMethod::Deflated),
                    )?;
                    zip.write_all(bytes)?;
                }
                zip.finish()?;
            } else {
                arcsafe_testsupport::zip(&archive, ITEMS, true, zip64, None)?;
            }
            let offsets = positions(&archive)?;
            let mut bytes = fs::read(&archive)?;
            bytes.truncate(offsets[2].0 + offsets[2].1 / 2);
            fs::write(&archive, &bytes)?;
            let preview = scan_salvage(&archive)?;
            assert!(!preview.report().inventory_complete);
            assert_eq!(
                preview.report().recoverable_count(),
                2,
                "{zip64}/{streaming}: {:?}",
                preview.report()
            );
            assert_eq!(preview.report().entries[2].state, SalvageState::Missing);
            let out = dir.path().join("out");
            assert!(salvage(&preview, &out, false).is_err());
            let report = salvage(&preview, &out, true)?;
            assert!(report.error.is_none());
            for (name, data) in &ITEMS[..2] {
                assert_eq!(fs::read(out.join(name))?, *data);
            }
            assert!(!out.join("last.txt").exists());
            assert_eq!(fs::read(&archive)?, bytes);
        }
    }
    Ok(())
}

fn local_stored(out: &mut Vec<u8>, name: &str, bytes: &[u8]) {
    out.extend(b"PK\x03\x04");
    for n in [20u16, 0, 0, 0, 0] {
        out.extend(n.to_le_bytes());
    }
    out.extend(crc32fast::hash(bytes).to_le_bytes());
    out.extend((bytes.len() as u32).to_le_bytes());
    out.extend((bytes.len() as u32).to_le_bytes());
    out.extend((name.len() as u16).to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out.extend(name.as_bytes());
    out.extend(bytes);
}

#[test]
fn unsafe_duplicate_paths_and_stale_review_are_refused() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let archive = dir.path().join("local-only.zip");
    let mut bytes = Vec::new();
    for name in [
        "../escape.txt",
        "same.txt",
        "same.txt",
        "Parent",
        "parent/child.txt",
        "ok.txt",
    ] {
        local_stored(&mut bytes, name, b"payload");
    }
    fs::write(&archive, &bytes)?;
    let preview = scan_salvage(&archive)?;
    assert_eq!(
        preview.report().recoverable_count(),
        1,
        "{:?}",
        preview.report()
    );
    assert_eq!(
        preview
            .report()
            .entries
            .iter()
            .filter(|e| e.state == SalvageState::Unsafe)
            .count(),
        5
    );
    let out = dir.path().join("out");
    fs::OpenOptions::new()
        .append(true)
        .open(&archive)?
        .write_all(b"changed")?;
    assert!(salvage(&preview, &out, true).is_err());
    assert!(!out.exists());
    fs::write(&archive, &bytes)?;
    let preview = scan_salvage(&archive)?;
    salvage(&preview, &out, true)?;
    assert_eq!(fs::read(out.join("ok.txt"))?, b"payload");
    assert!(!dir.path().join("escape.txt").exists());
    assert!(!out.join("same.txt").exists());
    assert!(!out.join("Parent").exists());
    assert_eq!(fs::read(&archive)?, bytes);
    Ok(())
}

#[test]
fn central_directory_recovers_after_corrupted_local_header() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let archive = dir.path().join("damaged-header.zip");
    arcsafe_testsupport::zip(&archive, ITEMS, false, false, None)?;
    let mut bytes = fs::read(&archive)?;
    bytes[0] ^= 0xff;
    fs::write(&archive, &bytes)?;
    let preview = scan_salvage(&archive)?;
    assert_eq!(preview.report().entries[0].state, SalvageState::Corrupt);
    assert_eq!(preview.report().recoverable_count(), 2);
    let output = dir.path().join("out");
    salvage(&preview, &output, true)?;
    assert_eq!(fs::read(output.join("last.txt"))?, ITEMS[2].1);
    assert_eq!(fs::read(&archive)?, bytes);
    Ok(())
}

#[test]
fn local_crc_failure_can_be_skipped_and_unknown_tail_is_reported() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let archive = dir.path().join("download.zip.crdownload");
    let mut bytes = Vec::new();
    local_stored(&mut bytes, "bad.txt", b"bad data");
    bytes[30 + "bad.txt".len()] ^= 1;
    local_stored(&mut bytes, "good.txt", b"good data");
    bytes.extend(b"PK\x03\x04");
    fs::write(&archive, &bytes)?;
    let preview = scan_salvage(&archive)?;
    assert!(!preview.report().inventory_complete);
    assert_eq!(preview.report().entries[0].state, SalvageState::Corrupt);
    assert_eq!(preview.report().recoverable_count(), 1);
    let out = dir.path().join("out");
    let report = salvage(&preview, &out, true)?;
    assert!(report.error.is_none());
    assert_eq!(fs::read(out.join("good.txt"))?, b"good data");
    assert!(!out.join("bad.txt").exists());
    assert_eq!(fs::read(archive)?, bytes);
    Ok(())
}

#[test]
fn encrypted_and_symlink_members_are_not_published() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let archive = dir.path().join("mixed.zip");
    let mut zip = zip::ZipWriter::new(fs::File::create(&archive)?);
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    zip.add_symlink("link", "../outside", options)?;
    zip.start_file(
        "secret.txt",
        options.with_aes_encryption(zip::AesMode::Aes256, "test-password"),
    )?;
    zip.write_all(b"secret")?;
    zip.start_file("good.txt", options)?;
    zip.write_all(b"good")?;
    zip.finish()?;
    let before = fs::read(&archive)?;
    let preview = scan_salvage(&archive)?;
    assert!(preview.report().inventory_complete);
    assert_eq!(preview.report().entries[0].state, SalvageState::Unsafe);
    assert_eq!(preview.report().entries[1].state, SalvageState::Unsupported);
    assert_eq!(preview.report().recoverable_count(), 1);
    let out = dir.path().join("out");
    salvage(&preview, &out, true)?;
    assert_eq!(fs::read(out.join("good.txt"))?, b"good");
    assert!(!out.join("link").exists() && !out.join("secret.txt").exists());
    assert_eq!(fs::read(archive)?, before);
    Ok(())
}
