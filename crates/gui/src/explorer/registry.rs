#![allow(unsafe_code)]

use anyhow::{Context, Result, ensure};
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR},
    System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
        RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegGetValueW, RegOpenKeyExW,
        RegSetValueExW,
    },
    UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_FLUSHNOWAIT, SHCNF_IDLIST, SHChangeNotify},
};

const PREFIX: &str = r"Software\Classes\SystemFileAssociations";
const OWNER_VALUE: &str = "ArcSafe.ContextMenuOwner";
const OWNER: &str = "ArcSafe.Explorer.v1";
const MENU: &str = "ArcSafe";
const ICON: &[u8] = include_bytes!("../../assets/arc-obsidian.ico");
const MENU_KEY: &str = "ArcSafe.Archive";
const CHILDREN: &str = "shell";
const EXTENSIONS: &[&str] = &[
    ".zip", ".zip64", ".z01", ".001", ".7z", ".rar", ".r00", ".tar", ".tgz", ".gz", ".txz", ".xz",
    ".tzst", ".zst", ".tbz2", ".bz2", ".iso", ".udf", ".ar", ".deb", ".rpm", ".lz4", ".br",
];
const VERBS: &[(&str, &str, &str)] = &[
    ("01.Check", "Check archive and disk space", "check"),
    ("02.MaxSpace", "Extract (Max-Space)", "max-space"),
    ("03.Safe", "Extract (Safe)", "safe"),
    ("04.Here", "Extract here", "here-review"),
    ("05.Folder", "Extract to folder…", "folder"),
    (
        "06.HereKeepArchive",
        "Extract here (keep archive)",
        "here-keep",
    ),
];
const LEGACY_VERBS: &[&str] = &["Safe", "Here", "MaxSpace", "Check"];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Status {
    Disabled,
    Enabled,
    NeedsRepair,
}

struct Verb {
    key: String,
    label: &'static str,
    command: String,
}

fn menu_keys() -> impl Iterator<Item = String> {
    EXTENSIONS
        .iter()
        .map(|ext| format!(r"{PREFIX}\{ext}\shell\{MENU_KEY}"))
}

fn legacy_keys() -> impl Iterator<Item = String> {
    menu_keys().flat_map(|menu| {
        LEGACY_VERBS
            .iter()
            .map(move |name| format!("{menu}.{name}"))
    })
}

