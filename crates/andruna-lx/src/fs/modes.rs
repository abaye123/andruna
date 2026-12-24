//! File modes and ownership: `umask`, `chmod` family, `chown` family.
//!
//! Modes are stored per file ([`crate::sys::ea`]) when lx creates a file
//! or directory (the `open`/`mkdir` mode less the umask) and when a
//! program changes them; `stat` and `access` report them. Files that lx
//! did not create and nobody changed report a mode derived from their
//! Windows attributes (`0644`, `0444` read-only, `0755` directories).
//!
//! # Deviations from Linux
//!
//! - Permission bits are recorded and reported, not enforced: Windows'
//!   access control decides what the process may open. `faccessat` checks
//!   the owner bits.
//! - Every file belongs to the process's user, and to its group unless
//!   `chown` gave it one of the process's supplementary groups (the
//!   framework gives an app's cache directories the app's cache group);
//!   that one is stored with the file. Any other owner or group is `EPERM`,
//!   as for a process without `CAP_CHOWN`.
//! - On a volume without extended attributes (FAT, some network shares)
//!   modes are not stored and the derived ones are reported.

use std::sync::atomic::{AtomicU32, Ordering};

use super::links::following;
use super::*;
use crate::linux::stat::{S_IFIFO, S_IFMT, S_IFREG, S_IFSOCK};
use crate::sys::ea;

/// The process's umask. Android starts application processes with 077.
static UMASK: AtomicU32 = AtomicU32::new(0o077);

/// `umask`: sets the mask, returns the old one.
pub fn umask(mask: u32) -> u32 {
    UMASK.swap(mask & 0o777, Ordering::Relaxed)
}

/// The current umask.
pub fn current_umask() -> u32 {
    UMASK.load(Ordering::Relaxed)
}

/// The mode a new file of type `kind` gets for the requested `mode`.
pub(crate) fn creation_mode(kind: u32, mode: u32) -> u32 {
    kind | (mode & 0o7777 & !current_umask())
}

/// Records the mode of a file just created through `h` (opened with
/// `FILE_WRITE_EA`). A volume without extended attributes keeps the
/// derived mode.
pub(crate) fn set_created(h: &OwnedHandle, mode: u32) {
    let _ = ea::write_mode(h.raw(), mode);
}

/// The mode to store for `perm` on a file described by `info`, keeping
/// the stored file type of a special file.
fn stored_mode(perm: u32, info: &os::Info) -> u32 {
    let kind = match info.mode {
        Some(m) if matches!(m & S_IFMT, S_IFSOCK | S_IFIFO) => m & S_IFMT,
        _ if info.directory => crate::linux::stat::S_IFDIR,
        _ => S_IFREG,
    };
    kind | (perm & 0o7777)
}

/// `fchmod`.
pub fn fchmod(fd: i32, mode: u32) -> SysResult<()> {
    let f = FDS.get(fd)?;
    if f.access() == O_PATH {
        return Err(Errno::EBADF);
    }
    let h = if let Some(r) = f.downcast::<RegularFile>() {
        r.raw_handle()
    } else if let Some(d) = f.downcast::<Directory>() {
        d.raw_handle()
    } else if let Some(h) = f.downcast().and_then(crate::pipe::PipeEnd::file) {
        h
    } else {
        // Pipes, sockets and lx's own files have no stored mode.
        return Err(Errno::EPERM);
    };
    let info = os::info(h)?;
    let w = ea::reopen_for_ea(h)?;
    ea::write_mode(w.raw(), stored_mode(mode, &info))
}

/// `fchmodat` / `fchmodat2`.
pub fn fchmodat(dirfd: i32, path: &[u8], mode: u32, flags: u32) -> SysResult<()> {
    if flags & !(AT_SYMLINK_NOFOLLOW | AT_EMPTY_PATH) != 0 {
        return Err(Errno::EINVAL);
    }
    if path.is_empty() && flags & AT_EMPTY_PATH != 0 {
        return fchmod(dirfd, mode);
    }
    let nofollow = flags & AT_SYMLINK_NOFOLLOW != 0;
    following(dirfd, path, !nofollow, |d, p| chmod(d, p, mode, nofollow))
}

