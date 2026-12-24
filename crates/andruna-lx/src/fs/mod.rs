//! Files and paths: `open`/`openat`, I/O on descriptors, `stat` family.
//!
//! # Deviations from Linux (this round)
//!
//! - Permission bits are not stored; `stat` reports fixed modes (see
//!   [`file::stat_from_info`]) and the `mode` argument of `open` is ignored.
//! - Symbolic links are not resolved by lx yet. Windows follows its own
//!   symbolic links on open; `O_NOFOLLOW` and `AT_SYMLINK_NOFOLLOW` detect
//!   them (`ELOOP`, `S_IFLNK`).
//! - `..` is resolved lexically ([`path::normalize`]).
//! - `*at` calls relative to a directory descriptor use the directory's
//!   path at open time; a directory renamed while open is not followed.
//! - `O_DIRECT` is accepted and ignored (I/O stays buffered).
//! - `O_TMPFILE` files exist under a hidden name for an instant before the
//!   name is removed, and cannot be given a name later (`linkat`).

pub mod data;
pub mod dev;
pub mod fifo;
pub mod file;
pub mod locks;
pub mod modes;
pub mod mount;
pub mod mounts;
mod names;
pub mod path;
pub mod proc;
pub mod shared;
pub mod statfs;
pub mod stream;
pub mod times;
pub mod transfer;
pub mod xattr;

pub use fifo::mknodat;
pub use modes::{fchmod, fchmodat, fchown, fchownat, umask};
pub use names::*;
pub use statfs::{fstatfs, statfs};
pub use times::utimensat;

use std::sync::{Arc, RwLock};

use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_DIRECTORY, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, GENERIC_READ,
    GENERIC_WRITE,
};
use windows::Win32::Storage::FileSystem::{
    CREATE_NEW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_CREATION_DISPOSITION,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_WRITE_THROUGH,
    FILE_FLAGS_AND_ATTRIBUTES, FILE_READ_ATTRIBUTES, FILE_READ_EA, FILE_WRITE_DATA, FILE_WRITE_EA,
    OPEN_EXISTING, SYNCHRONIZE,
};

use self::file::{Directory, RegularFile, is_symlink_tag, stat_from_info};
use self::mount::MOUNTS;
use self::path::{LinuxPath, normalize};
use crate::errno::{Errno, SysResult};
use crate::fd::{FDS, OpenFile};
use crate::linux::fcntl::*;
use crate::linux::stat::StatData;
use crate::sys::OwnedHandle;
use crate::sys::file as os;
use crate::util::{self, UserBuf};

/// The current working directory, a normalized Linux path (empty means
/// `/`).
static CWD: RwLock<Vec<u8>> = RwLock::new(Vec::new());

/// Sets the working directory used for relative paths (`chdir` is added
/// with the rest of the path calls).
pub fn set_cwd(dir: &str) -> SysResult<()> {
    let p = normalize(b"/", dir.as_bytes())?;
    *util::write(&CWD) = p.to_bytes();
    Ok(())
}

/// `chdir`: the directory must exist (`ENOENT`) and be a directory
/// (`ENOTDIR`).
pub fn chdir(path: &[u8]) -> SysResult<()> {
    let st = fstatat(AT_FDCWD, path, 0)?;
    if st.mode & crate::linux::stat::S_IFMT != crate::linux::stat::S_IFDIR {
        return Err(Errno::ENOTDIR);
    }
    let p = normalize(&cwd(), path)?;
    *util::write(&CWD) = p.to_bytes();
    Ok(())
}

/// The working directory, an absolute Linux path.
pub fn getcwd() -> Vec<u8> {
    cwd()
}

fn cwd() -> Vec<u8> {
    let c = util::read(&CWD);
    if c.is_empty() {
        b"/".to_vec()
    } else {
        c.clone()
    }
}

/// A path resolved for `*at` calls.
struct Resolved {
    linux: LinuxPath,
    /// NUL-terminated Windows path.
    windows: Vec<u16>,
}

fn linux_at(dirfd: i32, path: &[u8]) -> SysResult<LinuxPath> {
    // An empty path is checked before the directory descriptor.
    if path.is_empty() {
        return Err(Errno::ENOENT);
    }
    let base = if path.first() == Some(&b'/') {
        b"/".to_vec()
    } else if dirfd == AT_FDCWD {
        cwd()
    } else {
        let f = FDS.get(dirfd)?;
        f.ops().dir_path().ok_or(Errno::ENOTDIR)?.to_vec()
    };
    normalize(&base, path)
}

fn resolve_at(dirfd: i32, path: &[u8]) -> SysResult<Resolved> {
    let linux = linux_at(dirfd, path)?;
    if proc::is_proc(&linux) {
        // `/proc` is lx's own; names in it cannot be created or removed.
        return Err(Errno::EACCES);
    }
    if shared::shows(&linux) {
        // The callers that know the tree asked it before.
        return Err(Errno::EACCES);
    }
    let windows = util::read(&MOUNTS).resolve(&linux)?;
    Ok(Resolved { linux, windows })
}

/// A `/proc` path with its symbolic links followed (all but the last one
/// with `nofollow`), or `None` for paths outside `/proc`.
fn proc_lookup(
    dirfd: i32,
    path: &[u8],
    nofollow: bool,
) -> SysResult<Option<(LinuxPath, proc::Node)>> {
    let mut linux = linux_at(dirfd, path)?;
    if !proc::is_proc(&linux) {
        return Ok(None);
    }
    for _ in 0..8 {
        // Follow links in the middle of the path (`/proc/self/...`).
        let mut followed = false;
        for n in 2..linux.components.len() {
            let pre = linux.prefix(n);
            if let Ok(proc::Node::Link(t)) = proc::lookup(&pre) {
                let parent = linux.prefix(n - 1).to_bytes();
                let mut np = normalize(&parent, &t)?;
                np.components.extend_from_slice(&linux.components[n..]);
                np.trailing_slash = linux.trailing_slash;
                linux = np;
                followed = true;
                break;
            }
        }
        if followed {
            continue;
        }
        let node = proc::lookup(&linux)?;
        if let proc::Node::Link(t) = &node
            && !nofollow
        {
            let parent = linux.prefix(linux.components.len() - 1).to_bytes();
            let np = normalize(&parent, t)?;
            if !proc::is_proc(&np) {
                return Ok(Some((np, node)));
            }
            linux = np;
            continue;
        }
        return Ok(Some((linux, node)));
    }
    Err(Errno::ELOOP)
}

/// Opens a `/proc` node.
fn proc_open(dirfd: i32, path: &[u8], flags: u32) -> SysResult<Option<i32>> {
    let nofollow = flags & O_NOFOLLOW != 0;
    if !nofollow && let Some(fd) = reopen_fd(dirfd, path, flags)? {
        return Ok(Some(fd));
    }
    let Some((linux, node)) = proc_lookup(dirfd, path, nofollow)? else {
        return Ok(None);
    };
    let ops: Box<dyn crate::fd::FileOps> = match node {
        proc::Node::Link(_) if !proc::is_proc(&linux) => {
            // A link out of /proc (fd/N, exe): open the target itself.
            return openat(AT_FDCWD, &linux.to_bytes(), flags, 0).map(Some);
        }
        proc::Node::Link(_) if flags & O_PATH == 0 => return Err(Errno::ELOOP),
        proc::Node::Link(_) => return Err(Errno::ENXIO),
        proc::Node::Dir(e) => {
            if flags & O_ACCMODE != O_RDONLY || flags & O_CREAT != 0 {
                return Err(Errno::EISDIR);
            }
            Box::new(proc::ProcDir::new(linux.to_bytes(), e))
        }
        proc::Node::Device(d) => {
            if flags & O_DIRECTORY != 0 {
                return Err(Errno::ENOTDIR);
            }
            if flags & (O_CREAT | O_EXCL) == O_CREAT | O_EXCL {
                return Err(Errno::EEXIST);
            }
            Box::new(dev::DevFile(d))
        }
        proc::Node::Props => {
            if flags & O_ACCMODE != O_RDONLY {
                return Err(Errno::EACCES);
            }
            Box::new(proc::ProcFile::props())
        }
        proc::Node::File { content, comm_of } => {
            if flags & O_DIRECTORY != 0 {
                return Err(Errno::ENOTDIR);
            }
            if flags & O_ACCMODE != O_RDONLY && comm_of.is_none() {
                return Err(Errno::EACCES);
            }
            Box::new(proc::ProcFile::new(content, comm_of))
        }
    };
    let file = Arc::new(OpenFile::new(ops, flags));
    FDS.insert(file, flags & O_CLOEXEC != 0, 0).map(Some)
}

