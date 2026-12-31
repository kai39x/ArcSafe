use super::*;
use arcsafe_testsupport as fixture;
use std::{
    io::{BufRead, BufReader},
    process::{Command, Stdio},
};

const ITEMS: &[(&str, &[u8])] = &[("first/a.txt", b"first"), ("second/b.txt", b"second")];

fn zip_job(root: &Path, mode: Mode) -> Request {
    Request {
        archive: root.join("sample.zip"),
        output: root.join("out"),
        journal: Some(root.join("journal")),
        mode,
    }
}

fn verify_two(request: &Request) -> Result<()> {
    for &(key, expected) in ITEMS {
        assert_eq!(fs::read(request.output.join(key))?, expected);
    }
    Ok(())
}

#[cfg(all(windows, feature = "windows-ntfs"))]
fn inject_storage_full(
    job: &Request,
    options: plan::ExtractionOptions,
    boundary: Boundary,
    expected: &[(&str, &[u8])],
) -> Result<()> {
    let report = plan::plan_with_options(job, options)?;
    assert!(report.refusal.is_none(), "{:?}", report.refusal);
    let mut writes = 0;
    let mut waited = false;
    let result = extract_checked_with_checkpoints(
        job,
        &report,
        true,
        None,
        |event| {
            if matches!(event, Event::WaitingForSpace { .. }) {
                waited = true;
            }
            Ok(())
        },
        |point| {
            if point == boundary {
                writes += 1;
                if writes == 2 {
                    return Err(io::Error::new(
                        io::ErrorKind::StorageFull,
                        "Injected storage full",
                    )
                    .into());
                }
            }
            Ok(())
        },
    );
    let journal = job.journal.as_deref().unwrap();
    if options.wait_for_space {
        result?;
        assert!(waited);
    } else {
        let error = result.unwrap_err();
        assert_eq!(
            crate::FailureKind::classify(&error),
            crate::FailureKind::Space
        );
        let checkpoint = verified_checkpoint(journal)?;
        assert_eq!(checkpoint["done"], false);
        assert!(checkpoint["recordedHoleBytes"].as_u64().unwrap_or(0) > 0);
        resume(journal, true, None, |_| Ok(()))?;
    }
    assert!(writes >= 2);
    for &(name, payload) in expected {
        assert_eq!(fs::read(job.output.join(name))?, payload);
    }
    assert!(journal_status(journal)?.done);
    Ok(())
}

#[cfg(all(windows, feature = "windows-ntfs"))]
#[test]
fn phase23_storage_full_after_release() -> Result<()> {
    let root = tempfile::tempdir()?;
    let job = zip_job(root.path(), Mode::MaxSpace);
    let payload = vec![42; 6 * 1024 * 1024];
    let items = [
        ("first.bin", payload.as_slice()),
        ("second.bin", payload.as_slice()),
    ];
    fixture::zip(&job.archive, &items, false, false, None)?;
    inject_storage_full(
        &job,
        plan::ExtractionOptions {
            hole_punch: true,
            ..Default::default()
        },
        Boundary::StageWriting,
        &items,
    )
}

#[cfg(all(windows, feature = "windows-ntfs"))]
#[test]
fn phase24_storage_full_after_release() -> Result<()> {
    let root = tempfile::tempdir()?;
    let job = zip_job(root.path(), Mode::MaxSpace);
    let mut payload = vec![0; 82 * 1024 * 1024];
    blake3::Hasher::new()
        .update(b"phase24")
        .finalize_xof()
        .fill(&mut payload);
    let items = [("data.bin", payload.as_slice())];
    fixture::zip(&job.archive, &items, true, false, None)?;
    inject_storage_full(
        &job,
        plan::ExtractionOptions {
            hole_punch: true,
            stream_chunk_mib: Some(64),
            ..Default::default()
        },
        Boundary::StreamBatchWriting,
        &items,
    )
}

#[cfg(all(windows, feature = "windows-ntfs-split-seven"))]
#[test]
fn phase25_storage_full_after_release() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut job = zip_job(root.path(), Mode::MaxSpace);
    job.archive.set_extension("7z");
    let mut payload = vec![0; 6 * 1024 * 1024];
    blake3::Hasher::new()
        .update(b"phase25")
        .finalize_xof()
        .fill(&mut payload);
    let items = [
        ("a.bin", payload.as_slice()),
        ("b.bin", payload.as_slice()),
        ("c.bin", payload.as_slice()),
    ];
    fixture::seven_zip_restarts(&job.archive, &items, payload.len() as u64)?;
    inject_storage_full(
        &job,
        plan::ExtractionOptions {
            hole_punch: true,
            stream_chunk_mib: Some(64),
            ..Default::default()
        },
        Boundary::StageWriting,
        &items,
    )
}

#[cfg(all(windows, feature = "windows-ntfs"))]
#[test]
fn phase26_storage_full_after_release() -> Result<()> {
    let root = tempfile::tempdir()?;
    let job = zip_job(root.path(), Mode::MaxSpace);
    let payload = vec![78; 96 * 1024 * 1024];
    let items = [("data.bin", payload.as_slice())];
    fixture::zip(&job.archive, &items, false, false, None)?;
    inject_storage_full(
        &job,
        plan::ExtractionOptions {
            adaptive: true,
            wait_for_space: true,
            ..Default::default()
        },
        Boundary::StreamBatchWriting,
        &items,
    )
}

#[cfg(windows)]
#[test]
fn waits_on_space_failure_and_reopens_the_journal() -> Result<()> {
    let root = tempfile::tempdir()?;
    let job = zip_job(root.path(), Mode::Safe);
    let payload = vec![11; 64 * 1024];
    fixture::zip(&job.archive, &[("file.bin", &payload)], false, false, None)?;
    let original = fs::read(&job.archive)?;
    let report = plan::plan_with_options(
        &job,
        plan::ExtractionOptions {
            wait_for_space: true,
            ..Default::default()
        },
    )?;
    assert!(report.refusal.is_none(), "{:?}", report.refusal);
    let mut waited = false;
    let mut failed = false;
    let mut reopened = 0;
    extract_checked_with_checkpoints(
        &job,
        &report,
        false,
        None,
        |event| {
            match event {
                Event::Journal(_) => reopened += 1,
                Event::WaitingForSpace { .. } => waited = true,
                _ => {}
            }
            Ok(())
        },
        |boundary| {
            if boundary == Boundary::StageSynced && !failed {
                failed = true;
                return Err(Refusal::new(
                    RefusalKind::OutputSpace {
                        available: 0,
                        required: 1,
                    },
                    "Injected space failure",
                )
                .into());
            }
            Ok(())
        },
    )?;
    assert!(waited && reopened >= 2);
    assert_eq!(fs::read(&job.archive)?, original);
    assert_eq!(fs::read(job.output.join("file.bin"))?, payload);
    assert!(journal_status(job.journal.as_deref().unwrap())?.done);
    Ok(())
}

#[cfg(all(windows, feature = "windows-ntfs"))]
#[test]
fn adaptive_stream_resumes_an_authorized_group() -> Result<()> {
    const MIB: u64 = 1024 * 1024;
    let root = tempfile::tempdir()?;
    if fs2::available_space(root.path())? < 512 * MIB {
        return Ok(());
    }
    let job = zip_job(root.path(), Mode::MaxSpace);
    let payload = vec![0x61; 96 * MIB as usize];
    fixture::zip(&job.archive, &[("data.bin", &payload)], false, false, None)?;
    let report = plan::plan_with_options(
        &job,
        plan::ExtractionOptions {
            adaptive: true,
            ..Default::default()
        },
    )?;
    assert!(report.refusal.is_none() && report.space_estimate().adaptive.unwrap().sparse_selected);
    let error = extract_checked_with_checkpoints(
        &job,
        &report,
        true,
        None,
        |_| Ok(()),
        |point| {
            ensure!(
                point != Boundary::StreamHoleZeroed,
                "Injected interruption inside adaptive group"
            );
            Ok(())
        },
    )
    .unwrap_err();
    assert!(format!("{error:#}").contains("Injected interruption"));
    let journal = job.journal.as_deref().unwrap();
    let checkpoint = verified_checkpoint(journal)?;
    assert_eq!(checkpoint["streamPending"], true);
    assert!(checkpoint["streamBatchEnd"].as_u64().unwrap() > 1);
    resume(journal, true, None, |_| Ok(()))?;
    assert_eq!(fs::read(job.output.join("data.bin"))?, payload);
    assert!(journal_status(journal)?.done);
    Ok(())
}

