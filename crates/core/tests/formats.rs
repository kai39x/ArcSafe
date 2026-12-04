use anyhow::Result;
use arcsafe_core::{Format, Mode, Request, extract, inspect, plan, plan_selected, preview};
use arcsafe_core::{IntegrityReport, check_integrity};
use arcsafe_testsupport as fixture;
use std::{fs, path::Path, sync::Arc};

const ITEMS: &[(&str, &[u8])] = &[("hello.txt", b"hello"), ("nested/world.txt", b"world")];

fn request(base: &Path, name: &str, mode: Mode) -> Request {
    Request {
        archive: base.join(name),
        output: base.join(format!("{name}.{mode}.out")),
        journal: None,
        mode,
    }
}

fn check_output(req: &Request) -> Result<()> {
    for &(path, bytes) in ITEMS {
        assert_eq!(fs::read(req.output.join(path))?, bytes);
    }
    Ok(())
}

#[test]
fn safe_streams_preserve_source() -> Result<()> {
    let base = tempfile::tempdir()?;
    let tar = base.path().join("plain.payload");
    fixture::tar(&tar, ITEMS)?;
    fixture::gzip(&tar, &base.path().join("gzip.payload"))?;
    fixture::xz(&tar, &base.path().join("xz.payload"))?;
    fixture::bzip2(&tar, &base.path().join("bzip2.payload"))?;
    fixture::zstd(&tar, &base.path().join("zstd.payload"))?;
    fixture::zip(&base.path().join("zip.payload"), ITEMS, true, false, None)?;
    fixture::seven_zip(&base.path().join("solid.payload"), ITEMS, true)?;
    fixture::seven_zip(&base.path().join("independent.payload"), ITEMS, false)?;
    for (name, format) in [
        ("plain.payload", Format::Tar),
        ("gzip.payload", Format::TarGzip),
        ("xz.payload", Format::TarXz),
        ("zstd.payload", Format::TarZstd),
        ("bzip2.payload", Format::TarBzip2),
        ("zip.payload", Format::Zip),
        ("solid.payload", Format::SevenZip),
        ("independent.payload", Format::SevenZip),
    ] {
        let req = request(base.path(), name, Mode::Safe);
        let original = fs::read(&req.archive)?;
        assert_eq!(inspect(&req.archive)?.format, format, "{name}");
        assert!(plan(&req)?.refusal.is_none(), "{name}");
        extract(&req, false, None, |_| Ok(()))?;
        assert_eq!(fs::read(&req.archive)?, original, "{name}");
        check_output(&req)?;
        check_selected(req, &original)?;
    }
    Ok(())
}

#[test]
fn rar_is_safe_only() -> Result<()> {
    let base = tempfile::tempdir()?;
    let req = request(base.path(), "data.bin", Mode::Safe);
    let mut rar = rars::Builder::new(rars::ArchiveVersion::Rar40).store(true);
    for &(name, bytes) in ITEMS {
        rar.add_bytes(name.as_bytes().to_vec(), bytes.to_vec(), None, None)?;
    }
    rar.write_to_path(&req.archive, None)?;
    let inspection = inspect(&req.archive)?;
    assert_eq!(inspection.format, Format::Rar);
    assert!(inspection.max_refusal.unwrap().contains("RAR"));
    let original = fs::read(&req.archive)?;
    extract(&req, false, None, |_| Ok(()))?;
    assert_eq!(fs::read(req.output.join("hello.txt"))?, b"hello");
    assert_eq!(fs::read(&req.archive)?, original);
    check_selected(req, &original)
}

fn check_selected(mut req: Request, original: &[u8]) -> Result<()> {
    req.output.set_extension("selected");
    let inventory = Arc::new(preview(&req.archive)?);
    let selected = inventory.select_paths(&["nested/".into(), "nested/world.txt".into()])?;
    assert_eq!(selected.len(), 1);
    assert!(inventory.select_paths(&["hello.txt/".into()]).is_err());
    assert!(inventory.select_paths(&["missing".into()]).is_err());
    let report = plan_selected(&req, inventory, selected)?;
    assert_eq!(report.output_bytes, 5);
    arcsafe_core::extract_checked(&req, &report, false, None, |_| Ok(()))?;
    assert!(!req.output.join("hello.txt").exists());
    assert_eq!(fs::read(req.output.join("nested/world.txt"))?, b"world");
    assert_eq!(fs::read(&req.archive)?, original);
    Ok(())
}

