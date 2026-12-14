#![forbid(unsafe_code)]

use anyhow::{Context, Result, bail, ensure};
use arcsafe_core::{
    Event, ExistingFiles, ExtractionOptions, FailureKind, Mode, Preflight, Request, SpaceEstimate,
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
}
impl Selection {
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
    /// Extract one archive, or several into separate folders under --output.
    Extract {
        #[command(flatten)]
        selection: Selection,
        /// Additional archives. In batch mode --output names an existing parent directory.
        #[arg(conflicts_with_all = ["journal", "select", "resume", "checkpoint_stdio"])]
        additional_archives: Vec<PathBuf>,
        /// Confirm permanent truncation and removal of consumed split volumes.
        #[arg(long)]
        yes: bool,
        /// Resume via the explicit journal or the output-derived default.
        #[arg(long, conflicts_with_all = ["select", "workers", "keep_free", "replace", "skip_existing", "verify_first"])]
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
    /// Write a standalone ZIP containing intact data from a partially cut archive.
    Restore {
        journal: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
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
            let entries =
                arcsafe_core::verify_integrity(&archive, password.as_deref()).map_err(|error| {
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
        } => {
            let members = std::mem::take(&mut selection.select);
            let options = selection.options();
            let report = plan_members(&selection.into(), &members, options)?;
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
            password_file,
            checkpoint_stdio,
        } => {
            let members = std::mem::take(&mut selection.select);
            let options = selection.options();
            let request: Request = selection.into();
            if resume {
                let journal = arcsafe_core::journal_path(&request)?;
                ensure!(
                    arcsafe_core::journal_contains_source(&journal, &request.archive)?,
                    "The journal belongs to a different archive"
                );
                return resume_job(journal, yes, password_file);
            }
            let batch = !additional_archives.is_empty();
            let requests = if batch {
                batch_requests(request, additional_archives)?
            } else {
                vec![request]
            };
            let password = if dry_run {
                None
            } else {
                read_password(password_file)?
            };
            for request in requests {
                if batch {
                    println!("Archive: {}", request.archive.display());
                }
                let result = (|| {
                    if dry_run {
                        print_preflight(&plan_members(&request, &members, options)?);
                        return Ok(());
                    }
                    warn(request.mode, yes)?;
                    let report = (options != ExtractionOptions::default() || !members.is_empty())
                        .then(|| plan_members(&request, &members, options))
                        .transpose()?;
                    extract_job(
                        &request,
                        report.as_ref(),
                        yes,
                        password.as_deref(),
                        checkpoint_stdio,
                    )
                })();
                result.with_context(|| format!("{}", request.archive.display()))?;
            }
        }
        Command::Resume {
            journal,
            yes,
            password_file,
        } => resume_job(journal, yes, password_file)?,
        Command::Restore { journal, output } => {
            let entries = arcsafe_core::restore(&journal, &output)?;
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
            Published
                | BlockMemberPublished
                | BeforeTruncate
                | Truncated
                | BeforeAllocation
                | PartTruncated
                | PartSynced
                | CutSynced
                | CutRecorded
                | PartDeleted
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
            if point == CutRecorded {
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
) -> Result<Preflight> {
    if members.is_empty() {
        return arcsafe_core::plan_with_options(request, options);
    }
    ensure!(request.mode == Mode::Safe, "--select requires Safe mode");
    let preview = Arc::new(arcsafe_core::preview(&request.archive)?);
    let ordinals = preview.select_paths(members)?;
    arcsafe_core::plan_selected_with_options(request, preview, ordinals, options)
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
        Event::Verifying => eprintln!("Verifying archive payload checksums before cutting…"),
        Event::Verified => eprintln!("Archive payload checksums verified."),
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
    let mut details = format!(
        "Available at preflight: {}\nEstimated peak additional space: {}\nExpected source allocation release: {}\nExpected logical shortening: {}",
        describe_bytes(estimate.map(|estimate| estimate.available_bytes)),
        describe_bytes(estimate.and_then(|estimate| estimate.peak_required_bytes)),
        describe_bytes(estimate.and_then(|estimate| estimate.expected_allocated_release)),
        describe_bytes(estimate.and_then(|estimate| estimate.expected_logical_release))
    );
    if let Some(block) = estimate.and_then(|estimate| estimate.largest_seven_block) {
        details.push('\n');
        details.push_str(seven_block_estimate(block).trim_end());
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
            if let Some(end) = p.cut_target(index) {
                print!(" · cut {} bytes", remaining.saturating_sub(end));
                remaining = end;
            }
        }
        println!();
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
