use anyhow::{Result, ensure};
use arcsafe_core::{
    Event, IntegrityReport, Mode, Request, check_integrity, extract, journal_path, plan, resume,
    verified_checkpoint,
};
use arcsafe_testsupport as fixture;
use std::{
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const VOLUME: usize = 64 * 1024;

fn parts(root: &Path, profile: &str, entries: &[(&str, &[u8])]) -> Result<Vec<PathBuf>> {
    let numbered =
        |chunks: Vec<Vec<u8>>, name: &dyn Fn(usize, usize) -> String| -> Result<Vec<PathBuf>> {
            let count = chunks.len();
            ensure!(count >= 3, "Fixture must contain at least three volumes");
            chunks
                .into_iter()
                .enumerate()
                .map(|(index, data)| {
                    let path = root.join(name(index, count));
                    fs::write(&path, data)?;
                    Ok(path)
                })
                .collect()
        };
    if matches!(
        profile,
        "rar5" | "rar4" | "rar5-compressed" | "rar4-compressed"
    ) {
        let format = if profile.starts_with("rar5") {
            rars::ArchiveVersion::Rar50
        } else {
            rars::ArchiveVersion::Rar40
        };
        let mut builder = rars::Builder::new(format)
            .store(!profile.ends_with("compressed"))
            .volume_size(Some(VOLUME));
        for &(name, data) in entries {
            builder.add_bytes(name.as_bytes().to_vec(), data.to_vec(), None, None)?;
        }
        let volumes = builder.build_volumes(None)?;
        return numbered(volumes, &|index, _| {
            if profile.starts_with("rar5") {
                format!("sample.part{}.rar", index + 1)
            } else if index == 0 {
                "sample.rar".into()
            } else {
                format!("sample.r{:02}", index - 1)
            }
        });
    }
    let original = root.join("reference");
    let seven = matches!(profile, "7z" | "7z-independent");
    if seven {
        fixture::seven_zip(&original, entries, profile == "7z")?;
    } else {
        fixture::zip(
            &original,
            entries,
            false,
            matches!(profile, "zip64" | "z64"),
            None,
        )?;
    }
    let mut bytes = fs::read(&original)?;
    if matches!(profile, "z01" | "z64") {
        bytes = to_pkware_disks(bytes, entries.len(), profile == "z64");
        return numbered(
            bytes.chunks(VOLUME).map(<[u8]>::to_vec).collect(),
            &|index, total| {
                if index + 1 == total {
                    "sample.zip".into()
                } else {
                    format!("sample.z{:02}", index + 1)
                }
            },
        );
    }
    let ext = if seven { "7z" } else { "zip" };
    numbered(
        bytes.chunks(VOLUME).map(<[u8]>::to_vec).collect(),
        &|index, _| format!("sample.{ext}.{:03}", index + 1),
    )
}

fn to_pkware_disks(zip: Vec<u8>, entries: usize, wide: bool) -> Vec<u8> {
    fn word(bytes: &[u8], at: usize) -> usize {
        u16::from_le_bytes(bytes[at..at + 2].try_into().unwrap()).into()
    }
    fn dword(bytes: &[u8], at: usize) -> usize {
        u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize
    }
    let mut bytes = b"PK\x07\x08".to_vec();
    bytes.extend(zip);
    let end = bytes.len() - 22;
    let central = 4 + dword(&bytes, end + 16);
    let disk = end / VOLUME;
    assert_eq!(central / VOLUME, disk);
    let mut at = central;
    for _ in 0..entries {
        assert_eq!(&bytes[at..at + 4], b"PK\x01\x02");
        let local = dword(&bytes, at + 42) + 4;
        bytes[at + 34..at + 36].copy_from_slice(&((local / VOLUME) as u16).to_le_bytes());
        bytes[at + 42..at + 46].copy_from_slice(&((local % VOLUME) as u32).to_le_bytes());
        at += 46 + word(&bytes, at + 28) + word(&bytes, at + 30) + word(&bytes, at + 32);
    }
    assert_eq!(at, end);
    bytes[end + 4..end + 6].copy_from_slice(&(disk as u16).to_le_bytes());
    bytes[end + 6..end + 8].copy_from_slice(&(disk as u16).to_le_bytes());
    bytes[end + 16..end + 20].copy_from_slice(&((central % VOLUME) as u32).to_le_bytes());
    if wide {
        let footer = bytes.split_off(end);
        bytes.extend(b"PK\x06\x06");
        bytes.extend(44u64.to_le_bytes());
        bytes.extend(45u16.to_le_bytes());
        bytes.extend(45u16.to_le_bytes());
        bytes.extend((disk as u32).to_le_bytes());
        bytes.extend((disk as u32).to_le_bytes());
        for field in [entries, entries, end - central, central % VOLUME] {
            bytes.extend((field as u64).to_le_bytes());
        }
        bytes.extend(b"PK\x06\x07");
        bytes.extend((disk as u32).to_le_bytes());
        bytes.extend(((end % VOLUME) as u64).to_le_bytes());
        bytes.extend(((disk + 1) as u32).to_le_bytes());
        bytes.extend(footer);
    }
    bytes
}

#[test]
fn encrypted_pkware_zip_sets_are_verified_and_preserved() -> Result<()> {
    let password = "fixture-password";
    let payload = vec![37u8; 3 * VOLUME + 1024];
    for wide in [false, true] {
        let base = tempfile::tempdir()?;
        let original = base.path().join("reference.zip");
        fixture::zip(
            &original,
            &[("payload.bin", &payload)],
            false,
            wide,
            Some(password),
        )?;
        let bytes = to_pkware_disks(fs::read(original)?, 1, wide);
        let count = bytes.chunks(VOLUME).count();
        let mut volumes = Vec::new();
        for (index, chunk) in bytes.chunks(VOLUME).enumerate() {
            let name = if index + 1 == count {
                "sample.zip".into()
            } else {
                format!("sample.z{:02}", index + 1)
            };
            let path = base.path().join(name);
            fs::write(&path, chunk)?;
            volumes.push(path);
        }
        let req = Request {
            archive: volumes[1].clone(),
            output: base.path().join("output"),
            journal: None,
            mode: Mode::Safe,
        };
        let secret = Some(password.as_bytes());
        assert!(matches!(
            check_integrity(&req.archive, secret),
            IntegrityReport::Healthy { .. }
        ));
        let report =
            arcsafe_core::plan_with_credentials(&req, Default::default(), None, &[], secret)?;
        assert!(report.refusal.is_none(), "{:?}", report.refusal);
        arcsafe_core::extract_checked(&req, &report, false, secret, |_| Ok(()))?;
        assert_eq!(fs::read(req.output.join("payload.bin"))?, payload);
        for (path, chunk) in volumes.iter().zip(bytes.chunks(VOLUME)) {
            assert_eq!(fs::read(path)?, chunk);
        }
    }
    Ok(())
}

#[test]
fn encrypted_rar_volume_sets_are_verified_and_preserved() -> Result<()> {
    let password = b"fixture-password";
    let payload = vec![37u8; 3 * VOLUME + 1024];
    for version in [rars::ArchiveVersion::Rar40, rars::ArchiveVersion::Rar50] {
        let base = tempfile::tempdir()?;
        let mut builder = rars::Builder::new(version)
            .store(true)
            .volume_size(Some(VOLUME))
            .password(Some(password.to_vec()))
            .header_encryption(true);
        builder.add_bytes(b"payload.bin".to_vec(), payload.clone(), None, None)?;
        let bytes = builder.build_volumes(None)?;
        assert!(bytes.len() >= 3);
        let mut volumes = Vec::new();
        for (index, data) in bytes.iter().enumerate() {
            let name = if version == rars::ArchiveVersion::Rar50 {
                format!("sample.part{}.rar", index + 1)
            } else if index == 0 {
                "sample.rar".into()
            } else {
                format!("sample.r{:02}", index - 1)
            };
            let path = base.path().join(name);
            fs::write(&path, data)?;
            volumes.push(path);
        }
        let req = Request {
            archive: volumes[1].clone(),
            output: base.path().join("output"),
            journal: None,
            mode: Mode::Safe,
        };
        assert!(matches!(
            check_integrity(&req.archive, Some(password)),
            IntegrityReport::Healthy { .. }
        ));
        let report = arcsafe_core::plan_with_credentials(
            &req,
            Default::default(),
            None,
            &[],
            Some(password),
        )?;
        assert!(report.refusal.is_none(), "{:?}", report.refusal);
        arcsafe_core::extract_checked(&req, &report, false, Some(password), |_| Ok(()))?;
        assert_eq!(fs::read(req.output.join("payload.bin"))?, payload);
        for (path, data) in volumes.iter().zip(bytes.iter()) {
            assert_eq!(fs::read(path)?, *data);
        }
    }
    Ok(())
}

#[test]
fn extract_here_from_a_middle_zip64_part_keeps_the_entire_set() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let filler = vec![41; 3 * VOLUME + 19];
    let path = "مجلد/بيانات.bin";
    let parts = parts(root, "zip64", &[(path, &filler)])?;
    let before = parts
        .iter()
        .map(fs::read)
        .collect::<std::io::Result<Vec<_>>>()?;
    let req = Request {
        archive: parts[1].clone(),
        output: root.join("unused"),
        journal: None,
        mode: Mode::Safe,
    };
    let options = arcsafe_core::ExtractionOptions {
        archive_parent: true,
        ..Default::default()
    };
    let report = arcsafe_core::plan_with_options(&req, options)?;
    assert_eq!(report.inspection.volume_count, Some(parts.len()));
    assert_eq!(report.archive, arcsafe_core::archive_path(&parts[0])?);
    arcsafe_core::extract_checked(&req, &report, false, None, |_| Ok(()))?;
    assert!(arcsafe_core::journal_status(&report.journal)?.done);
    assert_eq!(fs::read(root.join(path))?, filler);
    for (part, original) in parts.iter().zip(before) {
        assert_eq!(fs::read(part)?, original);
    }
    Ok(())
}

