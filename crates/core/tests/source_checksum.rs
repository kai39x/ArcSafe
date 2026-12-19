use anyhow::Result;
use arcsafe_core::{
    FailureKind, Mode, Request, SourceChecksum, extract_checked, plan_with_source_checksum,
};
use arcsafe_testsupport as fixture;
use sha2::{Digest, Sha256};
use std::fs;

fn sha256(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[test]
fn checks_source_sha256_and_sfv_before_extraction() -> Result<()> {
    let root = tempfile::tempdir()?;
    let job = Request {
        archive: root.path().join("ملف اختبار.zip"),
        output: root.path().join("out"),
        journal: Some(root.path().join("journal")),
        mode: Mode::Safe,
    };
    fixture::zip(
        &job.archive,
        &[("sample.txt", b"hello")],
        false,
        false,
        None,
    )?;
    let data = fs::read(&job.archive)?;
    let sfv = root.path().join("checks.sfv");
    fs::write(
        &sfv,
        format!(
            "; generated sample\r\nملف اختبار.zip {:08X}\r\n",
            crc32fast::hash(&data)
        ),
    )?;
    let sums = root.path().join("SHA256SUMS.txt");
    fs::write(&sums, format!("{} *ملف اختبار.zip\n", sha256(&data)))?;
    for checksum in [
        SourceChecksum::Sha256(sha256(&data)),
        SourceChecksum::File(sfv.clone()),
        SourceChecksum::File(sums.clone()),
    ] {
        let report = plan_with_source_checksum(&job, Default::default(), Some(&checksum))?;
        assert_eq!(report.checked_source_count(), 1);
        assert!(report.refusal.is_none());
    }
    let wrong = SourceChecksum::Sha256("0".repeat(64));
    let error = plan_with_source_checksum(&job, Default::default(), Some(&wrong)).unwrap_err();
    assert_eq!(FailureKind::classify(&error), FailureKind::Corrupt);
    assert!(!job.output.exists() && !job.journal.as_ref().unwrap().exists());
    let invalid = root.path().join("invalid.sfv");
    for contents in [
        "ملف اختبار.zip 00000000\n",
        "ملف اختبار.zip ZZZZZZZZ\n",
        "unrelated.zip 12345678\n",
        "ملف اختبار.zip 12345678\nملف اختبار.zip 12345678\n",
    ] {
        fs::write(&invalid, contents)?;
        let checksum = SourceChecksum::File(invalid.clone());
        assert!(plan_with_source_checksum(&job, Default::default(), Some(&checksum)).is_err());
        assert!(!job.output.exists() && !job.journal.as_ref().unwrap().exists());
        assert_eq!(fs::read(&job.archive)?, data);
    }
    let report = plan_with_source_checksum(
        &job,
        Default::default(),
        Some(&SourceChecksum::File(sfv.clone())),
    )?;
    // A subsequent edit to the external checksum list cannot change the reviewed expectations.
    fs::write(&sfv, "ملف اختبار.zip 00000000\n")?;
    extract_checked(&job, &report, false, None, |_| Ok(()))?;
    assert_eq!(fs::read(job.output.join("sample.txt"))?, b"hello");
    assert_eq!(fs::read(&job.archive)?, data);
    Ok(())
}

#[test]
fn changed_source_is_rejected_again_before_journal_creation() -> Result<()> {
    let root = tempfile::tempdir()?;
    let job = Request {
        archive: root.path().join("sample.zip"),
        output: root.path().join("out"),
        journal: Some(root.path().join("journal")),
        mode: Mode::Safe,
    };
    fixture::zip(
        &job.archive,
        &[("sample.txt", b"hello")],
        false,
        false,
        None,
    )?;
    let mut data = fs::read(&job.archive)?;
    let checksum = SourceChecksum::Sha256(sha256(&data));
    let report = plan_with_source_checksum(&job, Default::default(), Some(&checksum))?;
    let modified = fs::metadata(&job.archive)?.modified()?;
    let extent = report.inspection.entries[0].extent.as_ref().unwrap();
    data[extent.data as usize] ^= 1;
    fs::write(&job.archive, &data)?;
    fs::File::options()
        .write(true)
        .open(&job.archive)?
        .set_modified(modified)?;
    let error = extract_checked(&job, &report, false, None, |_| Ok(())).unwrap_err();
    assert_eq!(
        FailureKind::classify(&error),
        FailureKind::Corrupt,
        "{error:#}"
    );
    assert!(!job.output.exists() && !job.journal.as_ref().unwrap().exists());
    assert_eq!(fs::read(&job.archive)?, data);
    Ok(())
}
