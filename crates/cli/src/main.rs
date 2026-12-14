#![forbid(unsafe_code)]

use anyhow::{Context, Result, bail, ensure};
use arcsafe_core::{
    Event, ExtractionOptions, IntegrityReport, Mode, Preflight, Request, SpaceEstimate,
};
use clap::{CommandFactory, Parser, Subcommand, ValueEnum};
use std::{io, path::PathBuf, process::ExitCode, sync::Arc};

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

#[derive(Subcommand)]
enum Command {
    /// Detect and inspect archive headers.
    Inspect { archive: PathBuf },
    /// List archive member paths and uncompressed sizes.
    List {
        archive: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Verify archive data without creating outputs or a journal.
    Verify {
        archive: PathBuf,
        /// Read the ZIP password from the named file (trailing bytes are significant).
        #[arg(long)]
        password_file: Option<PathBuf>,
    },
    /// Calculate the extraction plan without writing anything.
    Plan {
        #[command(flatten)]
        selection: Selection,
        #[arg(long)]
        details: bool,
    },
    /// Extract an archive to a new directory.
    Extract {
        #[command(flatten)]
        selection: Selection,
        /// Confirm permanent truncation of the source.
        #[arg(long)]
        yes: bool,
        /// Resume via the explicit journal or the output-derived default.
        #[arg(long, conflicts_with_all = ["select", "workers"])]
        resume: bool,
        /// Print the preflight report only.
        #[arg(long, conflicts_with = "resume")]
        dry_run: bool,
        /// Read the ZIP password from the named file (trailing bytes are significant).
        #[arg(long)]
        password_file: Option<PathBuf>,
        /// Report cut checkpoints on stdout and wait for "continue" on stdin.
        #[arg(long, conflicts_with_all = ["resume", "dry_run", "select"])]
        checkpoint_stdio: bool,
    },
    /// Check the journal and carry on from its last durable checkpoint.
    Resume {
        journal: PathBuf,
        #[arg(long)]
        yes: bool,
        #[arg(long)]
        password_file: Option<PathBuf>,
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
            ExitCode::FAILURE
        }
    }
}