/// Opening `/proc/self/fd/N` (or `/proc/<pid>/fd/N`) of a file or
/// directory opens that same file again, as Linux does, also when its name
/// was removed or now names another file. `None` for other paths.
fn reopen_fd(dirfd: i32, path: &[u8], flags: u32) -> SysResult<Option<i32>> {
    let linux = linux_at(dirfd, path)?;
    let c = &linux.components;
    let pid = crate::process::getpid().to_string();
    if c.len() != 4 || c[0] != b"proc" || c[2] != b"fd" {
        return Ok(None);
    }
    if c[1] != b"self" && c[1] != pid.as_bytes() {
        return Ok(None);
    }
    let Some(n) = std::str::from_utf8(&c[3])
        .ok()
        .and_then(|s| s.parse::<i32>().ok())
    else {
        return Ok(None);
    };
    let Ok(f) = FDS.get(n) else {
        return Ok(None);
    };
    let (h, path, dir) = if let Some(r) = f.downcast::<RegularFile>() {
        (r.raw_handle(), f.ops().path().unwrap_or_default(), false)
    } else if let Some(d) = f.downcast::<Directory>() {
        (
            d.raw_handle(),
            f.ops().dir_path().unwrap_or_default().to_vec(),
            true,
        )
    } else {
        return Ok(None);
    };
    let path: Vec<u8> = path.strip_suffix(b" (deleted)").unwrap_or(&path).to_vec();
    let acc = flags & O_ACCMODE;
    if dir && flags & O_PATH == 0 && (acc != O_RDONLY || flags & O_TRUNC != 0) {
        return Err(Errno::EISDIR);
    }
    if !dir && flags & O_DIRECTORY != 0 {
        return Err(Errno::ENOTDIR);
    }
    let mut access = FILE_READ_ATTRIBUTES.0 | FILE_READ_EA.0 | SYNCHRONIZE.0;
    if flags & O_PATH == 0 {
        access |= match acc {
            O_RDONLY => GENERIC_READ.0,
            O_WRONLY => GENERIC_WRITE.0,
            _ => GENERIC_READ.0 | GENERIC_WRITE.0,
        };
    }
    let nh = os::reopen(h, access)?;
    if !dir && flags & O_TRUNC != 0 && flags & O_PATH == 0 && acc != O_RDONLY {
        os::set_len(nh.raw(), 0)?;
    }
    let ops: Box<dyn crate::fd::FileOps> = if dir {
        Box::new(Directory::new(nh, path))
    } else {
        Box::new(RegularFile::with_path(nh, path))
    };
    let file = Arc::new(OpenFile::new(ops, flags));
    FDS.insert(file, flags & O_CLOEXEC != 0, 0).map(Some)
}

/// Refines "not found" for `path`: `ENOTDIR` when a parent component
/// exists but is not a directory.
fn not_found(path: &LinuxPath) -> Errno {
    let mounts = util::read(&MOUNTS);
    for n in 1..path.components.len() {
        let Ok(w) = mounts.resolve(&path.prefix(n)) else {
            break;
        };
        match os::attributes(&w) {
            None => return Errno::ENOENT,
            Some(a) if a & FILE_ATTRIBUTE_DIRECTORY.0 == 0 => return Errno::ENOTDIR,
            Some(_) => {}
        }
    }
    Errno::ENOENT
}

fn is_directory(windows: &[u16]) -> bool {
    os::attributes(windows).is_some_and(|a| a & FILE_ATTRIBUTE_DIRECTORY.0 != 0)
}

/// Opens `r` and handles reparse points: with `nofollow`, a symbolic link
/// is opened itself; any other reparse point (mount points, cloud files) is
/// opened normally.
fn open_handle(
    r: &Resolved,
    access: u32,
    disposition: FILE_CREATION_DISPOSITION,
    mut flags: FILE_FLAGS_AND_ATTRIBUTES,
    nofollow: bool,
) -> SysResult<(OwnedHandle, os::Info)> {
    flags |= FILE_FLAG_BACKUP_SEMANTICS;
    let base_flags = flags;
    if nofollow {
        flags |= FILE_FLAG_OPEN_REPARSE_POINT;
    }
    let map_err = |code: u32| -> Errno {
        match windows::Win32::Foundation::WIN32_ERROR(code) {
            ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND | ERROR_DIRECTORY => not_found(&r.linux),
            ERROR_ACCESS_DENIED
                if access & (GENERIC_WRITE.0 | FILE_WRITE_DATA.0) != 0
                    && is_directory(&r.windows) =>
            {
                Errno::EISDIR
            }
            _ => Errno::from_win32(code),
        }
    };
    let h = os::create(&r.windows, access, disposition, flags).map_err(map_err)?;
    let info = os::info(h.raw())?;
    if nofollow && info.reparse_tag != 0 && !is_symlink_tag(info.reparse_tag) {
        drop(h);
        let h = os::create(&r.windows, access, disposition, base_flags).map_err(map_err)?;
        let info = os::info(h.raw())?;
        return Ok((h, info));
    }
    Ok((h, info))
}

