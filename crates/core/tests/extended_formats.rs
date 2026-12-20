use anyhow::Result;
use arcsafe_core::{Mode, Request, extract_checked, journal_status, plan, resume};
use std::{fs, io::Write, path::Path};

const ITEMS: &[(&str, &[u8])] = &[("日本語.txt", b"Japanese"), ("中文.txt", b"Chinese")];

fn request(root: &Path, name: &str, mode: Mode) -> Request {
    Request {
        archive: root.join(name),
        output: root.join(format!("{name}.out")),
        journal: None,
        mode,
    }
}

fn check_safe(req: &Request, items: &[(&str, &[u8])]) -> Result<()> {
    let original = fs::read(&req.archive)?;
    let report = plan(req)?;
    assert!(report.refusal.is_none(), "{:?}", report.refusal);
    assert!(
        extract_checked(req, &report, false, None, |event| {
            if matches!(event, arcsafe_core::Event::Published(_)) {
                anyhow::bail!("stop after publication");
            }
            Ok(())
        })
        .is_err()
    );
    assert_eq!(journal_status(&report.journal)?.completed, 1);
    resume(&report.journal, false, None, |_| Ok(()))?;
    assert!(journal_status(&report.journal)?.done);
    for &(name, data) in items {
        assert_eq!(fs::read(req.output.join(name))?, data);
    }
    assert_eq!(fs::read(&req.archive)?, original);
    Ok(())
}

fn zip_with_codec(
    path: &Path,
    items: &[(&str, &[u8])],
    codec: zip::CompressionMethod,
) -> Result<()> {
    let mut zip = zip::ZipWriter::new(fs::File::create(path)?);
    for &(name, data) in items {
        zip.start_file(
            name,
            zip::write::SimpleFileOptions::default().compression_method(codec),
        )?;
        zip.write_all(data)?;
    }
    zip.finish()?.sync_all()?;
    Ok(())
}

#[test]
fn new_zip_and_seven_zip_codecs_preserve_unicode_payloads_and_resume() -> Result<()> {
    let root = tempfile::tempdir()?;
    for (name, codec) in [
        ("ppmd.zip", zip::CompressionMethod::Ppmd),
        ("xz.zip", zip::CompressionMethod::Xz),
    ] {
        let req = request(root.path(), name, Mode::Safe);
        zip_with_codec(&req.archive, ITEMS, codec)?;
        check_safe(&req, ITEMS)?;
    }
    for codec in ["ppmd", "lz4", "brotli"] {
        let req = request(root.path(), &format!("{codec}.7z"), Mode::Safe);
        arcsafe_testsupport::seven_zip_codec(&req.archive, ITEMS, codec)?;
        check_safe(&req, ITEMS)?;
        let max_request = Request {
            output: root.path().join(format!("{codec}-max")),
            mode: Mode::MaxSpace,
            ..req
        };
        assert!(plan(&max_request)?.refusal.is_some());
    }
    Ok(())
}

#[cfg(windows)]
#[test]
fn ntfs_long_unicode_component() -> Result<()> {
    let root = tempfile::tempdir()?;
    let req = request(root.path(), "long-unicode.zip", Mode::Safe);
    let name = format!("{}.txt", "日本語".repeat(40));
    let items = [(name.as_str(), b"long Unicode name".as_slice()), ITEMS[1]];
    zip_with_codec(&req.archive, &items, zip::CompressionMethod::Stored)?;
    check_safe(&req, &items)
}

#[cfg(all(windows, feature = "windows-ntfs"))]
#[test]
fn xz_zip_ntfs_tail_release_and_resume() -> Result<()> {
    let root = tempfile::tempdir()?;
    let req = request(root.path(), "xz-max.zip", Mode::MaxSpace);
    let mut state = 123456789u64;
    let data: Vec<u8> = (0..2 * 1024 * 1024)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as u8
        })
        .collect();
    let items = [
        ("first.bin", data.as_slice()),
        ("second.bin", data.as_slice()),
    ];
    zip_with_codec(&req.archive, &items, zip::CompressionMethod::Xz)?;
    let original = fs::read(&req.archive)?;
    let report = plan(&req)?;
    assert!(report.refusal.is_none(), "{:?}", report.refusal);
    assert!(
        extract_checked(&req, &report, true, None, |event| {
            if matches!(event, arcsafe_core::Event::Released { .. }) {
                anyhow::bail!("stop after first release");
            }
            Ok(())
        })
        .is_err()
    );
    let status = journal_status(&report.journal)?;
    assert_eq!(status.completed, 1);
    assert!(status.recorded_allocated_release.is_some_and(|n| n > 0));
    let retained = fs::read(&req.archive)?;
    assert!(retained.len() < original.len());
    assert_eq!(retained, original[..retained.len()]);
    assert_eq!(fs::read(req.output.join("second.bin"))?, data);
    resume(&report.journal, true, None, |_| Ok(()))?;
    assert!(journal_status(&report.journal)?.done);
    for (name, _) in items {
        assert_eq!(fs::read(req.output.join(name))?, data);
    }
    Ok(())
}