fn chmod(dirfd: i32, path: &[u8], mode: u32, nofollow: bool) -> SysResult<()> {
    if proc_lookup(dirfd, path, nofollow)?.is_some() {
        return Err(Errno::EPERM);
    }
    let r = resolve_at(dirfd, path)?;
    let (h, info) = open_handle(
        &r,
        FILE_READ_ATTRIBUTES.0 | FILE_READ_EA.0 | FILE_WRITE_EA.0,
        OPEN_EXISTING,
        FILE_FLAGS_AND_ATTRIBUTES(0),
        nofollow,
    )?;
    if nofollow && is_symlink_tag(info.reparse_tag) {
        // Linux cannot change the mode of a symbolic link.
        return Err(Errno::EOPNOTSUPP);
    }
    let info = os::Info {
        mode: ea::read_mode(h.raw()).or(info.mode),
        ..info
    };
    // `h` already has FILE_WRITE_EA.
    ea::write_mode(h.raw(), stored_mode(mode, &info))
}

fn check_owner(uid: u32, gid: u32) -> SysResult<()> {
    let uid_ok = uid == u32::MAX || uid == crate::process::uid();
    if uid_ok && (gid == u32::MAX || crate::process::in_group(gid)) {
        Ok(())
    } else {
        Err(Errno::EPERM)
    }
}

/// Whether a change to `gid` must be stored in a file with `info`.
fn changes_group(gid: u32, info: &os::Info) -> bool {
    gid != u32::MAX && gid != stat_from_info(info).gid
}

/// `fchown`.
pub fn fchown(fd: i32, uid: u32, gid: u32) -> SysResult<()> {
    let f = FDS.get(fd)?;
    check_owner(uid, gid)?;
    let h = if let Some(r) = f.downcast::<RegularFile>() {
        r.raw_handle()
    } else if let Some(d) = f.downcast::<Directory>() {
        d.raw_handle()
    } else {
        // Pipes, sockets and lx's own files keep the process's group.
        return Ok(());
    };
    if changes_group(gid, &os::info(h)?) {
        ea::write_group(ea::reopen_for_ea(h)?.raw(), gid)?;
    }
    Ok(())
}

/// `fchownat` (and `chown`, `lchown`).
pub fn fchownat(dirfd: i32, path: &[u8], uid: u32, gid: u32, flags: u32) -> SysResult<()> {
    if flags & !(AT_SYMLINK_NOFOLLOW | AT_EMPTY_PATH) != 0 {
        return Err(Errno::EINVAL);
    }
    if path.is_empty() && flags & AT_EMPTY_PATH != 0 && dirfd != AT_FDCWD {
        return fchown(dirfd, uid, gid);
    }
    let st = fstatat(dirfd, path, flags)?;
    check_owner(uid, gid)?;
    let nofollow = flags & AT_SYMLINK_NOFOLLOW != 0;
    if gid == u32::MAX || gid == st.gid || proc_lookup(dirfd, path, nofollow)?.is_some() {
        return Ok(());
    }
    following(dirfd, path, !nofollow, |d, p| {
        let (h, _) = open_handle(
            &resolve_at(d, p)?,
            FILE_READ_ATTRIBUTES.0 | FILE_WRITE_EA.0,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            nofollow,
        )?;
        ea::write_group(h.raw(), gid)
    })
}

/// Marks the file at `path` (just created by `bind`) as a socket.
pub(crate) fn mark_socket(path: &[u8]) -> SysResult<()> {
    following(AT_FDCWD, path, false, |d, p| {
        let (h, _) = open_handle(
            &resolve_at(d, p)?,
            FILE_READ_ATTRIBUTES.0 | FILE_WRITE_EA.0,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            true,
        )?;
        ea::write_mode(h.raw(), creation_mode(S_IFSOCK, 0o777))
    })
}