#[test]
fn checksum_manifest_must_cover_every_physical_part() -> Result<()> {
    use arcsafe_core::{SourceChecksum, plan_with_source_checksum};
    let dir = tempfile::tempdir()?;
    let large = vec![42; 4 * VOLUME];
    let volumes = parts(dir.path(), "zip64", &[("payload.bin", &large)])?;
    let job = Request {
        archive: volumes[1].clone(),
        output: dir.path().join("output"),
        journal: None,
        mode: Mode::Safe,
    };
    let sfv = dir.path().join("parts.sfv");
    let mut lines = Vec::new();
    for part in &volumes {
        lines.push(format!(
            "{} {:08X}\n",
            part.file_name().unwrap().to_str().unwrap(),
            crc32fast::hash(&fs::read(part)?)
        ));
    }
    let checksum = SourceChecksum::File(sfv.clone());
    fs::write(&sfv, lines[1..].concat())?;
    assert!(plan_with_source_checksum(&job, Default::default(), Some(&checksum)).is_err());
    fs::write(&sfv, lines.concat())?;
    let report = plan_with_source_checksum(&job, Default::default(), Some(&checksum))?;
    assert_eq!(report.checked_source_count(), volumes.len());
    arcsafe_core::extract_checked(&job, &report, false, None, |_| Ok(()))?;
    assert_eq!(fs::read(job.output.join("payload.bin"))?, large);
    Ok(())
}

