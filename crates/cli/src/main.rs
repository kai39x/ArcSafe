#![forbid(unsafe_code)]

use anyhow::{Context, Result, bail, ensure};
use arcsafe_core::{
    Event, ExistingFiles, ExtractionOptions, FailureKind, Mode, Preflight, Request, SourceChecksum,
    SpaceEstimate,
};
use clap::{CommandFactory, Parser, Subcommand, ValueEnum};
use std::{collections::BTreeSet, io, path::PathBuf, process::ExitCode, sync::Arc};

#[derive(Parser)]
#[command(
    name = "arcsafe",
    version,
    about = "Resumable archive extraction with offline verification"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Clone, Copy, ValueEnum)]
enum Choice {
    Safe,
    MaxSpace,
}

impl From<Choice> for Mode {
    fn from(choice: Choice) -> Self {
        match choice {
            Choice::Safe => Mode::Safe,
            Choice::MaxSpace => Mode::MaxSpace,
        }
    }
}

#[derive(clap::Args)]
struct Selection {
    archive: PathBuf,
    #[arg(short, long)]
    output: PathBuf,
    #[arg(long, value_enum, default_value = "safe")]
    mode: Choice,
    #[arg(long)]
    journal: Option<PathBuf>,
    /// Select an exact archive path or a folder and its descendants. Repeat to select more.
    #[arg(long, value_name = "MEMBER")]
    select: Vec<String>,
    /// Independent decode workers for eligible ZIP and 7z archives (default: 1).
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=i64::from(ExtractionOptions::MAX_WORKERS)))]
    workers: Option<u32>,
    /// Keep this much space free on the output and journal volumes (bytes or KiB/MiB/GiB/TiB).
    #[arg(long, value_name = "SIZE", value_parser = parse_keep_free)]
    keep_free: Option<u64>,
    /// Replace individually reviewed regular files (Safe only).
    #[arg(long, conflicts_with = "skip_existing")]
    replace: bool,
    /// Leave existing regular files untouched (Safe only).
    #[arg(long)]
    skip_existing: bool,
    /// Verify all archive payload checksums before Max-Space can cut any data.
    #[arg(long)]
    verify_first: bool,
    /// Experimental NTFS sparse release for Stored ZIP/ZIP64, Stored RAR, plain TAR and eligible compressed TAR or single GZ/XZ/ZST/BZ2 files.
    #[arg(long)]
    hole_punch: bool,
    /// Experimental ZIP, plain TAR, Stored RAR, 7z and independent single compressed file streaming on NTFS. Compression-unit boundaries determine single-file batches.
    #[arg(long, num_args = 0..=1, default_missing_value = "auto", value_parser = parse_stream_batch)]
    stream: Option<u32>,
    /// Compare supported release strategies and adapt streaming batch sizes.
    #[arg(long, conflicts_with_all = ["hole_punch", "stream"])]
    adaptive: bool,
    /// Wait for disk space and retry from the last durable checkpoint.
    #[arg(long)]
    wait_for_space: bool,
    /// Experimental Max-Space for independent RAR volume members on local NTFS.
    #[arg(long)]
    rar_split: bool,
    /// Experimental authenticated ZIP AES Max-Space on fixed local NTFS.
    #[arg(long, conflicts_with_all = ["rar_split","hole_punch","stream","adaptive"])]
    encrypted_zip: bool,
    /// Other RAR volumes, including those in different folders (repeat for every other part).
    #[arg(long, value_name = "PATH")]
    rar_part: Vec<PathBuf>,
    /// Expected SHA-256 of a single physical archive file.
    #[arg(long, conflicts_with = "checksum_file")]
    sha256: Option<String>,
    /// Verify archive parts against a UTF-8 SHA256SUMS or .sfv file before extraction.
    #[arg(long)]
    checksum_file: Option<PathBuf>,
}
impl Selection {
    fn source_checksum(&self) -> Option<SourceChecksum> {
        self.sha256
            .clone()
            .map(SourceChecksum::Sha256)
            .or_else(|| self.checksum_file.clone().map(SourceChecksum::File))
    }
    fn options(&self) -> ExtractionOptions {
        ExtractionOptions {
            workers: self.workers.unwrap_or(1),
            extra_reserve_bytes: self.keep_free.unwrap_or(0),
            existing_files: if self.replace {
                ExistingFiles::Replace
            } else if self.skip_existing {
                ExistingFiles::Skip
            } else {
                ExistingFiles::Refuse
            },
            verify_first: self.verify_first,
            hole_punch: self.hole_punch || self.stream.is_some(),
            stream_chunk_mib: self.stream,
            adaptive: self.adaptive,
            wait_for_space: self.wait_for_space,
            rar_split: self.rar_split,
            encrypted_zip: self.encrypted_zip,
            ..Default::default()
        }
    }
}
impl From<Selection> for Request {
    fn from(s: Selection) -> Self {
        Self {
            archive: s.archive,
            output: s.output,
            journal: s.journal,
            mode: s.mode.into(),
        }
    }
}

