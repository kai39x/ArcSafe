use super::{output_path, recovery::export_json, released_allocation, verified_file, verify_final};
use crate::{Mode, fsops, journal::Journal};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

#[derive(Debug, Serialize)]
pub struct GameFile {
    pub member: String,
    pub output: Option<PathBuf>,
    pub size: u64,
    pub expected_blake3: String,
    pub verified: bool,
    pub problem: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct GameReport {
    pub journal: PathBuf,
    pub archive_parts: Vec<PathBuf>,
    pub mode: Mode,
    pub output: PathBuf,
    pub game_folder: PathBuf,
    pub executables: Vec<PathBuf>,
    pub allocated_released_bytes: Option<u64>,
    pub selective: bool,
    pub verified: bool,
    pub files: Vec<GameFile>,
}

/// Re-read the outputs against the completed journal without opening the source.
pub fn game_report(path: &Path) -> Result<GameReport> {
    let path = fsops::target(path)?;
    let journal = Journal::open(&path, false)?;
    let plan = &journal.plan;
    ensure!(plan.options.game, "This journal is not a Game extraction");
    ensure!(
        journal.state.done,
        "Finish Game extraction before verifying its outputs"
    );
    ensure!(
        fsops::target(&plan.output)? == plan.output,
        "Output parent changed"
    );
    ensure!(
        fsops::metadata(&plan.output)?.is_some_and(|meta| meta.is_dir()),
        "Output root is missing or is not a directory"
    );
    let mut files = Vec::new();
    let mut executables = Vec::new();
    let mut game_folder = None;
    for (index, (entry, hash)) in plan
        .entries
        .iter()
        .zip(&journal.state.completed)
        .enumerate()
    {
        if !plan.includes(index) {
            continue;
        }
        let hash = hash
            .as_ref()
            .context("Completed Game entry has no fingerprint")?;
        let output = output_path(plan, entry);
        if !entry.directory {
            let top = Path::new(&entry.path)
                .parent()
                .and_then(|parent| parent.components().next())
                .map_or_else(
                    || plan.output.clone(),
                    |component| plan.output.join(component),
                );
            game_folder = Some(match game_folder {
                None => top,
                Some(previous) if previous == top => previous,
                Some(_) => plan.output.clone(),
            });
        }
        let verification = (|| {
            let output = output
                .as_ref()
                .map_err(|error| anyhow::anyhow!("{error:#}"))?;
            if !entry.directory
                && output
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
            {
                let mut file = verified_file(output, entry.size, hash)?;
                if is_pe(&mut file, entry.size)? {
                    executables.push(output.clone());
                }
                Ok(())
            } else {
                verify_final(plan, entry, hash)
            }
        })();
        files.push(GameFile {
            member: entry.path.clone(),
            output: output.ok(),
            size: entry.size,
            expected_blake3: hash.clone(),
            verified: verification.is_ok(),
            problem: verification.err().map(|error| format!("{error:#}")),
        });
    }
    executables.sort();
    Ok(GameReport {
        journal: path,
        archive_parts: plan.volumes.as_ref().map_or_else(
            || vec![plan.archive.clone()],
            |parts| parts.paths().map(Path::to_owned).collect(),
        ),
        mode: plan.mode,
        output: plan.output.clone(),
        game_folder: game_folder.unwrap_or_else(|| plan.output.clone()),
        executables,
        allocated_released_bytes: released_allocation(&journal),
        selective: plan.selection.is_some(),
        verified: files.iter().all(|file| file.verified),
        files,
    })
}

// Read only the signatures from the already-verified file handle.
fn is_pe(file: &mut File, size: u64) -> Result<bool> {
    if size < 68 {
        return Ok(false);
    }
    let mut dos = [0u8; 64];
    file.rewind()?;
    file.read_exact(&mut dos)?;
    let offset = u64::from(u32::from_le_bytes(dos[60..64].try_into()?));
    if !dos.starts_with(b"MZ") || !(64..=size - 4).contains(&offset) {
        return Ok(false);
    }
    let mut signature = [0u8; 4];
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(&mut signature)?;
    Ok(&signature == b"PE\0\0")
}

pub fn export_game_report(report: &GameReport, path: &Path) -> Result<()> {
    export_json(report, path)
}
