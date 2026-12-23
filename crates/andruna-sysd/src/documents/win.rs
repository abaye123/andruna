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

/// The identity of an open file: volume and file id.
pub fn file_id(f: &File) -> io::Result<(u64, u128)> {
    use windows::Win32::Storage::FileSystem::{
        FILE_ID_INFO, FileIdInfo, GetFileInformationByHandleEx,
    };
    let mut i = FILE_ID_INFO::default();
    // SAFETY: an open handle borrowed from `f`, and a buffer of the type
    // and size that `FileIdInfo` fills.
    unsafe {
        GetFileInformationByHandleEx(
            HANDLE(f.as_raw_handle()),
            FileIdInfo,
            (&raw mut i).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    }
    .map_err(|_| io::Error::last_os_error())?;
    Ok((
        i.VolumeSerialNumber,
        u128::from_le_bytes(i.FileId.Identifier),
    ))
}

/// Deletes the file `f` is open on (with `DELETE` access), whatever its
/// path names by now.
pub fn delete_open(f: &File) -> io::Result<()> {
    use windows::Win32::Storage::FileSystem::{
        FILE_DISPOSITION_FLAG_DELETE, FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
        FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO, FILE_DISPOSITION_INFO_EX,
        FILE_DISPOSITION_INFO_EX_FLAGS, FileDispositionInfo, FileDispositionInfoEx,
        SetFileInformationByHandle,
    };
    let h = HANDLE(f.as_raw_handle());
    let ex = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_INFO_EX_FLAGS(
            FILE_DISPOSITION_FLAG_DELETE.0
                | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS.0
                | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE.0,
        ),
    };
    // SAFETY: an open handle borrowed from `f`, and a value of the type and
    // size that `FileDispositionInfoEx` reads.
    let r = unsafe {
        SetFileInformationByHandle(
            h,
            FileDispositionInfoEx,
            (&raw const ex).cast(),
            size_of::<FILE_DISPOSITION_INFO_EX>() as u32,
        )
    };
    if r.is_ok() {
        return Ok(());
    }
    // File systems other than NTFS do not know it.
    let old = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: as above, for `FileDispositionInfo`.
    unsafe {
        SetFileInformationByHandle(
            h,
            FileDispositionInfo,
            (&raw const old).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    }
    .map_err(|_| io::Error::last_os_error())
}

/// Gives the file `f` is open on (with `DELETE` access) the full path `to`
/// on the same volume; `AlreadyExists` when something has that name.
pub fn rename_open(f: &File, to: &std::path::Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::{
        FILE_RENAME_INFO, FileRenameInfo, SetFileInformationByHandle,
    };
    let name: Vec<u16> = to.as_os_str().encode_wide().collect();
    let at = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
    let bytes = at + (name.len() + 1) * 2;
    // Of u64s, for the alignment of the structure.
    let mut buf = vec![0u64; bytes.max(size_of::<FILE_RENAME_INFO>()).div_ceil(8)];
    let info = buf.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    // SAFETY: `buf` is aligned for the structure and long enough for it with
    // the name and its NUL; zeros are valid for its other fields (no
    // replacing, no root directory). The handle is borrowed from `f`.
    unsafe {
        (*info).FileNameLength = (name.len() * 2) as u32;
        std::ptr::copy_nonoverlapping(
            name.as_ptr(),
            buf.as_mut_ptr().cast::<u8>().add(at).cast::<u16>(),
            name.len(),
        );
        SetFileInformationByHandle(
            HANDLE(f.as_raw_handle()),
            FileRenameInfo,
            buf.as_ptr().cast(),
            bytes as u32,
        )
    }
    .map_err(|_| io::Error::last_os_error())
}

/// An entry of a folder.
#[derive(Clone, Debug)]
pub struct Listed {
    pub name: String,
    pub attributes: u32,
    pub size: u64,
    /// A Windows file time.
    pub modified: u64,
    /// It leads to another place: a link or a mount.
    pub link: bool,
}

impl Listed {
    pub fn is_dir(&self) -> bool {
        self.attributes & 0x10 != 0
    }
}

/// The entries of the folder `dir` is open on (with `FILE_LIST_DIRECTORY`),
/// whatever its path names by now. Names that are no Unicode are left out.
pub fn list_open(dir: &File) -> io::Result<Vec<Listed>> {
    use windows::Win32::Foundation::ERROR_NO_MORE_FILES;
    use windows::Win32::Storage::FileSystem::{
        FILE_FULL_DIR_INFO, FileFullDirectoryInfo, FileFullDirectoryRestartInfo,
        GetFileInformationByHandleEx,
    };
    const REPARSE_POINT: u32 = 0x400;
    const NAME_SURROGATE: u32 = 0x2000_0000;
    const NAME_AT: usize = std::mem::offset_of!(FILE_FULL_DIR_INFO, FileName);
    // Of u64s, for the alignment of the entries.
    let mut buf = vec![0u64; 8 << 10];
    let mut out = Vec::new();
    let mut class = FileFullDirectoryRestartInfo;
    loop {
        // SAFETY: an open handle borrowed from `dir`, and a buffer of the
        // size that is given.
        let r = unsafe {
            GetFileInformationByHandleEx(
                HANDLE(dir.as_raw_handle()),
                class,
                buf.as_mut_ptr().cast(),
                (buf.len() * 8) as u32,
            )
        };
        if r.is_err() {
            let e = io::Error::last_os_error();
            if e.raw_os_error() == Some(ERROR_NO_MORE_FILES.0 as i32) {
                return Ok(out);
            }
            return Err(e);
        }
        class = FileFullDirectoryInfo;
        let mut at = 0;
        loop {
            // SAFETY: Windows wrote an aligned entry at `at`, with its name
            // of `FileNameLength` bytes behind it, all in `buf`.
            let (e, name) = unsafe {
                let p = buf.as_ptr().cast::<u8>().add(at);
                let e = p.cast::<FILE_FULL_DIR_INFO>().read_unaligned();
                let n = e.FileNameLength as usize / 2;
                (
                    e,
                    std::slice::from_raw_parts(p.add(NAME_AT).cast::<u16>(), n),
                )
            };
            if let Ok(name) = String::from_utf16(name)
                && name != "."
                && name != ".."
            {
                out.push(Listed {
                    name,
                    attributes: e.FileAttributes,
                    size: e.EndOfFile as u64,
                    modified: e.LastWriteTime as u64,
                    // Of a reparse point, this is its tag.
                    link: e.FileAttributes & REPARSE_POINT != 0 && e.EaSize & NAME_SURROGATE != 0,
                });
            }
            if e.NextEntryOffset == 0 {
                break;
            }
            at += e.NextEntryOffset as usize;
        }
    }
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