#[cfg(all(windows, feature = "windows-ntfs"))]
#[test]
fn reviewed_deflate_checks_payload_identity_destination_and_space() -> Result<()> {
    let root = tempfile::tempdir()?;
    let job = zip_job(root.path(), Mode::MaxSpace);
    let payload = vec![0x61; 2 * 1024 * 1024];
    fixture::zip(&job.archive, &[("data.bin", &payload)], true, false, None)?;
    let mut report = plan::plan_with_options(
        &job,
        plan::ExtractionOptions {
            hole_punch: true,
            stream_chunk_mib: Some(16),
            ..Default::default()
        },
    )?;
    assert!(report.can_start(), "{:?}", report.refusal);
    let original = fs::read(&job.archive)?;
    let mtime = fs::metadata(&job.archive)?.modified()?;
    let journal = job.journal.as_deref().unwrap();

    let changed_output = Request {
        output: root.path().join("different"),
        ..job.clone()
    };
    let error = extract_checked(&changed_output, &report, true, None, |_| Ok(())).unwrap_err();
    assert!(format!("{error:#}").contains("extraction plan changed"));
    assert!(!changed_output.output.exists());

    // Model a reduced usable budget without allocating space on the host disk.
    report.options.extra_reserve_bytes = fs2::available_space(root.path())? + 64 * 1024 * 1024;
    let (result, timing) =
        profile::collect(|| extract_checked(&job, &report, true, None, |_| Ok(())));
    let error = result.unwrap_err();
    assert!(matches!(
        error.downcast_ref::<Refusal>().map(|r| r.kind),
        Some(RefusalKind::OutputSpace { .. })
    ));
    assert_eq!(
        serde_json::to_value(timing.unwrap())?["counters"]["deflate_indexes_reused"],
        1
    );
    report.options.extra_reserve_bytes = 0;
    assert_eq!(fs::read(&job.archive)?, original);
    assert!(!journal.exists());

    let mut damaged = original;
    let extent = report.inspection.entries[0].extent.as_ref().unwrap();
    // Set the reserved Deflate block type while preserving length and ZIP headers.
    let first_byte = &mut damaged[extent.data as usize];
    *first_byte = (*first_byte & !7) | 7;
    for replace in [false, true] {
        if replace {
            fs::rename(&job.archive, root.path().join("old.zip"))?;
        }
        fs::write(&job.archive, &damaged)?;
        File::options()
            .write(true)
            .open(&job.archive)?
            .set_modified(mtime)?;
        let (result, timing) =
            profile::collect(|| extract_checked(&job, &report, true, None, |_| Ok(())));
        assert!(format!("{:#}", result.unwrap_err()).contains("Deflate decoder: DataError"));
        let timing = serde_json::to_value(timing.unwrap())?;
        assert!(timing["counters"].get("deflate_indexes_reused").is_none());
        assert_eq!(timing["stages"]["restart_index"]["calls"], 1);
        assert_eq!(
            timing["stages"].get("restart_index_proof").is_none(),
            replace
        );
        assert_eq!(fs::read(&job.archive)?, damaged);
        assert!(!job.output.exists() && !journal.exists());
    }
    Ok(())
}
#[cfg(all(windows, feature = "windows-ntfs-split-seven"))]
#[test]
fn solid_stream_restarts_inside_single_and_split_blocks() -> Result<()> {
    const SIZE: usize = 6 * 1024 * 1024;
    let mut data = [vec![0u8; SIZE], vec![0u8; SIZE], vec![0u8; SIZE]];
    for (i, bytes) in data.iter_mut().enumerate() {
        blake3::Hasher::new()
            .update(&[i as u8])
            .finalize_xof()
            .fill(bytes);
    }
    let entries = [
        ("a.bin", data[0].as_slice()),
        ("b.bin", data[1].as_slice()),
        ("c.bin", data[2].as_slice()),
    ];
    let reference = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
    let archive = reference.path().join("reference.7z");
    fixture::seven_zip_restarts(&archive, &entries, SIZE as u64)?;
    let original = fs::read(&archive)?;
    for split in [false, true] {
        for stop in [
            Boundary::SolidReady,
            Boundary::SolidPartZeroed,
            Boundary::SolidSynced,
            Boundary::SolidRecorded,
        ] {
            let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
            let mut job = zip_job(root.path(), Mode::MaxSpace);
            job.archive.set_extension("7z");
            fs::copy(&archive, &job.archive)?;
            let mut paths = vec![job.archive.clone()];
            if split {
                paths.clear();
                for (i, part) in original.chunks(3 * 1024 * 1024 + 31).enumerate() {
                    let path = root.path().join(format!("sample.7z.{:03}", i + 1));
                    fs::write(&path, part)?;
                    paths.push(path);
                }
                job.archive = paths[1].clone();
            }
            let before = paths
                .iter()
                .map(|path| fs2::FileExt::allocated_size(&File::open(path)?))
                .collect::<io::Result<Vec<_>>>()?
                .iter()
                .sum::<u64>();
            let options = plan::ExtractionOptions {
                hole_punch: true,
                stream_chunk_mib: Some(64),
                ..Default::default()
            };
            let reviewed = plan::plan_with_options(&job, options)?;
            assert!(reviewed.refusal.is_none(), "{:?}", reviewed.refusal);
            assert_eq!(
                reviewed.solid_segments.len(),
                3,
                "{:?}",
                reviewed.solid_segment_counts()
            );
            let first = &reviewed.solid_segments[0];
            assert!(!first.hashes.is_empty());
            let err = extract_checked_with_checkpoints(
                &job,
                &reviewed,
                true,
                None,
                |_| Ok(()),
                |point| {
                    ensure!(point != stop, "Injected solid interruption");
                    Ok(())
                },
            )
            .unwrap_err();
            assert!(
                format!("{err:#}").contains("Injected solid interruption"),
                "{err:#}"
            );
            let after = paths
                .iter()
                .map(|path| fs2::FileExt::allocated_size(&File::open(path)?))
                .collect::<io::Result<Vec<_>>>()?
                .iter()
                .sum::<u64>();
            let retained = paths
                .iter()
                .map(fs::read)
                .collect::<io::Result<Vec<_>>>()?
                .concat();
            assert_eq!(retained.len(), original.len());
            let mut expected = original.clone();
            if stop != Boundary::SolidReady {
                for &(start, end) in first
                    .holes
                    .iter()
                    .take(if stop == Boundary::SolidPartZeroed {
                        1
                    } else {
                        usize::MAX
                    })
                {
                    expected[start as usize..end as usize].fill(0);
                }
                assert!(after < before, "No allocation released");
            }
            assert_eq!(retained, expected);
            assert_eq!(fs::read(job.output.join("a.bin"))?, data[0]);
            assert!(!job.output.join("b.bin").exists());
            let journal = job.journal.as_deref().unwrap();
            let state = verified_checkpoint(journal)?;
            assert_eq!(state["completed"], 1);
            assert_eq!(
                state["solidSegments"],
                usize::from(stop == Boundary::SolidRecorded)
            );
            eprintln!(
                "split={split} {stop:?}: first allocation released {} bytes",
                before as i128 - after as i128
            );
            if split && stop == Boundary::SolidPartZeroed {
                let missing = paths.last().unwrap();
                let displaced = root.path().join("temporarily-missing.part");
                fs::rename(missing, &displaced)?;
                assert!(resume(journal, true, None, |_| Ok(())).is_err());
                fs::rename(&displaced, missing)?;
                let published = job.output.join("a.bin");
                fs::OpenOptions::new()
                    .write(true)
                    .open(&published)?
                    .write_all(&[data[0][0] ^ 1])?;
                assert!(resume(journal, true, None, |_| Ok(())).is_err());
                fs::OpenOptions::new()
                    .write(true)
                    .open(&published)?
                    .write_all(&data[0][..1])?;
                let last = paths.last().unwrap();
                let old = fs::read(last)?[0];
                fs::OpenOptions::new()
                    .write(true)
                    .open(last)?
                    .write_all(&[old ^ 1])?;
                assert!(resume(journal, true, None, |_| Ok(())).is_err());
                fs::OpenOptions::new()
                    .write(true)
                    .open(last)?
                    .write_all(&[old])?;
            }
            resume(journal, true, None, |_| Ok(()))?;
            assert_eq!(verified_checkpoint(journal)?["done"], true);
            for (name, bytes) in entries {
                assert_eq!(fs::read(job.output.join(name))?, bytes);
            }
            assert!(paths.iter().all(|path| path.exists()));
        }
    }
    Ok(())
}

#[cfg(all(windows, feature = "windows-ntfs-seven-zip"))]
#[test]
fn solid_stream_falls_back_to_whole_block_without_restart() -> Result<()> {
    let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
    let mut job = zip_job(root.path(), Mode::MaxSpace);
    job.archive.set_extension("7z");
    let mut payload = vec![0; 4 * 1024 * 1024];
    blake3::Hasher::new()
        .update(b"solid fallback")
        .finalize_xof()
        .fill(&mut payload);
    fixture::seven_zip(
        &job.archive,
        &[("a.bin", &payload), ("b.bin", &payload)],
        true,
    )?;
    let length = fs::metadata(&job.archive)?.len();
    let options = plan::ExtractionOptions {
        hole_punch: true,
        stream_chunk_mib: Some(64),
        ..Default::default()
    };
    let report = plan::plan_with_options(&job, options)?;
    assert!(report.refusal.is_none(), "{:?}", report.refusal);
    assert_eq!(report.solid_segment_counts(), (0, 1));
    extract_checked(&job, &report, true, None, |_| Ok(()))?;
    assert_eq!(fs::metadata(&job.archive)?.len(), length);
    assert_eq!(fs::read(job.output.join("a.bin"))?, payload);
    assert_eq!(fs::read(job.output.join("b.bin"))?, payload);
    let state = journal_status(job.journal.as_deref().unwrap())?;
    assert!(state.done && state.recorded_allocated_release.unwrap_or(0) > 0);
    Ok(())
}

#[cfg(all(windows, feature = "windows-ntfs", feature = "windows-ntfs-tar"))]
#[test]
fn sparse_release_preserves_eof_and_recovers_at_publication_and_hole_boundaries() -> Result<()> {
    let first = vec![0x35; 5 * 1024 * 1024];
    let second = vec![0x79; 6 * 1024 * 1024];
    let items = [
        ("first.bin", first.as_slice()),
        ("second.bin", second.as_slice()),
    ];
    for format in ["zip", "zip64", "tar"] {
        for stop in [
            Boundary::Published,
            Boundary::BeforeHole,
            Boundary::SparseMarked,
            Boundary::HoleZeroed,
            Boundary::HoleSynced,
            Boundary::HoleRecorded,
        ] {
            let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
            let mut job = zip_job(root.path(), Mode::MaxSpace);
            if format == "tar" {
                job.archive.set_extension("tar");
                fixture::tar(&job.archive, &items)?;
            } else {
                fixture::zip(&job.archive, &items, false, format == "zip64", None)?;
            }
            let original = fs::read(&job.archive)?;
            let allocation = |path: &Path| -> Result<u64> {
                Ok(fs2::FileExt::allocated_size(&File::open(path)?)?)
            };
            let before = allocation(&job.archive)?;
            let report = plan::plan_with_options(
                &job,
                plan::ExtractionOptions {
                    hole_punch: true,
                    ..Default::default()
                },
            )?;
            assert!(report.refusal.is_none(), "{:?}", report.refusal);
            let (start, end) = plan::hole_range(&report.inspection.entries[0])?;
            let journal = job.journal.as_deref().unwrap();
            assert!(extract_checked(&job, &report, false, None, |_| Ok(())).is_err());
            assert!(!journal.exists());
            let error = extract_checked_with_checkpoints(
                &job,
                &report,
                true,
                None,
                |_| Ok(()),
                |point| {
                    ensure!(point != stop, "Injected interruption");
                    Ok(())
                },
            )
            .unwrap_err();
            assert!(
                error.to_string().contains("Injected interruption"),
                "{error:#}"
            );
            let retained = fs::read(&job.archive)?;
            assert_eq!(retained.len(), original.len());
            assert_eq!(&retained[..start as usize], &original[..start as usize]);
            assert_eq!(&retained[end as usize..], &original[end as usize..]);
            assert_eq!(fs::read(job.output.join("second.bin"))?, second);
            if stop == Boundary::HoleRecorded {
                let restored = root.path().join(if format == "tar" {
                    "restored.tar"
                } else {
                    "restored.zip"
                });
                let recorded = fs::read(journal)?;
                assert_eq!(restore(journal, &restored)?, 1);
                let safe = Request {
                    archive: restored,
                    output: root.path().join("restored-out"),
                    journal: None,
                    mode: Mode::Safe,
                };
                extract(&safe, false, None, |_| Ok(()))?;
                assert_eq!(fs::read(safe.output.join("first.bin"))?, first);
                assert!(!safe.output.join("second.bin").exists());
                assert_eq!(fs::read(&job.archive)?, retained);
                assert_eq!(fs::read(journal)?, recorded);
            }
            let released = i128::from(before) - i128::from(allocation(&job.archive)?);
            if matches!(
                stop,
                Boundary::Published | Boundary::BeforeHole | Boundary::SparseMarked
            ) {
                if stop != Boundary::SparseMarked {
                    assert_eq!(released, 0);
                }
                assert_eq!(retained, original);
            } else {
                assert!(
                    retained[start as usize..end as usize]
                        .iter()
                        .all(|&b| b == 0)
                );
                assert!(released > 0, "{format} did not release allocation");
            }
            eprintln!(
                "{format} {stop:?}: first range {} bytes, allocation released {released} bytes",
                end - start
            );
            assert_eq!(&fs::read(journal)?[..9], b"ARCSAFE\x0a\n");
            verified_checkpoint(journal)?;
            if stop == Boundary::SparseMarked {
                // Model interruption inside the authorized range, before all bytes are zero.
                let mut source = fs::OpenOptions::new().write(true).open(&job.archive)?;
                use std::io::{Seek, SeekFrom};
                source.seek(SeekFrom::Start(start))?;
                source.write_all(&vec![0; 64 * 1024])?;
                source.sync_all()?;
                verified_checkpoint(journal)?;
            }
            // A damaged retained byte must stop resume without further mutation.
            fs::OpenOptions::new()
                .write(true)
                .open(&job.archive)?
                .write_all(&[original[0] ^ 1])?;
            assert!(resume(journal, true, None, |_| Ok(())).is_err());
            fs::OpenOptions::new()
                .write(true)
                .open(&job.archive)?
                .write_all(&original[..1])?;
            // A changed published payload must also prevent completing a pending hole.
            fs::OpenOptions::new()
                .write(true)
                .open(job.output.join("second.bin"))?
                .write_all(&[0])?;
            assert!(resume(journal, true, None, |_| Ok(())).is_err());
            fs::OpenOptions::new()
                .write(true)
                .open(job.output.join("second.bin"))?
                .write_all(&second[..1])?;
            let restored = root.path().join("remaining.zip");
            assert_eq!(restore(journal, &restored)?, 1);
            let mut rebuilt = zip::ZipArchive::new(File::open(restored)?)?;
            assert_eq!(rebuilt.len(), 1);
            let mut recovered = Vec::new();
            rebuilt.by_name("first.bin")?.read_to_end(&mut recovered)?;
            assert_eq!(recovered, first);
            resume(journal, true, None, |_| Ok(()))?;
            assert_eq!(verified_checkpoint(journal)?["done"], true);
            assert_eq!(fs::read(job.output.join("first.bin"))?, first);
            assert_eq!(fs::read(job.output.join("second.bin"))?, second);
            assert_eq!(fs::metadata(&job.archive)?.len(), original.len() as u64);
            assert_eq!(
                journal_status(journal)?.recorded_allocated_release,
                Some(before - allocation(&job.archive)?)
            );
        }
    }
    Ok(())
}