#[cfg(all(windows, feature = "windows-ntfs-split-zip"))]
#[test]
fn split_cut_rechecks_published_bytes_before_releasing_any_part() -> Result<()> {
    let root = tempfile::tempdir()?;
    let large = vec![42; 4 * VOLUME];
    let volumes = parts(
        root.path(),
        "zip64",
        &[("large", &large), ("last", b"right")],
    )?;
    let before = volumes
        .iter()
        .map(fs::read)
        .collect::<std::io::Result<Vec<_>>>()?;
    let job = Request {
        archive: volumes[1].clone(),
        output: root.path().join("out"),
        journal: None,
        mode: Mode::MaxSpace,
    };
    let report = plan(&job)?;
    assert!(report.refusal.is_none(), "{:?}", report.refusal);
    let err = arcsafe_core::extract_checked_with_checkpoints(
        &job,
        &report,
        true,
        None,
        |_| Ok(()),
        |point| {
            if point == arcsafe_core::Boundary::BeforeTruncate {
                fs::write(job.output.join("last"), b"wrong")?;
            }
            Ok(())
        },
    )
    .unwrap_err();
    assert!(format!("{err:#}").contains("checksum"), "{err:#}");
    for (path, bytes) in volumes.iter().zip(before) {
        assert_eq!(fs::read(path)?, bytes);
    }
    fs::write(job.output.join("last"), b"right")?;
    resume(&report.journal, true, None, |_| Ok(()))?;
    assert_eq!(fs::read(job.output.join("large"))?, large);
    Ok(())
}

