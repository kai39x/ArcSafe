//! Narrow Win32 adapter for file, volume and system queries.
#![cfg(windows)]

pub mod credentials;

use std::{fs::File, io, mem::size_of, os::windows::io::AsRawHandle, ptr::null_mut};
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::{
    IO::DeviceIoControl,
    Ioctl::{FILE_ZERO_DATA_INFORMATION, FSCTL_SET_SPARSE, FSCTL_SET_ZERO_DATA},
    SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX},
};

fn checked(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// The smallest available amount across physical memory, process commit and address space.
pub fn available_memory() -> io::Result<u64> {
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: status is writable and its length is set for the Win32 call.
    checked(unsafe { GlobalMemoryStatusEx(&mut status) })?;
    Ok(status
        .ullAvailPhys
        .min(status.ullAvailPageFile)
        .min(status.ullAvailVirtual))
}

pub fn file_info(file: &File) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the borrowed handle is live and info is writable for the call.
    checked(unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) })?;
    Ok(info)
}

pub fn file_id_128(file: &File) -> io::Result<(u64, [u8; 16])> {
    let mut info = FILE_ID_INFO::default();
    // SAFETY: the borrowed handle is live and info is writable for the call.
    checked(unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            (&raw mut info).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    })?;
    Ok((info.VolumeSerialNumber, info.FileId.Identifier))
}

pub fn local_volume(file: &File) -> io::Result<String> {
    // Only the 49-character volume GUID root is needed, but this API returns
    // the full name. Allocate the size requested by Windows, including NUL.
    let handle = file.as_raw_handle();
    // SAFETY: null buffer with zero length is the documented sizing query.
    let capacity = unsafe { GetFinalPathNameByHandleW(handle, null_mut(), 0, VOLUME_NAME_GUID) };
    if capacity == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut name = vec![0u16; capacity as usize];
    // SAFETY: the buffer contains capacity writable UTF-16 units.
    let length =
        unsafe { GetFinalPathNameByHandleW(handle, name.as_mut_ptr(), capacity, VOLUME_NAME_GUID) };
    if length == 0 {
        return Err(io::Error::last_os_error());
    }
    let prefix = r"\\?\Volume{";
    let root_len = prefix.len() + 36 + 2;
    if length >= capacity || (length as usize) < root_len {
        return Err(io::Error::other("Expected a local volume GUID path"));
    }
    let root = String::from_utf16(&name[..root_len]).map_err(io::Error::other)?;
    if !root.starts_with(prefix) || !root.ends_with("}\\") {
        return Err(io::Error::other("Expected a local volume GUID root"));
    }
    name[root_len] = 0;
    // SAFETY: name starts with the NUL-terminated volume root and trailing slash.
    const DRIVE_FIXED: u32 = 3;
    if unsafe { GetDriveTypeW(name.as_ptr()) } != DRIVE_FIXED {
        return Err(io::Error::other("Expected a fixed local drive"));
    }
    Ok(root)
}

/// Repeated live space queries on the local volume of an open file.
pub struct VolumeSpaceQuery(Vec<u16>);

impl VolumeSpaceQuery {
    pub fn new(file: &File) -> io::Result<Self> {
        let root = local_volume(file)?.encode_utf16().chain([0]).collect();
        Ok(Self(root))
    }

    /// Return the caller's available bytes and the allocation unit in bytes.
    pub fn query(&self) -> io::Result<(u64, u64)> {
        let (mut sectors, mut sector_bytes, mut free_clusters, mut total_clusters) = (0, 0, 0, 0);
        // SAFETY: the volume root is NUL-terminated and all four outputs are writable.
        checked(unsafe {
            GetDiskFreeSpaceW(
                self.0.as_ptr(),
                &mut sectors,
                &mut sector_bytes,
                &mut free_clusters,
                &mut total_clusters,
            )
        })?;
        let unit = u64::from(sectors) * u64::from(sector_bytes);
        Ok((u64::from(free_clusters) * unit, unit))
    }
}

pub struct VolumeFeatures {
    pub name: String,
    pub sparse_files: bool,
    pub hard_links: bool,
    pub file_ids: bool,
    pub read_only: bool,
}

/// Windows disk number for a fixed volume with exactly one reported extent.
pub fn single_disk(file: &File) -> io::Result<u32> {
    use std::{fs::OpenOptions, os::windows::fs::OpenOptionsExt};
    use windows_sys::Win32::System::Ioctl::VOLUME_DISK_EXTENTS;

    let root = local_volume(file)?;
    let volume = OpenOptions::new()
        .access_mode(0)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(root.trim_end_matches('\\'))?;
    let mut extents = VOLUME_DISK_EXTENTS::default();
    let mut returned = 0;
    // SAFETY: the volume handle and both output buffers are live for the call.
    checked(unsafe {
        DeviceIoControl(
            volume.as_raw_handle(),
            IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
            std::ptr::null(),
            0,
            (&raw mut extents).cast(),
            size_of::<VOLUME_DISK_EXTENTS>() as u32,
            &mut returned,
            null_mut(),
        )
    })?;
    if returned < size_of::<VOLUME_DISK_EXTENTS>() as u32 || extents.NumberOfDiskExtents != 1 {
        return Err(io::Error::other("Expected a single disk extent"));
    }
    Ok(extents.Extents[0].DiskNumber)
}