#[cfg(all(windows, feature = "windows-ntfs"))]
#[test]
fn sparse_release_is_explicit_and_refuses_compressed_zip() -> Result<()> {
    let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
    let mut job = zip_job(root.path(), Mode::Safe);
    fixture::zip(&job.archive, ITEMS, true, false, None)?;
    let original = fs::read(&job.archive)?;
    let options = plan::ExtractionOptions {
        hole_punch: true,
        ..Default::default()
    };
    assert!(plan::plan_with_options(&job, options).is_err());
    job.mode = Mode::MaxSpace;
    let report = plan::plan_with_options(&job, options)?;
    assert!(
        report
            .refusal
            .as_deref()
            .is_some_and(|reason| reason.contains("Hole punching requires"))
    );
    assert!(extract_checked(&job, &report, true, None, |_| Ok(())).is_err());
    assert_eq!(fs::read(&job.archive)?, original);
    assert!(!job.output.exists() && !job.journal.as_ref().unwrap().exists());
    assert!(plan::plan(&job)?.refusal.is_none());
    Ok(())
}

#[cfg(all(windows, feature = "windows-ntfs-rar"))]
#[test]
fn windows_rar_recovers_after_truncation_without_a_cut_record() -> Result<()> {
    for version in [rars::ArchiveVersion::Rar40, rars::ArchiveVersion::Rar50] {
        for stored in [true, false] {
            let root = tempfile::tempdir()?;
            let mut request = zip_job(root.path(), Mode::MaxSpace);
            request.archive.set_extension("rar");
            let mut archive = rars::Builder::new(version).store(stored);
            for &(name, data) in ITEMS {
                archive.add_bytes(name.as_bytes().to_vec(), data.repeat(512), None, None)?;
            }
            archive.write_to_path(&request.archive, None)?;
            // Remove the builder's advisory producer block to exercise standard member framing.
            let parsed = rars::ArchiveReader::read_path(&request.archive)?;
            let producer = match &parsed {
                rars::Archive::Rar15To40(archive) => archive.new_subs().find_map(|sub| {
                    (sub.file.name == b"RARS")
                        .then_some(sub.file.block.offset..sub.file.packed_range.end)
                }),
                rars::Archive::Rar50Plus(archive) => archive.blocks.iter().find_map(|block| {
                    if let rars::rar50::Block::Service(service) = block
                        && service.name == b"RARS"
                    {
                        return Some(service.block.offset..service.block.data_range.end);
                    }
                    None
                }),
                _ => None,
            };
            drop(parsed);
            if let Some(producer) = producer {
                let mut bytes = fs::read(&request.archive)?;
                bytes.drain(producer);
                fs::write(&request.archive, bytes)?;
            }
            let original = fs::read(&request.archive)?;
            let reviewed = plan::plan_with_options(
                &request,
                plan::ExtractionOptions {
                    verify_first: true,
                    ..Default::default()
                },
            )?;
            assert!(
                reviewed.refusal.is_none(),
                "{version:?} {stored}: {:?}",
                reviewed.refusal
            );
            let journal = request.journal.as_deref().unwrap();
            assert!(extract_checked(&request, &reviewed, false, None, |_| Ok(())).is_err());
            assert_eq!(fs::read(&request.archive)?, original);
            assert!(!journal.exists());
            let stop = extract_checked_with_checkpoints(
                &request,
                &reviewed,
                true,
                None,
                |_| Ok(()),
                |point| {
                    ensure!(point != Boundary::CutSynced, "Simulated interruption");
                    Ok(())
                },
            )
            .unwrap_err();
            assert!(
                stop.to_string().contains("Simulated interruption"),
                "{stop:#}"
            );
            let remaining = fs::read(&request.archive)?;
            assert!(remaining.len() < original.len() && original.starts_with(&remaining));
            assert_eq!(&fs::read(journal)?[..9], b"ARCSAFE\x09\n");
            let state = verified_checkpoint(journal)?;
            assert_eq!(state["pending"], "Published");
            assert_eq!(state["completed"], 0);
            let restored = root.path().join("retained.rar");
            let recorded = fs::read(journal)?;
            assert_eq!(restore(journal, &restored)?, 1);
            assert!(fs::read(&restored)?.starts_with(&remaining));
            assert_eq!(fs::read(&request.archive)?, remaining);
            assert_eq!(fs::read(journal)?, recorded);
            let safe = Request {
                archive: restored,
                output: root.path().join("restored-out"),
                journal: None,
                mode: Mode::Safe,
            };
            extract(&safe, false, None, |_| Ok(()))?;
            assert_eq!(
                fs::read(safe.output.join(ITEMS[0].0))?,
                ITEMS[0].1.repeat(512)
            );
            resume(journal, true, None, |_| Ok(()))?;
            assert_eq!(verified_checkpoint(journal)?["done"], true);
            for &(name, data) in ITEMS {
                assert_eq!(fs::read(request.output.join(name))?, data.repeat(512));
            }
        }
    }
    Ok(())
}

#[cfg(all(windows, feature = "windows-ntfs"))]
#[test]
fn windows_zip64_admits_bzip2_and_zstandard_and_recovers_between_cuts() -> Result<()> {
    for method in [zip::CompressionMethod::Bzip2, zip::CompressionMethod::Zstd] {
        let root = tempfile::tempdir()?;
        let request = zip_job(root.path(), Mode::MaxSpace);
        let mut zip = zip::ZipWriter::new(File::create(&request.archive)?);
        for &(path, bytes) in ITEMS {
            zip.start_file(
                path,
                zip::write::SimpleFileOptions::default()
                    .compression_method(method)
                    .large_file(true),
            )?;
            zip.write_all(bytes)?;
        }
        zip.finish()?.sync_all()?;
        let reviewed = plan::plan_with_options(
            &request,
            plan::ExtractionOptions {
                verify_first: true,
                ..Default::default()
            },
        )?;
        assert!(
            reviewed.refusal.is_none(),
            "{method:?}: {:?}",
            reviewed.refusal
        );
        let error = extract_checked_with_checkpoints(
            &request,
            &reviewed,
            true,
            None,
            |_| Ok(()),
            |point| {
                ensure!(point != Boundary::CutRecorded, "Simulated interruption");
                Ok(())
            },
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("Simulated interruption"),
            "{error:#}"
        );
        let journal = request.journal.as_deref().unwrap();
        assert_eq!(verified_checkpoint(journal)?["completed"], 1);
        resume(journal, true, None, |_| Ok(()))?;
        verify_two(&request)?;
    }
    Ok(())
}

#[cfg(all(windows, feature = "windows-ntfs-seven-zip"))]
#[test]
fn windows_7z_reports_largest_solid_block_and_releases_non_solid_files() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut request = zip_job(root.path(), Mode::MaxSpace);
    request.archive.set_extension("7z");
    fixture::seven_zip(&request.archive, ITEMS, false)?;
    let before = fs::metadata(&request.archive)?.len();
    let report = plan::plan(&request)?;
    assert!(report.refusal.is_none(), "{:?}", report.refusal);
    assert!(report.largest_seven_block.is_none());
    assert!(report.cut_target(0).is_some() && report.cut_target(1).is_some());
    extract(&request, true, None, |_| Ok(()))?;
    assert!(fs::metadata(&request.archive)?.len() < before);
    verify_two(&request)?;

    request.archive = root.path().join("solid.7z");
    request.output = root.path().join("solid-output");
    request.journal = Some(root.path().join("solid.journal"));
    let small = [11u8; 2300];
    let large = [42u8; 9500];
    let tiny: &[(&str, &[u8])] = &[("a.bin", &small), ("b.bin", &small)];
    let big: &[(&str, &[u8])] = &[("c.bin", &large), ("d.bin", &large)];
    fixture::seven_zip_blocks(&request.archive, &[tiny, big])?;
    let reviewed = plan::plan(&request)?;
    assert!(reviewed.refusal.is_none(), "{:?}", reviewed.refusal);
    let block = reviewed
        .largest_seven_block
        .context("Missing largest block")?;
    let unit = fs2::statvfs(root.path())?.allocation_granularity().max(512);
    let expected = plan::MARGIN + 2 * (9500u64.div_ceil(unit) + 5) * unit;
    assert_eq!(block.unpacked_bytes, 19_000);
    assert_eq!(block.required_bytes, expected);
    assert!(reviewed.peak_extra_bytes.unwrap() >= block.required_bytes);
    assert!(reviewed.cut_target(0).is_none() && reviewed.cut_target(1).is_some());
    Ok(())
}