fn run(command: Command) -> Result<()> {
    match command {
        Command::Inspect { archive } => {
            let i = arcsafe_core::inspect(&archive)?;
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
        Command::List { archive, json } => {
            let preview = arcsafe_core::preview(&archive)?;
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
            password_file,
        } => {
            let password = read_password(password_file).context("Could not verify the archive")?;
            match arcsafe_core::check_integrity(&archive, password.as_deref()) {
                IntegrityReport::Healthy { entries } => {
                    println!("Healthy ({entries} entries checked)")
                }
                IntegrityReport::Corrupt { reason } => bail!("Corrupt archive: {reason}"),
                IntegrityReport::Unverified { reason } => {
                    bail!("Could not verify the archive: {reason}")
                }
            }
        }
        Command::Plan {
            mut selection,
            details,
        } => {
            let members = std::mem::take(&mut selection.select);
            let options = ExtractionOptions {
                workers: selection.workers.unwrap_or(1),
                ..Default::default()
            };
            let report = plan_members(&selection.into(), &members, options)?;
            print_preflight(&report);
            if details && report.refusal.is_none() {
                print_steps(&report);
            }
        }
        Command::Extract {
            mut selection,
            yes,
            resume,
            dry_run,
            password_file,
            checkpoint_stdio,
        } => {
            let members = std::mem::take(&mut selection.select);
            let explicit_workers = selection.workers;
            let options = ExtractionOptions {
                workers: explicit_workers.unwrap_or(1),
                ..Default::default()
            };
            let request: Request = selection.into();
            if resume {
                let journal = arcsafe_core::journal_path(&request)?;
                let status = arcsafe_core::journal_status(&journal)?;
                ensure!(
                    status.archive == arcsafe_core::archive_path(&request.archive)?,
                    "The journal belongs to a different archive"
                );
                return resume_job(journal, yes, password_file);
            }
            if dry_run {
                print_preflight(&plan_members(&request, &members, options)?);
                return Ok(());
            }
            let reviewed = (explicit_workers.is_some() || !members.is_empty())
                .then(|| plan_members(&request, &members, options))
                .transpose()?;
            warn(request.mode, yes)?;
            let password = read_password(password_file)?;
            if checkpoint_stdio {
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
                        Published
                            | BlockMemberPublished
                            | BeforeTruncate
                            | Truncated
                            | BeforeAllocation
                            | PartTruncated
                            | PartSynced
                            | CutSynced
                            | CutRecorded
                    ) {
                        println!("CHECKPOINT {cut} {point:?}");
                        io::stdout().flush()?;
                        let mut ack = String::new();
                        io::stdin().read_line(&mut ack)?;
                        ensure!(
                            ack.trim_end() == "continue",
                            "Checkpoint acknowledgement missing"
                        );
                        if point == CutRecorded {
                            cut += 1;
                        }
                    }
                    Ok(())
                };
                if let Some(report) = &reviewed {
                    arcsafe_core::extract_checked_with_checkpoints(
                        &request,
                        report,
                        yes,
                        password.as_deref(),
                        progress,
                        checkpoint,
                    )?;
                } else {
                    arcsafe_core::extract_with_checkpoints(
                        &request,
                        yes,
                        password.as_deref(),
                        progress,
                        checkpoint,
                    )?;
                }
            } else if let Some(report) = &reviewed {
                arcsafe_core::extract_checked(
                    &request,
                    report,
                    yes,
                    password.as_deref(),
                    progress,
                )?;
            } else {
                arcsafe_core::extract(&request, yes, password.as_deref(), progress)?;
            }
        }
        Command::Resume {
            journal,
            yes,
            password_file,
        } => resume_job(journal, yes, password_file)?,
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

fn plan_members(
    request: &Request,
    members: &[String],
    options: ExtractionOptions,
) -> Result<Preflight> {
    if members.is_empty() {
        return arcsafe_core::plan_with_options(request, options);
    }
    ensure!(request.mode == Mode::Safe, "--select requires Safe mode");
    let preview = Arc::new(arcsafe_core::preview(&request.archive)?);
    let ordinals = preview.select_paths(members)?;
    arcsafe_core::plan_selected_with_options(request, preview, ordinals, options)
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
        "Format: {}\nMode: {}\nArchive bytes: {}\nOutput bytes: {}\nFree bytes: {}",
        p.inspection.format, p.mode, p.original_bytes, p.output_bytes, p.free_bytes
    );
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

fn read_password(path: Option<PathBuf>) -> Result<Option<Vec<u8>>> {
    use std::io::Read;
    let Some(path) = path else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    std::fs::File::open(&path)
        .context("Cannot open password file")?
        .take(4097)
        .read_to_end(&mut bytes)?;
    ensure!(
        !bytes.is_empty() && bytes.len() <= 4096,
        "ZIP password file must contain between 1 and 4096 bytes"
    );
    Ok(Some(bytes))
}

fn warn(mode: Mode, yes: bool) -> Result<()> {
    if mode == Mode::MaxSpace {
        eprintln!("{}", arcsafe_core::SOLE_COPY_WARNING);
        if !yes {
            bail!("Pass --yes to confirm permanent truncation");
        }
    }
    Ok(())
}

fn resume_job(journal: PathBuf, yes: bool, password_file: Option<PathBuf>) -> Result<()> {
    warn(arcsafe_core::journal_status(&journal)?.mode, yes)?;
    let password = read_password(password_file)?;
    arcsafe_core::resume(&journal, yes, password.as_deref(), progress)
}

fn progress(event: Event) -> Result<()> {
    match event {
        Event::Journal(path) => eprintln!("Journal: {}", path.display()),
        Event::DecodingBatch(count) => eprintln!("Decoding {count} independent ranges in parallel"),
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
    format!(
        "Available at preflight: {}\nEstimated peak additional space: {}\nExpected source allocation release: {}\nExpected logical shortening: {}",
        describe_bytes(estimate.map(|estimate| estimate.available_bytes)),
        describe_bytes(estimate.and_then(|estimate| estimate.peak_required_bytes)),
        describe_bytes(estimate.and_then(|estimate| estimate.expected_allocated_release)),
        describe_bytes(estimate.and_then(|estimate| estimate.expected_logical_release))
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
            if let Some(end) = p.cut_target(index) {
                print!(" · cut {} bytes", remaining.saturating_sub(end));
                remaining = end;
            }
        }
        println!();
    }
}