#[test]
fn split_profiles_resume_without_modifying_any_part() -> Result<()> {
    let mut large = vec![0; 4 * VOLUME + 1234];
    blake3::Hasher::new().finalize_xof().fill(&mut large);
    let items: &[(&str, &[u8])] = &[
        ("start.txt", b"first"),
        ("nested/big.bin", &large),
        ("end.txt", b"last"),
    ];
    for profile in ["zip", "zip64", "z01", "z64", "7z", "rar5", "rar4"] {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let parts = parts(root, profile, items)?;
        let before = parts
            .iter()
            .map(fs::read)
            .collect::<std::io::Result<Vec<_>>>()?;
        let req = Request {
            archive: parts[1].clone(),
            output: root.join("output"),
            journal: None,
            mode: Mode::Safe,
        };
        let report = plan(&req).map_err(|e| anyhow::anyhow!("{profile}: {e:#}"))?;
        assert_eq!(report.inspection.volume_count, Some(parts.len()));
        assert_eq!(report.inspection.entries.len(), items.len());
        assert_eq!(report.archive, arcsafe_core::archive_path(&parts[0])?);
        assert!(report.refusal.is_none(), "{profile}: {:?}", report.refusal);
        for selected in &parts {
            assert_eq!(arcsafe_core::archive_path(selected)?, report.archive);
            assert_eq!(
                arcsafe_core::inspect(selected)?.volume_count,
                Some(parts.len()),
                "{profile}: {selected:?}"
            );
        }
        assert_eq!(
            check_integrity(&req.archive, None),
            IntegrityReport::Healthy {
                entries: items.len()
            },
            "{profile}"
        );
        let journal = journal_path(&req)?;
        let max = Request {
            mode: Mode::MaxSpace,
            ..req.clone()
        };
        if (cfg!(all(windows, feature = "windows-ntfs-split-zip"))
            && matches!(profile, "zip" | "zip64"))
            || (cfg!(all(windows, feature = "windows-ntfs-zip-disks"))
                && matches!(profile, "z01" | "z64"))
            || (cfg!(all(windows, feature = "windows-ntfs-split-seven")) && profile == "7z")
        {
            assert!(
                extract(&max, false, None, |_| panic!(
                    "Unconfirmed Max-Space started"
                ))
                .is_err()
            );
        } else {
            let max_plan = plan(&max)?;
            assert_eq!(
                max_plan.refusal_kind,
                Some(arcsafe_core::RefusalKind::SplitArchive)
            );
            assert!(extract(&max, true, None, |_| panic!("Split Max-Space started")).is_err());
        }
        assert!(!req.output.exists() && !journal.exists());

        let missing = parts[2].with_extension("missing");
        fs::rename(&parts[2], &missing)?;
        let error = plan(&req).unwrap_err();
        assert!(format!("{error:#}").contains("Missing archive part 3"));
        fs::rename(&missing, &parts[2])?;
        let last = parts.last().unwrap();
        fs::rename(last, &missing)?;
        assert!(plan(&req).is_err(), "{profile} accepted missing final part");
        fs::rename(&missing, last)?;

        let selected_request = Request {
            output: root.join("selected"),
            ..req.clone()
        };
        let inventory = std::sync::Arc::new(arcsafe_core::preview(&req.archive)?);
        let selected = inventory.select_paths(&["nested/".into()])?;
        let selected_report = arcsafe_core::plan_selected(&selected_request, inventory, selected)?;
        arcsafe_core::extract_checked(
            &selected_request,
            &selected_report,
            false,
            None,
            |_| Ok(()),
        )?;
        assert_eq!(
            fs::read(selected_request.output.join("nested/big.bin"))?,
            large
        );
        assert!(!selected_request.output.join("start.txt").exists());
        assert!(!selected_request.output.join("end.txt").exists());
        for (part, original) in parts.iter().zip(&before) {
            assert_eq!(&fs::read(part)?, original);
        }

        let mut copying_spanned = false;
        let mut copied: u64 = 0;
        let stopped = extract(&req, false, None, |event| {
            match event {
                Event::File { path, .. } => copying_spanned = path == "nested/big.bin",
                Event::Written(n) if copying_spanned => {
                    copied += n;
                    if copied >= VOLUME as u64 * 2 {
                        anyhow::bail!("Stop inside volume-spanning member");
                    }
                }
                _ => {}
            }
            Ok(())
        });
        assert!(
            format!("{:#}", stopped.unwrap_err()).contains("Stop inside volume-spanning member")
        );
        assert!(!req.output.join("nested/big.bin").exists());
        assert!(fs::read(&journal)?.starts_with(b"ARCSAFE\x03\n"));
        assert_eq!(verified_checkpoint(&journal)?["completed"], 1);
        fs::rename(&parts[2], &missing)?;
        assert!(resume(&journal, false, None, |_| Ok(())).is_err());
        fs::rename(&missing, &parts[2])?;

        if profile == "zip" {
            let modified = fs::metadata(&parts[2])?.modified()?;
            let mut corrupt = before[2].clone();
            corrupt[0] ^= 1;
            fs::write(&parts[2], &corrupt)?;
            fs::OpenOptions::new()
                .write(true)
                .open(&parts[2])?
                .set_times(fs::FileTimes::new().set_modified(modified))?;
            assert!(
                format!(
                    "{:#}",
                    resume(&journal, false, None, |_| Ok(())).unwrap_err()
                )
                .contains("part fingerprint differs")
            );
            fs::write(&parts[2], &before[2])?;
            fs::OpenOptions::new()
                .write(true)
                .open(&parts[2])?
                .set_times(fs::FileTimes::new().set_modified(modified))?;
        }
        resume(&journal, false, None, |_| Ok(()))?;
        for &(name, expected) in items {
            assert_eq!(fs::read(req.output.join(name))?, expected);
        }
        let status = verified_checkpoint(&journal)?;
        assert_eq!(status["completed"], items.len());
        assert_eq!(status["done"], true);
        for (path, expected) in parts.iter().zip(before) {
            assert_eq!(fs::read(path)?, expected);
        }
    }
    Ok(())
}