#[derive(clap::Args)]
struct PasswordArgs {
    /// Read the archive password from a file (trailing bytes are significant).
    #[arg(long, conflicts_with = "use_saved_password")]
    password_file: Option<PathBuf>,
    /// Explicitly use the password saved for this archive in Windows Credential Manager.
    #[arg(long)]
    use_saved_password: bool,
}

type Secret = zeroize::Zeroizing<Vec<u8>>;

impl PasswordArgs {
    fn load(&self, archive: &std::path::Path, parts: &[PathBuf]) -> Result<Option<Secret>> {
        if self.use_saved_password {
            return Ok(Some(Secret::new(
                arcsafe_core::load_password(archive, parts)?
                    .context("No saved password for this archive")?,
            )));
        }
        read_password(self.password_file.as_deref())
    }

    fn load_journal(&self, journal: &std::path::Path) -> Result<Option<Secret>> {
        if self.use_saved_password {
            return Ok(Some(Secret::new(
                arcsafe_core::load_journal_password(journal)?
                    .context("No saved password for this journal's archive")?,
            )));
        }
        read_password(self.password_file.as_deref())
    }
}

#[derive(Subcommand)]
enum Command {
    /// Detect and inspect archive headers.
    Inspect {
        archive: PathBuf,
        #[arg(long, value_name = "PATH")]
        rar_part: Vec<PathBuf>,
        #[command(flatten)]
        password: PasswordArgs,
    },
    /// List archive member paths and uncompressed sizes.
    List {
        archive: PathBuf,
        #[arg(long, value_name = "PATH")]
        rar_part: Vec<PathBuf>,
        #[command(flatten)]
        password: PasswordArgs,
        #[arg(long)]
        json: bool,
    },
    /// Verify archive data without creating outputs or a journal.
    Verify {
        archive: PathBuf,
        #[arg(long, value_name = "PATH")]
        rar_part: Vec<PathBuf>,
        #[command(flatten)]
        password: PasswordArgs,
    },
    /// Calculate the extraction plan without writing anything.
    Plan {
        #[command(flatten)]
        selection: Selection,
        #[command(flatten)]
        password: PasswordArgs,
        #[arg(long)]
        details: bool,
    },
    /// Extract one archive, or several into separate folders under --output.
    Extract {
        #[command(flatten)]
        selection: Selection,
        /// Additional archives. In batch mode --output names an existing parent directory.
        #[arg(conflicts_with_all = ["journal", "select", "resume", "checkpoint_stdio", "sha256", "rar_part"])]
        additional_archives: Vec<PathBuf>,
        /// Confirm permanent source data release and applicable removal of consumed volumes.
        #[arg(long)]
        yes: bool,
        /// Resume via the explicit journal or the output-derived default.
        #[arg(long, conflicts_with_all = ["select", "workers", "keep_free", "replace", "skip_existing", "verify_first", "hole_punch", "stream", "adaptive", "wait_for_space", "sha256", "checksum_file", "rar_split", "rar_part", "encrypted_zip"])]
        resume: bool,
        /// Print the preflight report only.
        #[arg(long, conflicts_with = "resume")]
        dry_run: bool,
        #[command(flatten)]
        password: PasswordArgs,
        /// Report cut checkpoints on stdout and wait for "continue" on stdin.
        #[arg(long, conflicts_with_all = ["resume", "dry_run", "select"])]
        checkpoint_stdio: bool,
    },
    /// Check the journal and carry on from its last durable checkpoint.
    Resume {
        journal: PathBuf,
        #[arg(long)]
        yes: bool,
        #[command(flatten)]
        password: PasswordArgs,
    },
    /// Verify an archive, then save its password in Windows Credential Manager.
    RememberPassword {
        archive: PathBuf,
        #[arg(long)]
        password_file: PathBuf,
        #[arg(long)]
        rar_part: Vec<PathBuf>,
    },
    /// Remove the saved password for an archive.
    ForgetPassword {
        archive: PathBuf,
        #[arg(long)]
        rar_part: Vec<PathBuf>,
    },
    /// Write a standalone ZIP containing intact data from a partially cut archive.
    Restore {
        journal: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[command(flatten)]
        password: PasswordArgs,
    },
    /// Display the journal's recorded checkpoint.
    Status {
        journal: PathBuf,
        /// Verify the retained archive and published files, then print checkpoint JSON.
        #[arg(long)]
        verify_json: bool,
    },
    /// Discard ArcSafe's private temporary payload, leaving the journal and final outputs.
    Clean { journal: PathBuf },
    /// Check free space, allocation granularity and directory sync support.
    Doctor {
        #[arg(default_value = ".")]
        directory: PathBuf,
    },
    /// Print the ArcSafe version.
    Version,
    /// Write shell completion definitions to standard output.
    Completions { shell: clap_complete::Shell },
}

