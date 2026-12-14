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
    assert!(fsops::publish(&staged, &final_path).is_err());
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
    validate_resume(&mut journal, &mut File::open(&job.archive)?, None)?;
    let mut prefix = original[..end].to_vec();
    fs::write(&job.archive, &prefix)?;
    validate_resume(&mut journal, &mut File::open(&job.archive)?, None)?;
    fs::write(&output, b"change")?;
    let bad_output =
        validate_resume(&mut journal, &mut File::open(&job.archive)?, None).unwrap_err();
    assert!(format!("{bad_output:#}").contains("Output checksum differs"));
    fs::write(&output, bytes)?;
    prefix[0] ^= 1;
    fs::write(&job.archive, &prefix)?;
    let bad_source =
        validate_resume(&mut journal, &mut File::open(&job.archive)?, None).unwrap_err();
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
    assert!(format!("{error:#}").contains("Payload digest mismatch"));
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