#[test]
fn split_worker() -> Result<()> {
    let Some(root) = std::env::var_os("ARCSAFE_SPLIT_TEST_ROOT") else {
        return Ok(());
    };
    let root = Path::new(&root);
    let req = Request {
        archive: root.join("sample.zip.002"),
        output: root.join("output"),
        journal: None,
        mode: Mode::Safe,
    };
    let mut active = false;
    let mut copied = 0u64;
    extract(&req, false, None, |event| {
        match event {
            Event::File { path, .. } => active = path == "large.bin",
            Event::Written(n) if active => {
                copied += n;
                if copied >= (2 * VOLUME) as u64 {
                    println!("ARCSAFE_SPANNED_PAYLOAD");
                    io::stdout().flush()?;
                    io::stdin().read_exact(&mut [0])?;
                    anyhow::bail!("Expected the worker to be killed");
                }
            }
            _ => {}
        }
        Ok(())
    })?;
    anyhow::bail!("Expected an interruption inside the spanned file")
}

#[test]
fn split_zip_resumes_after_killing_the_worker_mid_member() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let large = vec![23; 4 * VOLUME + 1234];
    let parts = parts(
        dir.path(),
        "zip",
        &[("first.txt", b"first"), ("large.bin", &large)],
    )?;
    let original = parts
        .iter()
        .map(fs::read)
        .collect::<std::io::Result<Vec<_>>>()?;
    let mut child = Command::new(std::env::current_exe()?)
        .args(["--exact", "split_worker", "--nocapture"])
        .env("ARCSAFE_SPLIT_TEST_ROOT", dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let started = BufReader::new(child.stdout.take().unwrap())
        .lines()
        .any(|line| line.is_ok_and(|line| line == "ARCSAFE_SPANNED_PAYLOAD"));
    if started {
        child.kill()?;
    }
    assert!(
        !child.wait()?.success() && started,
        "Worker did not reach the expected checkpoint"
    );
    let journal = dir.path().join("output.arcsafe-journal");
    assert_eq!(verified_checkpoint(&journal)?["completed"], 1);
    assert!(!dir.path().join("output/large.bin").exists());
    resume(&journal, false, None, |_| Ok(()))?;
    assert_eq!(fs::read(dir.path().join("output/large.bin"))?, large);
    for (path, expected) in parts.iter().zip(original) {
        assert_eq!(fs::read(path)?, expected);
    }
    Ok(())
}

#[cfg(all(windows, feature = "windows-ntfs-split-zip"))]
#[test]
fn ntfs_zip_resumes_from_an_intermediate_part_boundary() -> Result<()> {
    for profile in ["zip", "zip64"] {
        check_ntfs_split_recovery(profile)?;
    }
    Ok(())
}