fn main() -> ExitCode {
    match run(Cli::parse().command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("ArcSafe: {err:#}");
            ExitCode::from(match FailureKind::classify(&err) {
                FailureKind::Other => 1,
                FailureKind::Space => 3,
                FailureKind::Corrupt => 4,
                FailureKind::Password => 5,
                FailureKind::Unavailable => 6,
                FailureKind::Conflict => 7,
            })
        }
    }
}

fn run(command: Command) -> Result<()> {
    match command {
        Command::Inspect {
            archive,
            rar_part,
            password,
        } => {
            let secret = password.load(&archive, &rar_part)?;
            let i = arcsafe_core::inspect_with_credentials(
                &archive,
                &rar_part,
                secret.as_ref().map(|v| v.as_slice()),
            )?;
            println!("Format: {}", i.format);
            println!(
                "Solid: {}\nEncrypted: {}\nSplit: {}",
                yes_no(i.solid),
                yes_no(i.encrypted),
                if i.split { "yes" } else { "no or undetected" }
            );
            println!("Entries indexed: {}", i.entries.len());
            if let Some(count) = i.volume_count {
                println!("Archive volumes: {count}");
            }
            println!("Safe: {}", i.safe_refusal.as_deref().unwrap_or("supported"));
            println!(
                "Max-Space format eligibility: {}",
                i.max_refusal
                    .as_deref()
                    .unwrap_or("eligible, subject to volume and path checks")
            );
        }
        Command::List {
            archive,
            json,
            rar_part,
            password,
        } => {
            let secret = password.load(&archive, &rar_part)?;
            let preview = arcsafe_core::preview_with_credentials(
                &archive,
                &rar_part,
                secret.as_ref().map(|v| v.as_slice()),
            )?;
            let entries = preview
                .entries()
                .iter()
                .filter(|entry| !entry.path.is_empty());
            if json {
                let entries: Vec<_> = entries
                    .map(|entry| {
                        serde_json::json!({
                            "path": entry.path,
                            "bytes": entry.size,
                            "directory": entry.directory,
                        })
                    })
                    .collect();
                println!(
                    "{}",
                    serde_json::json!({
                        "format": preview.format().to_string(),
                        "encrypted": preview.encrypted(),
                        "entries": entries,
                    })
                );
            } else {
                for entry in entries {
                    let suffix = if entry.directory { "/" } else { "" };
                    println!("{}\t{}{suffix}", entry.size, entry.path);
                }
            }
        }
        Command::Verify {
            archive,
            password,
            rar_part,
        } => {
            let password = password
                .load(&archive, &rar_part)
                .context("Could not verify the archive")?;
            let entries = arcsafe_core::verify_integrity_with_rar_parts(
                &archive,
                password.as_ref().map(|v| v.as_slice()),
                &rar_part,
            )
            .map_err(|error| {
                let detail = match FailureKind::classify(&error) {
                    FailureKind::Corrupt => "Corrupt archive",
                    _ => "Could not verify the archive",
                };
                error.context(detail)
            })?;
            println!("Healthy ({entries} entries checked)");
        }
        Command::Plan {
            mut selection,
            details,
            password,
        } => {
            let secret = password.load(&selection.archive, &selection.rar_part)?;
            let members = std::mem::take(&mut selection.select);
            let rar_parts = std::mem::take(&mut selection.rar_part);
            let options = selection.options();
            let checksum = selection.source_checksum();
            let report = plan_members(
                &selection.into(),
                &members,
                options,
                checksum.as_ref(),
                &rar_parts,
                secret.as_ref().map(|v| v.as_slice()),
            )?;
            print_preflight(&report);
            if details && report.refusal.is_none() {
                print_steps(&report);
            }
        }
        Command::Extract {
            mut selection,
            additional_archives,
            yes,
            resume,
            dry_run,
            password,
            checkpoint_stdio,
        } => {
            let members = std::mem::take(&mut selection.select);
            let rar_parts = std::mem::take(&mut selection.rar_part);
            let options = selection.options();
            let checksum = selection.source_checksum();
            let request: Request = selection.into();
            if resume {
                let journal = arcsafe_core::journal_path(&request)?;
                ensure!(
                    arcsafe_core::journal_contains_source(&journal, &request.archive)?,
                    "The journal belongs to a different archive"
                );
                return resume_job(journal, yes, password);
            }
            let batch = !additional_archives.is_empty();
            let requests = if batch {
                batch_requests(request, additional_archives)?
            } else {
                vec![request]
            };
            for request in requests {
                let secret = password.load(&request.archive, &rar_parts)?;
                if batch {
                    println!("Archive: {}", request.archive.display());
                }
                let result = (|| {
                    if dry_run {
                        print_preflight(&plan_members(
                            &request,
                            &members,
                            options,
                            checksum.as_ref(),
                            &rar_parts,
                            secret.as_ref().map(|v| v.as_slice()),
                        )?);
                        return Ok(());
                    }
                    warn(request.mode, yes)?;
                    let report = (options != ExtractionOptions::default()
                        || !members.is_empty()
                        || checksum.is_some()
                        || !rar_parts.is_empty()
                        || secret.is_some())
                    .then(|| {
                        plan_members(
                            &request,
                            &members,
                            options,
                            checksum.as_ref(),
                            &rar_parts,
                            secret.as_ref().map(|v| v.as_slice()),
                        )
                    })
                    .transpose()?;
                    extract_job(
                        &request,
                        report.as_ref(),
                        yes,
                        secret.as_ref().map(|v| v.as_slice()),
                        checkpoint_stdio,
                    )
                })();
                result.with_context(|| format!("{}", request.archive.display()))?;
            }
        }
        Command::Resume {
            journal,
            yes,
            password,
        } => resume_job(journal, yes, password)?,
        Command::RememberPassword {
            archive,
            password_file,
            rar_part,
        } => {
            let secret =
                read_password(Some(&password_file))?.context("Password file is required")?;
            let info = arcsafe_core::inspect_with_credentials(
                &archive,
                &rar_part,
                Some(secret.as_slice()),
            )?;
            ensure!(info.encrypted == Some(true), "The archive is not encrypted");
            arcsafe_core::verify_integrity_with_rar_parts(
                &archive,
                Some(secret.as_slice()),
                &rar_part,
            )?;
            arcsafe_core::save_password(&archive, &rar_part, &secret)?;
            println!("Password saved in Windows Credential Manager.");
        }
        Command::ForgetPassword { archive, rar_part } => {
            arcsafe_core::forget_password(&archive, &rar_part)?;
            println!("Saved password removed.");
        }
        Command::Restore {
            journal,
            output,
            password,
        } => {
            let secret = password.load_journal(&journal)?;
            if arcsafe_core::journal_status(&journal)?.encrypted {
                eprintln!("Restored ZIP contains decrypted payloads.");
            }
            let entries = arcsafe_core::restore_with_password(
                &journal,
                &output,
                secret.as_ref().map(|v| v.as_slice()),
            )?;
            println!("Restored {entries} members to {}", output.display());
        }
        Command::Status {
            journal,
            verify_json,
        } => {
            if verify_json {
                println!("{}", arcsafe_core::verified_checkpoint(&journal)?);
                return Ok(());
            }
            let state = arcsafe_core::journal_status(&journal)?;
            println!(
                "Archive: {}\nOutput: {}\nMode: {}\nCompleted: {}/{}\nRecorded logical bytes released: {}\nFinished: {}",
                state.archive.display(),
                state.output.display(),
                state.mode,
                state.completed,
                state.total,
                state.recorded_released_bytes,
                state.done
            );
            if let Some(n) = state.recorded_allocated_release {
                println!("Recorded archive allocation released: {n} bytes");
            }
            if state.hole_punch {
                println!("Release strategy: NTFS sparse payload ranges (EOF preserved)");
            }
            if state.mode == Mode::MaxSpace {
                println!("{}", max_space_estimate(state.space_estimate));
            }
            if !state.done {
                println!(
                    "Continue with resume, discard staged data with clean, or leave these files in place and select a different output. A shortened archive needs this journal."
                );
            }
        }
        Command::Clean { journal } => {
            arcsafe_core::clean(&journal)?;
            println!("Staging cleaned. The journal and published files are available for resume.");
        }
        Command::Doctor { directory } => println!("{}", arcsafe_core::doctor(&directory)?),
        Command::Version => println!("ArcSafe {}", env!("CARGO_PKG_VERSION")),
        Command::Completions { shell } => {
            clap_complete::generate(shell, &mut Cli::command(), "arcsafe", &mut io::stdout())
        }
    }
    Ok(())
}

