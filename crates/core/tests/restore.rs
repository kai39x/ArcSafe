#![cfg(any(target_os = "linux", all(windows, feature = "windows-ntfs")))]

use anyhow::{Context, Result, ensure};
use arcsafe_core::{
    Boundary, Mode, Request, extract_checked_with_checkpoints, plan, restore, resume,
};
use std::{
    fs,
    io::{Read, Write},
    path::Path,
};

fn request(root: &Path, name: &str) -> Request {
    Request {
        archive: root.join(name),
        output: root.join("out"),
        journal: Some(root.join("journal")),
        mode: Mode::MaxSpace,
    }
}

fn cut_once(req: &Request) -> Result<()> {
    let preflight = plan(req)?;
    assert!(preflight.can_start(), "{:?}", preflight.refusal);
    let error = extract_checked_with_checkpoints(
        req,
        &preflight,
        true,
        None,
        |_| Ok(()),
        |at| {
            ensure!(at != Boundary::CutRecorded, "stop after first cut");
            Ok(())
        },
    )
    .unwrap_err();
    assert!(format!("{error:#}").contains("stop after first cut"));
    Ok(())
}

#[test]
fn native_zip_rebuilds_index_and_preserves_packed_bytes() -> Result<()> {
    const NAME: &str = "\u{645}\u{62c}\u{644}\u{62f}/\u{65e5}\u{672c}\u{8a9e}.txt";
    let methods = [
        zip::CompressionMethod::Stored,
        zip::CompressionMethod::Deflated,
        #[cfg(windows)]
        zip::CompressionMethod::Bzip2,
        #[cfg(windows)]
        zip::CompressionMethod::Zstd,
        #[cfg(windows)]
        zip::CompressionMethod::Xz,
    ];
    let data = "Original compressed data with repeated words. "
        .repeat(4096)
        .into_bytes();
    for method in methods {
        for zip64 in [false, true] {
            let dir = tempfile::tempdir()?;
            let req = request(dir.path(), "sample.zip");
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(method)
                .large_file(zip64);
            // A streaming writer exercises local headers with bit 3 and data descriptors.
            let mut writer = zip::ZipWriter::new_stream(fs::File::create(&req.archive)?);
            writer.start_file(NAME, options)?;
            writer.write_all(&data)?;
            writer.start_file("second.bin", options)?;
            writer.write_all(b"second")?;
            writer.finish()?;
            let original = fs::read(&req.archive)?;
            let mut archive = zip::ZipArchive::new(fs::File::open(&req.archive)?)?;
            let (offset, size) = {
                let item = archive.by_index_raw(0)?;
                (
                    item.data_start().context("Missing data offset")? as usize,
                    item.compressed_size() as usize,
                )
            };
            drop(archive);
            cut_once(&req)?;
            let source = fs::read(&req.archive)?;
            let journal = req.journal.as_ref().unwrap();
            let journal_before = fs::read(journal)?;
            let restored = dir.path().join(if zip64 {
                "remaining.zip64"
            } else {
                "remaining.zip"
            });
            assert_eq!(restore(journal, &restored)?, 1);
            let bytes = fs::read(&restored)?;
            let mut parsed = zip::ZipArchive::new(fs::File::open(&restored)?)?;
            assert_eq!(parsed.len(), 1);
            let mut item = parsed.by_name(NAME)?;
            assert_eq!(item.compression(), method);
            let new_offset = item.data_start().context("Missing data offset")? as usize;
            assert_eq!(item.compressed_size(), size as u64);
            assert_eq!(
                bytes[new_offset..new_offset + size],
                original[offset..offset + size]
            );
            let mut unpacked = Vec::new();
            item.read_to_end(&mut unpacked)?;
            assert_eq!(unpacked, data);
            assert_eq!(bytes.windows(4).any(|w| w == b"PK\x06\x06"), zip64);
            assert!(restore(journal, &restored).is_err());
            assert_eq!(fs::read(&req.archive)?, source);
            assert_eq!(fs::read(journal)?, journal_before);
            // A damaged retained range must fail before publishing a new file.
            let mut damaged = source.clone();
            damaged[offset] ^= 0xff;
            fs::write(&req.archive, &damaged)?;
            let rejected = dir.path().join("rejected.zip");
            assert!(restore(journal, &rejected).is_err() && !rejected.exists());
            assert_eq!(fs::read(&req.archive)?, damaged);
            assert_eq!(fs::read(journal)?, journal_before);
            fs::write(&req.archive, &source)?;
            resume(journal, true, None, |_| Ok(()))?;
            assert_eq!(fs::read(req.output.join(NAME))?, data);
        }
    }
    Ok(())
}

#[cfg(all(windows, feature = "windows-ntfs-tar"))]
#[test]
fn native_tar_and_ar_restore_retained_prefix() -> Result<()> {
    let members = [
        ("first.txt", b"first".as_slice()),
        ("second.txt", b"second".as_slice()),
    ];
    for extension in ["tar", "ar", "a"] {
        let dir = tempfile::tempdir()?;
        let req = request(dir.path(), &format!("sample.{extension}"));
        if extension == "tar" {
            arcsafe_testsupport::tar(&req.archive, &members)?;
        } else {
            let mut archive = b"!<arch>\n".to_vec();
            for (name, data) in members {
                let name = format!("{name}/");
                writeln!(
                    &mut archive,
                    "{name:<16}{:<12}{:<6}{:<6}{:<8}{:<10}`",
                    0,
                    0,
                    0,
                    0o644,
                    data.len()
                )?;
                archive.extend(data);
                if data.len() % 2 != 0 {
                    archive.push(b'\n');
                }
            }
            fs::write(&req.archive, archive)?;
        }
        cut_once(&req)?;
        let prefix = fs::read(&req.archive)?;
        let journal = req.journal.as_ref().unwrap();
        let restored = dir.path().join(format!("remaining.{extension}"));
        let stored_journal = fs::read(journal)?;
        assert_eq!(restore(journal, &restored)?, 1);
        let bytes = fs::read(&restored)?;
        assert!(bytes.starts_with(&prefix));
        assert_eq!(
            bytes.len(),
            prefix.len() + if extension == "tar" { 1024 } else { 0 }
        );
        assert_eq!(fs::read(&req.archive)?, prefix);
        assert_eq!(fs::read(journal)?, stored_journal);
        resume(journal, true, None, |_| Ok(()))?;
        assert_eq!(fs::read(req.output.join("first.txt"))?, b"first");
    }
    Ok(())
}
