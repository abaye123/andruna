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
    FILE_DISPOSITION_INFO, FILE_RENAME_INFO, FileDispositionInfo, FileRenameInfo, FileRenameInfoEx,
    GetDiskFreeSpaceExW, SetFileInformationByHandle,
};
use windows::Win32::System::IO::IO_STATUS_BLOCK;
use windows::core::PCWSTR;

/// The extended attribute that holds a file's Linux mode (andruna-lx
/// `sys::ea`): four bytes, little-endian, the file type included.
const MODE: &[u8] = b"ANDRUNA.MODE";

/// `FILE_RENAME_FLAG_REPLACE_IF_EXISTS`, `FILE_RENAME_FLAG_POSIX_SEMANTICS`.
const REPLACE: u32 = 1;
const POSIX: u32 = 2;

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

/// Renames the open file `f`, which was opened with `DELETE` access, to the
/// absolute path `to`; a file there is replaced, also one that is open and
/// shares its deletion where the file system can.
pub fn rename_open(f: &File, to: &Path) -> io::Result<()> {
    let name: Vec<u16> = to.as_os_str().encode_wide().collect();
    let at = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
    let size = (at + (name.len() + 1) * 2).max(size_of::<FILE_RENAME_INFO>());
    // Of u64s, for the alignment; zeroed, so the name ends with a NUL.
    let mut buf = vec![0u64; size.div_ceil(8)];
    let info = buf.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    // SAFETY: `buf` is aligned for the structure and holds it with the whole
    // name; the handle is borrowed from `f`.
    unsafe {
        (&raw mut (*info).Anonymous.Flags).write(REPLACE | POSIX);
        (&raw mut (*info).FileNameLength).write((name.len() * 2) as u32);
        let text = (&raw mut (*info).FileName).cast::<u16>();
        std::ptr::copy_nonoverlapping(name.as_ptr(), text, name.len());
        if SetFileInformationByHandle(handle(f), FileRenameInfoEx, info.cast(), size as u32).is_ok()
        {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        if !matches!(e.raw_os_error(), Some(1 | 50 | 87)) {
            return Err(e);
        }
        // ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED,
        // ERROR_INVALID_PARAMETER: a file system without that.
        (&raw mut (*info).Anonymous.Flags).write(0);
        (&raw mut (*info).Anonymous.ReplaceIfExists).write(true);
        SetFileInformationByHandle(handle(f), FileRenameInfo, info.cast(), size as u32)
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