fn batch_requests(request: Request, additional_archives: Vec<PathBuf>) -> Result<Vec<Request>> {
    let parent = request
        .output
        .canonicalize()
        .context("Batch output must be an existing directory")?;
    ensure!(
        parent.is_dir(),
        "Batch output must be an existing directory"
    );
    let mut targets = BTreeSet::new();
    let mut requests = Vec::new();
    for archive in std::iter::once(request.archive).chain(additional_archives) {
        let archive = arcsafe_core::archive_path(&archive)?;
        let mut leaf = archive
            .file_name()
            .context("Archive has no filename")?
            .to_os_string();
        leaf.push(".extracted");
        ensure!(
            targets.insert(leaf.to_string_lossy().to_uppercase()),
            "Multiple archives map to {}",
            leaf.to_string_lossy()
        );
        requests.push(Request {
            archive,
            output: parent.join(leaf),
            journal: None,
            mode: request.mode,
        });
    }
    Ok(requests)
}

fn extract_job(
    request: &Request,
    report: Option<&Preflight>,
    yes: bool,
    password: Option<&[u8]>,
    checkpoint_stdio: bool,
) -> Result<()> {
    if !checkpoint_stdio {
        return if let Some(report) = report {
            arcsafe_core::extract_checked(request, report, yes, password, progress)
        } else {
            arcsafe_core::extract(request, yes, password, progress)
        };
    }
    use arcsafe_core::Boundary::*;
    use std::io::Write;
    ensure!(
        request.mode == Mode::MaxSpace,
        "Checkpoint control requires Max-Space"
    );
    let mut cut = 1;
    let checkpoint = |point| {
        if matches!(
            point,
            JournalCreated
                | JournalBeforeWrite
                | JournalMidWrite
                | JournalBeforeSync
                | JournalAfterSync
                | StageWriting
                | StageSynced
                | Staged
                | Renamed
                | DirectoriesSynced
                | Published
                | BlockMemberPublished
                | BeforeTruncate
                | Truncated
                | BeforeAllocation
                | PartTruncated
                | PartSynced
                | CutSynced
                | CutRecorded
                | BeforeHole
                | SparseMarked
                | HoleZeroed
                | HoleSynced
                | HoleRecorded
                | StreamChunkReady
                | StreamBatchWriting
                | StreamSparseMarked
                | StreamHoleZeroed
                | StreamHoleSynced
                | StreamChunkRecorded
                | SolidReady
                | SolidSparseMarked
                | SolidPartZeroed
                | SolidSynced
                | SolidRecorded
                | PartDeleted
                | Done
        ) {
            let index = if point == PartDeleted { cut - 1 } else { cut };
            println!("CHECKPOINT {index} {point:?}");
            io::stdout().flush()?;
            let mut ack = String::new();
            io::stdin().read_line(&mut ack)?;
            ensure!(
                ack.trim_end() == "continue",
                "Checkpoint acknowledgement missing"
            );
            if matches!(point, CutRecorded | HoleRecorded | SolidRecorded) {
                cut += 1;
            }
        }
        Ok(())
    };
    if let Some(report) = report {
        arcsafe_core::extract_checked_with_checkpoints(
            request, report, yes, password, progress, checkpoint,
        )
    } else {
        arcsafe_core::extract_with_checkpoints(request, yes, password, progress, checkpoint)
    }
}

