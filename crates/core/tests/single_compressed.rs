use anyhow::Result;
use arcsafe_core::{
    Format, IntegrityReport, Mode, Request, check_integrity, extract_checked, inspect,
    journal_status, plan,
};
use arcsafe_testsupport as fixture;
use std::{fs, path::Path};

fn request(root: &Path, name: &str, mode: Mode) -> Request {
    Request {
        archive: root.join(name),
        output: root.join("extracted"),
        journal: Some(root.join("job.journal")),
        mode,
    }
}

#[test]
fn single_compressed_safe_inventory_integrity_and_extraction() -> Result<()> {
    // Disk images commonly start with an all-zero sector; this must not
    // make a raw image look like an empty TAR.
    let mut expected = vec![0u8; 2048];
    expected.extend_from_slice(b"generated disk image");
    expected.extend_from_slice(&[17; 4096]);
    for (codec, format) in [
        ("gz", Format::Gzip),
        ("xz", Format::Xz),
        ("zst", Format::Zstd),
        ("bz2", Format::Bzip2),
    ] {
        let dir = tempfile::tempdir()?;
        let job = request(dir.path(), &format!("نسخة قرص.img.{codec}"), Mode::Safe);
        fixture::compressed_tar_units(
            &job.archive,
            codec,
            &[&expected[..2048], &expected[2048..]],
            true,
        )?;
        let original = fs::read(&job.archive)?;
        let info = inspect(&job.archive)?;
        assert_eq!(info.format, format);
        assert_eq!(info.entries.len(), 1);
        assert_eq!(info.entries[0].path, "نسخة قرص.img");
        assert_eq!(info.entries[0].size, expected.len() as u64);
        assert!(matches!(
            check_integrity(&job.archive, None),
            IntegrityReport::Healthy { .. }
        ));
        let review = plan(&job)?;
        assert!(review.refusal.is_none(), "{codec}: {:?}", review.refusal);
        extract_checked(&job, &review, false, None, |_| Ok(()))?;
        assert_eq!(fs::read(job.output.join("نسخة قرص.img"))?, expected);
        assert_eq!(fs::read(&job.archive)?, original);
        assert!(journal_status(job.journal.as_deref().unwrap())?.done);
        assert!(fs::read(job.journal.as_deref().unwrap())?.starts_with(b"ARCSAFE\x12\n"));

        let bad = dir.path().join(format!("truncated.img.{codec}"));
        fs::write(&bad, &original[..original.len() - 8])?;
        assert!(
            inspect(&bad).is_err(),
            "{codec}: incomplete source was accepted"
        );
    }
    Ok(())
}

#[test]
fn single_compressed_without_checksums_is_safe_only() -> Result<()> {
    for codec in ["xz", "zst"] {
        let dir = tempfile::tempdir()?;
        let job = request(dir.path(), &format!("backup.img.{codec}"), Mode::Safe);
        fixture::compressed_tar_units(&job.archive, codec, &[b"backup"], false)?;
        let original = fs::read(&job.archive)?;
        assert!(matches!(
            check_integrity(&job.archive, None),
            IntegrityReport::Unverified { .. }
        ));
        let review = plan(&job)?;
        extract_checked(&job, &review, false, None, |_| Ok(()))?;
        assert_eq!(fs::read(job.output.join("backup.img"))?, b"backup");
        assert_eq!(fs::read(&job.archive)?, original);
        let destructive = Request {
            mode: Mode::MaxSpace,
            output: dir.path().join("destructive"),
            journal: Some(dir.path().join("destructive.journal")),
            ..job
        };
        assert!(plan(&destructive)?.refusal.is_some());
        #[cfg(all(windows, feature = "windows-ntfs"))]
        {
            let options = arcsafe_core::ExtractionOptions {
                hole_punch: true,
                ..Default::default()
            };
            let report = arcsafe_core::plan_with_options(&destructive, options)?;
            assert!(
                report
                    .refusal
                    .as_deref()
                    .is_some_and(|reason| reason.contains("checksum")),
                "{codec}: {:?}",
                report.refusal
            );
            assert!(!destructive.output.exists());
            assert_eq!(fs::read(&destructive.archive)?, original);
        }
    }
    Ok(())
}

#[test]
fn compressed_tar_alias_and_empty_single_payload() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let tar = dir.path().join("fixture.tar");
    fixture::tar(&tar, &[("member.txt", b"legacy")])?;
    let alias = dir.path().join("old.gz");
    fixture::gzip(&tar, &alias)?;
    assert_eq!(inspect(&alias)?.format, Format::TarGzip);

    let job = request(dir.path(), "empty.img.gz", Mode::Safe);
    fixture::compressed_tar_units(&job.archive, "gz", &[b""], true)?;
    let review = plan(&job)?;
    assert_eq!(review.inspection.entries[0].size, 0);
    extract_checked(&job, &review, false, None, |_| Ok(()))?;
    assert_eq!(fs::read(job.output.join("empty.img"))?, b"");
    Ok(())
}

