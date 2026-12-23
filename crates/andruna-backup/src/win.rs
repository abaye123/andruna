//! The Windows calls of this crate.

use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;

use windows::Wdk::Storage::FileSystem::{NtQueryEaFile, NtSetEaFile};
use windows::Win32::Foundation::{
    HANDLE, RtlNtStatusToDosError, STATUS_EAS_NOT_SUPPORTED, STATUS_NO_EAS_ON_FILE,
};
use windows::Win32::Storage::FileSystem::{
    FILE_DISPOSITION_INFO, FileDispositionInfo, GetDiskFreeSpaceExW, SetFileInformationByHandle,
};
use windows::Win32::System::IO::IO_STATUS_BLOCK;
use windows::core::PCWSTR;

/// The extended attribute that holds a file's Linux mode (andruna-lx
/// `sys::ea`): four bytes, little-endian, the file type included.
const MODE: &[u8] = b"ANDRUNA.MODE";

fn handle(f: &File) -> HANDLE {
    HANDLE(f.as_raw_handle())
}

fn nt_error(st: windows::Win32::Foundation::NTSTATUS) -> io::Error {
    // SAFETY: converts a number; no preconditions.
    io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(st) } as i32)
}

/// The Linux mode stored with `f`, which was opened for reading; none when
/// it has none.
pub fn mode(f: &File) -> io::Result<Option<u32>> {
    // FILE_GET_EA_INFORMATION: next offset (u32), name length (u8), name,
    // NUL; and one FILE_FULL_EA_INFORMATION of at most 8 + 13 + 4 bytes.
    let mut list = [0u32; 5];
    let mut name = [0u8; 20];
    name[4] = MODE.len() as u8;
    name[5..5 + MODE.len()].copy_from_slice(MODE);
    for (w, c) in list.iter_mut().zip(name.chunks_exact(4)) {
        *w = u32::from_ne_bytes([c[0], c[1], c[2], c[3]]);
    }
    let mut buf = [0u32; 16];
    let mut iosb = IO_STATUS_BLOCK::default();
    // SAFETY: the handle is borrowed from `f`; `buf` and `list` are live
    // buffers of the lengths passed, aligned for their records.
    let st = unsafe {
        NtQueryEaFile(
            handle(f),
            &mut iosb,
            buf.as_mut_ptr().cast(),
            size_of_val(&buf) as u32,
            true,
            Some(list.as_ptr().cast::<c_void>()),
            size_of_val(&list) as u32,
            None,
            true,
        )
    };
    // A volume without extended attributes stores no modes.
    if st == STATUS_NO_EAS_ON_FILE || st == STATUS_EAS_NOT_SUPPORTED {
        return Ok(None);
    }
    if st.is_err() {
        return Err(nt_error(st));
    }
    let b: Vec<u8> = buf.iter().flat_map(|w| w.to_ne_bytes()).collect();
    let len = u16::from_le_bytes([b[6], b[7]]);
    let at = 8 + MODE.len() + 1;
    // A name the file does not have comes back with an empty value.
    Ok((len == 4).then(|| u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])))
}

/// Stores the Linux mode of `f`, which was opened for writing. A volume
/// without extended attributes keeps none, as for the app itself.
pub fn set_mode(f: &File, mode: u32) -> io::Result<()> {
    // FILE_FULL_EA_INFORMATION: next offset (u32), flags (u8), name length
    // (u8), value length (u16), name, NUL, value.
    let mut b = [0u8; 28];
    let at = 8 + MODE.len() + 1;
    b[5] = MODE.len() as u8;
    b[6] = 4;
    b[8..8 + MODE.len()].copy_from_slice(MODE);
    b[at..at + 4].copy_from_slice(&mode.to_le_bytes());
    let mut words = [0u32; 7];
    for (w, c) in words.iter_mut().zip(b.chunks_exact(4)) {
        *w = u32::from_ne_bytes([c[0], c[1], c[2], c[3]]);
    }
    let mut iosb = IO_STATUS_BLOCK::default();
    // SAFETY: the handle is borrowed from `f`; `words` holds one whole
    // record of `at + 4` bytes.
    let st = unsafe { NtSetEaFile(handle(f), &mut iosb, words.as_ptr().cast(), (at + 4) as u32) };
    if st.is_err() && st != STATUS_EAS_NOT_SUPPORTED {
        return Err(nt_error(st));
    }
    Ok(())
}

/// Says whether Windows deletes `f` when its last handle closes, also when
/// the process dies. `f` was opened with `DELETE` access.
pub fn delete_on_close(f: &File, delete: bool) -> io::Result<()> {
    let info = FILE_DISPOSITION_INFO { DeleteFile: delete };
    // SAFETY: the handle is borrowed from `f`; `info` is a live structure
    // of the class and size passed.
    unsafe {
        SetFileInformationByHandle(
            handle(f),
            FileDispositionInfo,
            std::ptr::from_ref(&info).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    }
    .map_err(|_| io::Error::last_os_error())
}

/// The bytes the user can still write to the drive of the directory `dir`.
pub fn free_space(dir: &Path) -> io::Result<u64> {
    let mut wide: Vec<u16> = dir.as_os_str().encode_wide().collect();
    // A share's root needs its trailing separator.
    if !wide.ends_with(&[u16::from(b'\\')]) {
        wide.push(u16::from(b'\\'));
    }
    wide.push(0);
    let mut free = 0u64;
    // SAFETY: `wide` is NUL-terminated and `free` a live out-pointer.
    unsafe { GetDiskFreeSpaceExW(PCWSTR(wide.as_ptr()), Some(&mut free), None, None) }
        .map_err(|_| io::Error::last_os_error())?;
    Ok(free)
}