fn plan_members(
    request: &Request,
    members: &[String],
    options: ExtractionOptions,
    checksum: Option<&SourceChecksum>,
    rar_parts: &[PathBuf],
    password: Option<&[u8]>,
) -> Result<Preflight> {
    if members.is_empty() {
        return arcsafe_core::plan_with_credentials(
            request, options, checksum, rar_parts, password,
        );
    }
    ensure!(request.mode == Mode::Safe, "--select requires Safe mode");
    let preview = Arc::new(arcsafe_core::preview_with_credentials(
        &request.archive,
        rar_parts,
        password,
    )?);
    let ordinals = preview.select_paths(members)?;
    arcsafe_core::plan_selected_with_credentials(
        request, preview, ordinals, options, checksum, rar_parts, password,
    )
}

fn parse_keep_free(size: &str) -> Result<u64, String> {
    let size = size.trim();
    let digits = size.bytes().take_while(u8::is_ascii_digit).count();
    let (number, unit) = size.split_at(digits);
    let multiplier = match unit.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 1,
        "kib" => 1 << 10,
        "mib" => 1 << 20,
        "gib" => 1 << 30,
        "tib" => 1 << 40,
        _ => return Err("Use bytes or a KiB, MiB, GiB or TiB suffix".into()),
    };
    number
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(multiplier))
        .filter(|&n| n <= ExtractionOptions::MAX_RESERVE_MIB * 1024 * 1024)
        .ok_or_else(|| "Keep-free size must be a whole number between 0 bytes and 1 TiB".into())
}