/// `openat`. Returns the new descriptor.
pub fn openat(dirfd: i32, path: &[u8], flags: u32, mode: u32) -> SysResult<i32> {
    if flags & __O_TMPFILE != 0 {
        return open_tmpfile(dirfd, path, flags, mode);
    }
    let path_only = flags & O_PATH != 0;
    // O_PATH ignores every flag except these.
    let flags = if path_only {
        flags & (O_PATH | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
    } else {
        flags
    };
    let acc = flags & O_ACCMODE;
    if !path_only && acc == O_ACCMODE {
        return Err(Errno::EINVAL);
    }
    if let Some(fd) = proc_open(dirfd, path, flags)? {
        return Ok(fd);
    }
    if let Ok(linux) = linux_at(dirfd, path)
        && let Some(r) = crate::handles::open(&linux, flags)
    {
        return r;
    }
    if let Ok(linux) = linux_at(dirfd, path)
        && let Some(open) = dev::registered(&linux)
    {
        let file = Arc::new(OpenFile::new(open(flags)?, flags));
        return FDS.insert(file, flags & O_CLOEXEC != 0, 0);
    }
    if let Ok(linux) = linux_at(dirfd, path)
        && let Some(r) = shared::open(&linux, flags)
    {
        return r;
    }
    let r = resolve_at(dirfd, path)?;
    let creat = flags & O_CREAT != 0;
    let trunc = flags & O_TRUNC != 0;
    if creat && r.linux.trailing_slash {
        return Err(Errno::EISDIR);
    }

    let mut access = FILE_READ_ATTRIBUTES.0 | SYNCHRONIZE.0;
    if !path_only {
        access |= match acc {
            O_RDONLY => GENERIC_READ.0,
            // FILE_READ_EA lets `fstat` see the stored mode.
            O_WRONLY => GENERIC_WRITE.0 | FILE_READ_EA.0,
            _ => GENERIC_READ.0 | GENERIC_WRITE.0,
        };
        if trunc {
            access |= FILE_WRITE_DATA.0;
        }
    }
    let mut attrs = FILE_ATTRIBUTE_NORMAL;
    if flags & (O_SYNC | O_DSYNC) != 0 {
        attrs |= FILE_FLAG_WRITE_THROUGH;
    }
    let nofollow = flags & O_NOFOLLOW != 0;
    // Creation is tried first so that lx knows whether it created the file
    // (and records its mode); without O_EXCL an existing file is opened.
    let (h, mut info, created) = if creat {
        match open_handle(&r, access | FILE_WRITE_EA.0, CREATE_NEW, attrs, nofollow) {
            Ok((h, i)) => (h, i, true),
            Err(e) if e == Errno::EEXIST && flags & O_EXCL == 0 => {
                let (h, i) = open_handle(&r, access, OPEN_EXISTING, attrs, nofollow)?;
                (h, i, false)
            }
            Err(e) => return Err(e),
        }
    } else {
        let (h, i) = open_handle(&r, access, OPEN_EXISTING, attrs, nofollow)?;
        (h, i, false)
    };
    if created && !info.directory {
        let m = modes::creation_mode(crate::linux::stat::S_IFREG, mode);
        modes::set_created(&h, m);
        info.mode = Some(m);
    }

    if is_symlink_tag(info.reparse_tag) && nofollow && !path_only {
        return Err(Errno::ELOOP);
    }
    let ops: Box<dyn crate::fd::FileOps> = if info.directory {
        if !path_only && (acc != O_RDONLY || creat || trunc) {
            return Err(Errno::EISDIR);
        }
        Box::new(Directory::new(h, r.linux.to_bytes()))
    } else {
        if flags & O_DIRECTORY != 0 || r.linux.trailing_slash {
            return Err(Errno::ENOTDIR);
        }
        if fifo::is_fifo(&info) && !path_only {
            let id = (info.volume, info.file_id);
            Box::new(crate::pipe::PipeEnd::open(
                id,
                h,
                r.linux.to_bytes(),
                flags,
            )?)
        } else {
            if trunc && !path_only {
                os::set_len(h.raw(), 0)?;
            }
            Box::new(RegularFile::with_path(h, r.linux.to_bytes()))
        }
    };
    let file = Arc::new(OpenFile::new(ops, flags));
    FDS.insert(file, flags & O_CLOEXEC != 0, 0)
}

/// `O_TMPFILE`: an unnamed file in directory `path`. lx creates it under a
/// unique name and removes the name at once, so the file lives until its
/// last descriptor is closed (`/proc/self/fd` shows it as deleted).
fn open_tmpfile(dirfd: i32, path: &[u8], flags: u32, mode: u32) -> SysResult<i32> {
    if flags & O_TMPFILE != O_TMPFILE || flags & O_ACCMODE == O_RDONLY || flags & O_CREAT != 0 {
        return Err(Errno::EINVAL);
    }
    let dir = linux_at(dirfd, path)?;
    let st = fstatat(AT_FDCWD, &dir.to_bytes(), 0)?;
    if st.mode & crate::linux::stat::S_IFMT != crate::linux::stat::S_IFDIR {
        return Err(Errno::ENOTDIR);
    }
    let base = dir.to_bytes();
    let keep = flags & !(O_TMPFILE | O_EXCL);
    for _ in 0..16 {
        let mut r = [0u8; 8];
        crate::sys::random::fill(&mut r)?;
        let name = format!(".andruna-tmpfile-{:016x}", u64::from_ne_bytes(r));
        let mut p = base.clone();
        if p.last() != Some(&b'/') {
            p.push(b'/');
        }
        p.extend_from_slice(name.as_bytes());
        match openat(AT_FDCWD, &p, keep | O_CREAT | O_EXCL, mode) {
            Ok(fd) => {
                if let Err(e) = unlinkat(AT_FDCWD, &p, 0) {
                    let _ = close(fd);
                    return Err(e);
                }
                return Ok(fd);
            }
            Err(e) if e == Errno::EEXIST => continue,
            Err(e) => return Err(e),
        }
    }
    Err(Errno::EEXIST)
}

/// `fstatat`.
pub fn fstatat(dirfd: i32, path: &[u8], flags: u32) -> SysResult<StatData> {
    if flags & !(AT_SYMLINK_NOFOLLOW | AT_EMPTY_PATH | AT_NO_AUTOMOUNT) != 0 {
        return Err(Errno::EINVAL);
    }
    if path.is_empty() && flags & AT_EMPTY_PATH != 0 {
        if dirfd == AT_FDCWD {
            return fstatat(AT_FDCWD, b".", flags & !AT_EMPTY_PATH);
        }
        return FDS.get(dirfd)?.stat();
    }
    let nofollow = flags & AT_SYMLINK_NOFOLLOW != 0;
    if let Some((linux, node)) = proc_lookup(dirfd, path, nofollow)? {
        if !proc::is_proc(&linux) {
            return fstatat(AT_FDCWD, &linux.to_bytes(), flags);
        }
        return Ok(proc::stat(&node));
    }
    if let Ok(linux) = linux_at(dirfd, path)
        && let Some(st) =
            dev::registered_stat(&linux).or_else(|| crate::socket::registered_stat(&linux))
    {
        return Ok(st);
    }
    if let Ok(linux) = linux_at(dirfd, path)
        && let Some(st) = shared::stat(&linux)
    {
        return st;
    }
    let r = resolve_at(dirfd, path)?;
    let open = |access: u32| {
        open_handle(
            &r,
            access,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            nofollow,
        )
    };
    // FILE_READ_EA shows the stored mode; a file that grants only its
    // attributes is still reported, with the derived mode.
    let (_h, info) = match open(FILE_READ_ATTRIBUTES.0 | FILE_READ_EA.0) {
        Err(e) if e == Errno::EACCES => open(FILE_READ_ATTRIBUTES.0)?,
        r => r?,
    };
    if r.linux.trailing_slash && !info.directory {
        return Err(Errno::ENOTDIR);
    }
    let mut st = stat_from_info(&info);
    // The installation records no modes; Android's programs are 0755
    // (a shell looks for the execute bits before it runs one).
    if info.mode.is_none()
        && st.mode & crate::linux::stat::S_IFMT == crate::linux::stat::S_IFREG
        && names::system_program(&r.linux.to_bytes())
    {
        st.mode |= 0o111;
    }
    Ok(st)
}

/// What an inotify watch of a path watches ([`crate::inotify`]).
pub(crate) struct WatchTarget {
    /// The directory to watch (NUL-terminated Windows path): the path
    /// itself, or the directory of a watched file.
    pub dir: Vec<u16>,
    /// For a file, its name in `dir` (Windows form).
    pub file: Option<Vec<u16>>,
    pub is_dir: bool,
    /// (volume, file id) of the watched object.
    pub ident: (u64, u64),
}

/// Resolves `path` for an inotify watch (following a final symbolic link
/// when `follow`).
pub(crate) fn watch_target(path: &[u8], follow: bool) -> SysResult<WatchTarget> {
    let r = resolve_at(AT_FDCWD, path)?;
    let (_h, info) = open_handle(
        &r,
        FILE_READ_ATTRIBUTES.0,
        OPEN_EXISTING,
        FILE_FLAGS_AND_ATTRIBUTES(0),
        !follow,
    )?;
    let ident = (info.volume, info.file_id);
    if info.directory {
        return Ok(WatchTarget {
            dir: r.windows,
            file: None,
            is_dir: true,
            ident,
        });
    }
    let w = &r.windows[..r.windows.len() - 1];
    let sep = w
        .iter()
        .rposition(|&c| c == u16::from(b'\\'))
        .ok_or(Errno::ENOENT)?;
    let mut dir = w[..sep].to_vec();
    // A drive root keeps its separator.
    if dir.last() == Some(&u16::from(b':')) {
        dir.push(u16::from(b'\\'));
    }
    dir.push(0);
    Ok(WatchTarget {
        dir,
        file: Some(w[sep + 1..].to_vec()),
        is_dir: false,
        ident,
    })
}

pub fn fstat(fd: i32) -> SysResult<StatData> {
    FDS.get(fd)?.stat()
}

pub fn read(fd: i32, buf: UserBuf) -> SysResult<usize> {
    FDS.get(fd)?.read(buf)
}

pub fn write(fd: i32, buf: UserBuf) -> SysResult<usize> {
    FDS.get(fd)?.write(buf)
}

pub fn pread(fd: i32, buf: UserBuf, offset: i64) -> SysResult<usize> {
    FDS.get(fd)?.pread(buf, offset)
}

pub fn pwrite(fd: i32, buf: UserBuf, offset: i64) -> SysResult<usize> {
    FDS.get(fd)?.pwrite(buf, offset)
}

pub fn lseek(fd: i32, offset: i64, whence: i32) -> SysResult<i64> {
    Ok(FDS.get(fd)?.seek(offset, whence)? as i64)
}

pub fn close(fd: i32) -> SysResult<()> {
    FDS.close(fd)
}

pub fn ftruncate(fd: i32, len: i64) -> SysResult<()> {
    FDS.get(fd)?.truncate(len)
}

pub fn fsync(fd: i32) -> SysResult<()> {
    FDS.get(fd)?.sync()
}

/// `getdents64` into a buffer of `max` bytes; returns the records.
pub fn getdents64(fd: i32, max: usize) -> SysResult<Vec<u8>> {
    let f = FDS.get(fd)?;
    let mut out = Vec::new();
    f.getdents(&mut out, max)?;
    Ok(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::linux::stat::{S_IFDIR, S_IFMT, S_IFREG};
    use std::path::PathBuf;
    use std::sync::OnceLock;

    /// Mounts a fresh temporary directory at `/` once per test process and
    /// returns a unique Linux directory under it for one test.
    pub fn test_dir(name: &str) -> String {
        static ROOT: OnceLock<PathBuf> = OnceLock::new();
        let root = ROOT.get_or_init(|| {
            let dir = std::env::temp_dir().join(format!("andruna-lx-test-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            mount::mount("/", &dir).unwrap();
            dir
        });
        std::fs::create_dir_all(root.join(name)).unwrap();
        format!("/{name}")
    }

    fn open(p: &str, flags: u32) -> SysResult<i32> {
        openat(AT_FDCWD, p.as_bytes(), flags, 0o644)
    }

    fn write_all(fd: i32, data: &[u8]) {
        assert_eq!(write(fd, UserBuf::from_ref(data)), Ok(data.len()));
    }

    fn read_n(fd: i32, n: usize) -> Vec<u8> {
        let mut b = vec![0u8; n];
        let got = read(fd, UserBuf::from_mut(&mut b)).unwrap();
        b.truncate(got);
        b
    }

    /// Record locks through `fcntl` on real files, as SQLite's unix VFS
    /// and `FileChannel.lock` use them.
    #[test]
    fn record_locks() {
        use crate::fd::FDS;
        use crate::fs::locks::*;
        let d = test_dir("locks");
        let p = format!("{d}/db");
        let a = open(&p, O_RDWR | O_CREAT).unwrap();
        let b = open(&p, O_RDWR).unwrap();
        let ro = open(&p, O_RDONLY).unwrap();
        let set = |fd: i32, cmd: i32, kind: i16, start: i64, len: i64| {
            let mut f = Flock {
                kind,
                whence: SEEK_SET as i16,
                start,
                len,
                pid: 0,
            }
            .to_bytes();
            let r = FDS.fcntl(fd, cmd, f.as_mut_ptr() as u64);
            (r, Flock::from_bytes(&f))
        };
        // A POSIX write lock over the whole file (FileChannel.lock()).
        assert_eq!(set(a, F_SETLK, F_WRLCK, 0, 0).0, Ok(0));
        // The process's own POSIX locks do not conflict, through any descriptor.
        assert_eq!(set(b, F_SETLK, F_WRLCK, 100, 1).0, Ok(0));
        // An OFD lock of another description conflicts, and F_OFD_GETLK says by whom.
        assert_eq!(set(b, F_OFD_SETLK, F_RDLCK, 5, 1).0, Err(Errno::EAGAIN));
        let (r, got) = set(b, F_OFD_GETLK, F_RDLCK, 5, 1);
        assert_eq!(r, Ok(0));
        assert_eq!((got.kind, got.pid), (F_WRLCK, crate::process::getpid()));
        // A write lock needs a writable descriptor.
        assert_eq!(set(ro, F_SETLK, F_WRLCK, 0, 1).0, Err(Errno::EBADF));
        // Bad kinds and OFD locks with a pid are refused.
        assert_eq!(set(a, F_SETLK, 7, 0, 1).0, Err(Errno::EINVAL));
        let mut f = Flock {
            kind: F_RDLCK,
            whence: 0,
            start: 0,
            len: 1,
            pid: 5,
        }
        .to_bytes();
        assert_eq!(
            FDS.fcntl(b, F_OFD_SETLK, f.as_mut_ptr() as u64),
            Err(Errno::EINVAL)
        );
        // Closing any descriptor of the file releases the POSIX locks.
        close(ro).unwrap();
        assert_eq!(set(b, F_OFD_SETLK, F_RDLCK, 5, 1).0, Ok(0));
        let (_, got) = set(a, F_GETLK, F_WRLCK, 5, 1);
        assert_eq!((got.kind, got.pid), (F_RDLCK, -1));
        // The OFD lock goes with its description.
        close(b).unwrap();
        assert_eq!(set(a, F_SETLK, F_WRLCK, 0, 0).0, Ok(0));
        close(a).unwrap();
    }

    #[test]
    fn create_write_read_seek() {
        let d = test_dir("crw");
        let p = format!("{d}/f.txt");
        assert_eq!(open(&p, O_RDONLY), Err(Errno::ENOENT));
        let fd = open(&p, O_CREAT | O_RDWR | O_CLOEXEC).unwrap();
        assert_eq!(FDS.cloexec(fd), Ok(true));
        write_all(fd, b"hello world");
        assert_eq!(lseek(fd, 0, SEEK_CUR), Ok(11));
        assert_eq!(lseek(fd, 6, SEEK_SET), Ok(6));
        assert_eq!(read_n(fd, 100), b"world");
        assert_eq!(read_n(fd, 100), b"");
        assert_eq!(lseek(fd, -5, SEEK_END), Ok(6));
        assert_eq!(lseek(fd, -100, SEEK_CUR), Err(Errno::EINVAL));
        assert_eq!(lseek(fd, 0, 99), Err(Errno::EINVAL));
        assert_eq!(lseek(fd, 3, SEEK_DATA), Ok(3));
        assert_eq!(lseek(fd, 3, SEEK_HOLE), Ok(11));
        assert_eq!(lseek(fd, 11, SEEK_DATA), Err(Errno::ENXIO));

        // pread/pwrite leave the offset alone.
        lseek(fd, 2, SEEK_SET).unwrap();
        let mut b = [0u8; 5];
        assert_eq!(pread(fd, UserBuf::from_mut(&mut b), 6,), Ok(5));
        assert_eq!(&b, b"world");
        assert_eq!(pwrite(fd, UserBuf::from_ref(b"W"), 6), Ok(1));
        assert_eq!(lseek(fd, 0, SEEK_CUR), Ok(2));
        assert_eq!(read_n(fd, 100), b"llo World");
        assert_eq!(pread(fd, UserBuf::from_mut(&mut b), -1), Err(Errno::EINVAL));

        let st = fstat(fd).unwrap();
        assert_eq!(st.mode & S_IFMT, S_IFREG);
        assert_eq!(st.size, 11);
        assert_eq!(st.nlink, 1);
        // (Closing twice is covered by the fd table tests; descriptors are
        // shared by the tests running in parallel here.)
        close(fd).unwrap();

        let st2 = fstatat(AT_FDCWD, p.as_bytes(), 0).unwrap();
        assert_eq!(st2.ino, st.ino);
        assert_eq!(st2.dev, st.dev);
        assert_ne!(st2.ino, 0);
    }

    #[test]
    fn create_flags() {
        let d = test_dir("flags");
        let p = format!("{d}/x");
        let fd = open(&p, O_CREAT | O_EXCL | O_WRONLY).unwrap();
        write_all(fd, b"12345");
        close(fd).unwrap();
        assert_eq!(open(&p, O_CREAT | O_EXCL | O_WRONLY), Err(Errno::EEXIST));
        // O_TRUNC empties the file.
        let fd = open(&p, O_WRONLY | O_TRUNC).unwrap();
        assert_eq!(fstat(fd).unwrap().size, 0);
        close(fd).unwrap();
        // Access mode enforcement.
        let fd = open(&p, O_RDONLY).unwrap();
        assert_eq!(write(fd, UserBuf::from_ref(b"x")), Err(Errno::EBADF));
        close(fd).unwrap();
        assert_eq!(open(&p, O_ACCMODE), Err(Errno::EINVAL));
        assert_eq!(open(&p, O_RDWR | O_TMPFILE), Err(Errno::ENOTDIR));
        assert_eq!(open(&d, O_RDONLY | O_TMPFILE), Err(Errno::EINVAL));
        // An unnamed file: usable, and gone from the directory.
        let fd = open(&d, O_RDWR | O_TMPFILE).unwrap();
        assert_eq!(write(fd, UserBuf::from_ref(b"tmp")), Ok(3));
        assert_eq!(fstat(fd).unwrap().size, 3);
        let link = readlinkat(AT_FDCWD, format!("/proc/self/fd/{fd}").as_bytes(), 4096).unwrap();
        assert!(
            link.ends_with(b" (deleted)"),
            "{}",
            String::from_utf8_lossy(&link)
        );
        // Opening it through /proc/self/fd opens the same file again.
        let again = open(&format!("/proc/self/fd/{fd}"), O_RDONLY).unwrap();
        assert_eq!(fstat(again).unwrap().ino, fstat(fd).unwrap().ino);
        let mut b = [0u8; 3];
        assert_eq!(read(again, UserBuf::from_mut(&mut b)), Ok(3));
        assert_eq!(&b, b"tmp");
        close(again).unwrap();
        close(fd).unwrap();
        assert_eq!(open(&format!("{p}/"), O_RDONLY), Err(Errno::ENOTDIR));
        assert_eq!(open(&p, O_RDONLY | O_DIRECTORY), Err(Errno::ENOTDIR));
        assert_eq!(open(&format!("{p}/y"), O_RDONLY), Err(Errno::ENOTDIR));
        assert_eq!(open(&format!("{d}/nodir/y"), O_RDONLY), Err(Errno::ENOENT));
        assert_eq!(
            open(&format!("{d}/new/"), O_CREAT | O_WRONLY),
            Err(Errno::EISDIR)
        );
    }

    #[test]
    fn append() {
        let d = test_dir("append");
        let p = format!("{d}/log");
        let a = open(&p, O_CREAT | O_WRONLY | O_APPEND).unwrap();
        let b = open(&p, O_WRONLY).unwrap();
        write_all(b, b"0123456789");
        write_all(a, b"ab");
        assert_eq!(lseek(a, 0, SEEK_CUR), Ok(12));
        // pwrite with O_APPEND appends (Linux behavior).
        assert_eq!(pwrite(a, UserBuf::from_ref(b"cd"), 0), Ok(2));
        // F_SETFL turns it off.
        FDS.fcntl(a, F_SETFL, 0).unwrap();
        assert_eq!(pwrite(a, UserBuf::from_ref(b"Z"), 0), Ok(1));
        close(a).unwrap();
        close(b).unwrap();
        let r = open(&p, O_RDONLY).unwrap();
        assert_eq!(read_n(r, 100), b"Z123456789abcd");
        close(r).unwrap();
    }

    #[test]
    fn directories_and_at_calls() {
        let d = test_dir("dirs");
        std::fs::create_dir_all(
            std::env::temp_dir()
                .join(format!("andruna-lx-test-{}", std::process::id()))
                .join("dirs")
                .join("sub"),
        )
        .unwrap();
        let dfd = open(&d, O_RDONLY | O_DIRECTORY).unwrap();
        assert_eq!(fstat(dfd).unwrap().mode & S_IFMT, S_IFDIR);
        assert_eq!(open(&d, O_WRONLY), Err(Errno::EISDIR));
        assert_eq!(open(&d, O_RDONLY | O_CREAT), Err(Errno::EISDIR));
        let mut b = [0u8; 4];
        assert_eq!(read(dfd, UserBuf::from_mut(&mut b)), Err(Errno::EISDIR));

        // Relative to the directory descriptor.
        let f = openat(dfd, b"sub/../a:b", O_CREAT | O_RDWR, 0).unwrap();
        write_all(f, b"xyz");
        close(f).unwrap();
        let st = fstatat(dfd, b"a:b", 0).unwrap();
        assert_eq!(st.size, 3);
        // The colon was escaped on disk.
        let on_disk = std::env::temp_dir()
            .join(format!("andruna-lx-test-{}", std::process::id()))
            .join("dirs")
            .join("a\u{f03a}b");
        assert!(on_disk.is_file());
        // A relative path against a file descriptor fails with ENOTDIR.
        let f = openat(dfd, b"a:b", O_RDONLY, 0).unwrap();
        assert_eq!(openat(f, b"x", O_RDONLY, 0), Err(Errno::ENOTDIR));
        assert_eq!(fstatat(f, b"", AT_EMPTY_PATH).unwrap().size, 3);
        assert_eq!(fstatat(f, b"", 0), Err(Errno::ENOENT));
        assert_eq!(fstatat(f, b"x", 0x4), Err(Errno::EINVAL));
        // An absolute path ignores the descriptor.
        assert!(fstatat(f, d.as_bytes(), 0).is_ok());
        assert_eq!(fstatat(dfd, b"a:b/", 0), Err(Errno::ENOTDIR));
        assert_eq!(openat(1234, b"x", O_RDONLY, 0), Err(Errno::EBADF));
        close(f).unwrap();

        // O_PATH descriptors.
        let p = openat(dfd, b"a:b", O_PATH | O_RDWR, 0).unwrap();
        assert_eq!(read(p, UserBuf::from_mut(&mut b)), Err(Errno::EBADF));
        assert_eq!(fstat(p).unwrap().size, 3);
        assert_eq!(FDS.fcntl(p, F_GETFL, 0).unwrap() as u32 & O_PATH, O_PATH);
        close(p).unwrap();
        close(dfd).unwrap();
    }

    #[test]
    fn dup_shares_offset() {
        let d = test_dir("dupoff");
        let p = format!("{d}/f");
        let a = open(&p, O_CREAT | O_RDWR).unwrap();
        write_all(a, b"abcdef");
        lseek(a, 1, SEEK_SET).unwrap();
        let b = FDS.dup_min(a, 0, false).unwrap();
        assert_eq!(read_n(b, 2), b"bc");
        assert_eq!(lseek(a, 0, SEEK_CUR), Ok(3));
        close(a).unwrap();
        // The description stays open through the duplicate.
        assert_eq!(read_n(b, 10), b"def");
        close(b).unwrap();
    }

    #[test]
    fn unlink_while_open_is_allowed() {
        let d = test_dir("unlink");
        let p = format!("{d}/f");
        let fd = open(&p, O_CREAT | O_RDWR).unwrap();
        write_all(fd, b"data");
        let host = std::env::temp_dir()
            .join(format!("andruna-lx-test-{}", std::process::id()))
            .join("unlink")
            .join("f");
        std::fs::remove_file(host).unwrap();
        assert_eq!(pread(fd, UserBuf::from_mut(&mut [0u8; 4]), 0), Ok(4));
        close(fd).unwrap();
    }

    fn names(buf: &[u8]) -> Vec<(String, u8)> {
        let mut out = Vec::new();
        let mut off = 0;
        while off < buf.len() {
            let reclen = u16::from_le_bytes([buf[off + 16], buf[off + 17]]) as usize;
            let kind = buf[off + 18];
            let name = &buf[off + 19..off + reclen];
            let end = name.iter().position(|&b| b == 0).unwrap();
            out.push((String::from_utf8_lossy(&name[..end]).into_owned(), kind));
            off += reclen;
        }
        out
    }

    #[test]
    fn names_unlink_mkdir_rename_getdents() {
        let d = test_dir("names");
        let f = format!("{d}/a.txt");
        let fd = open(&f, O_CREAT | O_RDWR).unwrap();
        write_all(fd, b"hello world");
        // ftruncate shrinks and grows without moving the offset.
        assert_eq!(ftruncate(fd, 5), Ok(()));
        assert_eq!(fstat(fd).unwrap().size, 5);
        assert_eq!(ftruncate(fd, -1), Err(Errno::EINVAL));
        assert_eq!(fsync(fd), Ok(()));
        let ro = open(&f, O_RDONLY).unwrap();
        assert_eq!(ftruncate(ro, 1), Err(Errno::EINVAL));
        assert_eq!(fsync(ro), Ok(()));
        close(ro).unwrap();
        assert_eq!(truncate(f.as_bytes(), 3), Ok(()));
        assert_eq!(fstat(fd).unwrap().size, 3);

        assert_eq!(
            mkdirat(AT_FDCWD, format!("{d}/sub").as_bytes(), 0o755),
            Ok(())
        );
        assert_eq!(
            mkdirat(AT_FDCWD, format!("{d}/sub").as_bytes(), 0o755),
            Err(Errno::EEXIST)
        );
        assert_eq!(
            mkdirat(AT_FDCWD, format!("{d}/no/sub").as_bytes(), 0o755),
            Err(Errno::ENOENT)
        );
        let g = format!("{d}/sub/b.txt");
        assert_eq!(
            renameat2(AT_FDCWD, f.as_bytes(), AT_FDCWD, g.as_bytes(), 0),
            Ok(())
        );
        assert_eq!(
            fstatat(AT_FDCWD, f.as_bytes(), 0).err(),
            Some(Errno::ENOENT)
        );
        // The open descriptor follows the file.
        assert_eq!(fstat(fd).unwrap().size, 3);
        // Replace an existing file; NOREPLACE refuses.
        let h = format!("{d}/c.txt");
        close(open(&h, O_CREAT | O_WRONLY).unwrap()).unwrap();
        assert_eq!(
            renameat2(
                AT_FDCWD,
                h.as_bytes(),
                AT_FDCWD,
                g.as_bytes(),
                RENAME_NOREPLACE
            ),
            Err(Errno::EEXIST)
        );
        assert_eq!(
            renameat2(AT_FDCWD, h.as_bytes(), AT_FDCWD, g.as_bytes(), 0),
            Ok(())
        );
        assert_eq!(fstatat(AT_FDCWD, g.as_bytes(), 0).unwrap().size, 0);
        assert_eq!(
            renameat2(AT_FDCWD, g.as_bytes(), AT_FDCWD, b"/x", RENAME_EXCHANGE),
            Err(Errno::EINVAL)
        );

        // getdents64 lists ., .., the file and nothing else.
        let dfd = open(&format!("{d}/sub"), O_RDONLY | O_DIRECTORY).unwrap();
        let mut all = Vec::new();
        loop {
            let b = getdents64(dfd, 64).unwrap();
            if b.is_empty() {
                break;
            }
            all.extend(names(&b));
        }
        assert_eq!(
            all,
            vec![
                (".".into(), file::DT_DIR),
                ("..".into(), file::DT_DIR),
                ("b.txt".into(), file::DT_REG)
            ]
        );
        // At the end: nothing more, whatever the size.
        assert_eq!(getdents64(dfd, 8), Ok(Vec::new()));
        assert_eq!(lseek(dfd, 0, SEEK_SET), Ok(0));
        assert_eq!(names(&getdents64(dfd, 4096).unwrap()).len(), 3);
        assert_eq!(getdents64(fd, 4096), Err(Errno::ENOTDIR));
        close(dfd).unwrap();

        // unlink and rmdir.
        assert_eq!(
            unlinkat(AT_FDCWD, format!("{d}/sub").as_bytes(), 0),
            Err(Errno::EISDIR)
        );
        assert_eq!(
            unlinkat(AT_FDCWD, format!("{d}/sub").as_bytes(), AT_REMOVEDIR),
            Err(Errno::ENOTEMPTY)
        );
        assert_eq!(
            unlinkat(AT_FDCWD, g.as_bytes(), AT_REMOVEDIR),
            Err(Errno::ENOTDIR)
        );
        assert_eq!(unlinkat(AT_FDCWD, g.as_bytes(), 0), Ok(()));
        assert_eq!(unlinkat(AT_FDCWD, g.as_bytes(), 0), Err(Errno::ENOENT));
        assert_eq!(
            unlinkat(AT_FDCWD, format!("{d}/sub").as_bytes(), AT_REMOVEDIR),
            Ok(())
        );
        // The renamed and unlinked file stays usable through the descriptor.
        assert_eq!(fstat(fd).unwrap().size, 3);
        close(fd).unwrap();

        assert_eq!(
            faccessat(AT_FDCWD, d.as_bytes(), R_OK | W_OK | X_OK, 0),
            Ok(())
        );
        let e = format!("{d}/e");
        close(open(&e, O_CREAT | O_WRONLY).unwrap()).unwrap();
        assert_eq!(faccessat(AT_FDCWD, e.as_bytes(), R_OK | W_OK, 0), Ok(()));
        assert_eq!(
            faccessat(AT_FDCWD, e.as_bytes(), X_OK, 0),
            Err(Errno::EACCES)
        );
        assert_eq!(faccessat(AT_FDCWD, b"/none", F_OK, 0), Err(Errno::ENOENT));
        assert_eq!(faccessat(AT_FDCWD, e.as_bytes(), 8, 0), Err(Errno::EINVAL));
    }

    #[test]
    fn symbolic_links() {
        let d = test_dir("links");
        let target = format!("{d}/t.txt");
        close(open(&target, O_CREAT | O_WRONLY).unwrap()).unwrap();
        let link = format!("{d}/l");
        match symlinkat(b"t.txt", AT_FDCWD, link.as_bytes()) {
            Err(Errno::EPERM) => {
                // Windows refuses links without developer mode or the
                // privilege: lx reports EPERM, as Linux does on file systems
                // without links. Nothing else to check here.
                eprintln!("symbolic links are not available to this user");
                return;
            }
            r => assert_eq!(r, Ok(())),
        }
        assert_eq!(
            readlinkat(AT_FDCWD, link.as_bytes(), 100),
            Ok(b"t.txt".to_vec())
        );
        assert_eq!(readlinkat(AT_FDCWD, link.as_bytes(), 2), Ok(b"t.".to_vec()));
        assert_eq!(
            readlinkat(AT_FDCWD, target.as_bytes(), 100),
            Err(Errno::EINVAL)
        );
        assert_eq!(
            symlinkat(b"t.txt", AT_FDCWD, link.as_bytes()),
            Err(Errno::EEXIST)
        );
        let st = fstatat(AT_FDCWD, link.as_bytes(), AT_SYMLINK_NOFOLLOW).unwrap();
        assert_eq!(st.mode & S_IFMT, crate::linux::stat::S_IFLNK);
        // Opening follows the link (Windows resolves it).
        let fd = open(&link, O_WRONLY).unwrap();
        write_all(fd, b"via link");
        close(fd).unwrap();
        assert_eq!(fstatat(AT_FDCWD, target.as_bytes(), 0).unwrap().size, 8);
        // Absolute targets round-trip through the mount table.
        let abs = format!("{d}/abs");
        symlinkat(target.as_bytes(), AT_FDCWD, abs.as_bytes()).unwrap();
        assert_eq!(
            readlinkat(AT_FDCWD, abs.as_bytes(), 200),
            Ok(target.as_bytes().to_vec())
        );
        // Relative targets with directories.
        let rel = format!("{d}/rel");
        symlinkat(b"../links/t.txt", AT_FDCWD, rel.as_bytes()).unwrap();
        assert_eq!(
            readlinkat(AT_FDCWD, rel.as_bytes(), 200),
            Ok(b"../links/t.txt".to_vec())
        );
        // unlink removes the link, not the target.
        unlinkat(AT_FDCWD, link.as_bytes(), 0).unwrap();
        assert!(fstatat(AT_FDCWD, target.as_bytes(), 0).is_ok());
        // A dangling link can be created and read.
        let dangling = format!("{d}/dangling");
        symlinkat(b"missing", AT_FDCWD, dangling.as_bytes()).unwrap();
        assert_eq!(
            readlinkat(AT_FDCWD, dangling.as_bytes(), 100),
            Ok(b"missing".to_vec())
        );
    }

    /// Windows I/O does not fault in reserved pages: reads into and writes
    /// from lazily committed memory (ADR 0143) work as on Linux.
    #[test]
    fn io_on_lazily_committed_memory() {
        use crate::linux::mman::*;
        crate::signal::install_handler();
        let d = test_dir("lazy-io");
        let f = format!("{d}/data");
        let fd = open(&f, O_CREAT | O_RDWR).unwrap();
        let data: Vec<u8> = (0..(3 << 20) / 2).map(|i| (i % 253) as u8).collect();
        write_all(fd, &data);
        let len = 4 << 20;
        let a = crate::mem::mmap(
            0,
            len,
            PROT_READ | PROT_WRITE,
            MAP_PRIVATE | MAP_ANONYMOUS,
            -1,
            0,
        )
        .unwrap();
        assert!(crate::mem::lazy::is_lazy(a));
        // A read into untouched lazy memory, not block-aligned.
        let at = a + (1 << 20) + 100;
        // SAFETY: an lx read-write mapping of `len` bytes nothing else uses.
        let buf = unsafe { UserBuf::new(at as *mut u8, data.len()) };
        assert_eq!(pread(fd, buf, 0), Ok(data.len()));
        // SAFETY: as above; the read filled it.
        let got = unsafe { core::slice::from_raw_parts(at as *const u8, data.len()) };
        assert!(got == &data[..]);
        // A write from untouched lazy memory writes zeros.
        let z = a + len - (256 << 10);
        // SAFETY: as above.
        let buf = unsafe { UserBuf::new(z as *mut u8, 200 << 10) };
        assert_eq!(pwrite(fd, buf, 0), Ok(200 << 10));
        let mut back = vec![1u8; 200 << 10];
        pread(fd, UserBuf::from_mut(&mut back), 0).unwrap();
        assert!(back.iter().all(|&b| b == 0));
        // PROT_NONE lazy memory stays inaccessible to I/O.
        crate::mem::mprotect(a, 1 << 20, PROT_NONE).unwrap();
        // SAFETY: as above.
        let buf = unsafe { UserBuf::new(a as *mut u8, 4096) };
        assert_eq!(pread(fd, buf, 0), Err(Errno::EFAULT));
        crate::mem::munmap(a, len).unwrap();
        crate::fs::close(fd).unwrap();
    }

    #[test]
    fn file_mappings() {
        use crate::linux::mman::*;
        let d = test_dir("mmap");
        let f = format!("{d}/m");
        let fd = open(&f, O_CREAT | O_RDWR).unwrap();
        let mut data = vec![0u8; 3 * PAGE_SIZE + 100];
        for (i, b) in data.iter_mut().enumerate() {
            *b = (i % 251) as u8;
        }
        write_all(fd, &data);
        // Private, from a page offset, beyond the end of the file.
        let len = 4 * PAGE_SIZE;
        let a = crate::mem::mmap(
            0,
            len,
            PROT_READ | PROT_WRITE,
            MAP_PRIVATE,
            fd,
            PAGE_SIZE as i64,
        )
        .unwrap();
        // SAFETY: a readable and writable mapping of `len` bytes.
        let m = unsafe { core::slice::from_raw_parts_mut(a as *mut u8, len) };
        assert_eq!(&m[..2 * PAGE_SIZE + 100], &data[PAGE_SIZE..]);
        // The rest of the last page reads as zero; the page wholly past
        // the end of the file raises SIGBUS.
        assert!(
            m[2 * PAGE_SIZE + 100..3 * PAGE_SIZE]
                .iter()
                .all(|&b| b == 0)
        );
        assert_eq!(
            crate::mem::fault_kind(a + 3 * PAGE_SIZE),
            Some(crate::mem::FaultKind::PastEof)
        );
        // Private writes do not reach the file.
        m[0] = 0xee;
        assert_eq!(
            pread(fd, UserBuf::from_mut(&mut [0u8; 1]), PAGE_SIZE as i64),
            Ok(1)
        );
        let mut one = [0u8; 1];
        pread(fd, UserBuf::from_mut(&mut one), PAGE_SIZE as i64).unwrap();
        assert_eq!(one[0], data[PAGE_SIZE]);
        crate::mem::munmap(a, len).unwrap();

        // Shared of a read-write descriptor: readable, and writable later.
        let a = crate::mem::mmap(0, PAGE_SIZE, PROT_READ, MAP_SHARED, fd, 0).unwrap();
        // SAFETY: a readable mapping of one page.
        assert_eq!(unsafe { *(a as *const u8).add(7) }, data[7]);
        assert_eq!(
            crate::mem::mprotect(a, PAGE_SIZE, PROT_READ | PROT_WRITE),
            Ok(())
        );
        crate::mem::munmap(a, PAGE_SIZE).unwrap();

        // Errors.
        let rw = PROT_READ | PROT_WRITE;
        assert_eq!(
            crate::mem::mmap(0, PAGE_SIZE, rw, MAP_PRIVATE, fd, 10),
            Err(Errno::EINVAL)
        );
        assert_eq!(
            crate::mem::mmap(0, PAGE_SIZE, rw, MAP_PRIVATE, -1, 0),
            Err(Errno::EBADF)
        );
        let wo = open(&f, O_WRONLY).unwrap();
        assert_eq!(
            crate::mem::mmap(0, PAGE_SIZE, PROT_READ, MAP_PRIVATE, wo, 0),
            Err(Errno::EACCES)
        );
        close(wo).unwrap();
        let ro = open(&f, O_RDONLY).unwrap();
        assert_eq!(
            crate::mem::mmap(0, PAGE_SIZE, rw, MAP_SHARED, ro, 0),
            Err(Errno::EACCES)
        );
        // A private writable mapping of a read-only descriptor is allowed.
        let a = crate::mem::mmap(0, PAGE_SIZE, rw, MAP_PRIVATE, ro, 0).unwrap();
        crate::mem::munmap(a, PAGE_SIZE).unwrap();
        close(ro).unwrap();
        let dfd = open(&d, O_RDONLY | O_DIRECTORY).unwrap();
        assert_eq!(
            crate::mem::mmap(0, PAGE_SIZE, PROT_READ, MAP_PRIVATE, dfd, 0),
            Err(Errno::ENODEV)
        );
        close(dfd).unwrap();
        close(fd).unwrap();
    }

    fn read_all(fd: i32) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let b = read_n(fd, 4096);
            if b.is_empty() {
                return out;
            }
            out.extend(b);
        }
    }

    fn read_path(p: &str) -> SysResult<Vec<u8>> {
        let fd = open(p, O_RDONLY)?;
        let b = read_all(fd);
        close(fd)?;
        Ok(b)
    }

    /// The files apps, crash reporters and game engines read, and the
    /// ones Android refuses them.
    #[test]
    fn proc_files_apps_read() {
        test_dir("procfs-apps");
        let text = |p: &str| String::from_utf8(read_path(p).unwrap()).unwrap();
        assert!(text("/proc/meminfo").contains("\nMemAvailable:"));
        assert!(text("/proc/cpuinfo").starts_with("processor\t: 0\n"));
        let status = text("/proc/self/status");
        let kb = |n: &str| -> u64 {
            let l = status.lines().find(|l| l.starts_with(n)).unwrap();
            l.split_whitespace().nth(1).unwrap().parse().unwrap()
        };
        assert!(kb("VmRSS:") > 0 && kb("VmRSS:") <= kb("VmHWM:"), "{status}");
        assert!(kb("VmSize:") > kb("VmRSS:"), "{status}");
        let statm = text("/proc/self/statm");
        let pages: Vec<u64> = statm
            .split_whitespace()
            .map(|v| v.parse().unwrap())
            .collect();
        assert_eq!(pages.len(), 7);
        assert!(pages[0] > pages[1] && pages[1] > 0);
        assert!(!text("/proc/self/comm").is_empty());
        assert_eq!(readlinkat(AT_FDCWD, b"/proc/self/cwd", 4096), Ok(getcwd()));
        for refused in ["stat", "uptime", "vmstat", "kmsg"] {
            let p = format!("/proc/{refused}");
            assert_eq!(read_path(&p), Err(Errno::EACCES), "{p}");
            assert_eq!(
                fstatat(AT_FDCWD, p.as_bytes(), 0).map(|s| s.mode),
                Err(Errno::EACCES)
            );
        }
        // A processor's directory for each processor.
        let dfd = open("/sys/devices/system/cpu", O_RDONLY | O_DIRECTORY).unwrap();
        let listed = names(&getdents64(dfd, 65536).unwrap());
        close(dfd).unwrap();
        let cpus = listed
            .iter()
            .filter(|(n, _)| {
                n.strip_prefix("cpu")
                    .is_some_and(|d| d.parse::<u32>().is_ok())
            })
            .count();
        assert_eq!(cpus, crate::sys::thread::processor_count());
        assert_eq!(
            read_path("/sys/devices/system/cpu/cpu0/cpufreq/cpuinfo_max_freq"),
            Err(Errno::ENOENT)
        );
    }

    /// `chown` to a group of the process, as the framework does for an
    /// app's cache directories, is kept and shown; to another it is
    /// refused. The ids are the process's, so the test runs alone.
    #[test]
    fn chown_to_a_group_of_the_app() {
        const CHILD: &str = "ANDRUNA_LX_TEST_CHOWN";
        if std::env::var_os(CHILD).is_none() {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "fs::tests::chown_to_a_group_of_the_app",
                    "--exact",
                    "--test-threads=1",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            assert!(out.status.success() && text.contains("1 passed"), "{text}");
            return;
        }
        crate::process::set_ids(10_123, 10_123);
        let d = test_dir("chown");
        let gid = |p: &str| fstatat(AT_FDCWD, p.as_bytes(), 0).unwrap().gid;
        let chown = |p: &str, uid: u32, gid: u32| fchownat(AT_FDCWD, p.as_bytes(), uid, gid, 0);
        assert_eq!(gid(&d), 10_123);
        let mode = fstatat(AT_FDCWD, d.as_bytes(), 0).unwrap().mode;
        // UserHandle.getCacheAppGid of the app.
        assert_eq!(chown(&d, u32::MAX, 20_123), Ok(()));
        assert_eq!(gid(&d), 20_123);
        assert_eq!(fstatat(AT_FDCWD, d.as_bytes(), 0).unwrap().mode, mode);
        fchmodat(AT_FDCWD, d.as_bytes(), 0o2771, 0).unwrap();
        assert_eq!(gid(&d), 20_123);
        assert_eq!(chown(&d, 10_123, 10_123), Ok(()));
        assert_eq!(gid(&d), 10_123);
        assert_eq!(chown(&d, 0, u32::MAX), Err(Errno::EPERM));
        assert_eq!(chown(&d, u32::MAX, 20_124), Err(Errno::EPERM));
        let p = format!("{d}/f");
        let fd = open(&p, O_CREAT | O_RDWR).unwrap();
        assert_eq!(fchown(fd, u32::MAX, 50_123), Ok(()));
        assert_eq!(gid(&p), 50_123);
        close(fd).unwrap();
        let status = String::from_utf8(read_path("/proc/self/status").unwrap()).unwrap();
        assert!(
            status.contains("\nGroups:\t9997 20123 50123 \n"),
            "{status}"
        );
    }

    #[test]
    fn proc_self() {
        let d = test_dir("procfs");
        let pid = crate::process::getpid();
        let tid = crate::process::gettid();

        let status = String::from_utf8(read_path("/proc/self/status").unwrap()).unwrap();
        assert!(status.contains(&format!("\nTgid:\t{pid}\n")), "{status}");
        assert!(status.contains("TracerPid:\t0"));
        let by_pid = read_path(&format!("/proc/{pid}/status")).unwrap();
        assert!(String::from_utf8(by_pid).unwrap().contains(&format!(
            "
Pid:	{pid}
"
        )));
        assert_eq!(read_path("/proc/1/status"), Err(Errno::ENOENT));
        assert_eq!(read_path("/proc/self/nonexistent"), Err(Errno::ENOENT));
        assert_eq!(
            readlinkat(AT_FDCWD, b"/proc/self", 64),
            Ok(pid.to_string().into_bytes())
        );
        assert_eq!(
            fstatat(AT_FDCWD, b"/proc/self/fd", 0).unwrap().mode & S_IFMT,
            S_IFDIR
        );
        // Names in /proc cannot be created.
        assert_eq!(
            open("/proc/self/new", O_CREAT | O_WRONLY),
            Err(Errno::ENOENT)
        );
        assert_eq!(
            unlinkat(AT_FDCWD, b"/proc/self/status", 0),
            Err(Errno::EACCES)
        );

        // fd: links to the open files, listed by getdents.
        let f = format!("{d}/x");
        let fd = open(&f, O_CREAT | O_RDWR).unwrap();
        write_all(fd, b"data");
        let link = format!("/proc/self/fd/{fd}");
        assert_eq!(
            readlinkat(AT_FDCWD, link.as_bytes(), 256),
            Ok(f.as_bytes().to_vec())
        );
        let again = open(&link, O_RDONLY).unwrap();
        assert_eq!(read_n(again, 10), b"data");
        close(again).unwrap();
        let dfd = open("/proc/self/fd", O_RDONLY | O_DIRECTORY).unwrap();
        let listed = names(&getdents64(dfd, 65536).unwrap());
        assert!(
            listed
                .iter()
                .any(|(n, k)| *n == fd.to_string() && *k == file::DT_LNK)
        );
        // Relative lookups from the directory descriptor.
        assert_eq!(
            readlinkat(dfd, fd.to_string().as_bytes(), 256),
            Ok(f.as_bytes().to_vec())
        );
        close(dfd).unwrap();

        // task: this thread, with a writable comm.
        let tdir = open("/proc/self/task", O_RDONLY | O_DIRECTORY).unwrap();
        let tasks = names(&getdents64(tdir, 65536).unwrap());
        assert!(tasks.iter().any(|(n, _)| *n == tid.to_string()));
        close(tdir).unwrap();
        let comm = format!("/proc/self/task/{tid}/comm");
        let c = open(&comm, O_WRONLY).unwrap();
        write_all(c, b"lx-test-thread-name-long\n");
        close(c).unwrap();
        assert_eq!(read_path(&comm).unwrap(), b"lx-test-thread-\n");
        assert_eq!(
            read_path("/proc/thread-self/comm").unwrap(),
            b"lx-test-thread-\n"
        );

        // maps: an lx mapping with its name.
        use crate::linux::mman::*;
        let a = crate::mem::mmap(
            0,
            2 * PAGE_SIZE,
            PROT_READ,
            MAP_PRIVATE | MAP_ANONYMOUS,
            -1,
            0,
        )
        .unwrap();
        let name = c"lx-test";
        // SAFETY: a NUL-terminated name.
        unsafe {
            crate::process::prctl(
                0x5356_4d41,
                0,
                a as u64,
                PAGE_SIZE as u64,
                name.as_ptr() as u64,
            )
        }
        .unwrap();
        let maps = String::from_utf8(read_path("/proc/self/maps").unwrap()).unwrap();
        let first = format!("{a:08x}-{:08x} r--p 00000000 00:00 0", a + PAGE_SIZE);
        let line = maps
            .lines()
            .find(|l| l.starts_with(&first))
            .expect("mapping listed");
        assert!(line.ends_with("[anon:lx-test]"), "{line}");
        let second = format!("{:08x}-{:08x} r--p", a + PAGE_SIZE, a + 2 * PAGE_SIZE);
        assert!(maps.lines().any(|l| l.starts_with(&second)));
        crate::mem::munmap(a, 2 * PAGE_SIZE).unwrap();
        // A file mapping is named after its file.
        let m = crate::mem::mmap(0, PAGE_SIZE, PROT_READ, MAP_PRIVATE, fd, 0).unwrap();
        let maps = String::from_utf8(read_path("/proc/self/maps").unwrap()).unwrap();
        assert!(
            maps.lines()
                .any(|l| l.starts_with(&format!("{m:08x}-")) && l.ends_with(&f))
        );
        crate::mem::munmap(m, PAGE_SIZE).unwrap();
        close(fd).unwrap();

        // exe and cmdline from the program the host recorded.
        let exe_rel = format!("{d}/prog");
        close(open(&exe_rel, O_CREAT | O_WRONLY).unwrap()).unwrap();
        let root = std::env::temp_dir().join(format!("andruna-lx-test-{}", std::process::id()));
        crate::process::set_program(
            &root.join("procfs").join("prog"),
            &["prog".into(), "-x".into()],
        );
        assert_eq!(
            readlinkat(AT_FDCWD, b"/proc/self/exe", 256),
            Ok(exe_rel.as_bytes().to_vec())
        );
        assert_eq!(read_path("/proc/self/cmdline").unwrap(), b"prog\0-x\0");

        // The property area, as bionic opens and maps it.
        let st = fstatat(AT_FDCWD, b"/dev/__properties__", 0).unwrap();
        assert_eq!((st.uid, st.gid, st.mode), (0, 0, S_IFREG | 0o444));
        let pfd = open("/dev/__properties__", O_RDONLY | O_NOFOLLOW | O_CLOEXEC).unwrap();
        assert_eq!(fstat(pfd).unwrap().size, st.size);
        let a = crate::mem::mmap(0, st.size as usize, PROT_READ, MAP_SHARED, pfd, 0).unwrap();
        // SAFETY: a readable mapping of the area; the magic is at offset 8.
        let magic = unsafe { *((a + 8) as *const u32) };
        assert_eq!(magic, 0x504f_5250);
        crate::mem::munmap(a, st.size as usize).unwrap();
        close(pfd).unwrap();
        assert_eq!(open("/dev/__properties__", O_RDWR), Err(Errno::EACCES));
    }

    /// A device the host registers has a status at its path, so `stat`
    /// and `access` see it (libbinder checks `access("/dev/binder")`).
    #[test]
    fn registered_devices_have_a_status() {
        fn open(_flags: u32) -> SysResult<Box<dyn crate::fd::FileOps>> {
            Err(Errno::ENXIO)
        }
        test_dir("registered");
        assert_eq!(
            fstatat(AT_FDCWD, b"/dev/lx-test-dev", 0),
            Err(Errno::ENOENT)
        );
        dev::register(b"lx-test-dev", open);
        let st = fstatat(AT_FDCWD, b"/dev/lx-test-dev", 0).unwrap();
        assert_eq!(st.mode, crate::linux::stat::S_IFCHR | 0o666);
        assert_eq!(
            faccessat(AT_FDCWD, b"/dev/lx-test-dev", R_OK | W_OK, 0),
            Ok(())
        );
        let given = crate::linux::stat::StatData {
            mode: crate::linux::stat::S_IFCHR | 0o600,
            rdev: (10 << 8) | 7,
            ..Default::default()
        };
        dev::register_with_stat(b"lx-test-dev", open, given);
        assert_eq!(fstatat(AT_FDCWD, b"/dev/lx-test-dev", 0), Ok(given));
        assert_eq!(
            openat(AT_FDCWD, b"/dev/lx-test-dev", O_RDWR, 0),
            Err(Errno::ENXIO)
        );
    }
}
