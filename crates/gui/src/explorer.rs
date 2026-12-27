use arcsafe_core::smart::ExtractionMode;
use std::{ffi::OsString, path::PathBuf};

#[cfg(windows)]
mod registry;
#[cfg(windows)]
pub use registry::{Status, register_installed, set_enabled, status, unregister_installed};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    Safe,
    MaxSpace,
    Check,
    Here,
    HereKeepArchive,
    Folder,
}

impl Action {
    pub fn mode(self, preferred: ExtractionMode) -> ExtractionMode {
        match self {
            Self::MaxSpace => ExtractionMode::MaxSpace,
            Self::Folder => preferred,
            Self::Safe | Self::Check | Self::Here | Self::HereKeepArchive => ExtractionMode::Safe,
        }
    }
}

pub struct Launch {
    pub action: Action,
    pub archive: PathBuf,
}

pub const INVALID_SELECTION: &str = "Explorer must select one archive at an absolute path.";

pub fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Option<Launch>, &'static str> {
    if args
        .next()
        .and_then(|arg| arg.into_string().ok())
        .as_deref()
        != Some("--explorer")
    {
        return Ok(None);
    }
    let action = match args
        .next()
        .and_then(|arg| arg.into_string().ok())
        .as_deref()
    {
        Some("safe") => Action::Safe,
        Some("max-space") => Action::MaxSpace,
        Some("check") => Action::Check,
        Some("here-review") => Action::Here,
        Some("here" | "here-keep") => Action::HereKeepArchive,
        Some("folder") => Action::Folder,
        _ => return Err(INVALID_SELECTION),
    };
    let archive = args.next().map(PathBuf::from).ok_or(INVALID_SELECTION)?;
    if !archive.is_absolute()
        || !archive.to_str().is_some_and(|path| path.trim() == path)
        || args.next().is_some()
    {
        return Err(INVALID_SELECTION);
    }
    Ok(Some(Launch { action, archive }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_launch_keeps_the_full_path_and_requires_one_archive() {
        let archive = std::env::current_dir().unwrap().join("أرشيف & نسخة.zip");
        for (verb, action) in [
            ("safe", Action::Safe),
            ("max-space", Action::MaxSpace),
            ("check", Action::Check),
            ("here-review", Action::Here),
            ("here", Action::HereKeepArchive),
            ("here-keep", Action::HereKeepArchive),
            ("folder", Action::Folder),
        ] {
            let args = [
                "--explorer".into(),
                verb.into(),
                archive.clone().into_os_string(),
            ];
            let launch = parse(args.clone().into_iter()).unwrap().unwrap();
            assert_eq!(launch.action, action);
            assert_eq!(launch.archive, archive);
            assert!(parse(args.into_iter().chain(std::iter::once("extra".into()))).is_err());
        }
        assert!(
            parse(
                ["--explorer", "max-space", "relative.zip"]
                    .into_iter()
                    .map(Into::into)
            )
            .is_err()
        );
        assert!(parse(std::iter::empty()).unwrap().is_none());
    }

    #[test]
    fn here_always_keeps_the_archive_and_folder_uses_the_preference() {
        assert_eq!(
            Action::Here.mode(ExtractionMode::MaxSpace),
            ExtractionMode::Safe
        );
        assert_eq!(
            Action::HereKeepArchive.mode(ExtractionMode::Smart),
            ExtractionMode::Safe
        );
        assert_eq!(
            Action::Safe.mode(ExtractionMode::Smart),
            ExtractionMode::Safe
        );
        assert_eq!(
            Action::Folder.mode(ExtractionMode::Smart),
            ExtractionMode::Smart
        );
    }
}