fn yes_no(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "yes",
        Some(false) => "no",
        None => "unknown",
    }
}

fn print_preflight(p: &Preflight) {
    println!(
        "Source filesystem: {}\nOutput filesystem: {}",
        p.source_filesystem.name, p.output_filesystem.name
    );
    if let Some(limit) = p.output_filesystem.max_file_bytes {
        println!("Output maximum file size: {limit} bytes");
    }
    println!(
        "Qualified source release: truncation={}, hole punching={}",
        p.source_filesystem.truncation, p.source_filesystem.hole_punching
    );
    if let Some(choice) = p.space_estimate().adaptive {
        println!(
            "Adaptive strategy: {}\nTruncation estimate: {}\nSparse streaming estimate: {}",
            if choice.sparse_selected {
                "Hole Punching"
            } else {
                "Truncation"
            },
            describe_bytes(choice.truncation_required),
            describe_bytes(choice.sparse_required)
        );
    }
    let (restarts, fallback) = p.solid_segment_counts();
    if restarts + fallback > 0 {
        if p.inspection.format.compressed_tar() {
            println!("Compressed TAR: {restarts} verified complete-entry intervals");
        } else {
            println!(
                "Solid 7z streaming: {restarts} verified restart intervals, {fallback} whole-block fallbacks"
            );
        }
    }
    if p.stream_checkpoint_count() > 0 {
        println!(
            "Verified streaming checkpoints: {}",
            p.stream_checkpoint_count()
        );
    }
    if p.checked_source_count() > 0 {
        println!(
            "Source checksums verified: {} physical archive file(s)",
            p.checked_source_count()
        );
    }
    println!(
        "Format: {}\nMode: {}\nArchive bytes: {}\nOutput bytes: {}\nFree bytes: {}",
        p.inspection.format, p.mode, p.original_bytes, p.output_bytes, p.free_bytes
    );
    if p.keep_free_bytes() > 0 {
        println!("Keep free: {} bytes", p.keep_free_bytes());
    }
    if p.skipped_count() > 0 {
        println!("Existing files to skip: {}", p.skipped_count());
    }
    if let Some(count) = p.inspection.volume_count {
        println!(
            "Archive volumes: {count}\nFirst volume: {}",
            p.archive.display()
        );
    }
    if let Some(peak) = p.peak_extra_bytes {
        println!(
            "Estimated peak additional bytes: {peak}\nLogical source bytes eligible for release: {}",
            p.estimated_reclaimed_bytes
        );
    }
    if p.mode == Mode::MaxSpace {
        println!(
            "Expected source allocation release: {}",
            describe_bytes(p.estimated_allocated_release)
        );
        if let Some(block) = p.largest_seven_block {
            print!("{}", seven_block_estimate(block));
        }
    }
    println!(
        "Output: {}\nJournal: {}",
        p.output.display(),
        p.journal.display()
    );
    for warning in &p.warnings {
        println!("Warning: {warning}");
    }
    if let Some(reason) = &p.refusal {
        println!("Refused: {reason}");
        if p.mode == Mode::MaxSpace
            && p.inspection.safe_refusal.is_none()
            && !matches!(
                p.refusal_kind,
                Some(
                    arcsafe_core::RefusalKind::OutputSpace { .. }
                        | arcsafe_core::RefusalKind::JournalSpace { .. }
                )
            )
        {
            println!("Try --mode safe with enough free space.");
        }
    } else if p.mode == Mode::MaxSpace {
        println!(
            "Accepted: independent extents, supported publication protocol and enough estimated space."
        );
    } else {
        println!("Accepted: the source will be opened read-only.");
    }
}