#[test]
fn encrypted_zip_and_password_retry() -> Result<()> {
    let base = tempfile::tempdir()?;
    let req = request(base.path(), "encrypted.zip", Mode::Safe);
    fixture::zip(&req.archive, ITEMS, true, false, Some("test-secret"))?;
    let inspection = inspect(&req.archive)?;
    assert_eq!(inspection.encrypted, Some(true));
    assert!(inspection.max_refusal.unwrap().contains("Encrypted ZIP"));
    assert!(extract(&req, false, None, |_| Ok(())).is_err());
    assert!(!req.output.exists());
    assert!(extract(&req, false, Some(b"wrong"), |_| Ok(())).is_err());
    assert!(!req.output.join("hello.txt").exists());
    let journal = arcsafe_core::journal_path(&req)?;
    arcsafe_core::resume(&journal, false, Some(b"test-secret"), |_| Ok(()))?;
    check_output(&req)?;
    Ok(())
}

#[test]
fn integrity_check_distinguishes_damage_from_unverified_and_only_reads() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let good = temp.path().join("سليم.zip");
    let bad = temp.path().join("تالف.zip");
    let protected = temp.path().join("encrypted.zip");
    let tar = temp.path().join("sample.tar");
    let gzip = temp.path().join("sample.tar.gz");
    let rar = temp.path().join("sample.rar");
    fixture::zip(&good, ITEMS, false, true, None)?;
    let original = fs::read(&good)?;
    let mut damaged = original.clone();
    let payload = inspect(&good)?.entries[0].extent.clone().unwrap();
    damaged[usize::try_from(payload.data)?] ^= 1;
    fs::write(&bad, &damaged)?;
    fixture::zip(&protected, ITEMS, false, false, Some("sample-password"))?;
    fixture::tar(&tar, ITEMS)?;
    fixture::gzip(&tar, &gzip)?;
    fixture::rar(&rar, "file", b"payload")?;
    assert_eq!(
        check_integrity(&good, None),
        IntegrityReport::Healthy { entries: 2 }
    );
    assert!(
        matches!(check_integrity(&bad, None), IntegrityReport::Corrupt { reason } if reason.contains("hello.txt") && reason.to_lowercase().contains("checksum"))
    );
    assert!(matches!(
        check_integrity(&protected, None),
        IntegrityReport::Unverified { .. }
    ));
    assert!(matches!(
        check_integrity(&protected, Some(b"wrong")),
        IntegrityReport::Unverified { .. }
    ));
    assert_eq!(
        check_integrity(&protected, Some(b"sample-password")),
        IntegrityReport::Healthy { entries: 2 }
    );
    assert!(matches!(
        check_integrity(&tar, None),
        IntegrityReport::Unverified { .. }
    ));
    assert_eq!(
        check_integrity(&gzip, None),
        IntegrityReport::Healthy { entries: 2 }
    );
    assert_eq!(
        check_integrity(&rar, None),
        IntegrityReport::Healthy { entries: 1 }
    );
    assert!(matches!(
        check_integrity(&temp.path().join("missing.zip"), None),
        IntegrityReport::Unverified { .. }
    ));
    assert_eq!(fs::read(&good)?, original);
    assert_eq!(fs::read(&bad)?, damaged);
    assert_eq!(fs::read_dir(temp.path())?.count(), 6);
    Ok(())
}

