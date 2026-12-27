use anyhow::Result;
use arcsafe_core::{Mode, PackFormat, PackProgress, PackRequest, Request, pack, verify_integrity};
use std::{fs, path::Path};

#[test]
fn pack_round_trips_zip_and_seven_zip_with_numbered_encrypted_parts() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let source = root.join("ملفات");
    fs::create_dir_all(source.join("empty"))?;
    let payload = (0..150_000)
        .map(|index| (index % 251) as u8)
        .collect::<Vec<_>>();
    fs::write(source.join("日本語.bin"), &payload)?;
    fs::write(source.join("zero"), [])?;
    fs::write(root.join("note.txt"), b"note")?;
    let password = "ArcSafe example اختبار".as_bytes();
    for format in [PackFormat::Zip, PackFormat::SevenZip] {
        for level in [0, 9] {
            let split = level == 0;
            let request = PackRequest {
                sources: vec![source.clone(), root.join("note.txt")],
                output: root.join(format!("packed-{level}.{}", format.extension())),
                format,
                level,
                part_bytes: split.then_some(64 * 1024),
            };
            let report = pack(&request, split.then_some(password), |_| {})?;
            assert_eq!(report.members, 5);
            if split {
                assert_eq!(report.volumes, 3);
                assert_eq!(fs::metadata(&report.first_volume)?.len(), 64 * 1024);
                assert!(!request.output.exists());
                assert!(verify_integrity(&report.first_volume, Some(b"wrong password")).is_err());
            } else {
                assert_eq!(report.volumes, 1);
                assert!(report.archive_bytes < 10_000);
            }
            let archive = report.first_volume.canonicalize()?;
            let output = root.join(format!("out-{level}-{}", format.extension()));
            let extract = Request {
                archive,
                output: output.clone(),
                mode: Mode::Safe,
                journal: None,
            };
            arcsafe_core::extract(&extract, false, split.then_some(password), |_| Ok(()))?;
            assert_eq!(fs::read(output.join("ملفات/日本語.bin"))?, payload);
            assert_eq!(fs::read(output.join("ملفات/zero"))?, b"");
            assert!(output.join("ملفات/empty").is_dir());
            assert_eq!(fs::read(output.join("note.txt"))?, b"note");
        }
    }
    assert_eq!(fs::read(source.join("日本語.bin"))?, payload);
    Ok(())
}

#[test]
fn pack_conflicts_and_concurrent_publication_preserve_existing_names() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let source = root.join("source");
    fs::create_dir(&source)?;
    fs::write(source.join("input"), b"contents")?;
    let mut request = PackRequest {
        sources: vec![source.clone()],
        output: source.join("nested.zip"),
        format: PackFormat::Zip,
        level: 0,
        part_bytes: None,
    };
    assert!(pack(&request, None, |_| {}).is_err());
    assert!(!request.output.exists());
    request.output = root.join("pack.zip");
    assert!(
        pack(&request, None, |event| {
            if matches!(event, PackProgress::Verifying) {
                fs::write(&request.output, b"competing file").unwrap();
            }
        })
        .is_err()
    );
    assert_eq!(fs::read(&request.output)?, b"competing file");

    request.part_bytes = Some(64 * 1024);
    let destination = root.join("pack.zip.parts");
    assert!(
        pack(&request, None, |event| {
            if matches!(event, PackProgress::Verifying) {
                fs::create_dir(&destination).unwrap();
            }
        })
        .is_err()
    );
    assert_eq!(fs::read_dir(destination)?.count(), 0);
    assert_eq!(fs::read(source.join("input"))?, b"contents");
    assert!(fs::read_dir(root)?.all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".arcsafe-pack-")
    }));
    Ok(())
}

#[test]
fn pack_rejects_duplicate_member_names_before_writing() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    for directory in ["one", "two"] {
        fs::create_dir(root.join(directory))?;
        fs::write(root.join(directory).join("file"), directory)?;
    }
    let request = PackRequest {
        sources: ["one/file", "two/file"]
            .map(|name| root.join(name))
            .to_vec(),
        output: root.join("duplicate.zip"),
        format: PackFormat::Zip,
        level: 5,
        part_bytes: None,
    };
    assert!(pack(&request, None, |_| {}).is_err());
    assert!(!Path::exists(&request.output));
    Ok(())
}