fn parse_stream_batch(value: &str) -> Result<u32, String> {
    match value {
        "auto" => Ok(0),
        "64" => Ok(64),
        "128" => Ok(128),
        "256" => Ok(256),
        _ => Err("Choose auto, 64, 128 or 256 MiB".into()),
    }
}

fn read_password(path: Option<&std::path::Path>) -> Result<Option<Secret>> {
    use std::io::Read;
    let Some(path) = path else {
        return Ok(None);
    };
    let mut bytes = Secret::new(Vec::new());
    std::fs::File::open(path)
        .context("Cannot open password file")?
        .take(4097)
        .read_to_end(&mut bytes)?;
    ensure!(
        !bytes.is_empty() && bytes.len() <= 4096,
        "Password file must contain between 1 and 4096 bytes"
    );
    Ok(Some(bytes))
}

fn warn(mode: Mode, yes: bool) -> Result<()> {
    if mode == Mode::MaxSpace {
        eprintln!("{}", arcsafe_core::SOLE_COPY_WARNING);
        if !yes {
            bail!("Pass --yes to confirm permanent release of source archive data");
        }
    }
    Ok(())
}

fn resume_job(journal: PathBuf, yes: bool, args: PasswordArgs) -> Result<()> {
    warn(arcsafe_core::journal_status(&journal)?.mode, yes)?;
    let password = args.load_journal(&journal)?;
    arcsafe_core::resume(
        &journal,
        yes,
        password.as_ref().map(|v| v.as_slice()),
        progress,
    )
}

fn progress(event: Event) -> Result<()> {
    match event {
        Event::Verifying => eprintln!("Verifying archive checksums…"),
        Event::Verified => eprintln!("Archive checksums verified."),
        Event::Journal(path) => eprintln!("Journal: {}", path.display()),
        Event::DecodingBatch(count) => eprintln!("Decoding {count} independent ranges in parallel"),
        Event::AdaptiveBatch { bytes, checkpoints } => {
            eprintln!("Adaptive batch: {bytes} decoded bytes across {checkpoints} checkpoints")
        }
        Event::WaitingForSpace {
            directory,
            available,
            required,
        } => eprintln!(
            "Waiting for disk space on {}: {available} bytes available, {} required",
            directory.display(),
            describe_bytes(required)
        ),
        Event::SpaceAvailable => eprintln!("Disk-space retry: checking the durable checkpoint…"),
        Event::File {
            path,
            index,
            total,
            bytes,
        } => eprintln!("[{index}/{total}] {path:?} ({bytes} bytes)"),
        Event::SpaceReport(report) => {
            eprintln!("{}", max_space_estimate(report.estimate));
            eprintln!(
                "Recorded logical bytes released: {}",
                report.logical_released_bytes
            );
            eprintln!(
                "Recorded archive allocation released: {}",
                describe_bytes(report.allocated_released_bytes)
            );
        }
        Event::Released {
            total, allocated, ..
        } => {
            eprintln!("Logical archive bytes released: {total}");
            if let Some(n) = allocated {
                eprintln!("Archive allocation released: {n} bytes");
            }
        }
        Event::Finished => eprintln!("Extraction completed."),
        Event::Written(_) | Event::Published(_) => {}
    }
    Ok(())
}