#[test]
fn safe_existing_policies_survive_interruption_and_preserve_source() -> Result<()> {
    use crate::ExistingFiles;
    for (policy, boundary) in [
        (ExistingFiles::Skip, Boundary::JournalCreated),
        (ExistingFiles::KeepBoth, Boundary::Staged),
        (ExistingFiles::Replace, Boundary::Staged),
        (ExistingFiles::Replace, Boundary::Renamed),
    ] {
        let root = tempfile::tempdir()?;
        let request = zip_job(root.path(), Mode::Safe);
        let items: &[(&str, &[u8])] = &[
            ("ملف.txt", b"new"),
            ("ملف (2).txt", b"separate member"),
            ("nested/a", b"standalone"),
        ];
        fixture::zip(&request.archive, items, false, false, None)?;
        let original = fs::read(&request.archive)?;
        fs::create_dir(&request.output)?;
        let existing = request.output.join("ملف.txt");
        fs::write(&existing, b"old")?;
        let reviewed = plan::plan_with_options(
            &request,
            plan::ExtractionOptions {
                existing_files: policy,
                ..Default::default()
            },
        )?;
        assert!(reviewed.refusal.is_none(), "{:?}", reviewed.refusal);
        assert!(
            extract_checked_with_checkpoints(
                &request,
                &reviewed,
                false,
                None,
                |_| Ok(()),
                |point| {
                    ensure!(point != boundary, "Simulated interruption");
                    Ok(())
                }
            )
            .is_err()
        );
        let journal = request.journal.as_deref().unwrap();
        verified_checkpoint(journal)?;
        resume(journal, false, None, |_| Ok(()))?;
        assert_eq!(fs::read(&request.archive)?, original);
        assert_eq!(
            fs::read(&existing)?,
            if policy == ExistingFiles::Replace {
                b"new"
            } else {
                b"old"
            }
        );
        assert_eq!(
            fs::read(request.output.join("ملف (2).txt"))?,
            b"separate member"
        );
        assert_eq!(fs::read(request.output.join("nested/a"))?, b"standalone");
        if policy == ExistingFiles::KeepBoth {
            assert_eq!(fs::read(request.output.join("ملف (3).txt"))?, b"new");
        }
        assert!(journal_status(journal)?.done);
    }
    Ok(())
}

#[test]
fn replacement_refuses_edits_after_preflight_or_staging() -> Result<()> {
    let root = tempfile::tempdir()?;
    let request = zip_job(root.path(), Mode::Safe);
    fixture::zip(
        &request.archive,
        &[("file.txt", b"new")],
        false,
        false,
        None,
    )?;
    fs::create_dir(&request.output)?;
    let output = request.output.join("file.txt");
    fs::write(&output, b"old")?;
    let options = plan::ExtractionOptions {
        existing_files: crate::ExistingFiles::Replace,
        ..Default::default()
    };
    let reviewed = plan::plan_with_options(&request, options)?;
    fs::write(&output, b"edit")?;
    assert!(extract_checked(&request, &reviewed, false, None, |_| Ok(())).is_err());
    assert!(!request.journal.as_ref().unwrap().exists());
    assert_eq!(fs::read(&output)?, b"edit");
    let reviewed = plan::plan_with_options(&request, options)?;
    let error = extract_checked_with_checkpoints(
        &request,
        &reviewed,
        false,
        None,
        |_| Ok(()),
        |point| {
            if point == Boundary::Staged {
                fs::write(&output, b"later edit")?;
            }
            Ok(())
        },
    )
    .unwrap_err();
    assert_eq!(
        crate::FailureKind::classify(&error),
        crate::FailureKind::Conflict
    );
    assert!(resume(request.journal.as_deref().unwrap(), false, None, |_| Ok(())).is_err());
    assert_eq!(fs::read(&output)?, b"later edit");
    Ok(())
}

#[cfg(any(target_os = "linux", all(windows, feature = "windows-ntfs")))]
#[test]
fn verify_first_detects_damage_ahead_of_the_first_cut_and_restore_rebuilds_the_prefix() -> Result<()>
{
    for zip64 in [false, true] {
        let root = tempfile::tempdir()?;
        let request = zip_job(root.path(), Mode::MaxSpace);
        fixture::zip(&request.archive, ITEMS, false, zip64, None)?;
        let original = fs::read(&request.archive)?;
        let options = plan::ExtractionOptions {
            verify_first: true,
            ..Default::default()
        };
        let pristine = plan::plan_with_options(&request, options)?;
        let earliest = pristine
            .inspection
            .entries
            .iter()
            .find(|entry| entry.ordinal == 0)
            .unwrap();
        let mut damaged = original.clone();
        damaged[earliest.extent.as_ref().unwrap().data as usize] ^= 0x80;
        fs::write(&request.archive, &damaged)?;
        let reviewed = plan::plan_with_options(&request, options)?;
        let err = extract_checked(&request, &reviewed, true, None, |_| Ok(())).unwrap_err();
        assert_eq!(
            crate::FailureKind::classify(&err),
            crate::FailureKind::Corrupt,
            "{err:#}"
        );
        let journal = request.journal.as_deref().unwrap();
        assert_eq!(fs::read(&request.archive)?, damaged);
        assert!(!journal.exists() && !request.output.exists());

        fs::write(&request.archive, &original)?;
        let reviewed = plan::plan_with_options(&request, options)?;
        let err = extract_checked_with_checkpoints(
            &request,
            &reviewed,
            true,
            None,
            |_| Ok(()),
            |boundary| {
                ensure!(
                    boundary != Boundary::Truncated,
                    "Simulated stop after the first physical cut"
                );
                Ok(())
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("Simulated stop"));
        let prefix = fs::read(&request.archive)?;
        assert!(prefix.len() < original.len());
        let recorded = fs::read(journal)?;
        let restored = root.path().join("restored.zip");
        assert_eq!(restore(journal, &restored)?, 1);
        let mut archive = zip::ZipArchive::new(File::open(&restored)?)?;
        assert_eq!(archive.len(), 1);
        let mut payload = Vec::new();
        archive.by_name(ITEMS[0].0)?.read_to_end(&mut payload)?;
        assert_eq!(payload, ITEMS[0].1);
        assert!(restore(journal, &restored).is_err());
        assert_eq!(fs::read(&request.archive)?, prefix);
        assert_eq!(fs::read(journal)?, recorded);
        resume(journal, true, None, |_| Ok(()))?;
        verify_two(&request)?;
    }
    Ok(())
}

#[test]
fn buffered_decoders_match_the_serial_reference() -> Result<()> {
    let root = tempfile::tempdir()?;
    let payload = vec![31; 256 * 1024];
    let items = [
        ("a.bin", payload.as_slice()),
        ("b.bin", payload.as_slice()),
        ("c.bin", payload.as_slice()),
        ("d.bin", payload.as_slice()),
    ];
    for format in ["zip", "zip64", "7z"] {
        let directory = root.path().join(format);
        fs::create_dir(&directory)?;
        let mut request = zip_job(&directory, Mode::Safe);
        if format == "7z" {
            request.archive.set_extension("7z");
            fixture::seven_zip_blocks(&request.archive, &[&items[..2], &items[2..]])?;
        } else {
            fixture::zip(&request.archive, &items, true, format == "zip64", None)?;
        }
        let original = fs::read(&request.archive)?;
        extract(&request, false, None, |_| Ok(()))?;
        let serial = request.output.clone();
        request.output = directory.join("parallel");
        request.journal = Some(directory.join("parallel.journal"));
        let options = plan::ExtractionOptions {
            workers: 4,
            ..Default::default()
        };
        let reviewed = plan::plan_with_options(&request, options)?;
        let mut workers = 0;
        extract_checked(&request, &reviewed, false, None, |event| {
            if let Event::DecodingBatch(count) = event {
                workers = count;
            }
            Ok(())
        })?;
        assert_eq!(workers, if format == "7z" { 2 } else { 4 });
        for (name, _) in items {
            assert_eq!(
                fs::read(request.output.join(name))?,
                fs::read(serial.join(name))?
            );
        }
        assert_eq!(fs::read(&request.archive)?, original);
    }
    Ok(())
}

#[test]
fn buffered_safe_cancels_a_batch_and_resumes_publication_in_order() -> Result<()> {
    let root = tempfile::tempdir()?;
    let request = zip_job(root.path(), Mode::Safe);
    let large = vec![31; 512 * 1024];
    let items = [
        ("large.bin", large.as_slice()),
        ("small.bin", b"small".as_slice()),
    ];
    fixture::zip(&request.archive, &items, true, false, None)?;
    let original = fs::read(&request.archive)?;
    let reviewed = plan::plan_with_options(
        &request,
        plan::ExtractionOptions {
            workers: 2,
            ..Default::default()
        },
    )?;
    let error = extract_checked(&request, &reviewed, false, None, |event| {
        ensure!(
            !matches!(event, Event::DecodingBatch(2)),
            "Canceled before decoding the batch"
        );
        Ok(())
    })
    .unwrap_err();
    assert!(format!("{error:#}").contains("Canceled before decoding the batch"));
    for (name, _) in items {
        assert!(!request.output.join(name).exists());
    }
    assert_eq!(fs::read(&request.archive)?, original);

    let journal = request.journal.as_deref().unwrap();
    let mut published = Vec::new();
    resume(journal, false, None, |event| {
        if let Event::Published(name) = event {
            published.push(name);
        }
        Ok(())
    })?;
    assert_eq!(published, ["large.bin", "small.bin"]);
    for (name, payload) in items {
        assert_eq!(fs::read(request.output.join(name))?, payload);
    }
    assert_eq!(fs::read(&request.archive)?, original);
    Ok(())
}

#[test]
fn buffered_safe_rejects_worker_decode_failure_before_publication() -> Result<()> {
    use std::io::{Seek, SeekFrom};

    let root = tempfile::tempdir()?;
    let request = zip_job(root.path(), Mode::Safe);
    let payload = vec![31; 256 * 1024];
    let items = [("a.bin", payload.as_slice()), ("b.bin", payload.as_slice())];
    fixture::zip(&request.archive, &items, true, false, None)?;
    let options = plan::ExtractionOptions {
        workers: 2,
        ..Default::default()
    };
    let reviewed = plan::plan_with_options(&request, options)?;
    let position = reviewed.inspection.entries[0].extent.as_ref().unwrap().data;
    let mut source = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&request.archive)?;
    source.seek(SeekFrom::Start(position))?;
    let mut first = [0u8];
    source.read_exact(&mut first)?;
    source.seek(SeekFrom::Start(position))?;
    source.write_all(&[first[0] | 0b110])?; // Reserved Deflate block type.
    source.sync_all()?;
    drop(source);
    let damaged = fs::read(&request.archive)?;
    let reviewed = plan::plan_with_options(&request, options)?;
    let mut batch = false;
    let mut published = false;
    let result = extract_checked(&request, &reviewed, false, None, |event| {
        batch |= matches!(event, Event::DecodingBatch(2));
        published |= matches!(event, Event::Published(_));
        Ok(())
    });
    assert!(batch && result.is_err() && !published, "{result:?}");
    for (name, _) in items {
        assert!(!request.output.join(name).exists());
    }
    assert_eq!(fs::read(&request.archive)?, damaged);
    Ok(())
}

