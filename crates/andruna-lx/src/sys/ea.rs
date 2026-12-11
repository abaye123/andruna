//! The Linux file mode stored in an NTFS extended attribute.
//!
//! lx keeps `st_mode` (permission bits, and the file type of special files
//! that NTFS has no type for, such as sockets) in the extended attribute
//! `ANDRUNA.MODE`: a 4-byte little-endian value. Files without it report
//! a mode derived from their Windows attributes.
//!
//! `ANDRUNA.GID` (4 bytes) is the group `chown` gave a file, and
//! `ANDRUNA.XATTR` its Linux extended attributes ([`crate::fs::xattr`]).

use core::ffi::c_void;

use windows::Wdk::Storage::FileSystem::{
    FILE_EA_INFORMATION, FileEaInformation, NtQueryEaFile, NtQueryInformationFile, NtSetEaFile,
};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_WRITE_EA,
};
use windows::Win32::System::IO::IO_STATUS_BLOCK;

use super::OwnedHandle;
use crate::errno::{Errno, SysResult};

const MODE: &[u8] = b"ANDRUNA.MODE";
const GID: &[u8] = b"ANDRUNA.GID";
/// The Linux extended attributes of a file.
pub const XATTR: &[u8] = b"ANDRUNA.XATTR";

/// Size of all extended attributes of the file (0: none).
pub fn ea_size(h: HANDLE) -> u32 {
    let mut info = FILE_EA_INFORMATION::default();
    let mut iosb = IO_STATUS_BLOCK::default();
    // SAFETY: `info` and `iosb` are valid out buffers of the sizes passed.
    let st = unsafe {
        NtQueryInformationFile(
            h,
            &mut iosb,
            (&mut info as *mut FILE_EA_INFORMATION).cast(),
            size_of::<FILE_EA_INFORMATION>() as u32,
            FileEaInformation,
        )
    };
    if st.is_ok() { info.EaSize } else { 0 }
}

/// Reads the attributes `names` of `h` into `buf` (a list of
/// FILE_FULL_EA_INFORMATION records, in the order of `names`, with an empty
/// value for each the file does not have).
fn query(h: HANDLE, names: &[&[u8]], buf: &mut [u64]) -> windows::Win32::Foundation::NTSTATUS {
    // FILE_GET_EA_INFORMATION, 4-byte aligned each: next offset (u32), name
    // length (u8), name with its NUL.
    let mut list: Vec<u32> = Vec::new();
    for (i, n) in names.iter().enumerate() {
        let words = (5 + n.len() + 1).div_ceil(4);
        let mut b = vec![0u8; words * 4];
        if i + 1 < names.len() {
            b[..4].copy_from_slice(&((words * 4) as u32).to_le_bytes());
        }
        b[4] = n.len() as u8;
        b[5..5 + n.len()].copy_from_slice(n);
        list.extend(
            b.chunks_exact(4)
                .map(|c| u32::from_ne_bytes([c[0], c[1], c[2], c[3]])),
        );
    }
    let mut iosb = IO_STATUS_BLOCK::default();
    // SAFETY: `buf` is a writable buffer of the size passed; `list` is a
    // valid list of FILE_GET_EA_INFORMATION of the length passed.
    unsafe {
        NtQueryEaFile(
            h,
            &mut iosb,
            buf.as_mut_ptr().cast(),
            size_of_val(buf) as u32,
            false,
            Some(list.as_ptr().cast::<c_void>()),
            (list.len() * 4) as u32,
            None,
            true,
        )
    }
}

/// The bytes of a query's buffer.
fn bytes(buf: &[u64]) -> &[u8] {
    // SAFETY: `buf` is initialized, and any byte of it is a valid `u8`.
    unsafe { core::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), size_of_val(buf)) }
}

/// The value of the FILE_FULL_EA_INFORMATION at `at` (next (u32), flags
/// (u8), name length (u8), value length (u16), name, NUL, value) and the
/// offset of the next one, if any.
fn record(b: &[u8], at: usize) -> Option<(&[u8], Option<usize>)> {
    let head = b.get(at..at + 8)?;
    let next = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
    let value = at + 8 + usize::from(head[5]) + 1;
    let len = usize::from(u16::from_le_bytes([head[6], head[7]]));
    let v = b.get(value..value + len)?;
    Some((v, (next != 0).then_some(at + next)))
}