#[test]
fn selective_zip_resumes_only_the_reviewed_entries() -> Result<()> {
    let base = tempfile::tempdir()?;
    let req = request(base.path(), "sample.zip", Mode::Safe);
    let items: &[(&str, &[u8])] = &[
        ("skip.txt", b"unselected"),
        ("ملفات/", b""),
        ("ملفات/one.txt", b"first"),
        ("ملفات/nested/two.txt", b"second"),
        ("standalone.txt", b"picked"),
        ("empty/", b""),
        ("leave-empty/", b""),
    ];
    fixture::zip(&req.archive, items, true, false, None)?;
    let original = fs::read(&req.archive)?;
    let inventory = std::sync::Arc::new(preview(&req.archive)?);
    let selected = inventory
        .entries()
        .iter()
        .filter(|e| !matches!(e.path.as_str(), "skip.txt" | "leave-empty"))
        .map(|e| e.ordinal)
        .collect();
    let report = plan_selected(&req, inventory.clone(), selected)?;
    assert!(report.refusal.is_none());
    assert!(report.is_selective());
    assert_eq!(report.entry_count(), 5);
    assert_eq!(report.output_bytes, 17);
    let max = Request {
        mode: Mode::MaxSpace,
        ..req.clone()
    };
    assert!(plan_selected(&max, inventory, [2, 3].into()).is_err());
    let stopped = arcsafe_core::extract_checked(&req, &report, false, None, |event| {
        if let arcsafe_core::Event::Published(name) = event
            && name == "ملفات/one.txt"
        {
            anyhow::bail!("stop after one file");
        }
        Ok(())
    });
    assert!(format!("{:#}", stopped.unwrap_err()).contains("stop after one file"));
    let journal = arcsafe_core::journal_path(&req)?;
    let status = arcsafe_core::journal_status(&journal)?;
    assert_eq!((status.completed, status.total, status.done), (2, 5, false));
    assert!(fs::read(&journal)?.starts_with(b"ARCSAFE\x02\n"));
    arcsafe_core::resume_checked(&journal, &status, false, None, |_| Ok(()))?;
    let status = arcsafe_core::journal_status(&journal)?;
    assert_eq!((status.completed, status.total, status.done), (5, 5, true));
    for &(name, payload) in &items[2..5] {
        assert_eq!(fs::read(req.output.join(name))?, payload);
    }
    assert!(req.output.join("empty").is_dir());
    assert!(!req.output.join("leave-empty").exists());
    assert!(!req.output.join("skip.txt").exists());
    assert_eq!(fs::read(&req.archive)?, original);
    Ok(())
}

#[test]
fn selective_extraction_handles_stream_dependencies_and_rejects_stale_preview() -> Result<()> {
    let base = tempfile::tempdir()?;
    let tar = base.path().join("sample.tar");
    fixture::tar(&tar, ITEMS)?;
    fixture::gzip(&tar, &base.path().join("sample.tar.gz"))?;
    fixture::seven_zip(&base.path().join("sample.7z"), ITEMS, true)?;
    for name in ["sample.tar.gz", "sample.7z"] {
        let req = request(base.path(), name, Mode::Safe);
        let inventory = std::sync::Arc::new(preview(&req.archive)?);
        let wanted = inventory
            .entries()
            .iter()
            .find(|entry| entry.path == ITEMS[1].0)
            .unwrap()
            .ordinal;
        let report = plan_selected(&req, inventory, [wanted].into())?;
        arcsafe_core::extract_checked(&req, &report, false, None, |_| Ok(()))?;
        assert_eq!(fs::read(req.output.join(ITEMS[1].0))?, ITEMS[1].1);
        assert!(!req.output.join(ITEMS[0].0).exists());
    }
    let req = request(base.path(), "changed.zip", Mode::Safe);
    fixture::zip(&req.archive, ITEMS, true, false, None)?;
    let inventory = std::sync::Arc::new(preview(&req.archive)?);
    assert!(plan_selected(&req, inventory.clone(), Default::default()).is_err());
    fixture::zip(
        &req.archive,
        &[("different.txt", b"replacement")],
        true,
        false,
        None,
    )?;
    assert!(
        plan_selected(&req, inventory, [0].into())
            .unwrap_err()
            .to_string()
            .contains("changed since preview")
    );
    assert!(!req.output.exists());
    assert!(!arcsafe_core::journal_path(&req)?.exists());
    Ok(())
}

