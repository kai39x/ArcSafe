use anyhow::Result;
use arcsafe_core::{
    ExtractionOptions, Format, Mode, RefusalKind, Request, extract, extract_checked, inspect,
    journal_status, plan, plan_selected, plan_with_options, preview, resume,
};
use arcsafe_core::{IntegrityReport, check_integrity};
use arcsafe_testsupport as fixture;
use std::{fs, path::Path, sync::Arc};

const ITEMS: &[(&str, &[u8])] = &[("hello.txt", b"hello"), ("nested/world.txt", b"world")];

#[cfg(windows)]
#[test]
fn automatic_max_space_streams_stored_and_verifies_the_whole_bzip2_member() -> Result<()> {
    use arcsafe_core::{Event, ReleaseStrategy};
    use std::io::Write;
    use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

    let dir = tempfile::tempdir()?;
    let req = request(dir.path(), "hybrid.zip", Mode::MaxSpace);
    let mut stored = vec![0; 32 * 1024 * 1024];
    let mut compressed = vec![0; 3 * 1024 * 1024];
    let mut data = blake3::Hasher::new().finalize_xof();
    data.fill(&mut stored);
    data.fill(&mut compressed);
    let mut archive = ZipWriter::new(fs::File::create(&req.archive)?);
    archive.start_file(
        "bzip2.bin",
        SimpleFileOptions::default().compression_method(CompressionMethod::Bzip2),
    )?;
    archive.write_all(&compressed)?;
    archive.start_file(
        "stored.bin",
        SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
    )?;
    archive.write_all(&stored)?;
    archive.finish()?.sync_all()?;

    let auto = plan_with_options(
        &req,
        ExtractionOptions {
            auto_max_space: true,
            ..Default::default()
        },
    )?;
    let ordinary = plan(&req)?;
    assert!(auto.can_start(), "{:?}", auto.refusal);
    assert_eq!(
        auto.space_estimate().budget.unwrap().strategy,
        ReleaseStrategy::HybridMemberStreaming
    );
    assert!(auto.peak_extra_bytes.unwrap() < ordinary.peak_extra_bytes.unwrap());
    let mut before_publish = false;
    let mut sample = None;
    extract_checked(&req, &auto, true, None, |event| {
        match event {
            Event::Released {
                allocated: Some(bytes),
                ..
            } if bytes > 0 && !req.output.join("stored.bin").exists() => before_publish = true,
            Event::SpaceSample(measured) => sample = Some(measured),
            _ => {}
        }
        Ok(())
    })?;
    assert!(before_publish && sample.is_some());
    assert_eq!(fs::read(req.output.join("stored.bin"))?, stored);
    assert_eq!(fs::read(req.output.join("bzip2.bin"))?, compressed);
    assert!(
        arcsafe_core::verified_checkpoint(&auto.journal)?["done"]
            .as_bool()
            .unwrap()
    );
    Ok(())
}

