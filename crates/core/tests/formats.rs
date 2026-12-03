use anyhow::Result;
use arcsafe_core::{Format, Mode, Request, extract, inspect, plan};
use arcsafe_testsupport as fixture;
use std::{fs, path::Path};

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
    }
    Ok(())
}

#[test]
fn rar_is_safe_only() -> Result<()> {
    let base = tempfile::tempdir()?;
    let req = request(base.path(), "data.bin", Mode::Safe);
    fixture::rar(&req.archive, "hello.txt", b"hello")?;
    let inspection = inspect(&req.archive)?;
    assert_eq!(inspection.format, Format::Rar);
    assert!(inspection.max_refusal.unwrap().contains("RAR"));
    let original = fs::read(&req.archive)?;
    extract(&req, false, None, |_| Ok(()))?;
    assert_eq!(fs::read(req.output.join("hello.txt"))?, b"hello");
    assert_eq!(fs::read(req.archive)?, original);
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