#[test]
fn refusal_reasons_and_split_signature() -> Result<()> {
    let base = tempfile::tempdir()?;
    let single = base.path().join("plain.tar");
    fixture::tar(&single, ITEMS)?;
    let req = request(base.path(), "compressed.tar.gz", Mode::MaxSpace);
    fixture::gzip(&single, &req.archive)?;
    assert!(plan(&req)?.refusal.unwrap().contains("single stream"));
    let req = request(base.path(), "solid.7z", Mode::MaxSpace);
    fixture::seven_zip(&req.archive, ITEMS, true)?;
    assert_eq!(inspect(&req.archive)?.solid, Some(true));
    assert!(plan(&req)?.refusal.unwrap().contains("Solid"));
    let req = request(base.path(), "split.zip", Mode::MaxSpace);
    fixture::zip(&req.archive, ITEMS, false, false, None)?;
    fixture::mark_zip_split(&req.archive)?;
    assert!(inspect(&req.archive)?.split);
    assert!(plan(&req)?.refusal.unwrap().contains("multiple volumes"));
    let req = request(base.path(), "forged.zip", Mode::Safe);
    fs::write(&req.archive, b"nonsense")?;
    assert!(
        inspect(&req.archive)
            .unwrap_err()
            .to_string()
            .contains("Unrecognized")
    );
    Ok(())
}

#[test]
fn unsafe_paths_and_space_checked_before_start() -> Result<()> {
    let base = tempfile::tempdir()?;
    for bad in ["../outside.txt", "NUL.txt", "a:b", "a/../../b"] {
        let req = request(base.path(), "bad.zip", Mode::Safe);
        fixture::zip(&req.archive, &[(bad, b"test")], false, false, None)?;
        assert!(plan(&req)?.refusal.is_some(), "{bad}");
        assert!(extract(&req, false, None, |_| Ok(())).is_err());
        assert!(!req.output.exists());
    }
    let req = request(base.path(), "space.zip", Mode::Safe);
    fixture::zip(&req.archive, ITEMS, true, true, None)?;
    let mut bytes = fs::read(&req.archive)?;
    let central = bytes.windows(4).position(|b| b == b"PK\x01\x02").unwrap();
    // Advertise a very large output by changing the ZIP64 size in both index and local record.
    let local_name = u16::from_le_bytes([bytes[26], bytes[27]]) as usize;
    bytes[30 + local_name + 4..30 + local_name + 12].copy_from_slice(&(1u64 << 63).to_le_bytes());
    let central_name = u16::from_le_bytes([bytes[central + 28], bytes[central + 29]]) as usize;
    if bytes[central + 46 + central_name..central + 48 + central_name] == [1, 0] {
        bytes[central + 50 + central_name..central + 58 + central_name]
            .copy_from_slice(&(1u64 << 63).to_le_bytes());
        fs::write(&req.archive, bytes)?;
        assert!(
            plan(&req)?
                .refusal
                .unwrap()
                .contains("Insufficient free space")
        );
        assert!(extract(&req, false, None, |_| Ok(())).is_err());
        assert!(!req.output.exists());
    } else {
        anyhow::bail!("Fixture did not generate a ZIP64 central size");
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn max_space_multiple_formats_release_the_allocated_source() -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let base = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
    for name in ["zip64.zip", "plain.tar", "independent.7z"] {
        let req = request(base.path(), name, Mode::MaxSpace);
        match name {
            "zip64.zip" => fixture::zip(&req.archive, ITEMS, true, true, None)?,
            "plain.tar" => fixture::tar(&req.archive, ITEMS)?,
            _ => fixture::seven_zip(&req.archive, ITEMS, false)?,
        }
        let before = fs::metadata(&req.archive)?;
        let report = plan(&req)?;
        assert!(report.refusal.is_none(), "{name}: {:?}", report.refusal);
        assert!(extract(&req, false, None, |_| Ok(())).is_err());
        assert_eq!(fs::metadata(&req.archive)?.len(), before.len());
        assert!(!req.output.exists());
        let mut released = 0;
        extract(&req, true, None, |event| {
            if let arcsafe_core::Event::Released { total, .. } = event {
                released = total;
            }
            Ok(())
        })?;
        check_output(&req)?;
        let after = fs::metadata(&req.archive)?;
        if name.ends_with(".7z") {
            assert_eq!(after.len(), 32);
        } else {
            assert_eq!(after.len(), 0);
            assert!(before.blocks() > after.blocks());
        }
        assert_eq!(released, before.len() - after.len());
    }
    Ok(())
}
