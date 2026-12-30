//! Expose Safe checkpoints to the P30 lab without changing the production CLI.
use anyhow::{Result, ensure};
use arcsafe_core::{
    ExtractionOptions, Mode, Request, extract_checked_with_checkpoints, plan_with_options, smart,
};
use std::io::{self, Write};

fn main() -> Result<()> {
    let request = Request {
        archive: "sample.zip".into(),
        output: "out".into(),
        journal: Some("job.journal".into()),
        mode: Mode::Safe,
    };
    let options = ExtractionOptions {
        workers: 1,
        extra_reserve_bytes: 256 * 1024 * 1024,
        ..Default::default()
    };
    let report = match std::env::args().nth(1).as_deref() {
        Some("safe") => plan_with_options(&request, options)?,
        Some("smart") => smart::plan_smart(&request, options, None, None, &[], None)?,
        _ => anyhow::bail!("Expected safe or smart"),
    };
    ensure!(report.mode == Mode::Safe && report.can_start());
    extract_checked_with_checkpoints(
        &request,
        &report,
        false,
        None,
        |_| Ok(()),
        |point| {
            println!("{point:?}");
            io::stdout().flush()?;
            let mut line = String::new();
            io::stdin().read_line(&mut line)?;
            ensure!(line.trim() == "continue", "Lab controller disconnected");
            Ok(())
        },
    )
}