#[cfg(all(windows, feature = "windows-ntfs-split-seven"))]
#[test]
fn ntfs_split_7z_resumes_after_a_consumed_part_name_disappears() -> Result<()> {
    use arcsafe_core::{Boundary, extract_checked_with_checkpoints};
    use std::io::Read;

    let root = tempfile::tempdir()?;
    let mut head = vec![0; VOLUME * 2 + 31];
    let mut tail = vec![0; VOLUME * 3 + 79];
    let mut data = blake3::hash(b"split 7z release");
    blake3::Hasher::new()
        .update(data.as_bytes())
        .finalize_xof()
        .fill(&mut head);
    data = blake3::hash(data.as_bytes());
    blake3::Hasher::new()
        .update(data.as_bytes())
        .finalize_xof()
        .fill(&mut tail);
    let volumes = parts(
        root.path(),
        "7z-independent",
        &[("head.bin", &head), ("tail.bin", &tail)],
    )?;
    let output = root.path().join("out");
    let request = Request {
        archive: volumes[1].clone(),
        output: output.clone(),
        journal: None,
        mode: Mode::MaxSpace,
    };
    let report = arcsafe_core::plan_with_options(
        &request,
        arcsafe_core::ExtractionOptions {
            verify_first: true,
            ..Default::default()
        },
    )?;
    assert!(report.refusal.is_none(), "{:?}", report.refusal);
    let before = volumes
        .iter()
        .map(fs::read)
        .collect::<std::io::Result<Vec<_>>>()?
        .concat();
    let cut = report.cut_target(0).unwrap() as usize;
    let err = extract_checked_with_checkpoints(
        &request,
        &report,
        true,
        None,
        |_| Ok(()),
        |point| {
            ensure!(
                point != Boundary::PartDeleted,
                "Stop after a durable part unlink"
            );
            Ok(())
        },
    )
    .unwrap_err();
    assert!(format!("{err:#}").contains("Stop after a durable part unlink"));
    let journal = journal_path(&request)?;
    assert!(!volumes.last().unwrap().exists());
    assert!(arcsafe_core::journal_contains_source(
        &journal,
        volumes.last().unwrap()
    )?);
    let retained = volumes
        .iter()
        .take_while(|part| part.exists())
        .map(fs::read)
        .collect::<std::io::Result<Vec<_>>>()?
        .concat();
    assert_eq!(retained, before[..cut]);
    assert_eq!(verified_checkpoint(&journal)?["completed"], 1);

    // A newly created file at a released name is never treated as the deleted part.
    let deleted_name = volumes.last().unwrap();
    fs::write(deleted_name, b"new unrelated file")?;
    assert!(resume(&journal, true, None, |_| Ok(())).is_err());
    assert_eq!(fs::read(deleted_name)?, b"new unrelated file");
    fs::remove_file(deleted_name)?;

    let restored = root.path().join("restored.zip");
    assert_eq!(arcsafe_core::restore(&journal, &restored)?, 1);
    let mut zip = zip::ZipArchive::new(fs::File::open(&restored)?)?;
    let mut restored_bytes = Vec::new();
    zip.by_name("head.bin")?.read_to_end(&mut restored_bytes)?;
    assert_eq!(restored_bytes, head);
    assert!(resume(&journal, false, None, |_| Ok(())).is_err());
    resume(&journal, true, None, |_| Ok(()))?;
    assert_eq!(fs::read(output.join("head.bin"))?, head);
    assert_eq!(fs::read(output.join("tail.bin"))?, tail);
    assert_eq!(fs::read(&volumes[0])?, before[..32]);
    assert!(volumes[1..].iter().all(|part| !part.exists()));
    assert_eq!(verified_checkpoint(&journal)?["done"], true);
    Ok(())
}

#[cfg(all(windows, feature = "windows-ntfs-zip-disks"))]
#[test]
fn ntfs_disk_zip_resumes_from_an_intermediate_part_boundary() -> Result<()> {
    for profile in ["z01", "z64"] {
        check_ntfs_split_recovery(profile)?;
    }
    Ok(())
}