#[test]
fn extract_here_reuses_directories_preserves_source_and_resumes() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("مجلد اختبار");
    fs::create_dir_all(root.join("مجلد موجود"))?;
    fs::write(root.join("مجلد موجود/ملف قديم.txt"), b"keep")?;
    let req = request(&root, "أرشيف اختبار.zip", Mode::Safe);
    let entries: &[(&str, &[u8])] = &[
        ("ملف أول.txt", b"first"),
        ("مجلد موجود/ملف ثان.txt", b"second"),
    ];
    fixture::zip(&req.archive, entries, true, false, None)?;
    let archive = fs::read(&req.archive)?;
    let options = ExtractionOptions {
        archive_parent: true,
        extra_reserve_bytes: 16 * 1024 * 1024,
        ..Default::default()
    };
    let report = plan_with_options(&req, options)?;
    assert_eq!(report.output, root.canonicalize()?);
    assert!(report.refusal.is_none(), "{:?}", report.refusal);
    assert!(
        extract_checked(&req, &report, false, None, |event| {
            if matches!(event, arcsafe_core::Event::Published(_)) {
                anyhow::bail!("simulated stop after publication");
            }
            Ok(())
        })
        .is_err()
    );
    assert_eq!(journal_status(&report.journal)?.completed, 1);
    resume(&report.journal, false, None, |_| Ok(()))?;
    assert!(journal_status(&report.journal)?.done);
    for (member, content) in entries {
        assert_eq!(fs::read(root.join(member))?, *content);
    }
    assert_eq!(fs::read(&req.archive)?, archive);
    assert_eq!(fs::read(root.join("مجلد موجود/ملف قديم.txt"))?, b"keep");
    assert!(!req.output.exists());
    assert!(
        plan_with_options(
            &Request {
                mode: Mode::MaxSpace,
                ..req
            },
            options
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn extract_here_refuses_a_member_named_like_the_source_or_an_existing_file() -> Result<()> {
    let root = tempfile::tempdir()?;
    let req = request(root.path(), "source.zip", Mode::Safe);
    let options = ExtractionOptions {
        archive_parent: true,
        ..Default::default()
    };
    for conflict in ["source.zip", "keep.txt"] {
        let occupied = root.path().join("keep.txt");
        fs::write(&occupied, b"keep")?;
        fixture::zip(
            &req.archive,
            &[("fresh.txt", b"fresh"), (conflict, b"replace")],
            false,
            false,
            None,
        )?;
        let original = fs::read(&req.archive)?;
        let report = plan_with_options(&req, options)?;
        assert_eq!(report.refusal_kind, Some(RefusalKind::OutputExists));
        assert!(extract_checked(&req, &report, false, None, |_| Ok(())).is_err());
        assert!(!root.path().join("fresh.txt").exists());
        assert!(!report.journal.exists());
        assert_eq!(fs::read(&occupied)?, b"keep");
        assert_eq!(fs::read(&req.archive)?, original);
    }
    Ok(())
}

#[test]
fn reserve_changes_preflight_budget_and_7z_stream_accepts_configured_threads() -> Result<()> {
    let root = tempfile::tempdir()?;
    let req = request(root.path(), "threads.7z", Mode::Safe);
    fixture::seven_zip(&req.archive, ITEMS, true)?;
    let original = fs::read(&req.archive)?;
    let base = plan(&req)?.peak_extra_bytes.unwrap();
    let options = ExtractionOptions {
        extra_reserve_bytes: 33 * 1024 * 1024,
        decoder_threads: 3,
        ..Default::default()
    };
    let report = plan_with_options(&req, options)?;
    assert_eq!(
        report.peak_extra_bytes,
        Some(base + options.extra_reserve_bytes)
    );
    let available = report.free_bytes;
    if available < ExtractionOptions::MAX_RESERVE_MIB * 1024 * 1024 {
        let blocked = plan_with_options(
            &req,
            ExtractionOptions {
                extra_reserve_bytes: ExtractionOptions::MAX_RESERVE_MIB * 1024 * 1024,
                ..options
            },
        )?;
        assert!(matches!(
            blocked.refusal_kind,
            Some(RefusalKind::OutputSpace { .. })
        ));
    }
    extract_checked(&req, &report, false, None, |_| Ok(()))?;
    assert!(journal_status(&report.journal)?.done);
    check_output(&req)?;
    assert_eq!(fs::read(&req.archive)?, original);
    Ok(())
}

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
fn rar_safe_preserves_original_and_supports_selection() -> Result<()> {
    let base = tempfile::tempdir()?;
    let req = request(base.path(), "data.bin", Mode::Safe);
    let mut rar = rars::Builder::new(rars::ArchiveVersion::Rar40).store(true);
    for &(name, bytes) in ITEMS {
        rar.add_bytes(name.as_bytes().to_vec(), bytes.to_vec(), None, None)?;
    }
    rar.write_to_path(&req.archive, None)?;
    let inspection = inspect(&req.archive)?;
    assert_eq!(inspection.format, Format::Rar);
    if !cfg!(windows) {
        assert!(inspection.max_refusal.unwrap().contains("RAR"));
    }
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
    let original = fs::read(&req.archive)?;
    let failure = extract(&req, false, Some(b"wrong"), |_| Ok(())).unwrap_err();
    assert_ambiguous_password(&failure);
    assert!(!req.output.exists());
    assert_eq!(fs::read(&req.archive)?, original);
    let journal = arcsafe_core::journal_path(&req)?;
    arcsafe_core::resume(&journal, false, Some(b"test-secret"), |_| Ok(()))?;
    check_output(&req)?;
    assert_eq!(fs::read(&req.archive)?, original);
    Ok(())
}

fn assert_ambiguous_password(error: &anyhow::Error) {
    use arcsafe_core::FailureKind;
    assert_eq!(FailureKind::classify(error), FailureKind::Password);
    let detail = format!("{error:#}");
    assert!(detail.contains("password") && detail.contains("damaged"));
    assert!(!detail.contains("password is incorrect"));
}

#[test]
fn encrypted_rar_headers_require_password_and_preserve_source() -> Result<()> {
    let password = b"fixture-password";
    for version in [rars::ArchiveVersion::Rar40, rars::ArchiveVersion::Rar50] {
        let base = tempfile::tempdir()?;
        let req = request(base.path(), "encrypted.rar", Mode::Safe);
        let mut builder = rars::Builder::new(version)
            .store(true)
            .password(Some(password.to_vec()))
            .header_encryption(true);
        for &(name, bytes) in ITEMS {
            builder.add_bytes(name.as_bytes().to_vec(), bytes.to_vec(), None, None)?;
        }
        builder.write_to_path(&req.archive, None)?;
        let original = fs::read(&req.archive)?;
        assert!(inspect(&req.archive).is_err());
        let preview = arcsafe_core::preview_with_credentials(&req.archive, &[], Some(password))?;
        assert!(preview.encrypted());
        assert_eq!(preview.entries().len(), ITEMS.len());
        assert!(extract(&req, false, Some(b"wrong"), |_| Ok(())).is_err());
        assert!(!req.output.exists());
        let reviewed = arcsafe_core::plan_with_credentials(
            &req,
            Default::default(),
            None,
            &[],
            Some(password),
        )?;
        let interrupted = arcsafe_core::extract_checked_with_checkpoints(
            &req,
            &reviewed,
            false,
            Some(password),
            |_| Ok(()),
            |point| {
                anyhow::ensure!(
                    point != arcsafe_core::Boundary::Published,
                    "Stop after publication"
                );
                Ok(())
            },
        )
        .unwrap_err();
        assert!(format!("{interrupted:#}").contains("Stop after publication"));
        assert!(
            arcsafe_core::resume(&reviewed.journal, false, Some(b"wrong"), |_| Ok(())).is_err()
        );
        arcsafe_core::resume(&reviewed.journal, false, Some(password), |_| Ok(()))?;
        check_output(&req)?;
        assert_eq!(fs::read(&req.archive)?, original);
        assert!(
            !fs::read(&reviewed.journal)?
                .windows(password.len())
                .any(|w| w == password)
        );
    }
    Ok(())
}

#[cfg(all(windows, feature = "windows-ntfs"))]
#[test]
fn zip64_aes_authentication_precedes_any_cut_and_survives_resume() -> Result<()> {
    use arcsafe_core::{
        Boundary, ExtractionOptions, extract_checked_with_checkpoints, plan_with_credentials,
    };
    let base = tempfile::tempdir()?;
    let req = request(base.path(), "encrypted.zip", Mode::MaxSpace);
    let password = b"fixture-password";
    let first = vec![13; 260_000];
    let second = vec![87; 270_000];
    fixture::zip(
        &req.archive,
        &[("first.bin", &first), ("second.bin", &second)],
        false,
        true,
        Some(std::str::from_utf8(password)?),
    )?;
    let original = fs::read(&req.archive)?;
    let options = ExtractionOptions {
        encrypted_zip: true,
        ..Default::default()
    };
    assert!(plan_with_credentials(&req, options, None, &[], None).is_err());
    let automatic = ExtractionOptions {
        auto_max_space: true,
        ..Default::default()
    };
    let review = plan_with_credentials(&req, automatic, None, &[], Some(password))?;
    assert!(review.can_start(), "{:?}", review.refusal);
    assert_eq!(
        review.space_estimate().budget.unwrap().strategy,
        arcsafe_core::ReleaseStrategy::AuthenticatedZip
    );
    let journal = review.journal.clone();
    let failure =
        arcsafe_core::extract_checked(&req, &review, true, Some(b"wrong"), |_| Ok(())).unwrap_err();
    assert_ambiguous_password(&failure);
    assert_eq!(fs::read(&req.archive)?, original);
    assert!(!journal.exists() && !req.output.exists());
    let mut tampered = original.clone();
    let extent = review.inspection.entries[0].extent.as_ref().unwrap();
    tampered[(extent.data + extent.packed - 1) as usize] ^= 1;
    fs::write(&req.archive, &tampered)?;
    let damaged = plan_with_credentials(&req, options, None, &[], Some(password))?;
    let failure = arcsafe_core::extract_checked(&req, &damaged, true, Some(password), |_| Ok(()))
        .unwrap_err();
    assert_ambiguous_password(&failure);
    assert_eq!(fs::read(&req.archive)?, tampered);
    assert!(!journal.exists() && !req.output.exists());
    fs::write(&req.archive, &original)?;
    let review = plan_with_credentials(&req, options, None, &[], Some(password))?;
    let interrupted = extract_checked_with_checkpoints(
        &req,
        &review,
        true,
        Some(password),
        |_| Ok(()),
        |point| {
            anyhow::ensure!(point != Boundary::CutSynced, "Stop after authenticated cut");
            Ok(())
        },
    )
    .unwrap_err();
    assert!(format!("{interrupted:#}").contains("Stop after authenticated cut"));
    let retained = fs::read(&req.archive)?;
    assert!(retained.len() < original.len() && original.starts_with(&retained));
    let recorded = fs::read(&journal)?;
    let restored = base.path().join("remaining.zip");
    assert!(arcsafe_core::restore_with_password(&journal, &restored, Some(b"wrong")).is_err());
    assert!(!restored.exists());
    assert_eq!(
        arcsafe_core::restore_with_password(&journal, &restored, Some(password))?,
        1
    );
    let mut zip = zip::ZipArchive::new(fs::File::open(restored)?)?;
    let mut item = zip.by_name("first.bin")?;
    assert!(!item.encrypted());
    let mut contents = Vec::new();
    std::io::Read::read_to_end(&mut item, &mut contents)?;
    assert_eq!(contents, first);
    assert_eq!(fs::read(&req.archive)?, retained);
    assert_eq!(fs::read(&journal)?, recorded);
    let failure = arcsafe_core::resume(&journal, true, Some(b"wrong"), |_| Ok(())).unwrap_err();
    assert_ambiguous_password(&failure);
    assert_eq!(fs::read(&req.archive)?, retained);
    arcsafe_core::resume(&journal, true, Some(password), |_| Ok(()))?;
    assert_eq!(fs::read(req.output.join("first.bin"))?, first);
    assert_eq!(fs::read(req.output.join("second.bin"))?, second);
    assert!(
        arcsafe_core::verified_checkpoint(&journal)?["done"]
            .as_bool()
            .unwrap()
    );
    let journal_bytes = fs::read(&journal)?;
    assert_eq!(&journal_bytes[..9], b"ARCSAFE\x10\n");
    assert!(!journal_bytes.windows(password.len()).any(|w| w == password));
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
fn incomplete_archives_are_never_reported_healthy() -> Result<()> {
    let base = tempfile::tempdir()?;
    let payload = vec![42; 8192];
    let entries: &[(&str, &[u8])] = &[("data.bin", &payload)];
    let tar = base.path().join("sample.tar");
    fixture::tar(&tar, entries)?;
    fixture::gzip(&tar, &base.path().join("sample.tar.gz"))?;
    fixture::xz(&tar, &base.path().join("sample.tar.xz"))?;
    fixture::bzip2(&tar, &base.path().join("sample.tar.bz2"))?;
    fixture::zstd(&tar, &base.path().join("sample.tar.zst"))?;
    fixture::seven_zip(&base.path().join("sample.7z"), entries, false)?;
    fixture::rar(&base.path().join("sample.rar"), "data.bin", &payload)?;
    fixture::zip(&base.path().join("sample.zip"), entries, false, true, None)?;
    fixture::zip(
        &base.path().join("encrypted.zip"),
        entries,
        false,
        false,
        Some("test-password"),
    )?;
    for name in [
        "sample.tar",
        "sample.tar.gz",
        "sample.tar.xz",
        "sample.tar.bz2",
        "sample.tar.zst",
        "sample.7z",
        "sample.rar",
        "sample.zip",
        "encrypted.zip",
    ] {
        let job = request(base.path(), name, Mode::Safe);
        let mut bytes = fs::read(&job.archive)?;
        bytes.truncate(bytes.len() / 2);
        fs::write(&job.archive, &bytes)?;
        let password = (name == "encrypted.zip").then_some(b"test-password".as_slice());
        assert!(
            !matches!(
                check_integrity(&job.archive, password),
                IntegrityReport::Healthy { .. }
            ),
            "{name}"
        );
        assert!(
            extract(&job, false, password, |_| Ok(())).is_err(),
            "{name}"
        );
        assert!(!job.output.join("data.bin").exists(), "{name}");
        assert_eq!(fs::read(&job.archive)?, bytes);
    }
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
    assert!(
        plan(&req)?
            .refusal
            .unwrap()
            .contains("no verified boundaries")
    );
    let req = request(base.path(), "solid.7z", Mode::MaxSpace);
    fixture::seven_zip(&req.archive, ITEMS, true)?;
    assert_eq!(inspect(&req.archive)?.solid, Some(true));
    let solid_report = plan(&req)?;
    if cfg!(all(windows, feature = "windows-ntfs-seven-zip")) {
        assert!(solid_report.refusal.is_none(), "{:?}", solid_report.refusal);
    } else {
        assert!(solid_report.refusal.unwrap().contains("Solid"));
    }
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

#[cfg(all(windows, feature = "windows-ntfs"))]
#[test]
fn compressed_tar_forward_release_and_resume() -> Result<()> {
    use arcsafe_core::{
        Boundary, ExtractionOptions, extract_checked_with_checkpoints, plan_with_options,
    };
    use fs2::FileExt;
    let base = tempfile::tempdir()?;
    let mut state = 29u64;
    let mut payload = || {
        (0..(2 * 1024 * 1024 + 17000))
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state as u8
            })
            .collect::<Vec<_>>()
    };
    let a = payload();
    let b = payload();
    let c = payload();
    let items = [
        ("first.bin", a.as_slice()),
        ("folder/", &[][..]),
        ("folder/second.bin", b.as_slice()),
        ("third.bin", c.as_slice()),
    ];
    let raw_path = base.path().join("reference.tar");
    fixture::tar(&raw_path, &items)?;
    let raw = fs::read(raw_path)?;
    let end_a = 512 + a.len().div_ceil(512) * 512;
    let end_b = end_a + 512 + 512 + b.len().div_ceil(512) * 512;
    let options = ExtractionOptions {
        hole_punch: true,
        ..Default::default()
    };
    for codec in ["gz", "bz2", "xz", "zst"] {
        let dir = tempfile::tempdir_in(base.path())?;
        let req = request(dir.path(), &format!("sample.tar.{codec}"), Mode::MaxSpace);
        // The second entry spans two compression units; the first restart is
        // safe only at a complete TAR entry, and the last includes end markers.
        fixture::compressed_tar_units(
            &req.archive,
            codec,
            &[
                &raw[..end_a],
                &raw[end_a..end_a + 8192],
                &raw[end_a + 8192..end_b],
                &raw[end_b..],
            ],
            true,
        )?;
        let original = fs::read(&req.archive)?;
        let original_allocation = fs::File::open(&req.archive)?.allocated_size()?;
        let report = plan_with_options(&req, options)?;
        assert!(report.can_start(), "{codec}: {:?}", report.refusal);
        assert_eq!(report.solid_segment_counts(), (3, 0), "{codec}");
        let simulation = report.simulation.as_ref().unwrap();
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
            report
                .estimated_allocated_release
                .is_some_and(|bytes| bytes > 0),
            "{codec}"
        );
        assert_eq!(report.solid_segment_at(0).unwrap().0, 0);
        let failure = extract_checked_with_checkpoints(
            &req,
            &report,
            true,
            None,
            |_| Ok(()),
            |point| {
                anyhow::ensure!(
                    point != Boundary::SolidRecorded,
                    "stop after first group release"
                );
                Ok(())
            },
        )
        .unwrap_err();
        assert!(
            format!("{failure:#}").contains("stop after first group release"),
            "{codec}: {failure:#}"
        );
        let cold = arcsafe_core::verified_checkpoint(&report.journal)?;
        assert_eq!(cold["solidSegments"], 1);
        let retained = fs::read(&req.archive)?;
        assert_eq!(retained.len(), original.len());
        assert!(retained[..1024 * 1024].iter().all(|&byte| byte == 0));
        assert!(fs::File::open(&req.archive)?.allocated_size()? < original_allocation);
        assert_eq!(fs::read(req.output.join("first.bin"))?, a);
        assert!(!req.output.join("folder/second.bin").exists());
        let restored = dir.path().join("remaining.zip");
        assert_eq!(arcsafe_core::restore(&report.journal, &restored)?, 3);
        let native = dir.path().join(format!("remaining.tar.{codec}"));
        let group_start = report.solid_segment_at(1).unwrap().0 as usize;
        let journal_before = fs::read(&report.journal)?;
        assert_eq!(arcsafe_core::restore(&report.journal, &native)?, 3);
        assert_eq!(fs::read(&native)?, original[group_start..]);
        assert_eq!(fs::read(&req.archive)?, retained);
        assert_eq!(fs::read(&report.journal)?, journal_before);
        arcsafe_core::resume(&report.journal, true, None, |_| Ok(()))?;
        for (name, payload) in items.iter().filter(|(name, _)| !name.ends_with('/')) {
            assert_eq!(fs::read(req.output.join(name))?, *payload);
        }
        let status = arcsafe_core::journal_status(&report.journal)?;
        assert!(status.done && status.recorded_allocated_release.unwrap() > 0);
        assert!(fs::read(&report.journal)?.starts_with(b"ARCSAFE\x11\n"));

        let single = request(dir.path(), &format!("single.tar.{codec}"), Mode::MaxSpace);
        fixture::compressed_tar_units(&single.archive, codec, &[&raw], true)?;
        let review = plan_with_options(&single, options)?;
        assert!(review.can_start(), "{codec}: {:?}", review.refusal);
        assert_eq!(review.solid_segment_counts(), (1, 0));
    }
    for codec in ["xz", "zst"] {
        let dir = tempfile::tempdir_in(base.path())?;
        let req = request(
            dir.path(),
            &format!("unchecked.tar.{codec}"),
            Mode::MaxSpace,
        );
        fixture::compressed_tar_units(&req.archive, codec, &[&raw], false)?;
        let before = fs::read(&req.archive)?;
        assert!(!plan_with_options(&req, options)?.can_start());
        assert_eq!(fs::read(&req.archive)?, before);
        assert!(!req.output.exists());
    }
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
