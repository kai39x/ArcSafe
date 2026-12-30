#![forbid(unsafe_code)]

use anyhow::{Context, Result, bail, ensure};
use arcsafe_core::manager;
use arcsafe_core::pack_max;
use arcsafe_core::profile;
use arcsafe_core::{
    Event, ExistingFiles, ExtractionOptions, FailureKind, Mode, PackFormat, PackRequest, Preflight,
    Request, SourceChecksum, SpaceEstimate,
};
use clap::{CommandFactory, Parser, Subcommand, ValueEnum};
use std::{
    collections::BTreeSet,
    io::{self, Write},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
};

#[derive(Parser)]
#[command(
    name = "arcsafe",
    version,
    about = "Create and extract archives with offline verification"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Choice {
    Safe,
    MaxSpace,
    Smart,
    Game,
}

impl From<Choice> for Mode {
    fn from(choice: Choice) -> Self {
        match choice {
            Choice::Safe | Choice::Smart | Choice::Game => Mode::Safe,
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
    /// Use the ordinary EOF release profile without comparing streaming profiles.
    #[arg(long, conflicts_with_all = ["adaptive", "stream", "hole_punch", "rar_split", "encrypted_zip"])]
    eof_only: bool,
    /// Experimentally prefer less extraction work among Max-Space plans that fit.
    /// Smart still checks Safe first. The default comparison favors the lower peak.
    #[arg(long, conflicts_with_all = ["eof_only", "stream", "hole_punch", "rar_split", "encrypted_zip"])]
    prefer_speed: bool,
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
            workers: self
                .workers
                .unwrap_or(if matches!(self.mode, Choice::Smart | Choice::Game) {
                    arcsafe_core::smart::DEFAULT_WORKER_CAP
                } else {
                    1
                }),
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
            auto_max_space: self.mode == Choice::MaxSpace
                && !self.eof_only
                && !self.adaptive
                && !self.hole_punch
                && self.stream.is_none()
                && !self.rar_split
                && !self.encrypted_zip,
            prefer_speed: self.prefer_speed,
            wait_for_space: self.wait_for_space,
            rar_split: self.rar_split,
            encrypted_zip: self.encrypted_zip,
            game: self.mode == Choice::Game,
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
    /// Diagnose an extraction journal or repair an incomplete tail with a backup.
    Recovery {
        #[command(subcommand)]
        command: RecoveryCommand,
    },
    /// Browse members, verify a preview, edit a ZIP copy or expand nested archives.
    Manage {
        #[command(subcommand)]
        command: ManagerCommand,
    },
    /// Journaled Max-Space compression. Source deletion requires a qualified build.
    PackMax {
        #[command(subcommand)]
        command: MaxPackCommand,
    },
    /// Create a ZIP or 7z archive while keeping the source files.
    Pack {
        #[arg(required = true, value_name = "SOURCE")]
        sources: Vec<PathBuf>,
        /// New .zip or .7z path. Split output is published in <name>.parts.
        #[arg(short, long)]
        output: PathBuf,
        /// Compression level from 0 (store) to 9 (maximum).
        #[arg(long, default_value_t = 5, value_parser = clap::value_parser!(u8).range(0..=9))]
        level: u8,
        /// Encrypt with AES-256. Read the password from a file (trailing bytes are significant).
        #[arg(long)]
        password_file: Option<PathBuf>,
        /// Create numbered parts of at most this size (bytes or KiB/MiB/GiB/TiB).
        #[arg(long, value_name = "SIZE", value_parser = parse_part_size)]
        part_size: Option<u64>,
    },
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
        /// Show estimated free space through the extraction steps.
        #[arg(long)]
        simulate: bool,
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
        #[arg(long, conflicts_with_all = ["select", "workers", "keep_free", "replace", "skip_existing", "verify_first", "hole_punch", "stream", "adaptive", "prefer_speed", "wait_for_space", "sha256", "checksum_file", "rar_split", "rar_part", "encrypted_zip"])]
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
    /// Reverify a completed Game extraction and print or save the JSON report.
    GameReport {
        journal: PathBuf,
        #[arg(short, long)]
        output: Option<PathBuf>,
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
    /// Scan or recover verified members from a damaged/incomplete ZIP without changing it.
    Salvage {
        archive: PathBuf,
        /// New output directory. Omit to scan and print a detailed JSON report.
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Explicitly approve skipping damaged, unknown or unsupported members.
        #[arg(long, requires = "output")]
        skip_damaged: bool,
    },
    /// Restore intact remaining members; choose the output format by extension.
    /// Use .zip for a compatible fallback, or the supported original archive extension.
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

#[derive(Clone, Copy, ValueEnum)]
enum MemberSort {
    Name,
    Size,
    Date,
}

#[derive(Subcommand)]
enum RecoveryCommand {
    /// Verify the retained source and each previously published output.
    Diagnose {
        journal: PathBuf,
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Back up the journal before removing only its incomplete trailing frame.
    Repair {
        journal: PathBuf,
        #[arg(long)]
        backup: PathBuf,
    },
}

#[derive(Subcommand)]
enum ManagerCommand {
    /// List searchable member names, types and available metadata.
    List {
        archive: PathBuf,
        #[arg(long, default_value = "")]
        find: String,
        #[arg(long, value_enum, default_value = "name")]
        sort: MemberSort,
        #[arg(long)]
        descending: bool,
        #[command(flatten)]
        password: PasswordArgs,
    },
    /// Open a verified text or hex preview, or show link target bytes.
    Preview {
        archive: PathBuf,
        member: String,
        #[command(flatten)]
        password: PasswordArgs,
    },
    /// Add or remove entries in a verified standalone ZIP copy.
    Edit {
        archive: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long, value_name = "FILE")]
        add: Vec<PathBuf>,
        #[arg(long, value_name = "MEMBER")]
        remove: Vec<String>,
    },
    /// Extract a ZIP or plain TAR to a new folder, optionally expanding nested archives.
    Unpack {
        archive: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        nested: bool,
        #[arg(long)]
        skip_links: bool,
        #[command(flatten)]
        password: PasswordArgs,
    },
}

#[derive(Subcommand)]
enum MaxPackCommand {
    /// Compress regular files next to a new job directory.
    Start {
        #[arg(required = true, value_name = "SOURCE")]
        sources: Vec<PathBuf>,
        #[arg(long)]
        job: PathBuf,
        #[arg(long, default_value_t = 5, value_parser = clap::value_parser!(u8).range(1..=9))]
        level: u8,
        #[arg(long, default_value = "256MiB", value_parser = parse_batch_size)]
        batch_size: u64,
        /// Explicitly authorize permanent deletion after durable, verified publication.
        #[arg(long)]
        yes: bool,
        /// Wait at durable operation boundaries for "continue" or "stop" on stdin.
        #[arg(long)]
        checkpoint_stdio: bool,
    },
    /// Resume and authorize deletion of remaining verified originals.
    Resume {
        job: PathBuf,
        #[arg(long)]
        yes: bool,
        #[arg(long)]
        checkpoint_stdio: bool,
    },
    /// Validate the job journal and fingerprint of each authorized batch.
    Status { job: PathBuf },
    /// Restore verified files into a new sibling folder, keeping the job.
    Restore {
        job: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
    },
}

fn main() -> ExitCode {
    let command = Cli::parse().command;
    let result = if matches!(
        command,
        Command::Plan { .. } | Command::Extract { .. } | Command::Resume { .. }
    ) && let Some(path) = std::env::var_os("ARCSAFE_TIMINGS")
    {
        let (result, report) = profile::collect(|| run(command));
        if let Some(report) = report {
            let saved = (|| -> Result<()> {
                let mut data = serde_json::to_vec_pretty(&serde_json::json!({
                    "command_succeeded": result.is_ok(),
                    "timings": report,
                }))?;
                data.push(b'\n');
                std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(path)?
                    .write_all(&data)?;
                Ok(())
            })();
            if let Err(error) = saved {
                eprintln!("ArcSafe timings report could not be saved: {error:#}");
            }
        }
        result
    } else {
        run(command)
    };
    match result {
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
        Command::Manage { command } => run_manager(command)?,
        Command::PackMax { command } => run_pack_max(command)?,
        Command::Pack {
            sources,
            output,
            level,
            password_file,
            part_size,
        } => {
            let format = match output.extension().and_then(|ext| ext.to_str()) {
                Some(ext) if ext.eq_ignore_ascii_case("zip") => PackFormat::Zip,
                Some(ext) if ext.eq_ignore_ascii_case("7z") => PackFormat::SevenZip,
                _ => bail!("Archive output must end in .zip or .7z"),
            };
            let password = read_password(password_file.as_deref())?;
            let request = PackRequest {
                sources,
                output,
                format,
                level,
                part_bytes: part_size,
            };
            let report =
                arcsafe_core::pack(&request, password.as_deref().map(Vec::as_slice), |_| {})?;
            println!(
                "Created {} ({} members, {} volumes, {} bytes)",
                report.first_volume.display(),
                report.members,
                report.volumes,
                report.archive_bytes
            );
        }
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
        Command::Recovery { command } => match command {
            RecoveryCommand::Diagnose { journal, output } => {
                let report = arcsafe_core::diagnose_recovery(&journal);
                if let Some(output) = output {
                    arcsafe_core::export_recovery(&report, &output)?;
                } else {
                    println!("{}", serde_json::to_string_pretty(&report)?);
                }
            }
            RecoveryCommand::Repair { journal, backup } => {
                let report = arcsafe_core::diagnose_recovery(&journal);
                if let Some(error) = &report.journal_error {
                    anyhow::bail!("{error}");
                }
                let removed = arcsafe_core::repair_recovery_journal(&report, &backup)?;
                println!(
                    "Removed {removed} incomplete journal bytes. Backup: {}",
                    backup.display()
                );
            }
        },
        Command::Plan {
            mut selection,
            details,
            simulate,
            password,
        } => {
            let smart = matches!(selection.mode, Choice::Smart | Choice::Game);
            let secret = password.load(&selection.archive, &selection.rar_part)?;
            let members = std::mem::take(&mut selection.select);
            let rar_parts = std::mem::take(&mut selection.rar_part);
            let options = selection.options();
            let checksum = selection.source_checksum();
            let report = plan_members(
                &selection.into(),
                smart,
                &members,
                options,
                checksum.as_ref(),
                &rar_parts,
                secret.as_ref().map(|v| v.as_slice()),
            )?;
            print_preflight(&report);
            if simulate {
                print_simulation(report.simulation.as_ref());
            }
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
            let smart = matches!(selection.mode, Choice::Smart | Choice::Game);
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
                let result: Result<()> = (|| {
                    if dry_run {
                        print_preflight(&plan_members(
                            &request,
                            smart,
                            &members,
                            options,
                            checksum.as_ref(),
                            &rar_parts,
                            secret.as_ref().map(|v| v.as_slice()),
                        )?);
                        return Ok(());
                    }
                    if !smart && !options.prefer_speed {
                        warn(request.mode, yes)?;
                    }
                    let report = (smart
                        || options != ExtractionOptions::default()
                        || !members.is_empty()
                        || checksum.is_some()
                        || !rar_parts.is_empty()
                        || secret.is_some())
                    .then(|| {
                        plan_members(
                            &request,
                            smart,
                            &members,
                            options,
                            checksum.as_ref(),
                            &rar_parts,
                            secret.as_ref().map(|v| v.as_slice()),
                        )
                    })
                    .transpose()?;
                    let mut request = request.clone();
                    if smart || options.prefer_speed {
                        let reviewed = report
                            .as_ref()
                            .context("This mode requires a reviewed plan")?;
                        print_preflight(reviewed);
                        request.mode = reviewed.mode;
                        warn(request.mode, yes)?;
                    }
                    extract_job(
                        &request,
                        report.as_ref(),
                        yes,
                        secret.as_ref().map(|v| v.as_slice()),
                        checkpoint_stdio,
                    )?;
                    if let Some(reviewed) = report.as_ref().filter(|report| report.is_game()) {
                        print_game_report(&reviewed.journal, None)?;
                    }
                    Ok(())
                })();
                result.with_context(|| format!("{}", request.archive.display()))?;
            }
        }
        Command::Resume {
            journal,
            yes,
            password,
        } => resume_job(journal, yes, password)?,
        Command::GameReport { journal, output } => print_game_report(&journal, output.as_deref())?,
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
        Command::Salvage {
            archive,
            output,
            skip_damaged,
        } => {
            let preview = arcsafe_core::scan_salvage(&archive)?;
            if let Some(output) = output {
                if preview.report().requires_skip_confirmation() && !skip_damaged {
                    println!("{}", serde_json::to_string_pretty(preview.report())?);
                    bail!(
                        "Review the salvage report and pass --skip-damaged to approve skipping entries"
                    );
                }
                let report = arcsafe_core::salvage(&preview, &output, skip_damaged)?;
                println!("{}", serde_json::to_string_pretty(&report)?);
                if let Some(error) = report.error {
                    bail!("Salvage stopped: {error}");
                }
            } else {
                println!("{}", serde_json::to_string_pretty(preview.report())?);
            }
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

fn run_manager(command: ManagerCommand) -> Result<()> {
    use ManagerCommand::*;
    match command {
        List {
            archive,
            find,
            sort,
            descending,
            password,
        } => {
            let password = password.load(&archive, &[])?;
            let archive = manager::catalogue(&archive, password.as_deref().map(Vec::as_slice))?;
            let sort = match sort {
                MemberSort::Name => manager::Sort::Name,
                MemberSort::Size => manager::Sort::Size,
                MemberSort::Date => manager::Sort::Date,
            };
            let rows = archive
                .search(&find, sort, descending)
                .into_iter()
                .map(|index| &archive.members[index])
                .collect::<Vec<_>>();
            println!("{}", serde_json::to_string_pretty(&rows)?);
        }
        Preview {
            archive,
            member,
            password,
        } => {
            let password = password.load(&archive, &[])?;
            let secret = password.as_deref().map(Vec::as_slice);
            let archive = manager::catalogue(&archive, secret)?;
            let index = archive
                .members
                .iter()
                .position(|entry| entry.name == member)
                .context("No exact archive member")?;
            let bytes = manager::preview(&archive, index, secret)?;
            let (content, truncated) = manager::preview_content(&bytes);
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "member": archive.members[index], "content": content, "truncated": truncated,
                }))?
            );
        }
        Edit {
            archive,
            output,
            add,
            remove,
        } => {
            let archive = manager::catalogue(&archive, None)?;
            let count = manager::edit_zip(
                &archive,
                &manager::EditRequest {
                    output,
                    add,
                    remove,
                },
            )?;
            println!("Created verified ZIP copy with {count} members");
        }
        Unpack {
            archive,
            output,
            nested,
            skip_links,
            password,
        } => {
            let password = password.load(&archive, &[])?;
            let secret = password.as_deref().map(Vec::as_slice);
            let archive = manager::catalogue(&archive, secret)?;
            let report = manager::unpack(&archive, &output, secret, nested, skip_links)?;
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
    }
    Ok(())
}

fn run_pack_max(command: MaxPackCommand) -> Result<()> {
    let state = match command {
        MaxPackCommand::Start {
            sources,
            job,
            level,
            batch_size,
            yes,
            checkpoint_stdio,
        } => pack_max::start(
            &pack_max::Request {
                sources,
                job,
                level,
                batch_bytes: batch_size,
            },
            yes,
            |point| pack_checkpoint(checkpoint_stdio, point),
        )?,
        MaxPackCommand::Resume {
            job,
            yes,
            checkpoint_stdio,
        } => pack_max::resume(&job, yes, |point| pack_checkpoint(checkpoint_stdio, point))?,
        MaxPackCommand::Status { job } => pack_max::status(&job)?,
        MaxPackCommand::Restore { job, output } => {
            let restored = pack_max::restore(&job, &output)?;
            println!("Restored {restored} files to {}", output.display());
            return Ok(());
        }
    };
    println!("{}", serde_json::to_string(&state)?);
    Ok(())
}

fn pack_checkpoint(enabled: bool, point: pack_max::Boundary) -> bool {
    use std::io::Write;
    if !enabled {
        return true;
    }
    let mut output = io::stdout().lock();
    if writeln!(output, "PACK {point:?}")
        .and_then(|_| output.flush())
        .is_err()
    {
        return false;
    }
    drop(output);
    let mut line = String::new();
    io::stdin().read_line(&mut line).is_ok() && line.trim() == "continue"
}

fn parse_batch_size(size: &str) -> Result<u64, String> {
    let bytes = parse_byte_size(size, "Enter a valid batch size")?;
    if bytes == 0 {
        return Err("Batch size must be positive".into());
    }
    Ok(bytes)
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
    smart: bool,
    members: &[String],
    options: ExtractionOptions,
    checksum: Option<&SourceChecksum>,
    rar_parts: &[PathBuf],
    password: Option<&[u8]>,
) -> Result<Preflight> {
    if members.is_empty() {
        if smart {
            return arcsafe_core::smart::plan_smart(
                request, options, None, checksum, rar_parts, password,
            );
        }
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
    if smart {
        return arcsafe_core::smart::plan_smart(
            request,
            options,
            Some((preview, ordinals)),
            checksum,
            rar_parts,
            password,
        );
    }
    arcsafe_core::plan_selected_with_credentials(
        request, preview, ordinals, options, checksum, rar_parts, password,
    )
}

fn parse_part_size(size: &str) -> Result<u64, String> {
    let bytes = parse_byte_size(
        size,
        "Part size must be a whole number within the supported byte range",
    )?;
    if bytes < 64 * 1024 {
        return Err("Part size must be at least 64 KiB".into());
    }
    Ok(bytes)
}

fn parse_keep_free(size: &str) -> Result<u64, String> {
    parse_byte_size(
        size,
        "Keep-free size must be a whole number between 0 bytes and 1 TiB",
    )
    .and_then(|bytes| {
        if bytes <= ExtractionOptions::MAX_RESERVE_MIB * 1024 * 1024 {
            Ok(bytes)
        } else {
            Err("Keep-free size must be a whole number between 0 bytes and 1 TiB".into())
        }
    })
}

fn parse_byte_size(size: &str, range_error: &str) -> Result<u64, String> {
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
        .ok_or_else(|| range_error.into())
}

fn yes_no(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "yes",
        Some(false) => "no",
        None => "unknown",
    }
}

fn print_simulation(simulation: Option<&arcsafe_core::SpaceSimulation>) {
    println!("Space Simulator (estimated output-volume free space)");
    let Some(simulation) = simulation else {
        println!("Timeline unavailable. Review the preflight refusal above.");
        return;
    };
    println!("Before extraction: {} bytes", simulation.start_free_bytes);
    println!(
        "Lowest projected free space: {} bytes",
        simulation.lowest_free_bytes
    );
    println!("At completion: {} bytes", simulation.finish_free_bytes);
    println!(
        "Planning floor (keep-free plus margin): {} bytes",
        simulation.floor_bytes
    );
    println!(
        "Output space shortfall: {} bytes",
        simulation.shortfall_bytes
    );
    println!("{:>6}  {:>22}  Phase", "Step", "Estimated free bytes");
    for point in &simulation.points {
        println!(
            "{:>6}  {:>22}  {}",
            point.step,
            point.free_bytes,
            point.phase.label()
        );
    }
}

fn print_preflight(p: &Preflight) {
    if let Some(decision) = &p.smart {
        use arcsafe_core::smart::Reason::*;
        let reason = match decision.reason {
            SafeFits => "Safe fits in the available space",
            SafeRequired => "The selected extraction options require Safe",
            SafeBlocked => "Safe preflight refused the job before space comparison",
            MaxSpaceFits => "Safe needs more space; the qualified Max-Space plan fits",
            GameSpacePriority => "The qualified Max-Space plan prioritizes recovering disk space",
            MaxSpaceUnavailable => "Safe needs more space; no eligible Max-Space plan fits",
        };
        let profile = if p.is_game() { "Game" } else { "Smart" };
        println!(
            "{profile} recommendation: {}\n{profile} reason: {reason}",
            p.mode
        );
        println!(
            "Safe peak: {}\nMax-Space peak: {}",
            describe_bytes(decision.safe_required),
            describe_bytes(decision.max_space_required)
        );
        if let Some(refusal) = &decision.max_space_refusal {
            println!("Max-Space unavailable: {refusal}");
        }
        if let Some(rate) = decision.read_bytes_per_second {
            println!("Buffered source read sample: {rate} bytes/s");
        }
        println!("{profile} decode worker limit: {}", decision.workers);
    }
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
        let selected = match (p.release_recommendation, choice.sparse_selected) {
            (Some(arcsafe_core::ReleaseRecommendation::NoFittingPlan), _) => "Unavailable",
            (_, true) => "Hole Punching",
            (_, false) => "Truncation",
        };
        println!(
            "Adaptive strategy: {selected}\nTruncation estimate: {}\nSparse streaming estimate: {}",
            describe_bytes(choice.truncation_required),
            describe_bytes(choice.sparse_required)
        );
    }
    if let Some(recommendation) = p.release_recommendation {
        use arcsafe_core::ReleaseRecommendation::*;
        let (reason, confidence) = match recommendation {
            LessCheckpointWork => (
                "Truncation avoids intermediate readbacks and syncs during extraction",
                "Low (experimental comparison of checkpoint work)",
            ),
            FewerSpaceChecks => (
                "Streaming groups writes to reduce keep-free checks. Fewer checks may still take longer overall",
                "Low (experimental comparison of space checks and checkpoint work)",
            ),
            OnlyFittingPlan => ("Only one eligible plan fits", "Space eligibility only"),
            LeastSpaceFallback => (
                "Available evidence does not support a speed ranking; using the lower modeled peak",
                "Space estimate only",
            ),
            NoFittingPlan => (
                "No eligible plan fits in the available space",
                "No recommendation",
            ),
        };
        println!("Speed preference: {reason}\nConfidence: {confidence}");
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
        if p.mode == Mode::MaxSpace && p.keep_free_bytes() > 0 {
            println!(
                "Estimated free space needed above keep-free: {} bytes",
                peak.saturating_sub(p.keep_free_bytes())
            );
        }
    }
    if p.mode == Mode::MaxSpace {
        if let Some(budget) = p.space_estimate().budget {
            println!("{}", format_space_budget(budget));
        }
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
        "16" => Ok(16),
        "32" => Ok(32),
        "64" => Ok(64),
        "128" => Ok(128),
        "256" => Ok(256),
        _ => Err("Choose auto, 16, 32, 64, 128 or 256 MiB".into()),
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
    let status = arcsafe_core::journal_status(&journal)?;
    warn(status.mode, yes)?;
    let password = args.load_journal(&journal)?;
    arcsafe_core::resume(
        &journal,
        yes,
        password.as_ref().map(|v| v.as_slice()),
        progress,
    )?;
    if status.game {
        print_game_report(&journal, None)?;
    }
    Ok(())
}

fn print_game_report(journal: &Path, output: Option<&Path>) -> Result<()> {
    let report = arcsafe_core::game_report(journal)?;
    if let Some(output) = output {
        arcsafe_core::export_game_report(&report, output)?;
    } else {
        println!("{}", serde_json::to_string_pretty(&report)?);
    }
    ensure!(
        report.verified,
        "Game output verification failed; see the report"
    );
    Ok(())
}

fn progress(event: Event) -> Result<()> {
    profile::measure(profile::Stage::Progress, || match event {
        Event::Verifying => eprintln!("Verifying archive checksumsâ€¦"),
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
        Event::SpaceAvailable => eprintln!("Disk-space retry: checking the durable checkpointâ€¦"),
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
        Event::Written(_) | Event::Published(_) | Event::SpaceSample(_) => {}
    });
    Ok(())
}

fn describe_bytes(value: Option<u64>) -> String {
    value.map_or_else(|| "unavailable".into(), |n| format!("{n} bytes"))
}

fn format_space_budget(budget: arcsafe_core::SpaceBudget) -> String {
    format!(
        "Release strategy: {}\nSource allocation: {}\nConventional output allocation: {} bytes\nLargest indivisible write: {} bytes\nJournal budget: {} bytes",
        budget.strategy,
        describe_bytes(budget.source_allocated_bytes),
        budget.conventional_output_allocation,
        budget.largest_write_unit,
        budget.journal_bytes
    )
}

fn max_space_estimate(estimate: Option<SpaceEstimate>) -> String {
    let mut details = format!(
        "Available at preflight: {}\nEstimated peak additional space: {}\nExpected source allocation release: {}\nExpected logical bytes released: {}",
        describe_bytes(estimate.map(|estimate| estimate.available_bytes)),
        describe_bytes(estimate.and_then(|estimate| estimate.peak_required_bytes)),
        describe_bytes(estimate.and_then(|estimate| estimate.expected_allocated_release)),
        describe_bytes(estimate.and_then(|estimate| estimate.expected_logical_release))
    );
    if let Some(budget) = estimate.and_then(|value| value.budget) {
        details.push('\n');
        details.push_str(&format_space_budget(budget));
    }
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
            "[{}] {:?} آ· {} bytes آ· {:?}",
            index + 1,
            entry.path,
            entry.size,
            entry.check
        );
        if let Some(extent) = &entry.extent {
            print!(
                " آ· header {} آ· data {} آ· packed {}",
                extent.header, extent.data, extent.packed
            );
            if let Some((start, end)) = p.hole_range(index) {
                println!(
                    "  Sparse payload range: {start}..{end} ({} bytes)",
                    end - start
                );
            } else if let Some(end) = p.cut_target(index) {
                print!(" آ· cut {} bytes", remaining.saturating_sub(end));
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
