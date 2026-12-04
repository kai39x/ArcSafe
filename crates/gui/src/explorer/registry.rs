#![allow(unsafe_code)]

use anyhow::{Context, Result, ensure};
use std::{
    ffi::{OsStr, OsString},
    fs::{self, OpenOptions},
    io,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::Path,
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
const EXTENSIONS: &[&str] = &[
    ".zip", ".zip64", ".z01", ".001", ".7z", ".rar", ".r00", ".tar", ".tgz", ".gz", ".txz", ".xz",
    ".tzst", ".zst", ".tbz2", ".bz2",
];
const VERBS: &[(&str, &str, &str)] = &[
    ("Safe", "Extract with ArcSafe (Safe)", "safe"),
    ("MaxSpace", "Extract with ArcSafe (Max-Space)", "max-space"),
    ("Check", "Check archive and disk space", "check"),
];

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

fn verbs(exe: &Path) -> Result<impl Iterator<Item = Verb> + '_> {
    let exe = exe
        .to_str()
        .context("Explorer requires a Unicode application path")?;
    Ok(EXTENSIONS.iter().flat_map(move |ext| {
        VERBS.iter().map(move |&(name, label, action)| Verb {
            key: format!(r"{PREFIX}\{ext}\shell\ArcSafe.Archive.{name}"),
            label,
            command: format!(r#""{exe}" --explorer {action} "%1""#),
        })
    }))
}

pub fn status() -> Result<Status> {
    let exe = std::env::current_exe()?;
    let mut present = 0;
    let mut complete = 0;
    for verb in verbs(&exe)? {
        if let Some(key) = Key::open(&verb.key)? {
            present += 1;
            let command = Key::open(&format!(r"{}\command", verb.key))?;
            if key.owns_verb()?
                && key.value("MUIVerb")?.as_deref() == Some(OsStr::new(verb.label))
                && key.value("MultiSelectModel")?.as_deref() == Some(OsStr::new("Single"))
                && let Some(command) = command
                && command.value("")?.as_deref() == Some(OsStr::new(&verb.command))
            {
                complete += 1;
            }
        }
    }
    Ok(if present == 0 {
        Status::Disabled
    } else if complete == EXTENSIONS.len() * VERBS.len() {
        Status::Enabled
    } else {
        Status::NeedsRepair
    })
}

pub fn set_enabled(enabled: bool, state_dir: &Path) -> Result<()> {
    fs::create_dir_all(state_dir)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(state_dir.join("explorer.lock"))?;
    lock.try_lock()
        .context("Explorer integration is being changed by another ArcSafe window")?;
    let exe = std::env::current_exe()?;
    if enabled {
        for verb in verbs(&exe)? {
            if let Some(key) = Key::open(&verb.key)? {
                ensure!(
                    key.owns_verb()?,
                    "Explorer already has an unrelated registration at {}",
                    verb.key
                );
            }
        }
    }
    let result = change(enabled, &exe);
    // SAFETY: SHCNE_ASSOCCHANGED with SHCNF_IDLIST requires both pointers to be NULL.
    unsafe {
        SHChangeNotify(
            SHCNE_ASSOCCHANGED as i32,
            SHCNF_IDLIST | SHCNF_FLUSHNOWAIT,
            null(),
            null(),
        );
    }
    result
}

fn change(enabled: bool, exe: &Path) -> Result<()> {
    for verb in verbs(exe)? {
        if enabled {
            let key = Key::create(&verb.key)?;
            key.set(OWNER_VALUE, OsStr::new(OWNER))?;
            let command = Key::create(&format!(r"{}\command", verb.key))?;
            command.set("", OsStr::new(&verb.command))?;
            key.set("MultiSelectModel", OsStr::new("Single"))?;
            key.set("MUIVerb", OsStr::new(verb.label))?;
        } else if let Some(key) = Key::open(&verb.key)?
            && key.owns_verb()?
        {
            drop(key);
            Key::remove(&verb.key)?;
        }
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
        Ok(self.value(OWNER_VALUE)?.as_deref() == Some(OsStr::new(OWNER)))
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