fn describe_bytes(value: Option<u64>) -> String {
    value.map_or_else(|| "unavailable".into(), |n| format!("{n} bytes"))
}

fn max_space_estimate(estimate: Option<SpaceEstimate>) -> String {
    let mut details = format!(
        "Available at preflight: {}\nEstimated peak additional space: {}\nExpected source allocation release: {}\nExpected logical bytes released: {}",
        describe_bytes(estimate.map(|estimate| estimate.available_bytes)),
        describe_bytes(estimate.and_then(|estimate| estimate.peak_required_bytes)),
        describe_bytes(estimate.and_then(|estimate| estimate.expected_allocated_release)),
        describe_bytes(estimate.and_then(|estimate| estimate.expected_logical_release))
    );
    if let Some(block) = estimate.and_then(|estimate| estimate.largest_seven_block) {
        details.push('\n');
        details.push_str(seven_block_estimate(block).trim_end());
    }
    if let Some(choice) = estimate.and_then(|value| value.adaptive) {
        details.push_str(&format!(
            "\nAdaptive strategy: {}\nTruncation estimate: {}\nSparse streaming estimate: {}",
            if choice.sparse_selected {
                "Hole Punching"
            } else {
                "Truncation"
            },
            describe_bytes(choice.truncation_required),
            describe_bytes(choice.sparse_required)
        ));
    }
    details
}

fn seven_block_estimate(block: arcsafe_core::SevenBlockSpace) -> String {
    format!(
        "Unpacked size of the 7z block that needs the most space: {} bytes\nEstimated free space needed before that block can release space: {} bytes\n",
        block.unpacked_bytes, block.required_bytes
    )
}

fn print_steps(p: &Preflight) {
    let mut remaining = p.original_bytes;
    for (index, entry) in p.inspection.entries.iter().enumerate() {
        print!(
            "[{}] {:?} · {} bytes · {:?}",
            index + 1,
            entry.path,
            entry.size,
            entry.check
        );
        if let Some(extent) = &entry.extent {
            print!(
                " · header {} · data {} · packed {}",
                extent.header, extent.data, extent.packed
            );
            if let Some((start, end)) = p.hole_range(index) {
                println!(
                    "  Sparse payload range: {start}..{end} ({} bytes)",
                    end - start
                );
            } else if let Some(end) = p.cut_target(index) {
                print!(" · cut {} bytes", remaining.saturating_sub(end));
                remaining = end;
            }
        }
        println!();
        for (ordinal, (input, output, bits)) in p.stream_checkpoints(index).enumerate() {
            println!(
                "  Batch {}: compressed {input} bytes, decoded {output} bytes, restart bits {bits}",
                ordinal + 1
            );
        }
        if let Some((start, end, members, bytes, restart)) = p.solid_segment_at(index) {
            let strategy = if p.inspection.format.compressed_tar() {
                "compressed TAR restart interval"
            } else if restart {
                "7z verified LZMA2 restart interval"
            } else {
                "7z whole-block fallback"
            };
            println!(
                "  {strategy}: packed {start}..{end}, {members} members, {bytes} logical bytes eligible for release"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keep_free_uses_whole_bytes_and_binary_units() {
        for (value, expected) in [
            ("0", 0),
            ("512", 512),
            ("64 MiB", 64 << 20),
            ("1tib", 1 << 40),
        ] {
            assert_eq!(parse_keep_free(value).unwrap(), expected);
        }
        for invalid in ["", "-1", "1.5GiB", "1GB", "2TiB", "18446744073709551616"] {
            assert!(parse_keep_free(invalid).is_err(), "{invalid}");
        }
    }
}
