#![allow(unsafe_code)]

use anyhow::{Context, Result, ensure};
use arcsafe_core::{ArchivePreview, Mode, Request};
use std::{
    collections::BTreeSet,
    ffi::c_void,
    fs,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    ptr::{NonNull, null, null_mut},
    sync::Arc,
};
use windows_sys::{
    Win32::{
        Foundation::{DRAGDROP_S_DROP, HWND},
        System::Ole::{DROPEFFECT_COPY, OleInitialize, OleUninitialize},
        UI::Shell::{
            Common::ITEMIDLIST, ILCreateFromPathW, ILFindLastID, ILFree, SHBindToObject,
            SHDoDragDrop,
        },
    },
    core::{GUID, HRESULT},
};

const IID_SHELL_FOLDER: GUID = GUID::from_u128(0x000214e6_0000_0000_c000_000000000046);
const IID_DATA_OBJECT: GUID = GUID::from_u128(0x0000010e_0000_0000_c000_000000000046);

pub struct Prepared {
    _temporary: tempfile::TempDir,
    root: PathBuf,
}

impl Prepared {
    pub fn extract(
        archive: PathBuf,
        preview: Arc<ArchivePreview>,
        selected: BTreeSet<usize>,
        password: Option<&[u8]>,
        options: arcsafe_core::ExtractionOptions,
        checksum: Option<&arcsafe_core::SourceChecksum>,
    ) -> Result<Self> {
        options.check_output_reserve(&std::env::temp_dir())?;
        let temporary = tempfile::Builder::new().prefix("arcsafe-drag-").tempdir()?;
        let root = temporary.path().join("files");
        let request = Request {
            archive,
            output: root.clone(),
            journal: Some(temporary.path().join("drag.arcsafe-journal")),
            mode: Mode::Safe,
        };
        let report = arcsafe_core::plan_selected_with_credentials(
            &request,
            preview,
            selected,
            options,
            checksum,
            &[],
            password,
        )?;
        arcsafe_core::extract_checked(&request, &report, false, password, |_| Ok(()))?;
        Ok(Self {
            _temporary: temporary,
            root,
        })
    }

    pub fn contains(&self, path: &Path) -> bool {
        fs::canonicalize(path)
            .is_ok_and(|path| fs::canonicalize(&self.root).is_ok_and(|root| path.starts_with(root)))
    }

    pub fn drag(&self) -> Result<bool> {
        let _ole = Ole::initialize()?;
        let data = file_data(&self.root)?;
        let mut effect = 0;
        // SAFETY: OLE is initialized on this thread. Shell supplies the drop source and
        // its default synchronous data transfer keeps these staging paths valid through Drop.
        let result = unsafe {
            SHDoDragDrop(
                null_mut(),
                data.0.as_ptr(),
                null_mut(),
                DROPEFFECT_COPY,
                &mut effect,
            )
        };
        hresult(result, "Start Explorer drag")?;
        Ok(result == DRAGDROP_S_DROP && effect == DROPEFFECT_COPY)
    }
}

fn file_data(root: &Path) -> Result<Com> {
    let parent = Pidl::from_path(root)?;
    let items: Vec<_> = fs::read_dir(root)?
        .map(|entry| Pidl::from_path(&entry?.path()))
        .collect::<Result<_>>()?;
    ensure!(!items.is_empty(), "No files or folders to drag");
    let count = u32::try_from(items.len())?;
    let children: Vec<*const ITEMIDLIST> = items
        .iter()
        // SAFETY: each PIDL points to a child directly under parent and is kept alive.
        .map(|item| unsafe { ILFindLastID(item.0.as_ptr()).cast_const() })
        .collect();
    let mut raw = null_mut();
    // SAFETY: parent is an absolute filesystem PIDL. SHBindToObject returns one
    // owned IShellFolder reference when requested with IID_SHELL_FOLDER.
    let hr = unsafe {
        SHBindToObject(
            null_mut(),
            parent.0.as_ptr(),
            null_mut(),
            &IID_SHELL_FOLDER,
            &mut raw,
        )
    };
    let folder = Com::returned(hr, raw, "Bind staging folder")?;
    raw = null_mut();
    // SAFETY: GetUIObjectOf is the IShellFolder method at vtable slot 10.
    // It receives valid one-item child PIDLs relative to folder.
    let hr = unsafe {
        let vtable = &**folder.0.as_ptr().cast::<*const ShellFolderVtable>();
        (vtable.get_ui_object_of)(
            folder.0.as_ptr(),
            null_mut(),
            count,
            children.as_ptr(),
            &IID_DATA_OBJECT,
            null_mut(),
            &mut raw,
        )
    };
    Com::returned(hr, raw, "Create Shell file data object")
}