#[cfg(all(windows, feature = "windows-ntfs-zip-disks"))]
#[test]
fn ntfs_disk_zip_refuses_inconsistent_physical_footers_before_release() -> Result<()> {
    for profile in ["z01", "z64"] {
        let dir = tempfile::tempdir()?;
        let payload = vec![42; 3 * VOLUME + 128];
        let volumes = parts(dir.path(), profile, &[("payload.bin", &payload)])?;
        let last = volumes.last().unwrap();
        let mut footer = fs::read(last)?;
        let end = footer.len() - 22;
        if profile == "z01" {
            footer[end + 8..end + 10].fill(0); // Wrong number of entries on the final disk.
        } else {
            footer[end + 4..end + 6].fill(0); // Classic disk number contradicts ZIP64.
        }
        fs::write(last, footer)?;
        let before = volumes
            .iter()
            .map(fs::read)
            .collect::<std::io::Result<Vec<_>>>()?;
        let mut request = Request {
            archive: last.clone(),
            output: dir.path().join("output"),
            journal: None,
            mode: Mode::Safe,
        };
        assert!(plan(&request)?.refusal.is_none());
        request.mode = Mode::MaxSpace;
        let report = plan(&request)?;
        assert_eq!(
            report.refusal_kind,
            Some(arcsafe_core::RefusalKind::UnsupportedLayout)
        );
        assert!(
            extract(&request, true, None, |_| panic!(
                "Malformed set started extraction"
            ))
            .is_err()
        );
        assert!(!request.output.exists() && !journal_path(&request)?.exists());
        for (path, original) in volumes.iter().zip(before) {
            assert_eq!(fs::read(path)?, original);
        }
    }
    Ok(())
}

#[cfg(all(
    windows,
    any(feature = "windows-ntfs-split-zip", feature = "windows-ntfs-zip-disks")
))]
fn check_ntfs_split_recovery(profile: &str) -> Result<()> {
    use arcsafe_core::{Boundary, extract_with_checkpoints};
    use std::io::{Seek, SeekFrom};

    let dir = tempfile::tempdir()?;
    let root = dir.path().join("case");
    fs::create_dir(&root)?;
    let head = vec![31; VOLUME + 19];
    let tail = vec![83; VOLUME * 3 + 29];
    let parts = parts(&root, profile, &[("head.bin", &head), ("tail.bin", &tail)])?;
    let archive = Request {
        archive: parts[1].clone(),
        output: root.join("output"),
        journal: None,
        mode: Mode::MaxSpace,
    };
    let journal = journal_path(&archive)?;
    let before = parts
        .iter()
        .map(fs::read)
        .collect::<std::io::Result<Vec<_>>>()?;
    let failed = extract_with_checkpoints(
        &archive,
        true,
        None,
        |_| Ok(()),
        |point| {
            ensure!(
                point != Boundary::PartSynced,
                "Stop between volume releases"
            );
            Ok(())
        },
    )
    .unwrap_err();
    assert!(format!("{failed:#}").contains("Stop between volume releases"));
    assert_eq!(fs::read(parts.last().unwrap())?, b"");
    assert_eq!(fs::read(&parts[1])?, before[1]);
    assert_eq!(fs::read(archive.output.join("tail.bin"))?, tail);
    assert!(fs::read(&journal)?.starts_with(b"ARCSAFE\x08\n"));
    let state = verified_checkpoint(&journal)?;
    assert_eq!(state["pending"], "Published");
    assert_eq!(state["completed"], 0);

    // A zero-length part from an in-progress cut is still required until Cut is durable.
    let empty = parts.last().unwrap();
    let moved = root.join("empty-part-away");
    fs::rename(empty, &moved)?;
    let failure = verified_checkpoint(&journal).unwrap_err();
    assert!(format!("{failure:#}").contains("missing without a recorded cut"));
    fs::rename(&moved, empty)?;

    let mut part = fs::OpenOptions::new().write(true).open(&parts[0])?;
    part.seek(SeekFrom::Start(0))?;
    part.write_all(&[0])?;
    part.sync_all()?;
    drop(part);
    assert!(resume(&journal, true, None, |_| Ok(())).is_err());
    assert_eq!(fs::read(&parts[1])?, before[1]);
    fs::write(&parts[0], &before[0])?;

    let published = archive.output.join("tail.bin");
    let mut changed = tail.clone();
    changed[0] ^= 1;
    fs::write(&published, &changed)?;
    assert!(resume(&journal, true, None, |_| Ok(())).is_err());
    assert_eq!(fs::read(&parts[1])?, before[1]);
    fs::write(&published, &tail)?;

    assert!(resume(&journal, false, None, |_| Ok(())).is_err());
    resume(&journal, true, None, |_| Ok(()))?;
    assert_eq!(fs::read(archive.output.join("head.bin"))?, head);
    assert_eq!(fs::read(archive.output.join("tail.bin"))?, tail);
    assert!(verified_checkpoint(&journal)?["done"].as_bool().unwrap());
    assert_eq!(parts[0].metadata()?.len(), 0);
    assert!(parts[1..].iter().all(|part| !part.exists()));
    Ok(())
}

