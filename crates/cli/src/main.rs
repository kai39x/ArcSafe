#![forbid(unsafe_code)]

use anyhow::{Context, Result, bail, ensure};
use arcsafe_core::{Event, Mode, Preflight, Request};
use clap::{CommandFactory, Parser, Subcommand, ValueEnum};
use std::{io, path::PathBuf, process::ExitCode};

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
        #[arg(long)]
        resume: bool,
        /// Print the preflight report only.
        #[arg(long, conflicts_with = "resume")]
        dry_run: bool,
        /// Read the ZIP password from the named file (trailing bytes are significant).
        #[arg(long)]
        password_file: Option<PathBuf>,
        /// Report cut checkpoints on stdout and wait for "continue" on stdin.
        #[arg(long, conflicts_with_all = ["resume","dry_run"])]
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
            println!("Safe: {}", i.safe_refusal.as_deref().unwrap_or("supported"));
            println!(
                "Max-Space format eligibility: {}",
                i.max_refusal
                    .as_deref()
                    .unwrap_or("eligible, subject to volume and path checks")
            );
        }
        Command::Plan { selection, details } => {
            let report = arcsafe_core::plan(&selection.into())?;
            print_preflight(&report);
            if details && report.refusal.is_none() {
                print_steps(&report);
            }
        }
        Command::Extract {
            selection,
            yes,
            resume,
            dry_run,
            password_file,
            checkpoint_stdio,
        } => {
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
                print_preflight(&arcsafe_core::plan(&request)?);
                return Ok(());
            }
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
                arcsafe_core::extract_with_checkpoints(
                    &request,
                    yes,
                    password.as_deref(),
                    progress,
                    |point| {
                        if matches!(
                            point,
                            Published
                                | BeforeTruncate
                                | Truncated
                                | BeforeAllocation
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
                    },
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
    if let Some(peak) = p.peak_extra_bytes {
        println!(
            "Estimated peak additional bytes: {peak}\nLogical source bytes eligible for release: {}",
            p.estimated_reclaimed_bytes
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
        if p.mode == Mode::MaxSpace && p.inspection.safe_refusal.is_none() {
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
        Event::File {
            path,
            index,
            total,
            bytes,
        } => eprintln!("[{index}/{total}] {path:?} ({bytes} bytes)"),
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
            if p.mode == Mode::MaxSpace {
                print!(" · cut {} bytes", remaining.saturating_sub(extent.header));
                remaining = extent.header;
            }
        }
        println!();
    }
}