fn word(v: &[u8]) -> Option<u32> {
    Some(u32::from_le_bytes(v.try_into().ok()?))
}

/// The stored mode and group, if the file has them (and the handle may
/// read extended attributes).
pub fn read_mode_and_group(h: HANDLE) -> (Option<u32>, Option<u32>) {
    let mut buf = [0u64; 12];
    if query(h, &[MODE, GID], &mut buf).is_err() {
        return (None, None);
    }
    let b = bytes(&buf);
    let Some((mode, next)) = record(b, 0) else {
        return (None, None);
    };
    let gid = next.and_then(|at| record(b, at)).and_then(|(v, _)| word(v));
    (word(mode), gid)
}

/// The stored mode, if the file has one (and the handle may read
/// extended attributes).
pub fn read_mode(h: HANDLE) -> Option<u32> {
    read_mode_and_group(h).0
}

/// The value of the attribute `name`, `None` when the file does not have
/// it; the handle needs `FILE_READ_EA` access.
pub fn read(h: HANDLE, name: &[u8]) -> SysResult<Option<Vec<u8>>> {
    if ea_size(h) == 0 {
        return Ok(None);
    }
    // A value is at most 64 KiB less its header.
    let mut buf = vec![0u64; (64 * 1024 + 512) / 8];
    let st = query(h, &[name], &mut buf);
    if st == windows::Win32::Foundation::STATUS_NO_EAS_ON_FILE {
        return Ok(None);
    }
    if st.is_err() {
        return Err(Errno::from_ntstatus(st));
    }
    let (v, _) = record(bytes(&buf), 0).ok_or(Errno::EIO)?;
    Ok((!v.is_empty()).then(|| v.to_vec()))
}

/// Stores `mode`; the handle needs `FILE_WRITE_EA` access.
pub fn write_mode(h: HANDLE, mode: u32) -> SysResult<()> {
    write(h, MODE, &mode.to_le_bytes())
}

/// Stores the group `gid`; the handle needs `FILE_WRITE_EA` access.
pub fn write_group(h: HANDLE, gid: u32) -> SysResult<()> {
    write(h, GID, &gid.to_le_bytes())
}

/// Stores `value` as the attribute `name` (an empty value removes it); the
/// handle needs `FILE_WRITE_EA` access.
pub fn write(h: HANDLE, name: &[u8], value: &[u8]) -> SysResult<()> {
    let len = u16::try_from(value.len()).map_err(|_| Errno::ENOSPC)?;
    let at = 8 + name.len() + 1;
    let mut b = vec![0u8; at + value.len()];
    b[5] = name.len() as u8;
    b[6..8].copy_from_slice(&len.to_le_bytes());
    b[8..8 + name.len()].copy_from_slice(name);
    b[at..].copy_from_slice(value);
    // FILE_FULL_EA_INFORMATION records are 4-byte aligned in the buffer.
    let words: Vec<u32> = b
        .chunks(4)
        .map(|c| {
            let mut w = [0u8; 4];
            w[..c.len()].copy_from_slice(c);
            u32::from_ne_bytes(w)
        })
        .collect();
    let mut iosb = IO_STATUS_BLOCK::default();
    // SAFETY: `words` holds a valid FILE_FULL_EA_INFORMATION of `b.len()`
    // bytes.
    let st = unsafe { NtSetEaFile(h, &mut iosb, words.as_ptr().cast(), b.len() as u32) };
    if st.is_err() {
        return Err(match st {
            windows::Win32::Foundation::STATUS_EA_TOO_LARGE => Errno::ENOSPC,
            windows::Win32::Foundation::STATUS_EAS_NOT_SUPPORTED => Errno::EOPNOTSUPP,
            _ => Errno::from_ntstatus(st),
        });
    }
    Ok(())
}

/// A second handle to the same file with `FILE_WRITE_EA` access.
pub fn reopen_for_ea(h: HANDLE) -> SysResult<OwnedHandle> {
    reopen(h, FILE_WRITE_EA.0)
}

/// A second handle to the same file with `access`.
pub fn reopen(h: HANDLE, access: u32) -> SysResult<OwnedHandle> {
    super::file::reopen_with(
        h,
        access,
        FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
    )
}