#[repr(C)]
struct ShellFolderVtable {
    preceding_methods: [usize; 10],
    get_ui_object_of: unsafe extern "system" fn(
        *mut c_void,
        HWND,
        u32,
        *const *const ITEMIDLIST,
        *const GUID,
        *mut u32,
        *mut *mut c_void,
    ) -> HRESULT,
}

struct Ole;

impl Ole {
    fn initialize() -> Result<Self> {
        // SAFETY: the reserved argument must be NULL. Each successful call is balanced.
        hresult(unsafe { OleInitialize(null()) }, "Initialize OLE")?;
        Ok(Self)
    }
}

impl Drop for Ole {
    fn drop(&mut self) {
        // SAFETY: this guard balances OleInitialize on the same thread.
        unsafe { OleUninitialize() };
    }
}

struct Pidl(NonNull<ITEMIDLIST>);

impl Pidl {
    fn from_path(path: &Path) -> Result<Self> {
        let path: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: path is NUL-terminated and the returned PIDL is owned by this guard.
        NonNull::new(unsafe { ILCreateFromPathW(path.as_ptr()) })
            .map(Self)
            .context("Explorer could not identify a staged path")
    }
}

impl Drop for Pidl {
    fn drop(&mut self) {
        // SAFETY: this owns the PIDL returned by ILCreateFromPathW.
        unsafe { ILFree(self.0.as_ptr()) };
    }
}

struct Com(NonNull<c_void>);

impl Com {
    fn returned(hr: HRESULT, pointer: *mut c_void, operation: &str) -> Result<Self> {
        hresult(hr, operation)?;
        NonNull::new(pointer)
            .map(Self)
            .context("Shell returned no interface")
    }
}

#[repr(C)]
struct UnknownVtable {
    preceding_methods: [usize; 2],
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: this owns one reference. Every returned COM interface starts with IUnknown.
        unsafe {
            let vtable = &**self.0.as_ptr().cast::<*const UnknownVtable>();
            (vtable.release)(self.0.as_ptr());
        }
    }
}

fn hresult(hr: HRESULT, operation: &str) -> Result<()> {
    ensure!(hr >= 0, "{operation} failed (HRESULT 0x{:08X})", hr as u32);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::{
        System::{
            Com::{DVASPECT_CONTENT, FORMATETC, STGMEDIUM, TYMED_HGLOBAL},
            Ole::{CF_HDROP, ReleaseStgMedium},
        },
        UI::Shell::DragQueryFileW,
    };

    #[test]
    fn explorer_data_offers_wide_file_paths() -> Result<()> {
        #[repr(C)]
        struct DataVtable {
            unknown_methods: [usize; 3],
            get_data:
                unsafe extern "system" fn(*mut c_void, *const FORMATETC, *mut STGMEDIUM) -> HRESULT,
        }
        let _ole = Ole::initialize()?;
        let temp = tempfile::tempdir()?;
        fs::write(temp.path().join("ملف one.txt"), b"first")?;
        fs::create_dir(temp.path().join("nested"))?;
        fs::write(temp.path().join("nested/second.txt"), b"second")?;
        let data = file_data(temp.path())?;
        let format = FORMATETC {
            cfFormat: CF_HDROP,
            ptd: null_mut(),
            dwAspect: DVASPECT_CONTENT,
            lindex: -1,
            tymed: TYMED_HGLOBAL as u32,
        };
        // SAFETY: file_data returns IDataObject. Its GetData method is slot 3.
        let mut medium = STGMEDIUM::default();
        let hr = unsafe {
            let vtable = &**data.0.as_ptr().cast::<*const DataVtable>();
            (vtable.get_data)(data.0.as_ptr(), &format, &mut medium)
        };
        hresult(hr, "Read Shell file transfer data")?;
        let mut paths = BTreeSet::new();
        // SAFETY: a successful CF_HDROP GetData returns a valid global drop handle.
        // Each file buffer has room for its terminator and the medium is released once.
        unsafe {
            let drop = medium.u.hGlobal;
            let count = DragQueryFileW(drop, u32::MAX, null_mut(), 0);
            for index in 0..count {
                let len = DragQueryFileW(drop, index, null_mut(), 0);
                let mut buffer = vec![0; len as usize + 1];
                let written = DragQueryFileW(drop, index, buffer.as_mut_ptr(), len + 1);
                paths.insert(PathBuf::from(std::ffi::OsString::from_wide(
                    &buffer[..written as usize],
                )));
            }
            ReleaseStgMedium(&mut medium);
        }
        let paths = paths
            .iter()
            .map(fs::canonicalize)
            .collect::<std::io::Result<BTreeSet<_>>>()?;
        assert_eq!(
            paths,
            BTreeSet::from([
                fs::canonicalize(temp.path().join("ملف one.txt"))?,
                fs::canonicalize(temp.path().join("nested"))?,
            ])
        );
        Ok(())
    }
}