#[cfg(any(target_os = "linux", all(windows, feature = "windows-ntfs")))]
#[test]
fn buffered_max_space_commits_only_the_current_cut_and_resumes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let request = zip_job(root.path(), Mode::MaxSpace);
    let payload = vec![71; 256 * 1024];
    let items = [
        ("a.bin", payload.as_slice()),
        ("b.bin", payload.as_slice()),
        ("c.bin", payload.as_slice()),
    ];
    fixture::zip(&request.archive, &items, true, false, None)?;
    let original = fs::read(&request.archive)?;
    let reviewed = plan::plan_with_options(
        &request,
        plan::ExtractionOptions {
            workers: 3,
            ..Default::default()
        },
    )?;
    let first_cut = reviewed.cut_target(0).unwrap() as usize;
    let mut decoded = 0;
    let error = extract_checked_with_checkpoints(
        &request,
        &reviewed,
        true,
        None,
        |event| {
            if let Event::DecodingBatch(count) = event {
                decoded = count;
            }
            Ok(())
        },
        |point| {
            ensure!(
                point != Boundary::Truncated,
                "Interrupted with buffered future members"
            );
            Ok(())
        },
    )
    .unwrap_err();
    assert!(format!("{error:#}").contains("Interrupted with buffered future members"));
    assert_eq!(decoded, 3);
    assert_eq!(fs::read(&request.archive)?, original[..first_cut]);
    let journal = request.journal.as_deref().unwrap();
    let checkpoint = verified_checkpoint(journal)?;
    assert_eq!(checkpoint["pending"], "Published");
    assert_eq!(checkpoint["completed"], 0);
    assert_eq!(fs::read(request.output.join("c.bin"))?, payload);
    assert!(!request.output.join("a.bin").exists() && !request.output.join("b.bin").exists());
    let mut resumed_in_parallel = false;
    resume(journal, true, None, |event| {
        resumed_in_parallel |= matches!(event, Event::DecodingBatch(2));
        Ok(())
    })?;
    assert!(resumed_in_parallel);
    assert!(fs::read(&request.archive)?.is_empty());
    assert_eq!(verified_checkpoint(journal)?["done"], true);
    for (name, data) in items {
        assert_eq!(fs::read(request.output.join(name))?, data);
    }
    Ok(())
}

// The parent kills this process while its archive and journal are still open.
#[test]
fn crash_child() -> Result<()> {
    let Some(root) = std::env::var_os("ARCSAFE_CRASH_ROOT") else {
        return Ok(());
    };
    let boundary = std::env::var("ARCSAFE_CRASH_BOUNDARY")?;
    let mode = if std::env::var_os("ARCSAFE_CRASH_MAX").is_some() {
        Mode::MaxSpace
    } else {
        Mode::Safe
    };
    let mut job = zip_job(Path::new(&root), mode);
    let seven = job.archive.with_extension("7z");
    if seven.is_file() {
        job.archive = seven;
    }
    extract_inner(&job, true, None, None, &mut |_| Ok(()), &mut |next| {
        if format!("{next:?}") == boundary {
            println!("ARCSAFE_CHECKPOINT");
            io::stdout().flush()?;
            io::stdin().read_exact(&mut [0])?;
            bail!("Parent released the checkpoint without killing the worker");
        }
        Ok(())
    })?;
    bail!("Expected process exit injection")
}

fn crashed(root: &Path, mode: Mode, at: Boundary) -> Result<Request> {
    let job = zip_job(root, mode);
    fixture::zip(&job.archive, ITEMS, false, false, None)?;
    kill_at_checkpoint(&job, at)?;
    Ok(job)
}