#[cfg(all(windows, feature = "windows-ntfs"))]
#[test]
fn single_compressed_ntfs_release_resume_and_single_unit_fallback() -> Result<()> {
    use arcsafe_core::{
        Boundary, ExtractionOptions, extract_checked_with_checkpoints, plan_with_options, resume,
        verified_checkpoint,
    };
    use fs2::FileExt;

    let mut seed = 3026u64;
    let data: Vec<u8> = (0..(6 * 1024 * 1024 + 69_000))
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as u8
        })
        .collect();
    let options = ExtractionOptions {
        hole_punch: true,
        ..Default::default()
    };
    for codec in ["gz", "xz", "zst", "bz2"] {
        let dir = tempfile::tempdir()?;
        let job = request(dir.path(), &format!("backup.iso.{codec}"), Mode::MaxSpace);
        fixture::compressed_tar_units(
            &job.archive,
            codec,
            &[
                &data[..2 * 1024 * 1024 + 23_000],
                &data[2 * 1024 * 1024 + 23_000..4 * 1024 * 1024 + 46_000],
                &data[4 * 1024 * 1024 + 46_000..],
            ],
            true,
        )?;
        let source = fs::read(&job.archive)?;
        let initial = fs::File::open(&job.archive)?.allocated_size()?;
        let review = plan_with_options(&job, options)?;
        assert!(review.can_start(), "{codec}: {:?}", review.refusal);
        assert_eq!(review.stream_checkpoint_count(), 3);
        let simulation = review.simulation.as_ref().unwrap();
        assert_eq!(
            simulation
                .points
                .iter()
                .filter(|point| point.phase == arcsafe_core::SpacePhase::Write)
                .count(),
            3
        );
        assert_eq!(
            simulation
                .points
                .iter()
                .any(|point| point.phase == arcsafe_core::SpacePhase::Release),
            review
                .estimated_allocated_release
                .is_some_and(|bytes| bytes > 0),
            "{codec}"
        );
        let (first_input, _, _) = review.stream_checkpoints(0).next().unwrap();
        let first_end = (first_input / (1024 * 1024) * (1024 * 1024)) as usize;
        assert!(
            first_end > 0,
            "{codec}: first checkpoint has no aligned hole"
        );
        assert!(extract_checked(&job, &review, false, None, |_| Ok(())).is_err());
        assert_eq!(fs::read(&job.archive)?, source);
        let err = extract_checked_with_checkpoints(
            &job,
            &review,
            true,
            None,
            |_| Ok(()),
            |point| {
                anyhow::ensure!(
                    point != Boundary::StreamChunkRecorded,
                    "stop after first compressed unit"
                );
                Ok(())
            },
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("stop after first compressed unit"),
            "{codec}: {err:#}"
        );
        let journal = job.journal.as_deref().unwrap();
        let cold = verified_checkpoint(journal)?;
        assert_eq!(cold["streamChunks"], 1);
        assert_eq!(cold["streamOutputBytes"], 2 * 1024 * 1024 + 23_000);
        assert!(!job.output.join("backup.iso").exists());
        let retained = fs::read(&job.archive)?;
        assert_eq!(retained.len(), source.len());
        assert!(
            retained[..first_end].iter().all(|b| *b == 0),
            "{codec}: first checkpoint at {first_input}, first nonzero byte {:?}",
            retained[..first_end].iter().position(|&byte| byte != 0),
        );
        assert_eq!(retained[first_end..], source[first_end..]);
        assert!(fs::File::open(&job.archive)?.allocated_size()? < initial);
        resume(journal, true, None, |_| Ok(()))?;
        assert_eq!(fs::read(job.output.join("backup.iso"))?, data);
        assert!(journal_status(journal)?.done);

        let single_dir = tempfile::tempdir()?;
        let single = request(
            single_dir.path(),
            &format!("one.img.{codec}"),
            Mode::MaxSpace,
        );
        fixture::compressed_tar_units(
            &single.archive,
            codec,
            &[&data[..2 * 1024 * 1024 + 23_000]],
            true,
        )?;
        let review = plan_with_options(&single, options)?;
        assert!(review.can_start(), "{codec}: {:?}", review.refusal);
        assert_eq!(review.stream_checkpoint_count(), 1);
        extract_checked(&single, &review, true, None, |_| Ok(()))?;
        assert_eq!(
            fs::read(single.output.join("one.img"))?,
            &data[..2 * 1024 * 1024 + 23_000]
        );
        assert!(journal_status(single.journal.as_deref().unwrap())?.done);
    }
    Ok(())
}
