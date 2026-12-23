//! The Windows calls of the documents service. All `unsafe` code of
//! `documents` is here.

use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::PathBuf;

use windows::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, MAX_PATH};
use windows::Win32::Storage::FileSystem::{
    FILE_NAME_NORMALIZED, GETFINALPATHNAMEBYHANDLE_FLAGS, GetFinalPathNameByHandleW,
    VOLUME_NAME_DOS,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::Shell::{
    FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music, FOLDERID_Pictures, FOLDERID_Videos,
    KF_FLAG_DEFAULT, SHGetKnownFolderPath,
};

/// The user's shared folders (D-19).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Folder {
    Documents,
    Downloads,
    Music,
    Pictures,
    Videos,
}

/// The path of one of the user's folders.
pub fn known_folder(f: Folder) -> Option<PathBuf> {
    let id = match f {
        Folder::Documents => &FOLDERID_Documents,
        Folder::Downloads => &FOLDERID_Downloads,
        Folder::Music => &FOLDERID_Music,
        Folder::Pictures => &FOLDERID_Pictures,
        Folder::Videos => &FOLDERID_Videos,
    };
    // SAFETY: the returned string is copied and then freed with
    // CoTaskMemFree, as the API requires (also on failure, when it is
    // null and freeing does nothing).
    unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.map(PathBuf::from)
    }
}

/// Renames `from` to `to` on the same volume; `AlreadyExists` when
/// something has that name (`std::fs::rename` replaces a file).
pub fn rename_new(from: &std::path::Path, to: &std::path::Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::{MOVE_FILE_FLAGS, MoveFileExW};
    use windows::core::PCWSTR;
    let wide =
        |p: &std::path::Path| -> Vec<u16> { p.as_os_str().encode_wide().chain([0]).collect() };
    let (from, to) = (wide(from), wide(to));
    // SAFETY: two NUL-terminated paths that outlive the call.
    unsafe {
        MoveFileExW(
            PCWSTR(from.as_ptr()),
            PCWSTR(to.as_ptr()),
            MOVE_FILE_FLAGS(0),
        )
    }
    .map_err(|_| io::Error::last_os_error())
}

/// The path Windows resolves an open file or folder to (junctions and
/// symbolic links followed), as a DOS path without the `\\?\` prefix.
pub fn final_path(f: &File) -> io::Result<PathBuf> {
    let h = HANDLE(f.as_raw_handle());
    let mut buf = vec![0u16; MAX_PATH as usize];
    loop {
        // SAFETY: `h` is an open handle borrowed from `f`; the buffer is
        // valid for its length.
        let n = unsafe {
            GetFinalPathNameByHandleW(
                h,
                &mut buf,
                GETFINALPATHNAMEBYHANDLE_FLAGS(FILE_NAME_NORMALIZED.0 | VOLUME_NAME_DOS.0),
            )
        } as usize;
        if n == 0 {
            return Err(io::Error::last_os_error());
        }
        if n < buf.len() {
            buf.truncate(n);
            break;
        }
        buf.resize(n + 1, 0);
    }
    let s = OsString::from_wide(&buf).to_string_lossy().into_owned();
    let s = if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        s
    };
    Ok(PathBuf::from(s))
}

/// A handle of process `pid` that handles can be duplicated into.
pub fn open_process_for_handles(pid: u32) -> io::Result<OwnedHandle> {
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_DUP_HANDLE};
    // SAFETY: no memory preconditions; the handle is owned at once.
    let h = unsafe { OpenProcess(PROCESS_DUP_HANDLE, false, pid) }
        .map_err(|e| io::Error::from_raw_os_error(e.code().0 & 0xFFFF))?;
    // SAFETY: a fresh process handle owned by nothing else.
    Ok(unsafe { OwnedHandle::from_raw_handle(h.0) })
}

/// Duplicates `h` into `process` (a handle with `PROCESS_DUP_HANDLE`);
/// returns the value there. The copy belongs to that process.
pub fn duplicate_into(h: RawHandle, process: RawHandle) -> io::Result<u64> {
    let mut out = HANDLE::default();
    // SAFETY: both handles are open for the duration of the call; the
    // duplicate is created in `process` and only its value is kept here.
    unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            HANDLE(h),
            HANDLE(process),
            &mut out,
            0,
            false,
            DUPLICATE_SAME_ACCESS,
        )
    }
    .map_err(|e| io::Error::from_raw_os_error(e.code().0 & 0xFFFF))?;
    Ok(out.0 as u64)
}
