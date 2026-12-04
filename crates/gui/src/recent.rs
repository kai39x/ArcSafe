use anyhow::{Context, Result};
use arcsafe_core::{JournalStatus, Mode};
use serde::{Deserialize, Serialize};
use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

const LIMIT: usize = 20;
const FILE_NAME: &str = "recent.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Operation {
    pub journal: PathBuf,
    pub archive: PathBuf,
    pub output: PathBuf,
    pub mode: Mode,
}

impl Operation {
    pub fn matches(&self, status: &JournalStatus) -> bool {
        self.archive == status.archive && self.output == status.output && self.mode == status.mode
    }
}

pub fn state_dir() -> Option<PathBuf> {
    let absolute_env = |name| {
        env::var_os(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    if cfg!(windows) {
        absolute_env("LOCALAPPDATA").map(|dir| dir.join("ArcSafe"))
    } else if cfg!(target_os = "macos") {
        absolute_env("HOME").map(|dir| dir.join("Library/Application Support/ArcSafe"))
    } else {
        absolute_env("XDG_STATE_HOME")
            .or_else(|| absolute_env("HOME").map(|dir| dir.join(".local/state")))
            .map(|dir| dir.join("arcsafe"))
    }
}

pub fn load(dir: &Path) -> Result<Vec<Operation>> {
    let mut operations = read(dir)?;
    // A job may also have finished in the CLI or another GUI instance.
    // Keep unavailable journals so the user can retry and see the error.
    operations.retain(|op| {
        !arcsafe_core::journal_status(&op.journal)
            .is_ok_and(|status| op.matches(&status) && status.done)
    });
    Ok(operations)
}

pub fn remember(dir: &Path, operation: &Operation) -> Result<()> {
    update(dir, |operations| {
        operations.retain(|op| op.journal != operation.journal);
        operations.insert(0, operation.clone());
        operations.truncate(LIMIT);
    })
}

pub fn forget(dir: &Path, operation: &Operation) -> Result<()> {
    update(dir, |operations| operations.retain(|op| op != operation))
}

fn read(dir: &Path) -> Result<Vec<Operation>> {
    match File::open(dir.join(FILE_NAME)) {
        Ok(file) => serde_json::from_reader(file).context("Cannot read recent extraction history"),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error).context("Cannot open recent extraction history"),
    }
}

fn update(dir: &Path, change: impl FnOnce(&mut Vec<Operation>)) -> Result<()> {
    fs::create_dir_all(dir)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("recent.lock"))?;
    lock.lock()?;
    let mut operations = read(dir)?;
    change(&mut operations);
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut temp, &operations)?;
    temp.flush()?;
    temp.as_file().sync_all()?;
    temp.persist(dir.join(FILE_NAME))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_reloads_and_keeps_other_operations_when_one_finishes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path();
        let first = Operation {
            journal: path.join("سجل أول.journal"),
            archive: path.join("أرشيف أول.zip"),
            output: path.join("مجلد الإخراج"),
            mode: Mode::Safe,
        };
        let second = Operation {
            journal: path.join("سجل ثان.journal"),
            ..first.clone()
        };
        std::thread::scope(|scope| {
            let peer = scope.spawn(|| remember(path, &second));
            remember(path, &first)?;
            peer.join().unwrap()
        })?;
        remember(path, &first)?;
        assert_eq!(load(path)?, [first.clone(), second.clone()]);
        forget(path, &first)?;
        assert_eq!(load(path)?, [second]);
        Ok(())
    }
}