fn verbs<'a>(menu: &'a str, exe: &'a str) -> impl Iterator<Item = Verb> + 'a {
    VERBS.iter().map(move |&(name, label, action)| Verb {
        key: format!(r"{menu}\{CHILDREN}\{name}"),
        label,
        command: format!(r#""{exe}" --explorer {action} "%1""#),
    })
}

fn icon_path(state_dir: &Path) -> std::path::PathBuf {
    state_dir.join("explorer-menu.ico")
}

fn icon_value(path: &Path) -> Result<String> {
    let path = path
        .to_str()
        .context("Explorer requires a Unicode icon path")?;
    Ok(format!(r#""{path}",0"#))
}

pub fn status(state_dir: &Path) -> Result<Status> {
    let exe = std::env::current_exe()?;
    let exe = exe
        .to_str()
        .context("Explorer requires a Unicode application path")?;
    let icon = icon_path(state_dir);
    let icon_value = icon_value(&icon)?;
    let mut present = 0;
    let mut complete = 0;
    for menu in menu_keys() {
        let Some(key) = Key::open(&menu)? else {
            continue;
        };
        present += 1;
        if key.owns_verb()?
            && key.matches("MUIVerb", MENU)?
            && key.matches("Icon", &icon_value)?
            && key.matches("SubCommands", "")?
            && key.matches("MultiSelectModel", "Single")?
            && verbs_complete(verbs(&menu, exe))?
        {
            complete += 1;
        }
    }
    for path in legacy_keys() {
        if key_is_owned(&path)? {
            return Ok(Status::NeedsRepair);
        }
    }
    Ok(if present == 0 {
        Status::Disabled
    } else if complete == EXTENSIONS.len() && fs::read(icon).is_ok_and(|bytes| bytes == ICON) {
        Status::Enabled
    } else {
        Status::NeedsRepair
    })
}

fn verbs_complete(verbs: impl Iterator<Item = Verb>) -> Result<bool> {
    for verb in verbs {
        let Some(item) = Key::open(&verb.key)? else {
            return Ok(false);
        };
        let Some(command) = Key::open(&format!(r"{}\command", verb.key))? else {
            return Ok(false);
        };
        if !item.matches("MUIVerb", verb.label)?
            || !item.matches("MultiSelectModel", "Single")?
            || !command.matches("", &verb.command)?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn key_is_owned(path: &str) -> io::Result<bool> {
    Key::open(path)?.map_or(Ok(false), |key| key.owns_verb())
}

pub fn set_enabled(enabled: bool, state_dir: &Path) -> Result<()> {
    let _lock = lock_registration(state_dir)?;
    let result = change(enabled, state_dir);
    notify_explorer();
    result
}

pub fn unregister_installed(state_dir: &Path) -> Result<()> {
    let _lock = lock_registration(state_dir)?;
    let exe = std::env::current_exe()?.canonicalize()?;
    for menu in menu_keys() {
        if key_is_owned(&menu)? && installed_target(&menu)?.as_deref() == Some(&exe) {
            Key::remove(&menu)?;
        }
    }
    notify_explorer();
    Ok(())
}

pub fn register_installed(state_dir: &Path) -> Result<()> {
    let _lock = lock_registration(state_dir)?;
    let exe = std::env::current_exe()?.canonicalize()?;
    for menu in menu_keys() {
        if let Some(key) = Key::open(&menu)?
            && (!key.owns_verb()? || installed_target(&menu)?.is_some_and(|target| target != exe))
        {
            // An existing portable registration takes precedence until the user switches it.
            return Ok(());
        }
    }
    let result = change(true, state_dir);
    notify_explorer();
    result
}

fn installed_target(menu: &str) -> Result<Option<PathBuf>> {
    // This command also exists in installations that predate the new commands.
    let Some(key) = Key::open(&format!(r"{menu}\shell\01.Check\command"))? else {
        return Ok(None);
    };
    let Some(value) = key.value("")? else {
        return Ok(None);
    };
    let Some(value) = value.to_str() else {
        return Ok(None);
    };
    let Some(target) = value
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix(r#"" --explorer check "%1""#))
    else {
        return Ok(None);
    };
    match Path::new(target).canonicalize() {
        Ok(path) => Ok(Some(path)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn lock_registration(state_dir: &Path) -> Result<File> {
    fs::create_dir_all(state_dir)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(state_dir.join("explorer.lock"))?;
    lock.try_lock()
        .context("Explorer integration is being changed by another ArcSafe window")?;
    Ok(lock)
}

fn notify_explorer() {
    // SAFETY: SHCNE_ASSOCCHANGED with SHCNF_IDLIST requires both pointers to be NULL.
    unsafe {
        SHChangeNotify(
            SHCNE_ASSOCCHANGED as i32,
            SHCNF_IDLIST | SHCNF_FLUSHNOWAIT,
            null(),
            null(),
        );
    }
}

fn change(enabled: bool, state_dir: &Path) -> Result<()> {
    if enabled {
        install(state_dir)?;
    } else {
        for menu in menu_keys() {
            remove_owned(&menu)?;
        }
    }
    for legacy in legacy_keys() {
        remove_owned(&legacy)?;
    }
    Ok(())
}

fn remove_owned(path: &str) -> io::Result<()> {
    if key_is_owned(path)? {
        Key::remove(path)?;
    }
    Ok(())
}

fn install(state_dir: &Path) -> Result<()> {
    for menu in menu_keys() {
        if let Some(key) = Key::open(&menu)? {
            ensure!(
                key.owns_verb()?,
                "Explorer already has an unrelated registration at {menu}"
            );
        }
    }
    let exe = std::env::current_exe()?;
    let exe = exe
        .to_str()
        .context("Explorer requires a Unicode application path")?;
    let icon = icon_path(state_dir);
    let icon_value = icon_value(&icon)?;
    if !fs::read(&icon).is_ok_and(|bytes| bytes == ICON) {
        let mut temporary = tempfile::NamedTempFile::new_in(state_dir)?;
        temporary.write_all(ICON)?;
        temporary.as_file().sync_all()?;
        temporary.persist(icon)?;
    }
    for menu in menu_keys() {
        let key = Key::create(&menu)?;
        key.set(OWNER_VALUE, OsStr::new(OWNER))?;
        key.set("Icon", OsStr::new(&icon_value))?;
        key.set("MultiSelectModel", OsStr::new("Single"))?;
        for verb in verbs(&menu, exe) {
            let child = Key::create(&verb.key)?;
            child.set("MUIVerb", OsStr::new(verb.label))?;
            child.set("MultiSelectModel", OsStr::new("Single"))?;
            let command = Key::create(&format!(r"{}\command", verb.key))?;
            command.set("", OsStr::new(&verb.command))?;
        }
        // An empty list tells Explorer to read the commands from the local shell subkey.
        key.set("SubCommands", OsStr::new(""))?;
        key.set("MUIVerb", OsStr::new(MENU))?;
    }
    Ok(())
}

struct Key(HKEY);

impl Key {
    fn open(path: &str) -> io::Result<Option<Self>> {
        let path = wide(path);
        let mut handle = null_mut();
        // SAFETY: path is NUL-terminated and handle has storage for the returned key.
        let result =
            unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, path.as_ptr(), 0, KEY_READ, &mut handle) };
        match result {
            ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(None),
            _ => checked(result).map(|()| Some(Self(handle))),
        }
    }

    fn create(path: &str) -> io::Result<Self> {
        let path = wide(path);
        let mut handle = null_mut();
        // SAFETY: path and the output key are valid, optional parameters are NULL.
        checked(unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                path.as_ptr(),
                0,
                null(),
                REG_OPTION_NON_VOLATILE,
                KEY_READ | KEY_WRITE,
                null(),
                &mut handle,
                null_mut(),
            )
        })?;
        Ok(Self(handle))
    }

    fn owns_verb(&self) -> io::Result<bool> {
        self.matches(OWNER_VALUE, OWNER)
    }

    fn matches(&self, name: &str, value: &str) -> io::Result<bool> {
        Ok(self.value(name)?.as_deref() == Some(OsStr::new(value)))
    }

    fn value(&self, name: &str) -> io::Result<Option<OsString>> {
        let name = wide(name);
        let mut bytes = 0;
        // SAFETY: this first call queries the size without supplying an output buffer.
        let result = unsafe {
            RegGetValueW(
                self.0,
                null(),
                name.as_ptr(),
                RRF_RT_REG_SZ,
                null_mut(),
                null_mut(),
                &mut bytes,
            )
        };
        if result == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        checked(result)?;
        if bytes > 128 * 1024 {
            return Err(io::Error::other("Explorer registration value is too large"));
        }
        let mut buffer = vec![0u16; bytes.div_ceil(2) as usize];
        // SAFETY: buffer has at least the requested number of writable bytes.
        checked(unsafe {
            RegGetValueW(
                self.0,
                null(),
                name.as_ptr(),
                RRF_RT_REG_SZ,
                null_mut(),
                buffer.as_mut_ptr().cast(),
                &mut bytes,
            )
        })?;
        let len = buffer
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(buffer.len());
        Ok(Some(OsString::from_wide(&buffer[..len])))
    }

    fn set(&self, name: &str, value: &OsStr) -> io::Result<()> {
        let name = wide(name);
        let value: Vec<_> = value.encode_wide().chain(std::iter::once(0)).collect();
        // SAFETY: name and value are terminated, value reserves the supplied UTF-16 length.
        checked(unsafe {
            RegSetValueExW(
                self.0,
                name.as_ptr(),
                0,
                REG_SZ,
                value.as_ptr().cast(),
                (value.len() * 2) as u32,
            )
        })
    }

    fn remove(path: &str) -> io::Result<()> {
        let path = wide(path);
        // SAFETY: the caller supplies an owned ArcSafe verb path, terminated for Windows.
        match unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, path.as_ptr()) } {
            ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(()),
            result => checked(result),
        }
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: this owns the handle returned by RegOpenKeyExW or RegCreateKeyExW.
        unsafe {
            RegCloseKey(self.0);
        }
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn checked(code: WIN32_ERROR) -> io::Result<()> {
    if code == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code as i32))
    }
}