fn kill_at_checkpoint(job: &Request, at: Boundary) -> Result<()> {
    let root = job
        .archive
        .parent()
        .context("Missing test archive parent")?;
    let mut command = Command::new(std::env::current_exe()?);
    command
        .args(["--exact", "engine::tests::crash_child", "--nocapture"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .env("ARCSAFE_CRASH_ROOT", root)
        .env("ARCSAFE_CRASH_BOUNDARY", format!("{at:?}"))
        .env_remove("ARCSAFE_CRASH_MAX");
    if job.mode == Mode::MaxSpace {
        command.env("ARCSAFE_CRASH_MAX", "1");
    }
    let mut child = command.spawn().context("Cannot start crash test worker")?;
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    loop {
        let line = lines.next().context("Worker exited before checkpoint")??;
        if line.contains("ARCSAFE_CHECKPOINT") {
            break;
        }
    }
    let competing = resume(job.journal.as_deref().unwrap(), true, None, |_| Ok(()));
    child.kill().context("Cannot kill crash test worker")?;
    assert!(
        !child
            .wait()
            .context("Cannot reap crash test worker")?
            .success()
    );
    let error = competing.unwrap_err();
    assert!(
        error.chain().any(|e| e
            .downcast_ref::<io::Error>()
            .is_some_and(|e| e.raw_os_error() == fs2::lock_contended_error().raw_os_error())),
        "{error:#}"
    );
    Ok(())
}

#[cfg(all(windows, feature = "windows-ntfs-seven-zip"))]
#[test]
fn solid_seven_resumes_inside_a_block_and_on_both_sides_of_cut_recording() -> Result<()> {
    let third = [
        ("third.bin", b"third".as_slice()),
        ("fourth.bin", b"fourth".as_slice()),
    ];
    for (at, completed, pending) in [
        (Boundary::BlockMemberPublished, 1, serde_json::Value::Null),
        (Boundary::CutSynced, 1, serde_json::json!("Published")),
        (Boundary::CutRecorded, 2, serde_json::Value::Null),
    ] {
        let root = tempfile::tempdir()?;
        let mut job = zip_job(root.path(), Mode::MaxSpace);
        job.archive.set_extension("7z");
        fixture::seven_zip_blocks(&job.archive, &[ITEMS, &third])?;
        let before = fs::read(&job.archive)?;
        let report = plan::plan(&job)?;
        assert!(report.refusal.is_none(), "{:?}", report.refusal);
        let first_cut = report.inspection.entries[0].extent.as_ref().unwrap().header as usize;
        kill_at_checkpoint(&job, at)?;
        let journal = job.journal.as_deref().unwrap();
        let checked = verified_checkpoint(journal)?;
        assert_eq!(checked["completed"], completed);
        assert_eq!(checked["pending"], pending);
        let retained = if at == Boundary::BlockMemberPublished {
            before.len()
        } else {
            first_cut
        };
        assert_eq!(fs::read(&job.archive)?, before[..retained]);
        assert_eq!(fs::read(job.output.join("third.bin"))?, b"third");
        assert_eq!(
            job.output.join("fourth.bin").exists(),
            at != Boundary::BlockMemberPublished
        );
        assert!(fs::read(journal)?.starts_with(b"ARCSAFE\x06\n"));
        assert!(resume(journal, false, None, |_| Ok(())).is_err());
        resume(journal, true, None, |_| Ok(()))?;
        verify_two(&job)?;
        for (name, bytes) in third {
            assert_eq!(fs::read(job.output.join(name))?, bytes);
        }
        assert_eq!(fs::read(&job.archive)?, before[..32]);
        assert_eq!(verified_checkpoint(journal)?["done"], true);
    }
    Ok(())
}

#[cfg(all(windows, feature = "windows-ntfs-seven-zip"))]
#[test]
fn solid_seven_checks_every_published_member_before_cutting_the_block() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut job = zip_job(root.path(), Mode::MaxSpace);
    job.archive.set_extension("7z");
    fixture::seven_zip(&job.archive, ITEMS, true)?;
    let before = fs::read(&job.archive)?;
    let error = extract(&job, true, None, |event| {
        if matches!(event, Event::Published(name) if name == "second/b.txt") {
            fs::write(job.output.join("first/a.txt"), b"wrong")?;
        }
        Ok(())
    })
    .unwrap_err();
    assert!(format!("{error:#}").contains("checksum"), "{error:#}");
    assert_eq!(fs::read(&job.archive)?, before);
    assert!(verified_checkpoint(job.journal.as_deref().unwrap()).is_err());
    Ok(())
}

#[test]
fn safe_resumes_after_worker_kill_at_each_boundary() -> Result<()> {
    for at in [
        Boundary::JournalCreated,
        Boundary::StageSynced,
        Boundary::Staged,
        Boundary::Renamed,
        Boundary::DirectoriesSynced,
        Boundary::Published,
        Boundary::Done,
    ] {
        let root = tempfile::tempdir()?;
        let job = crashed(root.path(), Mode::Safe, at)?;
        let original = fs::read(&job.archive)?;
        resume(job.journal.as_deref().unwrap(), false, None, |_| Ok(()))?;
        verify_two(&job)?;
        assert_eq!(fs::read(&job.archive)?, original);
    }
    Ok(())
}

#[test]
fn safe_resume_rejects_same_size_change_to_published_file() -> Result<()> {
    let root = tempfile::tempdir()?;
    let job = crashed(root.path(), Mode::Safe, Boundary::Published)?;
    let path = job.output.join(ITEMS[0].0);
    fs::write(&path, b"other")?;
    let journal = job.journal.as_deref().unwrap();
    let error = resume(journal, false, None, |_| Ok(())).unwrap_err();
    assert!(format!("{error:#}").contains("Output checksum differs"));
    assert!(!job.output.join(ITEMS[1].0).exists());
    fs::write(path, ITEMS[0].1)?;
    resume(journal, false, None, |_| Ok(()))?;
    verify_two(&job)
}

#[test]
fn checked_resume_rejects_replacement_with_the_same_paths() -> Result<()> {
    let root = tempfile::tempdir()?;
    let job = crashed(root.path(), Mode::Safe, Boundary::JournalCreated)?;
    let journal = job.journal.as_deref().unwrap();
    let reviewed = journal_status(journal)?;
    fs::remove_file(journal)?;
    let report = plan::plan(&job)?;
    let mut source = File::open(&job.archive)?;
    drop(Journal::create(plan::prepare(&mut source, None, report)?)?);

    let error = resume_checked(journal, &reviewed, false, None, |_| Ok(())).unwrap_err();
    assert!(format!("{error:#}").contains("journal was replaced"));
    assert!(!job.output.exists());
    resume_checked(journal, &journal_status(journal)?, false, None, |_| Ok(()))?;
    verify_two(&job)
}

#[test]
fn failed_publication_preserves_existing_name_and_staged_payload() -> Result<()> {
    let root = tempfile::tempdir()?;
    let staged = root.path().join("payload.part");
    let final_path = root.path().join("final");
    fs::write(&staged, b"verified payload")?;
    fs::write(&final_path, b"already present")?;
    assert!(fsops::publish(&staged, &final_path, Mode::Safe).is_err());
    assert_eq!(fs::read(staged)?, b"verified payload");
    assert_eq!(fs::read(final_path)?, b"already present");
    Ok(())
}

#[cfg(any(target_os = "linux", all(windows, feature = "windows-ntfs")))]
#[test]
fn resume_rejects_changed_retained_zip_prefix_after_cut() -> Result<()> {
    let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
    let job = crashed(root.path(), Mode::MaxSpace, Boundary::Truncated)?;
    let mut prefix = fs::read(&job.archive)?;
    prefix[0] ^= 1;
    fs::write(&job.archive, &prefix)?;
    let error = resume(job.journal.as_deref().unwrap(), true, None, |_| Ok(())).unwrap_err();
    assert!(format!("{error:#}").contains("Retained archive bytes changed"));
    assert_eq!(fs::read(&job.archive)?, prefix);
    Ok(())
}

#[cfg(all(windows, feature = "windows-ntfs"))]
#[test]
fn ntfs_zip64_resume_checks_prefix_and_output_when_eof_rolls_back() -> Result<()> {
    let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
    let job = zip_job(root.path(), Mode::MaxSpace);
    fixture::zip(&job.archive, ITEMS, true, true, None)?;
    let original = fs::read(&job.archive)?;
    let journal = job.journal.as_deref().unwrap();
    kill_at_checkpoint(&job, Boundary::Truncated)?;
    let prefix = fs::read(&job.archive)?;
    let mut rolled_back = prefix.clone();
    rolled_back.resize(original.len(), 0);
    assert_ne!(blake3::hash(&rolled_back), blake3::hash(&original));

    let mut changed_prefix = rolled_back.clone();
    changed_prefix[0] ^= 1;
    fs::write(&job.archive, &changed_prefix)?;
    let error = resume(journal, true, None, |_| Ok(())).unwrap_err();
    assert!(format!("{error:#}").contains("Retained archive bytes changed"));
    assert_eq!(fs::read(&job.archive)?, changed_prefix);

    fs::write(&job.archive, &rolled_back[..original.len() - 1])?;
    assert!(verified_checkpoint(journal).is_err());
    fs::write(&job.archive, &rolled_back)?;
    let (name, expected) = ITEMS[1];
    let published = job.output.join(name);
    fs::write(&published, b"SECOND")?;
    assert!(verified_checkpoint(journal).is_err());
    let error = resume(journal, true, None, |_| Ok(())).unwrap_err();
    assert!(format!("{error:#}").contains("Output checksum differs"));
    assert_eq!(fs::read(&job.archive)?, rolled_back);
    fs::write(published, expected)?;

    assert_eq!(verified_checkpoint(journal)?["done"], false);
    assert!(resume(journal, false, None, |_| Ok(())).is_err());
    assert_eq!(fs::read(&job.archive)?, rolled_back);
    resume(journal, true, None, |_| Ok(()))?;
    verify_two(&job)?;
    assert_eq!(verified_checkpoint(journal)?["done"], true);
    Ok(())
}

#[cfg(all(windows, feature = "windows-ntfs"))]
#[test]
fn ntfs_zip64_rejects_tail_damage_without_published_record() -> Result<()> {
    let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
    let job = zip_job(root.path(), Mode::MaxSpace);
    fixture::zip(&job.archive, ITEMS, true, true, None)?;
    kill_at_checkpoint(&job, Boundary::Renamed)?;
    let mut changed = fs::read(&job.archive)?;
    *changed.last_mut().unwrap() ^= 1;
    fs::write(&job.archive, &changed)?;
    let journal = job.journal.as_deref().unwrap();
    assert!(verified_checkpoint(journal).is_err());
    assert!(resume(journal, true, None, |_| Ok(())).is_err());
    assert_eq!(fs::read(&job.archive)?, changed);
    Ok(())
}

// Validate both input lengths of a pending Published checkpoint even on hosts
// where policy prohibits issuing a cut. Only the test builds the shorter image.
#[test]
fn validate_pending_zip_checkpoint_before_and_after_simulated_cut() -> Result<()> {
    let root = tempfile::tempdir()?;
    let job = zip_job(root.path(), Mode::Safe);
    fixture::zip(&job.archive, ITEMS, true, true, None)?;
    let original = fs::read(&job.archive)?;
    let mut report = plan::plan(&job)?;
    assert!(report.inspection.max_refusal.is_none());
    report.mode = Mode::MaxSpace;
    report.inspection.entries.reverse();
    let plan = plan::prepare(&mut File::open(&job.archive)?, None, report)?;
    let end = plan.entries[0].extent.as_ref().unwrap().header as usize;
    let (name, bytes) = ITEMS[1];
    assert_eq!(plan.entries[0].path, name);
    let output = job.output.join(name);
    fs::create_dir_all(output.parent().unwrap())?;
    fs::write(&output, bytes)?;
    let mut journal = Journal::create(plan)?;
    journal.append(Record::Staged {
        index: 0,
        hash: blake3::hash(bytes).to_hex().to_string(),
    })?;
    journal.append(Record::Published { index: 0 })?;
    validate_resume(&journal, &mut File::open(&job.archive)?, None)?;
    let mut prefix = original[..end].to_vec();
    fs::write(&job.archive, &prefix)?;
    validate_resume(&journal, &mut File::open(&job.archive)?, None)?;
    fs::write(&output, b"change")?;
    let bad_output = validate_resume(&journal, &mut File::open(&job.archive)?, None).unwrap_err();
    assert!(format!("{bad_output:#}").contains("Output checksum differs"));
    fs::write(&output, bytes)?;
    prefix[0] ^= 1;
    fs::write(&job.archive, &prefix)?;
    let bad_source = validate_resume(&journal, &mut File::open(&job.archive)?, None).unwrap_err();
    assert!(format!("{bad_source:#}").contains("Retained archive bytes changed"));
    #[cfg(windows)]
    {
        drop(journal);
        let error = resume(job.journal.as_deref().unwrap(), true, None, |_| Ok(())).unwrap_err();
        assert!(
            format!("{error:#}").contains("Retained archive bytes changed")
                || !cfg!(feature = "windows-ntfs")
        );
        assert_eq!(fs::read(&job.archive)?, prefix);
    }
    Ok(())
}

#[cfg(any(target_os = "linux", all(windows, feature = "windows-ntfs")))]
#[test]
fn destructive_resume_at_each_boundary_without_data_loss() -> Result<()> {
    for at in [
        Boundary::JournalCreated,
        Boundary::StageSynced,
        Boundary::Staged,
        Boundary::Renamed,
        Boundary::DirectoriesSynced,
        Boundary::Published,
        Boundary::Truncated,
        Boundary::CutSynced,
        Boundary::CutRecorded,
        Boundary::Done,
    ] {
        let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
        let job = crashed(root.path(), Mode::MaxSpace, at)?;
        let copy = root.path().join("reference.zip");
        fixture::zip(&copy, ITEMS, false, false, None)?;
        let original = fs::read(copy)?;
        let shortened = fs::read(&job.archive)?;
        assert_eq!(shortened, original[..shortened.len()]);
        if matches!(
            at,
            Boundary::Truncated | Boundary::CutSynced | Boundary::CutRecorded | Boundary::Done
        ) {
            assert!(shortened.len() < original.len());
            assert_eq!(fs::read(job.output.join("second/b.txt"))?, ITEMS[1].1);
        } else {
            assert_eq!(shortened, original);
        }
        let journal = job.journal.as_deref().unwrap();
        let before_resume = journal_status(journal)
            .with_context(|| format!("Cannot inspect journal after killing worker at {at:?}"))?
            .max_space_report()
            .unwrap();
        let mut observed = None;
        resume(journal, true, None, |event| {
            if let Event::SpaceReport(report) = event {
                observed = Some(report);
            }
            Ok(())
        })?;
        assert_eq!(observed, Some(before_resume));
        let finished = journal_status(journal)
            .with_context(|| format!("Cannot inspect journal after resuming from {at:?}"))?
            .max_space_report()
            .unwrap();
        assert_eq!(finished.estimate, before_resume.estimate);
        assert_eq!(
            finished.estimate.unwrap().expected_logical_release,
            Some(original.len() as u64)
        );
        assert_eq!(finished.logical_released_bytes, original.len() as u64);
        verify_two(&job)?;
        assert_eq!(fs::metadata(job.archive)?.len(), 0);
    }
    Ok(())
}

#[test]
fn torn_journal_tail_and_unflushed_staged_name_are_recoverable() -> Result<()> {
    let root = tempfile::tempdir()?;
    let job = crashed(root.path(), Mode::Safe, Boundary::Staged)?;
    let path = job.journal.as_deref().unwrap();
    let stage = stage_file(&Journal::open(&fsops::target(path)?, false)?.plan);
    fs::remove_file(stage)?;
    let mut file = OpenOptions::new().append(true).open(path)?;
    file.write_all(&18u32.to_le_bytes())?;
    file.write_all(b"{\"torn")?;
    file.sync_all()?;
    drop(file);
    resume(path, false, None, |_| Ok(()))?;
    verify_two(&job)
}

#[cfg(any(target_os = "linux", all(windows, feature = "windows-ntfs")))]
#[test]
fn torn_cut_record_and_modified_final_are_detected() -> Result<()> {
    let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
    let job = crashed(root.path(), Mode::MaxSpace, Boundary::CutSynced)?;
    let journal = job.journal.as_deref().unwrap();
    let len = fs::metadata(&job.archive)?.len();
    let mut file = OpenOptions::new().append(true).open(journal)?;
    file.write_all(&[31, 0, 0, 0, b'{', b'"'])?;
    file.sync_all()?;
    drop(file);
    fs::write(job.output.join("second/b.txt"), b"tamper")?;
    assert!(resume(journal, true, None, |_| Ok(())).is_err());
    assert_eq!(fs::metadata(&job.archive)?.len(), len);
    fs::write(job.output.join("second/b.txt"), b"second")?;
    resume(journal, true, None, |_| Ok(()))?;
    verify_two(&job)
}

#[cfg(any(target_os = "linux", all(windows, feature = "windows-ntfs")))]
#[test]
fn final_is_read_again_at_the_last_pre_cut_boundary() -> Result<()> {
    let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
    let job = zip_job(root.path(), Mode::MaxSpace);
    fixture::zip(&job.archive, ITEMS, false, false, None)?;
    let original = fs::read(&job.archive)?;
    let report = plan::plan(&job)?;
    let error = extract_checked_with_checkpoints(
        &job,
        &report,
        true,
        None,
        |_| Ok(()),
        |boundary| {
            if boundary == Boundary::BeforeTruncate {
                fs::write(job.output.join("second/b.txt"), b"tamper")?;
            }
            Ok(())
        },
    )
    .unwrap_err();
    assert!(format!("{error:#}").contains("checksum"), "{error:#}");
    assert_eq!(fs::read(&job.archive)?, original);
    fs::write(job.output.join("second/b.txt"), b"second")?;
    resume(job.journal.as_deref().unwrap(), true, None, |_| Ok(()))?;
    verify_two(&job)
}

#[test]
fn damaged_journal_plan_and_intermediate_frames_are_rejected() -> Result<()> {
    let root = tempfile::tempdir()?;
    let job = crashed(root.path(), Mode::Safe, Boundary::Published)?;
    let journal = job.journal.as_deref().unwrap();
    let original = fs::read(journal)?;
    let source = fs::read(&job.archive)?;
    let published = fs::read(job.output.join("first/a.txt"))?;
    let first_frame_end = 13 + u32::from_le_bytes(original[9..13].try_into()?) as usize + 32;
    for offset in [0, 9, first_frame_end - 1, first_frame_end + 4] {
        let mut damaged = original.clone();
        damaged[offset] ^= 1;
        fs::write(journal, &damaged)?;
        assert!(resume(journal, false, None, |_| Ok(())).is_err());
        assert!(verified_checkpoint(journal).is_err());
        assert_eq!(fs::read(journal)?, damaged);
        assert_eq!(fs::read(&job.archive)?, source);
        assert_eq!(fs::read(job.output.join("first/a.txt"))?, published);
    }
    fs::write(journal, &original[..12])?;
    assert!(resume(journal, false, None, |_| Ok(())).is_err());
    fs::write(journal, original)?;
    resume(journal, false, None, |_| Ok(()))?;
    verify_two(&job)
}

#[cfg(any(target_os = "linux", all(windows, feature = "windows-ntfs")))]
#[test]
fn crc_corruption_prevents_first_cut() -> Result<()> {
    let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
    let job = zip_job(root.path(), Mode::MaxSpace);
    fixture::zip(&job.archive, ITEMS, false, false, None)?;
    let mut damaged = fs::read(&job.archive)?;
    let at = damaged
        .windows(6)
        .position(|bytes| bytes == b"second")
        .unwrap();
    // Replace payload, keeping central and local CRCs identical.
    let payload = damaged[at + 6..]
        .windows(6)
        .position(|bytes| bytes == b"second")
        .unwrap()
        + at
        + 6;
    damaged[payload] ^= 1;
    fs::write(&job.archive, &damaged)?;
    assert!(
        format!("{:#}", extract(&job, true, None, |_| Ok(())).unwrap_err())
            .contains("CRC mismatch")
    );
    assert_eq!(fs::read(&job.archive)?, damaged);
    assert!(!job.output.join("second/b.txt").exists());
    Ok(())
}

#[test]
fn changed_source_and_full_bad_journal_frame_are_rejected() -> Result<()> {
    let root = tempfile::tempdir()?;
    let job = crashed(root.path(), Mode::Safe, Boundary::Published)?;
    let journal = job.journal.as_deref().unwrap();
    let mut bytes = fs::read(journal)?;
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    fs::write(journal, bytes)?;
    assert!(
        format!(
            "{:#}",
            resume(journal, false, None, |_| Ok(())).unwrap_err()
        )
        .contains("checksum")
    );
    let root = tempfile::tempdir()?;
    let job = crashed(root.path(), Mode::Safe, Boundary::StageSynced)?;
    let modified = fs::metadata(&job.archive)?.modified()?;
    let mut bytes = fs::read(&job.archive)?;
    bytes[0] ^= 1;
    fs::write(&job.archive, bytes)?;
    File::options()
        .write(true)
        .open(&job.archive)?
        .set_modified(modified)?;
    let error = resume(job.journal.as_deref().unwrap(), false, None, |_| Ok(())).unwrap_err();
    assert!(
        format!("{error:#}").contains("fingerprint differs"),
        "{error:#}"
    );
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn seven_zip_recovers_after_its_first_packed_stream_is_released() -> Result<()> {
    let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
    let mut job = zip_job(root.path(), Mode::MaxSpace);
    job.archive.set_extension("7z");
    fixture::seven_zip(&job.archive, ITEMS, false)?;
    let start = fs::metadata(&job.archive)?.len();
    let failure = extract_inner(&job, true, None, None, &mut |_| Ok(()), &mut |at| {
        if at == Boundary::Truncated {
            bail!("interrupted");
        }
        Ok(())
    });
    assert!(format!("{:#}", failure.unwrap_err()).contains("interrupted"));
    assert!(fs::metadata(&job.archive)?.len() < start);
    resume(job.journal.as_deref().unwrap(), true, None, |_| Ok(()))?;
    verify_two(&job)
}

#[cfg(target_os = "linux")]
#[test]
fn tar_resumes_after_cut_and_stops_on_changed_payload() -> Result<()> {
    let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
    let mut job = zip_job(root.path(), Mode::MaxSpace);
    job.archive.set_extension("tar");
    fixture::tar(&job.archive, ITEMS)?;
    let start = fs::metadata(&job.archive)?.len();
    let failure = extract_inner(&job, true, None, None, &mut |_| Ok(()), &mut |at| {
        if at == Boundary::CutSynced {
            bail!("interrupted");
        }
        Ok(())
    });
    assert!(format!("{:#}", failure.unwrap_err()).contains("interrupted"));
    assert!(fs::metadata(&job.archive)?.len() < start);
    resume(job.journal.as_deref().unwrap(), true, None, |_| Ok(()))?;
    verify_two(&job)?;

    let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
    let mut job = zip_job(root.path(), Mode::MaxSpace);
    job.archive.set_extension("tar");
    fixture::tar(&job.archive, ITEMS)?;
    let start = fs::metadata(&job.archive)?.len();
    let report = plan::plan(&job)?;
    let at = report.inspection.entries[0].extent.as_ref().unwrap().data;
    let error = extract(&job, true, None, |event| {
        if matches!(event, Event::File { .. }) {
            use std::io::{Seek, SeekFrom};
            let mut file = OpenOptions::new().write(true).open(&job.archive)?;
            file.seek(SeekFrom::Start(at))?;
            file.write_all(b"!")?;
        }
        Ok(())
    })
    .unwrap_err();
    assert_eq!(
        error
            .downcast_ref::<arcsafe_formats::Damage>()
            .map(|damage| damage.0),
        Some("Archive payload digest mismatch"),
        "{error:#}"
    );
    assert_eq!(fs::metadata(&job.archive)?.len(), start);
    assert!(!job.output.join("second/b.txt").exists());
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn seven_zip_corrupt_block_does_not_allow_a_cut() -> Result<()> {
    let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
    let mut job = zip_job(root.path(), Mode::MaxSpace);
    job.archive.set_extension("7z");
    fixture::seven_zip(&job.archive, ITEMS, false)?;
    let report = plan::plan(&job)?;
    let at = report.inspection.entries[0].extent.as_ref().unwrap().data;
    let mut bytes = fs::read(&job.archive)?;
    bytes[at as usize] ^= 0xff;
    fs::write(&job.archive, &bytes)?;
    assert!(extract(&job, true, None, |_| Ok(())).is_err());
    assert_eq!(fs::read(&job.archive)?, bytes);
    assert!(!job.output.join("second/b.txt").exists());
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn final_is_rechecked_after_publication_and_before_cut() -> Result<()> {
    let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
    let job = zip_job(root.path(), Mode::MaxSpace);
    fixture::zip(&job.archive, ITEMS, false, false, None)?;
    let original = fs::read(&job.archive)?;
    let error = extract(&job, true, None, |event| {
        if let Event::Published(path) = event {
            fs::write(job.output.join(path), b"tamper")?;
        }
        Ok(())
    })
    .unwrap_err();
    assert!(format!("{error:#}").contains("checksum"));
    assert_eq!(fs::read(&job.archive)?, original);
    Ok(())
}

#[cfg(all(windows, feature = "windows-ntfs"))]
#[test]
fn removal_requires_max_space_and_separate_consent() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut job = zip_job(root.path(), Mode::Safe);
    fixture::zip(&job.archive, ITEMS, true, false, None)?;
    let bytes = fs::read(&job.archive)?;
    let consent = ExtractionConsent::RemoveAfterVerification;
    let safe = plan::plan(&job)?;
    assert!(extract_checked(&job, &safe, consent, None, |_| Ok(())).is_err());
    assert_eq!(bytes, fs::read(&job.archive)?);
    job.mode = Mode::MaxSpace;
    let reviewed = plan::plan(&job)?;
    assert!(extract_checked(&job, &reviewed, false, None, |_| Ok(())).is_err());
    assert_eq!(bytes, fs::read(&job.archive)?);
    let neighbor = root.path().join("sample.zip.002.bak");
    fs::write(&neighbor, &bytes)?;
    let mut finished = false;
    extract_checked(&job, &reviewed, consent, None, |event| {
        if matches!(event, Event::Finished) {
            finished = true;
        }
        Ok(())
    })?;
    assert!(finished && !job.archive.try_exists()?);
    assert_eq!(bytes, fs::read(&neighbor)?);
    verify_two(&job)?;
    assert!(journal_status(job.journal.as_ref().unwrap())?.done);
    Ok(())
}

#[cfg(all(windows, feature = "windows-ntfs"))]
#[test]
fn removal_keeps_checkpoint_and_requires_resume_consent() -> Result<()> {
    let root = tempfile::tempdir()?;
    let job = zip_job(root.path(), Mode::MaxSpace);
    fixture::zip(&job.archive, ITEMS, true, false, None)?;
    let original = job.archive.metadata()?.len();
    let consent = ExtractionConsent::RemoveAfterVerification;
    let reviewed = plan::plan(&job)?;
    let failed = extract_checked_with_checkpoints(
        &job,
        &reviewed,
        consent,
        None,
        |_| Ok(()),
        |point| {
            ensure!(point != Boundary::CutRecorded, "Interrupted after cut");
            Ok(())
        },
    );
    assert!(
        failed
            .unwrap_err()
            .to_string()
            .contains("Interrupted after cut")
    );
    let retained = job.archive.metadata()?.len();
    assert!(retained > 0 && retained < original);
    let journal = job.journal.as_ref().unwrap();
    let status = journal_status(journal)?;
    assert!(!status.done);
    assert!(resume_checked(journal, &status, false, None, |_| Ok(())).is_err());
    assert_eq!(retained, job.archive.metadata()?.len());
    resume_checked(journal, &status, consent, None, |_| Ok(()))?;
    verify_two(&job)?;
    assert!(!job.archive.try_exists()?);
    fs::write(&job.archive, b"replacement")?;
    assert!(resume_checked(journal, &status, consent, None, |_| Ok(())).is_err());
    assert_eq!(fs::read(&job.archive)?, b"replacement");
    Ok(())
}

#[cfg(all(windows, feature = "windows-ntfs"))]
#[test]
fn removal_rechecks_outputs_before_unlink() -> Result<()> {
    let root = tempfile::tempdir()?;
    let job = zip_job(root.path(), Mode::MaxSpace);
    fixture::zip(&job.archive, ITEMS, false, false, None)?;
    let reviewed = plan::plan(&job)?;
    let error = extract_checked_with_checkpoints(
        &job,
        &reviewed,
        ExtractionConsent::RemoveAfterVerification,
        None,
        |_| Ok(()),
        |point| {
            if point == Boundary::Done {
                fs::write(job.output.join("first/a.txt"), b"wrong")?;
            }
            Ok(())
        },
    )
    .unwrap_err();
    assert!(error.is::<CleanupFailure>(), "{error:#}");
    assert!(job.archive.try_exists()?);
    Ok(())
}

#[cfg(all(windows, feature = "windows-ntfs"))]
#[test]
fn removal_accepts_download_metadata_but_refuses_extra_payloads() -> Result<()> {
    for zone in [false, true] {
        let root = tempfile::tempdir()?;
        let job = zip_job(root.path(), Mode::MaxSpace);
        fixture::zip(&job.archive, ITEMS, true, false, None)?;
        let before = fs::read(&job.archive)?;
        let stream = if zone { "Zone.Identifier" } else { "extra" };
        let named = format!("{}:{stream}", job.archive.display());
        fs::write(&named, b"[ZoneTransfer]\r\nZoneId=3\r\n")?;
        let reviewed = plan::plan(&job)?;
        let result = extract_checked(
            &job,
            &reviewed,
            ExtractionConsent::RemoveAfterVerification,
            None,
            |_| Ok(()),
        );
        if zone {
            result?;
            assert!(!job.archive.try_exists()?);
            verify_two(&job)?;
        } else {
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("extra data streams")
            );
            assert_eq!(fs::read(&job.archive)?, before);
            assert!(fs::read(&named)?.starts_with(b"[ZoneTransfer]"));
        }
    }
    Ok(())
}

#[cfg(all(windows, feature = "windows-ntfs"))]
#[test]
fn removal_finishes_sparse_archives_after_output_verification() -> Result<()> {
    let root = tempfile::tempdir()?;
    let job = zip_job(root.path(), Mode::MaxSpace);
    let data = vec![5; 5 * 1024 * 1024];
    fixture::zip(&job.archive, &[("big.bin", &data)], false, false, None)?;
    let reviewed = plan::plan_with_options(
        &job,
        plan::ExtractionOptions {
            hole_punch: true,
            ..Default::default()
        },
    )?;
    let mut hole = false;
    extract_checked_with_checkpoints(
        &job,
        &reviewed,
        ExtractionConsent::RemoveAfterVerification,
        None,
        |_| Ok(()),
        |point| {
            if point == Boundary::HoleRecorded {
                hole = true;
                assert!(job.archive.try_exists()?);
            }
            Ok(())
        },
    )?;
    assert!(hole && !job.archive.try_exists()?);
    assert_eq!(fs::read(job.output.join("big.bin"))?, data);
    let status = diagnose_recovery(job.journal.as_ref().unwrap())
        .operation
        .unwrap();
    assert!(status.done && status.issues.is_empty() && status.source_required.is_empty());
    Ok(())
}

#[test]
fn staged_reserve_tracks_live_quota_and_independent_journal() -> Result<()> {
    let options = plan::ExtractionOptions {
        extra_reserve_bytes: 65536,
        ..Default::default()
    };
    let bytes = 4097;
    let unit = 4096;
    let required = options.extra_reserve_bytes + 3 * unit;
    // The caller can have less space than the disk. Change that quota between
    // writes, with the volume otherwise unchanged.
    let mut quota = required;
    let disk = required * 2;
    let output = |limit| options.check_keep_free_with(bytes, false, || Ok((disk.min(limit), unit)));
    output(quota)?;
    quota -= 1;
    assert_eq!(
        output(quota)
            .unwrap_err()
            .downcast::<Refusal>()
            .unwrap()
            .kind,
        RefusalKind::OutputSpace {
            available: quota,
            required
        }
    );
    // A redirected path can name a different, spacious volume. Until
    // this payload closes, its pinned query must still reject the write.
    let volumes = [(quota, unit), (disk, unit)];
    let mut named = 0;
    let pinned = named;
    named = 1;
    options.check_keep_free_with(bytes, false, || Ok(volumes[named]))?;
    assert!(
        options
            .check_keep_free_with(bytes, false, || Ok(volumes[pinned]))
            .is_err()
    );
    output(disk)?;
    let journal = options.check_keep_free_with(bytes, true, || Ok((0, unit)));
    assert_eq!(
        journal.unwrap_err().downcast::<Refusal>().unwrap().kind,
        RefusalKind::JournalSpace {
            available: 0,
            required
        }
    );
    let failed =
        options.check_keep_free_with(bytes, false, || Err(io::ErrorKind::PermissionDenied.into()));
    assert_eq!(
        failed.unwrap_err().downcast::<io::Error>().unwrap().kind(),
        io::ErrorKind::PermissionDenied
    );
    plan::ExtractionOptions::default().check_keep_free_with(bytes, false, || {
        panic!("no reserve must not query the volume")
    })
}

#[cfg(windows)]
#[test]
fn staged_volume_is_per_handle_and_requires_a_known_output() -> Result<()> {
    let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
    let path = root.path().join("payload.part");
    use std::os::windows::fs::OpenOptionsExt;
    let file = OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .share_mode(1)
        .open(&path)?;
    let size = COPY_BUFFER_BYTES + 1;
    assert!(stage_volume(&file, root.path(), size, 0).is_none());
    assert!(stage_volume(&file, root.path(), COPY_BUFFER_BYTES, 1).is_none());
    let query = stage_volume(&file, root.path(), size, 1).context("Expected local volume")?;
    let stats = fs2::statvfs(root.path())?;
    assert_eq!(query.query()?.1, stats.allocation_granularity());

    // The original handle still resolves to its volume. A new discovery
    // through a missing directory cannot inherit a previous member's root.
    let missing = root.path().join("missing");
    assert!(stage_volume(&file, &missing, size, 1).is_none());
    let options = plan::ExtractionOptions {
        extra_reserve_bytes: 1,
        ..Default::default()
    };
    assert!(fs::rename(&path, root.path().join("moved")).is_err());
    options.check_keep_free(root.path(), size, false)?;
    options.check_keep_free_with(size, false, || query.query())?;
    Ok(())
}

#[cfg(all(windows, feature = "windows-ntfs"))]
#[test]
fn sampling_cancel_before_release_keeps_source_and_resumes() -> Result<()> {
    let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
    let job = zip_job(root.path(), Mode::MaxSpace);
    let data = vec![23; 512 * 1024];
    fixture::zip(&job.archive, &[("payload", &data)], false, false, None)?;
    let original = fs::read(&job.archive)?;
    let mut synced = false;
    let error = extract_checked_with_checkpoints(
        &job,
        &plan::plan(&job)?,
        true,
        None,
        |event| {
            ensure!(!matches!(event, Event::SpaceSample(_)), "Cancel on sample");
            Ok(())
        },
        |point| {
            if point == Boundary::StageWriting {
                std::thread::sleep(std::time::Duration::from_millis(260));
            }
            synced |= point == Boundary::StageSynced;
            Ok(())
        },
    )
    .unwrap_err();
    assert!(format!("{error:#}").contains("Cancel on sample"));
    assert!(!synced && !job.output.join("payload").exists());
    assert_eq!(fs::read(&job.archive)?, original);
    let journal = job.journal.as_deref().unwrap();
    assert!(resume(journal, false, None, |_| Ok(())).is_err());
    assert_eq!(fs::read(&job.archive)?, original);
    resume(journal, true, None, |_| Ok(()))?;
    assert_eq!(fs::read(job.output.join("payload"))?, data);
    assert!(journal_status(journal)?.done);
    Ok(())
}

#[cfg(all(windows, feature = "windows-ntfs"))]
#[test]
fn sampling_restarts_after_wait_and_preserves_event_order() -> Result<()> {
    let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
    let job = zip_job(root.path(), Mode::MaxSpace);
    fixture::zip(&job.archive, ITEMS, false, false, None)?;
    let options = plan::ExtractionOptions {
        wait_for_space: true,
        ..Default::default()
    };
    let mut injected = false;
    let mut events = Vec::new();
    let mut sampled = false;
    extract_checked_with_checkpoints(
        &job,
        &plan::plan_with_options(&job, options)?,
        true,
        None,
        |event| {
            match event {
                Event::Journal(_) => {
                    sampled = false;
                    events.push("open");
                }
                Event::WaitingForSpace { required, .. } => {
                    assert_eq!(required, Some(1));
                    events.push("wait");
                }
                Event::SpaceAvailable => events.push("available"),
                Event::SpaceSample(_) => sampled = true,
                Event::Finished => {
                    assert!(sampled);
                    events.push("done");
                }
                _ => {}
            }
            Ok(())
        },
        |point| {
            if point == Boundary::StageSynced && !injected {
                injected = true;
                return Err(Refusal::new(
                    RefusalKind::OutputSpace {
                        available: 0,
                        required: 1,
                    },
                    "Injected space failure",
                )
                .into());
            }
            Ok(())
        },
    )?;
    assert_eq!(events, ["open", "wait", "available", "open", "done"]);
    verify_two(&job)
}
