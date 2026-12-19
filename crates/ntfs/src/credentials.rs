//! Narrow adapter to the current user's Windows Credential Manager.
use std::{io, ptr::null_mut};
use windows_sys::Win32::Security::Credentials::*;
use zeroize::Zeroize;

const NOT_FOUND: i32 = 1168;

fn name(target: &str) -> io::Result<Vec<u16>> {
    if target.is_empty() || target.contains('\0') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid credential name",
        ));
    }
    Ok(target.encode_utf16().chain([0]).collect())
}

pub fn save(target: &str, password: &[u8]) -> io::Result<()> {
    if password.is_empty() || password.len() > CRED_MAX_CREDENTIAL_BLOB_SIZE as usize {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Credential must contain 1–2560 bytes",
        ));
    }
    let mut target = name(target)?;
    let mut secret = zeroize::Zeroizing::new(password.to_vec());
    let credential = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: target.as_mut_ptr(),
        CredentialBlobSize: secret.len() as u32,
        CredentialBlob: secret.as_mut_ptr(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        ..Default::default()
    };
    // SAFETY: target and password buffers live for the entire synchronous call.
    super::checked(unsafe { CredWriteW(&credential, 0) })
}

pub fn load(target: &str) -> io::Result<Option<Vec<u8>>> {
    let target = name(target)?;
    let mut credential: *mut CREDENTIALW = null_mut();
    // SAFETY: the target is NUL terminated; the output pointer is writable.
    if unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut credential) } == 0 {
        let error = io::Error::last_os_error();
        return if error.raw_os_error() == Some(NOT_FOUND) {
            Ok(None)
        } else {
            Err(error)
        };
    }
    if credential.is_null() {
        return Err(io::Error::other(
            "Credential Manager returned a null pointer",
        ));
    }
    // SAFETY: a successful CredReadW returns one allocated CREDENTIALW with
    // a blob of the recorded size. Copy it, wipe it and release that allocation.
    let result = unsafe {
        let info = &mut *credential;
        let size = info.CredentialBlobSize as usize;
        if size == 0
            || size > CRED_MAX_CREDENTIAL_BLOB_SIZE as usize
            || info.CredentialBlob.is_null()
        {
            Err(io::Error::other("Invalid credential blob"))
        } else {
            let bytes = std::slice::from_raw_parts_mut(info.CredentialBlob, size);
            let saved = bytes.to_vec();
            bytes.zeroize();
            Ok(Some(saved))
        }
    };
    // SAFETY: this is the original allocation returned by CredReadW.
    unsafe { CredFree(credential.cast()) };
    result
}

pub fn forget(target: &str) -> io::Result<()> {
    let target = name(target)?;
    // SAFETY: target is NUL terminated and valid for the synchronous call.
    match super::checked(unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) }) {
        Err(error) if error.raw_os_error() == Some(NOT_FOUND) => Ok(()),
        result => result,
    }
}