pub fn volume_features(file: &File) -> io::Result<VolumeFeatures> {
    let mut name = [0u16; 256];
    let mut flags = 0;
    // SAFETY: optional outputs are null. The filesystem name buffer is writable.
    checked(unsafe {
        GetVolumeInformationByHandleW(
            file.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            &mut flags,
            name.as_mut_ptr(),
            name.len() as u32,
        )
    })?;
    let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    Ok(VolumeFeatures {
        name: String::from_utf16(&name[..end]).map_err(io::Error::other)?,
        sparse_files: flags & 0x40 != 0,
        hard_links: flags & 0x0040_0000 != 0,
        file_ids: flags & 0x0100_0000 != 0,
        read_only: flags & 0x0008_0000 != 0,
    })
}

pub fn is_ntfs(file: &File) -> io::Result<bool> {
    Ok(volume_features(file)?.name.eq_ignore_ascii_case("NTFS"))
}

pub fn trim_to_eof(file: &File, end: u64) -> io::Result<()> {
    if file.metadata()?.len() != end {
        return Err(io::Error::other(
            "Unexpected EOF before NTFS allocation change",
        ));
    }
    let info = FILE_ALLOCATION_INFO {
        AllocationSize: i64::try_from(end).map_err(io::Error::other)?,
    };
    // SAFETY: pointer/size describe a live FILE_ALLOCATION_INFO; Windows
    // borrows it synchronously. Operation targets the original locked handle.
    checked(unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileAllocationInfo,
            (&raw const info).cast(),
            size_of::<FILE_ALLOCATION_INFO>() as u32,
        )
    })
}

/// Mark the borrowed file sparse after a durable publication authorization.
pub fn mark_sparse(file: &File) -> io::Result<()> {
    let mut returned = 0;
    // SAFETY: synchronous request on the live handle with documented null input.
    checked(unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_SET_SPARSE,
            null_mut(),
            0,
            null_mut(),
            0,
            &mut returned,
            null_mut(),
        )
    })
}

/// Release a payload range without changing EOF. The caller synchronizes the
/// publication authorization beforehand and the file afterward.
pub fn punch(file: &File, start: u64, end: u64) -> io::Result<()> {
    if start >= end
        || end > file.metadata()?.len()
        || file_info(file)?.dwFileAttributes & 0x200 == 0
    {
        return Err(io::Error::other(
            "Invalid sparse release range or file attributes",
        ));
    }
    let range = FILE_ZERO_DATA_INFORMATION {
        FileOffset: i64::try_from(start).map_err(io::Error::other)?,
        BeyondFinalZero: i64::try_from(end).map_err(io::Error::other)?,
    };
    let mut returned = 0;
    // SAFETY: synchronous request on the live handle with the in-bounds input range.
    checked(unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_SET_ZERO_DATA,
            (&raw const range).cast(),
            size_of::<FILE_ZERO_DATA_INFORMATION>() as u32,
            null_mut(),
            0,
            &mut returned,
            null_mut(),
        )
    })
}

pub fn unlink_empty_part(file: &File) -> io::Result<()> {
    if file.metadata()?.len() != 0 {
        return Err(io::Error::other(
            "Refusing to unlink a nonempty archive part",
        ));
    }
    unlink_verified_file(file)
}

/// Unlink a file held by its DELETE-capable handle after the caller's durable authorization.
pub fn unlink_verified_file(file: &File) -> io::Result<()> {
    let info = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
    };
    // SAFETY: the file is open with DELETE access and the info buffer lives through the call.
    checked(unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfoEx,
            (&raw const info).cast(),
            size_of::<FILE_DISPOSITION_INFO_EX>() as u32,
        )
    })
}

/// Refuse extra data streams, including streams with no allocated bytes.
pub fn only_default_stream(file: &File) -> io::Result<bool> {
    let buffer = stream_info(file)?;
    let fields = buffer[0];
    if fields as u32 != 0 || (fields >> 32) != 14 {
        return Ok(false);
    }
    let name = [buffer[3].to_le_bytes(), buffer[4].to_le_bytes()].concat();
    Ok(name[..14] == *b":\0:\0$\0D\0A\0T\0A\0")
}

fn stream_info(file: &File) -> io::Result<[u64; 64]> {
    // FILE_STREAM_INFO requires 8-byte alignment. A small buffer suffices for
    // the unnamed stream alone. A buffer-size failure also refuses admission.
    let mut buffer = [0u64; 64];
    // SAFETY: the aligned buffer is writable and valid for the call's byte count.
    checked(unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileStreamInfo,
            buffer.as_mut_ptr().cast(),
            size_of::<[u64; 64]>() as u32,
        )
    })?;
    Ok(buffer)
}

/// A downloaded archive may carry Windows origin metadata. Refuse unrelated
/// named payloads. Never remove a stream separately from its archive.
pub fn archive_streams_only(file: &File) -> io::Result<bool> {
    let info = stream_info(file)?;
    let bytes: Vec<_> = info.into_iter().flat_map(u64::to_le_bytes).collect();
    let mut entry = bytes.as_slice();
    let mut data = false;
    let mut zone = false;
    while entry.len() >= 24 {
        let next = u32::from_le_bytes(entry[..4].try_into().unwrap()) as usize;
        let len = u32::from_le_bytes(entry[4..8].try_into().unwrap()) as usize;
        if len > entry.len() - 24 || !len.is_multiple_of(2) {
            return Ok(false);
        }
        let name = &entry[24..24 + len];
        if !data
            && name
                .iter()
                .copied()
                .eq("::$DATA".encode_utf16().flat_map(u16::to_le_bytes))
        {
            data = true;
        } else if !zone
            && name.iter().copied().eq(":Zone.Identifier:$DATA"
                .encode_utf16()
                .flat_map(u16::to_le_bytes))
        {
            zone = true;
        } else {
            return Ok(false);
        }
        if next == 0 {
            return Ok(data);
        }
        if next < 24 + len || next > entry.len() {
            return Ok(false);
        }
        entry = &entry[next..];
    }
    Ok(false)
}
