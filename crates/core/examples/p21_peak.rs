//! Live NTFS probe. Only generated inputs in a private temporary directory.
//! Run separately from other disk activity, never as a timing benchmark.
use anyhow::{Context, Result, ensure};
use arcsafe_core::{
    Boundary, Event, ExtractionOptions, Mode, Request, extract_checked_with_checkpoints,
    journal_status, plan_with_options, profile,
};
use std::{cell::Cell, fs, io::Write, time::Instant};

const MIB: u64 = 1024 * 1024;

fn probe(point: Boundary) -> Result<()> {
    let dir = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
    let root = dir.path();
    ensure!(fs2::available_space(root)? > 4096 * MIB);
    let job = Request {
        archive: root.join("generated.zip"),
        output: root.join("out"),
        journal: Some(root.join("trial.journal")),
        mode: Mode::MaxSpace,
    };
    let payload = vec![17; 96 * 1024];
    arcsafe_testsupport::zip(&job.archive, &[("payload", &payload)], false, false, None)?;
    let hole_punch = point == Boundary::BeforeHole;
    let plan = plan_with_options(
        &job,
        ExtractionOptions {
            hole_punch,
            ..Default::default()
        },
    )?;
    ensure!(plan.can_start(), "{:?}", plan.refusal);
    let mut writer = tempfile::tempfile_in(root)?;
    let release = writer.try_clone()?;
    let block = vec![0x5a; MIB as usize];
    let active = Cell::new(None);
    let mut samples = Vec::new();
    let mut drop_bytes = 0;
    let mut duration = None;
    let (result, report) = profile::collect(|| {
        extract_checked_with_checkpoints(
            &job,
            &plan,
            true,
            None,
            |event| {
                if let Event::SpaceSample(sample) = event {
                    ensure!(active.get().is_none(), "Periodic sample overlapped probe");
                    samples.push(sample);
                }
                let start = match point {
                    Boundary::StageSynced => matches!(event, Event::Written(_)),
                    _ => matches!(event, Event::Published(_)),
                };
                if start && active.get().is_none() {
                    let before = fs2::available_space(root)?;
                    active.set(Some(Instant::now()));
                    for _ in 0..64 {
                        writer.write_all(&block)?;
                    }
                    writer.sync_all()?;
                    drop_bytes = before.saturating_sub(fs2::available_space(root)?);
                }
                Ok(())
            },
            |boundary| {
                if point == boundary {
                    // The engine samples immediately before calling this hook.
                    let started = active.take().context("Missing writer")?;
                    release.set_len(0)?;
                    release.sync_all()?;
                    duration = Some(started.elapsed());
                }
                Ok(())
            },
        )
    });
    result?;
    let elapsed = duration.context("Missing boundary")?;
    let last = samples.last().context("No final display sample")?;
    let peak = last.observed_peak_extra_bytes;
    ensure!(elapsed.as_millis() < 250 && drop_bytes >= 56 * MIB);
    ensure!(
        peak.abs_diff(drop_bytes) < 8 * MIB,
        "Peak {peak} vs {drop_bytes}"
    );
    ensure!(
        samples
            .windows(2)
            .all(|s| s[0].observed_peak_extra_bytes <= s[1].observed_peak_extra_bytes)
    );
    ensure!(fs::read(job.output.join("payload"))? == payload);
    ensure!(journal_status(job.journal.as_deref().unwrap())?.done);
    let report = serde_json::to_value(report.context("Expected profile")?)?;
    let counts = &report["counters"];
    let release_key = if hole_punch {
        "sample_before_hole"
    } else {
        "sample_before_truncate"
    };
    ensure!(counts["sample_stage_synced"] == 1 && counts[release_key] == 1);
    ensure!(
        counts["sample_finished"] == 1
            && samples.len() as u64 == 1 + counts["sample_periodic"].as_u64().unwrap_or(0)
    );
    println!(
        "{}",
        serde_json::json!({
            "boundary": format!("{point:?}"), "duration_us": elapsed.as_micros(),
            "external_drop": drop_bytes, "observed_peak": peak, "counts": counts,
            "sample_calls": report["stages"]["space_sample"]["calls"],
        })
    );
    Ok(())
}

fn main() -> Result<()> {
    ensure!(cfg!(windows), "Requires local NTFS");
    for point in [
        Boundary::StageSynced,
        Boundary::BeforeTruncate,
        Boundary::BeforeHole,
    ] {
        probe(point)?;
    }
    Ok(())
}
