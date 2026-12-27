use anyhow::{Result, bail};
use arcsafe_core::{
    Boundary, Mode, RecoveryFileState, Request, diagnose_recovery, export_recovery,
    extract_with_checkpoints, journal_path, repair_recovery_journal, resume,
    scan_recovery_journals,
};
use std::{fs, io::Write, path::Path};
#[cfg(windows)]
use zip::ZipArchive;
use zip::{ZipWriter, write::SimpleFileOptions};

fn fixture(root: &Path, mode: Mode) -> Result<Request> {
    let archive = root.join("source.zip");
    let mut zip = ZipWriter::new(fs::File::create(&archive)?);
    for (name, byte) in [("first.bin", 1), ("second.bin", 2)] {
        zip.start_file(name, SimpleFileOptions::default())?;
        zip.write_all(&vec![byte; 128 * 1024])?;
    }
    zip.finish()?;
    Ok(Request {
        archive,
        output: root.join("output"),
        journal: None,
        mode,
    })
}

fn stop(request: &Request, boundary: Boundary) -> Result<()> {
    let error = extract_with_checkpoints(
        request,
        request.mode == Mode::MaxSpace,
        None,
        |_| Ok(()),
        |point| {
            if point == boundary {
                bail!("laboratory stop");
            }
            Ok(())
        },
    )
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("laboratory stop"),
        "{error:#}"
    );
    Ok(())
}

#[test]
fn recovery_diagnoses_changed_and_missing_outputs_and_discovers_unfinished_jobs() -> Result<()> {
    let root = tempfile::tempdir()?;
    let group = root.path().join("nested");
    fs::create_dir(&group)?;
    let request = fixture(&group, Mode::Safe)?;
    stop(&request, Boundary::Published)?;
    let journal = journal_path(&request)?;
    assert_eq!(
        scan_recovery_journals(root.path())?.journals.as_slice(),
        std::slice::from_ref(&journal)
    );
    let report = diagnose_recovery(&journal);
    let operation = report.operation.as_ref().unwrap();
    assert_eq!(operation.files[0].state, RecoveryFileState::Verified);
    assert_eq!(operation.files[1].state, RecoveryFileState::Remaining);
    assert!(!operation.restore_available);
    let output = request.output.join("first.bin");
    fs::write(&output, vec![9; 128 * 1024])?;
    let changed = diagnose_recovery(&journal);
    let file = &changed.operation.as_ref().unwrap().files[0];
    assert_eq!(file.state, RecoveryFileState::Required);
    assert!(file.problem.as_ref().unwrap().contains("checksum"));
    fs::remove_file(output)?;
    let missing = diagnose_recovery(&journal);
    let path = root.path().join("diagnostic.json");
    export_recovery(&missing, &path)?;
    let json: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
    assert_eq!(json["operation"]["files"][0]["state"], "required");
    assert!(
        json["operation"]["files"][0]["problem"]
            .as_str()
            .unwrap()
            .contains("missing")
    );
    assert!(export_recovery(&missing, &path).is_err());
    Ok(())
}

#[test]
fn recovery_backups_torn_tail_and_refuses_complete_corrupt_frames() -> Result<()> {
    let root = tempfile::tempdir()?;
    let req = fixture(root.path(), Mode::Safe)?;
    stop(&req, Boundary::Published)?;
    let journal = journal_path(&req)?;
    let prefix = fs::read(&journal)?;
    let mut torn = prefix.clone();
    torn.extend_from_slice(&[4, 0, 0]);
    fs::write(&journal, &torn)?;
    let report = diagnose_recovery(&journal);
    assert_eq!(report.incomplete_tail_bytes, 3);
    let backup = root.path().join("backup.bin");
    fs::write(&backup, b"existing")?;
    assert!(repair_recovery_journal(&report, &backup).is_err());
    assert_eq!(fs::read(&journal)?, torn);
    fs::remove_file(&backup)?;
    assert_eq!(repair_recovery_journal(&report, &backup)?, 3);
    assert_eq!(fs::read(&backup)?, torn);
    assert_eq!(fs::read(&journal)?, prefix);
    assert!(repair_recovery_journal(&report, &root.path().join("stale")).is_err());
    resume(&journal, false, None, |_| Ok(()))?;
    assert!(scan_recovery_journals(root.path())?.journals.is_empty());
    let mut corrupt = fs::read(&journal)?;
    *corrupt.last_mut().unwrap() ^= 1;
    fs::write(&journal, &corrupt)?;
    let report = diagnose_recovery(&journal);
    assert!(report.journal_error.as_ref().unwrap().contains("checksum"));
    assert!(repair_recovery_journal(&report, &root.path().join("corrupt-backup")).is_err());
    assert_eq!(fs::read(&journal)?, corrupt);
    Ok(())
}

#[cfg(windows)]
#[test]
fn recovery_reports_a_cut_and_restores_the_remaining_member() -> Result<()> {
    let root = tempfile::tempdir()?;
    let req = fixture(root.path(), Mode::MaxSpace)?;
    stop(&req, Boundary::CutRecorded)?;
    let journal = journal_path(&req)?;
    let cut = fs::read(&req.archive)?;
    let report = diagnose_recovery(&journal);
    let info = report.operation.unwrap();
    assert!(info.restore_available);
    assert_eq!(info.verified_frontier, Some(cut.len() as u64));
    assert!(info.original_bytes > cut.len() as u64);
    assert_eq!(info.files[0].state, RecoveryFileState::Verified);
    let destination = root.path().join("retained.zip");
    assert_eq!(arcsafe_core::restore(&journal, &destination)?, 1);
    let mut rebuilt = ZipArchive::new(fs::File::open(&destination)?)?;
    assert_eq!(rebuilt.len(), 1);
    let mut member = rebuilt.by_index(0)?;
    assert_eq!(member.name()?, "first.bin");
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut member, &mut bytes)?;
    assert_eq!(bytes, vec![1; 128 * 1024]);
    assert_eq!(fs::read(&req.archive)?, cut);
    Ok(())
}
