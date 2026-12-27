use anyhow::Result;
use arcsafe_core::manager::{self, EditRequest, Kind, Sort};
use std::{
    fs,
    io::{Cursor, Read, Write},
    time::{Duration, UNIX_EPOCH},
};
use zip::{ZipArchive, ZipWriter, write::FullFileOptions};

#[test]
fn edit_zip_verifies_retained_data_and_metadata_and_preserves_original() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let source = temp.path().join("source.zip");
    let mut zip = ZipWriter::new(fs::File::create(&source)?);
    zip.set_comment("archive comment")?;
    let date = zip::DateTime::from_date_and_time(2024, 8, 9, 10, 11, 12)?;
    let mut options = FullFileOptions::default()
        .last_modified_time(date)
        .system(zip::System::Unix)
        .unix_permissions(0o640)
        .with_file_comment("member comment")
        .large_file(true);
    options.add_extra_field(0xabcd, Box::from(*b"metadata"), false)?;
    zip.start_file("keep.txt", options)?;
    zip.write_all(b"verified contents")?;
    zip.start_file("remove.txt", zip::write::SimpleFileOptions::default())?;
    zip.write_all(b"removed from copy")?;
    zip.finish()?;
    let original = fs::read(&source)?;
    let archive = manager::catalogue(&source, None)?;
    assert_eq!(archive.search("KEEP", Sort::Date, false), vec![0]);
    assert_eq!(manager::preview(&archive, 0, None)?, b"verified contents");

    let added = temp.path().join("added.txt");
    let mut input = fs::File::create(&added)?;
    input.write_all(b"new contents")?;
    let modified = UNIX_EPOCH + Duration::new(1_700_111_111, 123_456_700);
    input.set_modified(modified)?;
    drop(input);
    let edited = temp.path().join("edited.zip");
    assert_eq!(
        manager::edit_zip(
            &archive,
            &EditRequest {
                output: edited.clone(),
                add: vec![added],
                remove: vec!["remove.txt".to_owned()],
            }
        )?,
        2
    );
    let mut zip = ZipArchive::new(fs::File::open(&edited)?)?;
    assert_eq!(zip.comment(), b"archive comment");
    assert!(zip.by_name("remove.txt").is_err());
    let retained = zip.by_name("keep.txt")?;
    assert_eq!(retained.comment(), "member comment");
    assert_eq!(retained.last_modified(), Some(date));
    assert_eq!(retained.unix_mode().unwrap() & 0o777, 0o640);
    assert!(
        retained
            .extra_data()
            .unwrap()
            .windows(8)
            .any(|bytes| bytes == b"metadata")
    );
    drop(retained);
    let unpacked = temp.path().join("unpacked");
    let report = manager::unpack(
        &manager::catalogue(&edited, None)?,
        &unpacked,
        None,
        false,
        false,
    )?;
    assert_eq!(report.files, 2);
    assert_eq!(
        fs::metadata(unpacked.join("added.txt"))?.modified()?,
        modified
    );
    assert_eq!(fs::read(&source)?, original);
    Ok(())
}

#[test]
fn nested_expansion_is_atomic_on_limit_conflict_and_bad_path() -> Result<()> {
    fn zip(name: &str, payload: &[u8]) -> Result<Vec<u8>> {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file(name, zip::write::SimpleFileOptions::default())?;
        zip.write_all(payload)?;
        Ok(zip.finish()?.into_inner())
    }
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("outer.zip");
    fs::write(
        &path,
        zip("inside.zip", &zip("readme.txt", b"nested text")?)?,
    )?;
    let out = temp.path().join("out");
    let archive = manager::catalogue(&path, None)?;
    let report = manager::unpack(&archive, &out, None, true, false)?;
    assert_eq!(report.nested_archives, 1);
    assert_eq!(
        fs::read(out.join("inside.zip.unpacked/readme.txt"))?,
        b"nested text"
    );
    assert!(out.join("inside.zip").is_file());
    assert!(manager::unpack(&archive, &out, None, true, false).is_err());

    let mut archive_bytes = zip("text", b"hello")?;
    for _ in 0..5 {
        archive_bytes = zip("child.zip", &archive_bytes)?;
    }
    fs::write(&path, archive_bytes)?;
    let blocked = temp.path().join("blocked");
    assert!(
        manager::unpack(
            &manager::catalogue(&path, None)?,
            &blocked,
            None,
            true,
            false
        )
        .is_err()
    );
    assert!(!blocked.exists());

    fs::write(&path, zip("inside.zip", &zip("../outside", b"no")?)?)?;
    assert!(
        manager::unpack(
            &manager::catalogue(&path, None)?,
            &blocked,
            None,
            true,
            false
        )
        .is_err()
    );
    assert!(!blocked.exists());
    Ok(())
}

#[test]
fn tar_links_are_browsable_and_only_direct_hard_links_can_be_copied() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("links.tar");
    let mut tar = tar::Builder::new(fs::File::create(&path)?);
    let payload = b"target data";
    let mut header = tar::Header::new_ustar();
    header.set_size(payload.len() as u64);
    header.set_mode(0o640);
    header.set_mtime(1_700_111_111);
    tar.append_data(&mut header, "target.txt", &payload[..])?;
    for (name, target, kind) in [
        ("hard.txt", "target.txt", tar::EntryType::Link),
        ("chain.txt", "hard.txt", tar::EntryType::Link),
        ("external.txt", "../outside", tar::EntryType::Symlink),
    ] {
        let mut header = tar::Header::new_ustar();
        header.set_entry_type(kind);
        header.set_size(0);
        header.set_mode(0o777);
        tar.append_link(&mut header, name, target)?;
    }
    tar.finish()?;
    drop(tar);
    let archive = manager::catalogue(&path, None)?;
    assert_eq!(archive.members[1].kind, Kind::HardLink);
    assert_eq!(manager::preview(&archive, 3, None)?, b"../outside");
    let out = temp.path().join("out");
    assert!(manager::unpack(&archive, &out, None, false, false).is_err());
    assert!(!out.exists());
    let report = manager::unpack(&archive, &out, None, false, true)?;
    assert_eq!(report.hard_links_copied, 1);
    assert_eq!(report.skipped_links.len(), 2);
    assert!(!out.join("external.txt").exists());
    let mut copied = Vec::new();
    fs::File::open(out.join("hard.txt"))?.read_to_end(&mut copied)?;
    assert_eq!(copied, payload);
    assert_eq!(
        fs::metadata(out.join("hard.txt"))?.modified()?,
        UNIX_EPOCH + Duration::from_secs(1_700_111_111)
    );
    Ok(())
}
