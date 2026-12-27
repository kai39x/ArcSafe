//! Time the normal Safe extraction boundaries without writing a per-file trace.
use anyhow::{Context, Result};
use arcsafe_core::{
    ExtractionOptions, Mode, Request, extract_checked_with_checkpoints, plan_with_options,
};
use std::{collections::BTreeMap, path::PathBuf, time::Instant};

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let request = Request {
        archive: PathBuf::from(args.next().context("Expected a fixture archive")?),
        output: PathBuf::from(args.next().context("Expected a fresh output directory")?),
        journal: None,
        mode: Mode::Safe,
    };
    let start = Instant::now();
    let review = plan_with_options(
        &request,
        ExtractionOptions {
            workers: 4,
            ..Default::default()
        },
    )?;
    let mut last = Instant::now();
    let review_ms = (last - start).as_millis();
    let mut previous = String::from("Review");
    let mut intervals = BTreeMap::<String, (u64, u128)>::new();
    extract_checked_with_checkpoints(
        &request,
        &review,
        false,
        None,
        |_| Ok(()),
        |boundary| {
            let now = Instant::now();
            let current = format!("{boundary:?}");
            let pair = intervals
                .entry(format!("{previous} -> {current}"))
                .or_default();
            pair.0 += 1;
            pair.1 += (now - last).as_micros();
            previous = current;
            last = now;
            Ok(())
        },
    )?;
    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::json!({
            "reviewMilliseconds": review_ms,
            "totalMilliseconds": start.elapsed().as_millis(),
            "countAndTotalMicroseconds": intervals,
        }))?
    );
    Ok(())
}
