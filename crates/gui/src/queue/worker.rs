use super::{Job, Limits, State, windows};
use anyhow::{Context, Result, ensure};
use arcsafe_core::{Event, ExtractionConsent, Mode, QueueBandwidth, QueueReview, QueueSummary};
use eframe::egui;
use serde::{Deserialize, Serialize};
use std::{
    io::{self, BufRead, BufReader, Write},
    process::{ChildStdin, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
    },
    thread,
};
use zeroize::Zeroizing;

const PAUSED: &str = "Queue worker paused";

#[derive(Serialize, Deserialize)]
struct Start {
    job: Job,
    limits: Limits,
}

#[derive(Serialize, Deserialize)]
pub(super) enum Reply {
    Review(Box<QueueSummary>, bool),
    Started,
    Progress(usize, usize),
    Finished(State),
}

pub(super) fn launch(
    job: &Job,
    limits: Limits,
    ctx: &egui::Context,
) -> Result<(ChildStdin, Receiver<Reply>)> {
    let mut command = Command::new(std::env::current_exe()?);
    let mut child = windows::hidden(&mut command)
        .arg("--queue-worker")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut input = child.stdin.take().context("Missing queue worker input")?;
    let output = child.stdout.take().context("Missing queue worker output")?;
    serde_json::to_writer(
        &mut input,
        &Start {
            job: job.clone(),
            limits,
        },
    )?;
    writeln!(input)?;
    input.flush()?;
    let (tx, rx) = mpsc::channel();
    let ctx = ctx.clone();
    thread::spawn(move || {
        let mut result = None;
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            match serde_json::from_str(&line) {
                Ok(Reply::Finished(state)) => result = Some(state),
                Ok(reply) => {
                    let _ = tx.send(reply);
                    ctx.request_repaint();
                }
                Err(_) => {}
            }
        }
        let state = match child.wait() {
            Ok(status) if status.success() => {
                result.unwrap_or_else(|| State::Failed("Worker ended without a result".into()))
            }
            Ok(status) => State::Failed(format!(
                "Extraction worker stopped ({status}). Open the journal to recover."
            )),
            Err(error) => State::Failed(error.to_string()),
        };
        let _ = tx.send(Reply::Finished(state));
        ctx.request_repaint();
    });
    Ok((input, rx))
}

pub fn main() -> Result<()> {
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    let start: Start = serde_json::from_str(&line)?;
    let stop = Arc::new(AtomicBool::new(false));
    let signal = Arc::clone(&stop);
    let (tx, approvals) = mpsc::sync_channel(1);
    thread::spawn(move || {
        // An approval is a response to one review on this pipe. EOF, pause
        // and malformed input all cancel a pending review.
        for command in io::stdin().lines().map_while(Result::ok) {
            let Some(token) = command.strip_prefix("approve ") else {
                break;
            };
            if tx.try_send(token.to_owned()).is_err() {
                break;
            }
        }
        signal.store(true, Ordering::Relaxed);
    });
    let state = match run(&start, &stop, &approvals) {
        Ok(()) => State::Complete,
        Err(error) if error.chain().any(|cause| cause.to_string() == PAUSED) => State::Paused,
        Err(error) => State::Failed(format!("{error:#}")),
    };
    emit(&Reply::Finished(state))
}

fn emit(reply: &Reply) -> Result<()> {
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, reply)?;
    writeln!(out)?;
    out.flush()?;
    Ok(())
}

fn run(start: &Start, stop: &AtomicBool, approvals: &Receiver<String>) -> Result<()> {
    let _job = windows::WorkerJob::apply(start.limits)?;
    let checkpoint = || {
        ensure!(!stop.load(Ordering::Relaxed), PAUSED);
        Ok(())
    };
    checkpoint()?;
    let req = start.job.request();
    let journal = arcsafe_core::journal_path(&req)?;
    let observe = |event| {
        if matches!(event, Event::Finished) {
            return Ok(());
        }
        checkpoint()?;
        if let Event::File { index, total, .. } = event {
            emit(&Reply::Progress(index, total))?;
        }
        Ok(())
    };
    let use_saved = start.job.use_saved;
    arcsafe_core::with_queue_bandwidth(
        QueueBandwidth {
            read_bytes_per_second: u64::from(start.limits.read_mib) * 1024 * 1024,
            write_bytes_per_second: u64::from(start.limits.write_mib) * 1024 * 1024,
        },
        || {
            if req.mode == Mode::MaxSpace {
                ensure!(
                    start.limits.read_mib == 0 && start.limits.write_mib == 0,
                    "Set read and write limits to zero for Max-Space"
                );
                let inspect = || QueueReview::inspect(&req, start.job.reserve_bytes);
                let mut review = inspect()?;
                let mut changed = false;
                loop {
                    checkpoint()?;
                    emit(&Reply::Review(Box::new(review.summary().clone()), changed))?;
                    let token = approvals.recv().map_err(|_| anyhow::anyhow!(PAUSED))?;
                    ensure!(token == review.summary().token, PAUSED);
                    checkpoint()?;
                    let current = inspect()?;
                    checkpoint()?;
                    if review.same_plan(&current) {
                        emit(&Reply::Started)?;
                        return current.run(ExtractionConsent::RemoveAfterVerification, observe);
                    }
                    review = current;
                    changed = true;
                }
            }
            if journal.try_exists()? {
                let status = arcsafe_core::queue_resume_status(&req)?;
                if status.done {
                    arcsafe_core::verified_checkpoint(&journal)?;
                    return Ok(());
                }
                let password = if use_saved {
                    arcsafe_core::load_journal_password(&journal)?
                } else {
                    None
                }
                .map(Zeroizing::new);
                let secret = password.as_ref().map(|password| password.as_slice());
                arcsafe_core::resume_checked(&journal, &status, false, secret, observe)
            } else {
                let password = if use_saved {
                    arcsafe_core::load_password(&req.archive, &[])?
                } else {
                    None
                }
                .map(Zeroizing::new);
                let secret = password.as_ref().map(|password| password.as_slice());
                let options = arcsafe_core::ExtractionOptions {
                    extra_reserve_bytes: start.job.reserve_bytes,
                    ..Default::default()
                };
                let report = arcsafe_core::plan_with_credentials(&req, options, None, &[], secret)?;
                checkpoint()?;
                arcsafe_core::extract_checked(&req, &report, false, secret, observe)
            }
        },
    )
}
