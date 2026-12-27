use anyhow::Result;
use arcsafe_core::{
    ExtractionOptions, Mode, Request,
    smart::{self, Reason},
};
use std::{fs, io::Write, sync::Arc};
use zip::{ZipWriter, write::SimpleFileOptions};

#[test]
fn smart_safe_plan_is_read_only_and_journal_records_concrete_mode() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let archive = temp.path().join("sample.zip");
    let mut zip = ZipWriter::new(fs::File::create(&archive)?);
    for (name, bytes) in [("first.txt", b"first"), ("other.txt", b"other")] {
        zip.start_file(name, SimpleFileOptions::default())?;
        zip.write_all(bytes)?;
    }
    zip.finish()?;
    let original = fs::read(&archive)?;
    let request = Request {
        archive: archive.clone(),
        output: temp.path().join("out"),
        journal: None,
        mode: Mode::Safe,
    };
    let options = ExtractionOptions {
        workers: smart::DEFAULT_WORKER_CAP,
        ..Default::default()
    };
    let report = smart::plan_smart(&request, options, None, None, &[], None)?;
    assert_eq!(report.mode, Mode::Safe);
    assert_eq!(report.smart.as_ref().unwrap().reason, Reason::SafeFits);
    let simulation = report.simulation.as_ref().unwrap();
    assert_eq!(simulation.start_free_bytes, report.free_bytes);
    assert_eq!(simulation.lowest_free_bytes, simulation.finish_free_bytes);
    assert!(
        simulation
            .points
            .windows(2)
            .all(|pair| pair[0].free_bytes >= pair[1].free_bytes)
    );
    assert!(!report.output.exists() && !report.journal.exists());
    arcsafe_core::extract_checked(&request, &report, false, None, |_| Ok(()))?;
    assert_eq!(fs::read(request.output.join("first.txt"))?, b"first");
    assert_eq!(fs::read(&archive)?, original);
    assert_eq!(
        arcsafe_core::journal_status(&report.journal)?.mode,
        Mode::Safe
    );
    Ok(())
}

#[test]
fn smart_preserves_selection_and_refuses_explicit_experimental_options() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let archive = temp.path().join("sample.zip");
    let mut zip = ZipWriter::new(fs::File::create(&archive)?);
    for member in ["one.txt", "two.txt"] {
        zip.start_file(member, SimpleFileOptions::default())?;
        zip.write_all(member.as_bytes())?;
    }
    zip.finish()?;
    let request = Request {
        archive,
        output: temp.path().join("out"),
        journal: None,
        mode: Mode::Safe,
    };
    let preview = Arc::new(arcsafe_core::preview(&request.archive)?);
    let selection = preview.select_paths(&["two.txt".into()])?;
    let report = smart::plan_smart(
        &request,
        ExtractionOptions::default(),
        Some((preview, selection)),
        None,
        &[],
        None,
    )?;
    assert_eq!(report.smart.as_ref().unwrap().reason, Reason::SafeRequired);
    assert!(report.is_selective());
    let simulation = report.simulation.as_ref().unwrap();
    assert_eq!(
        simulation
            .points
            .iter()
            .filter(|point| point.phase == arcsafe_core::SpacePhase::Write)
            .count(),
        1
    );
    let advanced = ExtractionOptions {
        adaptive: true,
        ..Default::default()
    };
    assert!(smart::plan_smart(&request, advanced, None, None, &[], None).is_err());
    arcsafe_core::extract_checked(&request, &report, false, None, |_| Ok(()))?;
    assert!(request.output.join("two.txt").is_file());
    assert!(!request.output.join("one.txt").exists());
    Ok(())
}