#[cfg(all(windows, feature = "windows-ntfs-rar"))]
#[test]
fn experimental_rar_volumes_preserve_and_release_explicit_sets() -> Result<()> {
    use arcsafe_core::{
        Boundary, ExtractionOptions, extract_checked, extract_checked_with_checkpoints,
        plan_selected_with_rar_parts, plan_with_rar_parts, preview_with_rar_parts,
    };
    let mut large = vec![0; 4 * VOLUME + 1234];
    blake3::Hasher::new().finalize_xof().fill(&mut large);
    let items: &[(&str, &[u8])] = &[
        ("start.txt", b"first"),
        ("big.bin", &large),
        ("end.txt", b"last"),
    ];
    for profile in ["rar5", "rar4", "rar5-compressed", "rar4-compressed"] {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let mut volumes = parts(root, profile, items)?;
        let remote = root.join("other folder");
        fs::create_dir(&remote)?;
        let moved = remote.join(volumes[1].file_name().unwrap());
        fs::rename(&volumes[1], &moved)?;
        volumes[1] = moved;
        let extra: Vec<_> = volumes
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != 1)
            .map(|(_, p)| p.clone())
            .collect();
        let req = Request {
            archive: volumes[1].clone(),
            output: root.join("safe"),
            journal: None,
            mode: Mode::Safe,
        };
        let before = volumes
            .iter()
            .map(fs::read)
            .collect::<std::io::Result<Vec<_>>>()?;
        assert!(
            plan_with_rar_parts(&req, ExtractionOptions::default(), None, &extra[1..]).is_err()
        );
        let review = plan_with_rar_parts(&req, ExtractionOptions::default(), None, &extra)?;
        let journal = review.journal.clone();
        let stopped = extract_checked_with_checkpoints(
            &req,
            &review,
            false,
            None,
            |_| Ok(()),
            |point| {
                ensure!(point != Boundary::Published, "Stop after Safe publication");
                Ok(())
            },
        )
        .unwrap_err();
        assert!(format!("{stopped:#}").contains("Stop after Safe publication"));
        resume(&journal, false, None, |_| Ok(()))?;
        assert!(verified_checkpoint(&journal)?["done"].as_bool().unwrap());
        for (name, bytes) in items {
            assert_eq!(fs::read(req.output.join(name))?, *bytes);
        }
        let preview = std::sync::Arc::new(preview_with_rar_parts(&req.archive, &extra)?);
        let selected = preview.select_paths(&["big.bin".to_owned()])?;
        let selective = Request {
            output: root.join("selected"),
            ..req.clone()
        };
        let reviewed = plan_selected_with_rar_parts(
            &selective,
            preview,
            selected,
            ExtractionOptions::default(),
            None,
            &extra,
        )?;
        extract_checked(&selective, &reviewed, false, None, |_| Ok(()))?;
        assert_eq!(fs::read(selective.output.join("big.bin"))?, large);
        assert!(!selective.output.join("start.txt").exists());
        for (part, bytes) in volumes.iter().zip(before) {
            assert_eq!(fs::read(part)?, bytes);
        }
        let req = Request {
            mode: Mode::MaxSpace,
            output: root.join("max"),
            ..req
        };
        let options = ExtractionOptions {
            rar_split: true,
            ..Default::default()
        };
        let review = plan_with_rar_parts(&req, options, None, &extra)?;
        assert!(review.can_start(), "{profile}: {:?}", review.refusal);
        assert!(extract_checked(&req, &review, false, None, |_| Ok(())).is_err());
        let stopped = extract_checked_with_checkpoints(
            &req,
            &review,
            true,
            None,
            |_| Ok(()),
            |point| {
                ensure!(
                    point != Boundary::PartDeleted,
                    "Stop after consumed RAR volume deletion"
                );
                Ok(())
            },
        )
        .unwrap_err();
        assert!(format!("{stopped:#}").contains("Stop after consumed RAR volume deletion"));
        verified_checkpoint(&review.journal)?;
        resume(&review.journal, true, None, |_| Ok(()))?;
        assert!(
            verified_checkpoint(&review.journal)?["done"]
                .as_bool()
                .unwrap()
        );
        for &(name, data) in items {
            assert_eq!(fs::read(root.join("max").join(name))?, data);
        }
        assert!(volumes[0].exists());
        assert!(volumes[1..].iter().all(|p| !p.exists()));
    }
    Ok(())
}
