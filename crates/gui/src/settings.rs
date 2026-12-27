use crate::locale::Language;
use anyhow::{Context, Result, ensure};
use arcsafe_core::{ExistingFiles, ExtractionOptions, smart::ExtractionMode};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, Write},
    path::Path,
};

const NAME: &str = "settings.json";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Collision {
    #[default]
    Stop,
    NewFolder,
    Replace,
    Skip,
    KeepBoth,
}

impl Collision {
    pub fn existing_files(self) -> ExistingFiles {
        match self {
            Self::Stop | Self::NewFolder => ExistingFiles::Refuse,
            Self::Replace => ExistingFiles::Replace,
            Self::Skip => ExistingFiles::Skip,
            Self::KeepBoth => ExistingFiles::KeepBoth,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    #[default]
    Obsidian,
    Light,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct Settings {
    pub reserve_mib: u64,
    pub collision: Collision,
    pub close_progress: bool,
    pub default_mode: ExtractionMode,
    pub language: Language,
    pub theme: Theme,
    pub decoder_threads: u32,
    pub workers: u32,
    pub adaptive_space: bool,
    pub wait_for_space: bool,
    pub auto_update: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            reserve_mib: 0,
            collision: Collision::Stop,
            close_progress: false,
            default_mode: ExtractionMode::Safe,
            language: Language::English,
            theme: Theme::Obsidian,
            decoder_threads: 1,
            workers: 1,
            adaptive_space: false,
            wait_for_space: false,
            auto_update: false,
        }
    }
}

impl Settings {
    pub fn options(self, archive_parent: bool) -> ExtractionOptions {
        ExtractionOptions {
            extra_reserve_bytes: self.reserve_mib * 1024 * 1024,
            decoder_threads: self.decoder_threads,
            workers: self.workers,
            archive_parent,
            existing_files: self.collision.existing_files(),
            adaptive: self.adaptive_space,
            wait_for_space: self.wait_for_space,
            ..Default::default()
        }
    }

    pub fn load(dir: &Path) -> Result<Self> {
        let path = dir.join(NAME);
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => {
                return Err(error).with_context(|| format!("Cannot open {}", path.display()));
            }
        };
        let preferences: Self = serde_json::from_reader(file)
            .with_context(|| format!("Cannot read {}", path.display()))?;
        preferences.validate()?;
        Ok(preferences)
    }

    pub fn save(self, dir: &Path) -> Result<()> {
        self.validate()?;
        fs::create_dir_all(dir)?;
        let mut temporary = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer_pretty(&mut temporary, &self)?;
        temporary.write_all(b"\n")?;
        temporary.as_file().sync_all()?;
        temporary.persist(dir.join(NAME))?;
        Ok(())
    }

    fn validate(self) -> Result<()> {
        ensure!(
            self.reserve_mib <= ExtractionOptions::MAX_RESERVE_MIB
                && (1..=ExtractionOptions::MAX_DECODER_THREADS).contains(&self.decoder_threads)
                && (1..=ExtractionOptions::MAX_WORKERS).contains(&self.workers),
            "Saved reserve or worker count is outside the supported range"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_preferences_round_trip_and_partial_settings_use_defaults() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let settings = Settings {
            reserve_mib: 137,
            collision: Collision::NewFolder,
            close_progress: true,
            default_mode: ExtractionMode::MaxSpace,
            language: Language::Arabic,
            theme: Theme::Light,
            decoder_threads: 4,
            workers: 3,
            adaptive_space: true,
            wait_for_space: true,
            auto_update: true,
        };
        assert_eq!(Settings::load(dir.path())?, Settings::default());
        fs::write(dir.path().join("recent.json"), b"[]")?;
        settings.save(dir.path())?;
        assert_eq!(Settings::load(dir.path())?, settings);
        settings.save(dir.path())?;
        assert_eq!(fs::read(dir.path().join("recent.json"))?, b"[]");
        fs::write(dir.path().join(NAME), br#"{"language":"arabic"}"#)?;
        assert_eq!(
            Settings::load(dir.path())?,
            Settings {
                language: Language::Arabic,
                ..Settings::default()
            }
        );
        Ok(())
    }
}
