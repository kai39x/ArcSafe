//! Standalone Safe capacity check with synthetic reserve pressure between files.
use anyhow::{Context, Result, ensure};
use arcsafe_core::{
    Event, ExtractionOptions, Mode, Refusal, RefusalKind, Request, extract_checked,
    plan_with_options, resume, verified_checkpoint,
};
use std::{fs, io::Write};

const MIB: u64 = 1024 * 1024;

fn main() -> Result<()> {
    let dir = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
    let root = dir.path();
    let free = fs2::available_space(root)?;
    ensure!(free > 4096 * MIB, "Need 4 GiB headroom");
    let log = root.join("job.journal");
    let job = Request {
        archive: root.join("generated.zip"),
        output: root.join("out"),
        journal: Some(log.clone()),
        mode: Mode::Safe,
    };
    let payload = [37; 4096];
    let items = [("one", payload.as_slice()), ("two", payload.as_slice())];
    arcsafe_testsupport::zip(&job.archive, &items, false, false, None)?;
    let original = fs::read(&job.archive)?;
    let reserve = free - 64 * MIB;
    let plan = plan_with_options(
        &job,
        ExtractionOptions {
            extra_reserve_bytes: reserve,
            ..Default::default()
        },
    )?;
    ensure!(plan.can_start(), "{:?}", plan.refusal);
    let mut other = tempfile::tempfile_in(root)?;
    let mut started = 0;
    let result = extract_checked(&job, &plan, false, None, |event| {
        match event {
            Event::File { .. } => started += 1,
            Event::Published(_) => {
                let block = vec![0x5a; MIB as usize];
                for _ in 0..96 {
                    other.write_all(&block)?;
                }
                other.sync_all()?;
            }
            _ => {}
        }
        Ok(())
    });
    let error = result.err().context("Expected second member refusal")?;
    let RefusalKind::OutputSpace {
        available,
        required,
    } = error
        .downcast_ref::<Refusal>()
        .context("Expected output space refusal")?
        .kind
    else {
        anyhow::bail!("Unexpected refusal: {error:#}");
    };
    ensure!(started == 1 && available < reserve && required > reserve);
    ensure!(!job.output.join("two").exists() && fs::read(&job.archive)? == original);
    drop(other);
    let state = verified_checkpoint(&log)?;
    ensure!(state["completed"] == 1 && state["done"] == false);
    resume(&log, false, None, |_| Ok(()))?;
    ensure!(verified_checkpoint(&log)?["done"] == true);
    for (name, bytes) in items {
        ensure!(fs::read(job.output.join(name))? == bytes);
    }
    ensure!(fs::read(&job.archive)? == original);
    println!(
        "{}",
        serde_json::json!({
            "started_before_refusal": started, "reserve": reserve, "available": available,
            "required": required, "resumed_files": items.len(), "source_unchanged": true
        })
    );
    Ok(())
}
