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
    let prefer_speed = ExtractionOptions {
        prefer_speed: true,
        ..options
    };
    let preferred = smart::plan_smart(&request, prefer_speed, None, None, &[], None)?;
    assert_eq!(preferred.mode, Mode::Safe);
    assert_eq!(preferred.smart.as_ref().unwrap().reason, Reason::SafeFits);
    assert!(preferred.release_recommendation.is_none());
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
fn smart_does_not_offer_release_after_non_space_refusal() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let archive = temp.path().join("sample.zip");
    let mut zip = ZipWriter::new(fs::File::create(&archive)?);
    zip.start_file("existing.txt", SimpleFileOptions::default())?;
    zip.write_all(b"from the archive")?;
    zip.finish()?;
    let original = fs::read(&archive)?;
    let request = Request {
        archive,
        output: temp.path().join("out"),
        journal: None,
        mode: Mode::Safe,
    };
    fs::create_dir(&request.output)?;
    fs::write(request.output.join("existing.txt"), b"existing output")?;

    for prefer_speed in [false, true] {
        let options = ExtractionOptions {
            prefer_speed,
            ..Default::default()
        };
        let report = smart::plan_smart(&request, options, None, None, &[], None)?;
        let decision = report.smart.as_ref().unwrap();
        assert_eq!(report.mode, Mode::Safe);
        assert_eq!(decision.reason, Reason::SafeBlocked);
        assert_eq!(
            report.refusal_kind,
            Some(arcsafe_core::RefusalKind::OutputExists)
        );
        assert!(decision.max_space_required.is_none() && report.release_recommendation.is_none());
        assert!(arcsafe_core::extract_checked(&request, &report, true, None, |_| Ok(())).is_err());
        assert!(!report.journal.exists());
        assert_eq!(fs::read(&request.archive)?, original);
        assert_eq!(
            fs::read(request.output.join("existing.txt"))?,
            b"existing output"
        );
    }
    Ok(())
}

#[cfg(all(windows, feature = "windows-ntfs"))]
#[test]
fn speed_preference_rechecks_space_before_starting_the_reviewed_plan() -> Result<()> {
    use arcsafe_core::{Refusal, RefusalKind, ReleaseRecommendation, ReleaseStrategy};

    const MIB: u64 = 1024 * 1024;
    let temp = tempfile::tempdir()?;
    let archive = temp.path().join("sample.zip");
    let mut zip = ZipWriter::new(fs::File::create(&archive)?);
    zip.start_file(
        "payload.bin",
        SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
    )?;
    let block = vec![0x5a; MIB as usize];
    for _ in 0..64 {
        zip.write_all(&block)?;
    }
    zip.finish()?.sync_all()?;
    let request = Request {
        archive,
        output: temp.path().join("out"),
        journal: None,
        mode: Mode::MaxSpace,
    };
    let options = ExtractionOptions {
        auto_max_space: true,
        prefer_speed: true,
        ..Default::default()
    };
    let probe = arcsafe_core::plan_with_options(&request, options)?;
    let peaks = probe.space_estimate().adaptive.unwrap();
    let initial_headroom = peaks.truncation_required.unwrap() + 24 * MIB;
    let free = fs2::available_space(temp.path())?;
    anyhow::ensure!(
        free > 2 * 1024 * MIB,
        "The test needs 2 GiB of actual free space"
    );
    let options = ExtractionOptions {
        extra_reserve_bytes: free - initial_headroom,
        ..options
    };
    let report = arcsafe_core::plan_with_options(&request, options)?;
    assert!(report.can_start());
    assert_eq!(
        report.release_recommendation,
        Some(ReleaseRecommendation::FewerSpaceChecks)
    );
    assert_eq!(
        report.space_estimate().budget.unwrap().strategy,
        ReleaseStrategy::MemberStreaming
    );
    let original = fs::read(&request.archive)?;
    // Simulate reduced headroom with a bounded allocation on an otherwise free volume.
    let mut allocation = tempfile::tempfile_in(temp.path())?;
    let bytes_to_consume = initial_headroom - peaks.sparse_required.unwrap() + 16 * MIB;
    for _ in 0..bytes_to_consume.div_ceil(MIB) {
        allocation.write_all(&block)?;
    }
    allocation.sync_all()?;
    let error =
        arcsafe_core::extract_checked(&request, &report, true, None, |_| Ok(())).unwrap_err();
    assert!(matches!(
        error.downcast_ref::<Refusal>().map(|refusal| refusal.kind),
        Some(RefusalKind::OutputSpace { .. })
    ));
    let refused = arcsafe_core::plan_with_options(&request, options)?;
    assert_eq!(
        refused.release_recommendation,
        Some(ReleaseRecommendation::NoFittingPlan)
    );
    assert!(!refused.can_start());
    assert!(!report.journal.exists() && !request.output.exists());
    assert_eq!(fs::read(&request.archive)?, original);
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
