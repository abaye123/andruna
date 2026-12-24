//! A `vfork` child while it runs on its parent's thread (ADR 0225).
//!
//! The child has its own copy of the process state a Linux child gets: a
//! descriptor table (the parent's descriptions, shared, as after `fork`),
//! the working directory, the umask, signal actions and mask, its process
//! group and session. Its system calls act on that copy ([`syscall`]);
//! the parent's state stays as it was. Calls that only read the process
//! or act on memory pass through; the rest fail with `ENOSYS`, which a
//! child between `vfork` and `execve` has no use for.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};

use super::table::{Child, State};
use super::{End, exec};
use crate::errno::{Errno, SysResult};
use crate::fd::{FDS, OpenFile};
use crate::ffi::{path_arg, read_arg, write_arg};
use crate::fs::file::DirEntry;
use crate::linux::fcntl::{
    AT_EMPTY_PATH, AT_FDCWD, F_DUPFD, F_DUPFD_CLOEXEC, F_GETFD, F_GETFL, F_SETFD, F_SETFL,
    FD_CLOEXEC, O_CLOEXEC,
};
use crate::linux::signal::{
    KernelSigaction, SIG_BLOCK, SIG_SETMASK, SIG_UNBLOCK, SigSet, UNBLOCKABLE,
};
use crate::linux::stat::Stat;
use crate::linux::syscall_nr::Sysno;
use crate::util::UserBuf;

/// The state of a child.
pub(super) struct Build {
    /// Its provisional pid.
    pub pid: i32,
    pub fds: BTreeMap<i32, (Arc<OpenFile>, bool)>,
    pub cwd: Vec<u8>,
    pub umask: u32,
    pub mask: SigSet,
    /// Actions the child set (others are the parent's).
    pub actions: BTreeMap<i32, KernelSigaction>,
    pub pgid: i32,
    pub sid: i32,
}

impl Build {
    /// A copy of the process's state.
    pub fn of_process() -> Self {
        Self {
            pid: provisional_pid(),
            fds: FDS
                .entries()
                .into_iter()
                .map(|(fd, f, c)| (fd, (f, c)))
                .collect(),
            cwd: crate::fs::getcwd(),
            umask: crate::fs::modes::current_umask(),
            mask: crate::signal::current().blocked(),
            actions: BTreeMap::new(),
            pgid: crate::process::pgid(),
            sid: crate::process::sid(),
        }
    }
}

thread_local! {
    static BUILD: RefCell<Option<Build>> = const { RefCell::new(None) };
    static EXECUTED: Cell<Option<i32>> = const { Cell::new(None) };
}

/// Threads that run a child: while there are none, the check on every
/// system call is one load.
static ACTIVE: AtomicUsize = AtomicUsize::new(0);

/// The next provisional pid: odd, so never a Windows process id, below
/// `pid_max`, counting down.
static NEXT_PID: AtomicI32 = AtomicI32::new(crate::sysinfo::PID_MAX as i32 - 1);

fn provisional_pid() -> i32 {
    let p = NEXT_PID.fetch_sub(2, Ordering::Relaxed);
    if p < 1_000_001 {
        // Wrapped around (after half a million children): start again.
        NEXT_PID.store(crate::sysinfo::PID_MAX as i32 - 1, Ordering::Relaxed);
    }
    p
}

pub(super) fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed) != 0 && BUILD.with(|b| b.borrow().is_some())
}

/// Starts a child on the calling thread: a copy of the process state.
pub(super) fn begin() -> SysResult<()> {
    if active() {
        return Err(Errno::ENOSYS);
    }
    BUILD.with(|s| *s.borrow_mut() = Some(Build::of_process()));
    EXECUTED.with(|e| e.set(None));
    ACTIVE.fetch_add(1, Ordering::SeqCst);
    Ok(())
}

/// Ends the child on the calling thread; its descriptors are dropped
/// with it.
fn end() -> Option<Build> {
    let b = BUILD.with(|s| s.borrow_mut().take());
    if b.is_some() {
        ACTIVE.fetch_sub(1, Ordering::SeqCst);
    }
    b
}

/// `_exit(code)` in the child: it becomes a zombie of the parent.
pub(super) fn exit(code: i32) -> i32 {
    let Some(b) = end() else {
        return 0;
    };
    let pid = b.pid;
    super::add(Child::without_process(pid, b.pgid, b.sid, State::Running));
    drop(b);
    super::ended(pid, End::Exited(code as u8), (0, 0));
    pid
}

pub(super) fn take_exec() -> Option<i32> {
    EXECUTED.with(Cell::take)
}

fn with<T>(f: impl FnOnce(&mut Build) -> SysResult<T>) -> SysResult<T> {
    BUILD.with(|s| match s.borrow_mut().as_mut() {
        Some(b) => f(b),
        None => Err(Errno::ENOSYS),
    })
}

fn file(fd: i32) -> SysResult<Arc<OpenFile>> {
    with(|b| b.fds.get(&fd).map(|e| e.0.clone()).ok_or(Errno::EBADF))
}

/// The lowest free descriptor not below `min`.
fn free_fd(b: &Build, min: i32) -> SysResult<i32> {
    (min.max(0)..crate::fd::NOFILE_MAX as i32)
        .find(|n| !b.fds.contains_key(n))
        .ok_or(Errno::EMFILE)
}

fn insert(file: Arc<OpenFile>, cloexec: bool, min: i32) -> SysResult<i32> {
    with(|b| {
        let n = free_fd(b, min)?;
        b.fds.insert(n, (file, cloexec));
        Ok(n)
    })
}

/// The absolute Linux path of `path` relative to `dirfd` in the child.
fn absolute(dirfd: i32, path: &[u8]) -> SysResult<Vec<u8>> {
    if path.first() == Some(&b'/') {
        return Ok(path.to_vec());
    }
    let base = if dirfd == AT_FDCWD {
        with(|b| Ok(b.cwd.clone()))?
    } else {
        file(dirfd)?
            .ops()
            .dir_path()
            .ok_or(Errno::ENOTDIR)?
            .to_vec()
    };
    Ok(crate::fs::path::normalize(&base, path)?.to_bytes())
}

/// Reads a NULL-terminated array of strings (`argv`, `envp`).
///
/// # Safety
///
/// `p` is null or a readable array of NUL-terminated strings.
pub(super) unsafe fn strings(p: usize) -> SysResult<Vec<Vec<u8>>> {
    /// Linux's limit on the total size of arguments and environment
    /// (a quarter of an 8 MiB stack).
    const ARG_MAX: usize = 2 << 20;
    let mut out = Vec::new();
    if p == 0 {
        return Ok(out);
    }
    let mut total = 0usize;
    for i in 0.. {
        // SAFETY: an element of the array (contract).
        let s = unsafe { read_arg((p as *const u64).add(i)) }?;
        if s == 0 {
            break;
        }
        // SAFETY: a NUL-terminated string (contract).
        let b = unsafe { path_arg(s as *const core::ffi::c_char) }?.to_vec();
        total += b.len() + 1 + 8;
        if total > ARG_MAX {
            return Err(Errno::E2BIG);
        }
        out.push(b);
    }
    Ok(out)
}

/// One `struct iovec` array.
///
/// # Safety
///
/// `v` is a readable array of `n` iovecs.
unsafe fn iovecs(v: usize, n: i32) -> SysResult<Vec<(usize, usize)>> {
    if !(0..=1024).contains(&n) {
        return Err(Errno::EINVAL);
    }
    (0..n as usize)
        .map(|i| {
            // SAFETY: an element of the array (contract).
            let [base, len] = unsafe { read_arg((v as *const [u64; 2]).add(i)) }?;
            Ok((base as usize, len as usize))
        })
        .collect()
}

/// `/proc/self/fd` of the child: its own descriptors, with `fd` (the
/// directory being opened) among them.
fn fd_dir(b: &Build, fd: i32) -> crate::fs::proc::ProcDir {
    use crate::fs::file::{DT_DIR, DT_LNK};
    let mut v: Vec<DirEntry> = vec![
        crate::fs::proc::entry(".", DT_DIR),
        crate::fs::proc::entry("..", DT_DIR),
    ];
    let mut fds: Vec<i32> = b.fds.keys().copied().collect();
    fds.push(fd);
    fds.sort_unstable();
    v.extend(
        fds.iter()
            .map(|n| crate::fs::proc::entry(&n.to_string(), DT_LNK)),
    );
    crate::fs::proc::ProcDir::new(b"/proc/self/fd".to_vec(), v)
}

/// Whether `p` names `/proc/self/fd` (or the child's or parent's pid's).
fn is_own_fd_dir(b: &Build, p: &[u8]) -> bool {
    let Ok(lp) = crate::fs::path::normalize(b"/", p) else {
        return false;
    };
    let c = &lp.components;
    c.len() == 3
        && c[0] == b"proc"
        && c[2] == b"fd"
        && (c[1] == b"self"
            || c[1] == b.pid.to_string().as_bytes()
            || c[1] == crate::process::getpid().to_string().as_bytes())
}

/// `openat` in the child.
fn openat(dirfd: i32, path: &[u8], flags: u32, mode: u32) -> SysResult<i64> {
    let abs = absolute(dirfd, path)?;
    let cloexec = flags & O_CLOEXEC != 0;
    let own = with(|b| Ok(is_own_fd_dir(b, &abs)))?;
    if own {
        return with(|b| {
            let n = free_fd(b, 0)?;
            let dir = fd_dir(b, n);
            b.fds
                .insert(n, (Arc::new(OpenFile::new(Box::new(dir), flags)), cloexec));
            Ok(i64::from(n))
        });
    }
    // Opened as the parent would, then moved into the child's table. The
    // umask of the child applies to a file it creates.
    let umask = with(|b| Ok(b.umask))?;
    let parent_umask = crate::fs::umask(umask);
    let r = crate::fs::openat(AT_FDCWD, &abs, flags, mode);
    crate::fs::umask(parent_umask);
    let fd = r?;
    let (f, c) = FDS.take(fd)?;
    insert(f, c, 0).map(i64::from)
}

fn fcntl(fd: i32, cmd: i32, arg: u64) -> SysResult<i64> {
    match cmd {
        F_DUPFD | F_DUPFD_CLOEXEC => {
            let f = file(fd)?;
            insert(f, cmd == F_DUPFD_CLOEXEC, arg as i32).map(i64::from)
        }
        F_GETFD => with(|b| {
            let e = b.fds.get(&fd).ok_or(Errno::EBADF)?;
            Ok(if e.1 { i64::from(FD_CLOEXEC) } else { 0 })
        }),
        F_SETFD => with(|b| {
            let e = b.fds.get_mut(&fd).ok_or(Errno::EBADF)?;
            e.1 = arg as i32 & FD_CLOEXEC != 0;
            Ok(0)
        }),
        F_GETFL => Ok(i64::from(file(fd)?.get_fl())),
        F_SETFL => {
            file(fd)?.set_fl(arg as u32);
            Ok(0)
        }
        _ => {
            file(fd)?;
            Err(Errno::EINVAL)
        }
    }
}

fn dup3(old: i32, new: i32, flags: u32) -> SysResult<i64> {
    if flags & !O_CLOEXEC != 0 || old == new {
        return Err(Errno::EINVAL);
    }
    if !(0..crate::fd::NOFILE_MAX as i32).contains(&new) {
        return Err(Errno::EBADF);
    }
    let f = file(old)?;
    // What `new` referred to is dropped after the table is updated.
    let _replaced = with(|b| Ok(b.fds.insert(new, (f, flags & O_CLOEXEC != 0))))?;
    Ok(i64::from(new))
}

fn close_range(first: u32, last: u32, flags: u32) -> SysResult<i64> {
    const CLOSE_RANGE_UNSHARE: u32 = 1 << 1;
    const CLOSE_RANGE_CLOEXEC: u32 = 1 << 2;
    if flags & !(CLOSE_RANGE_UNSHARE | CLOSE_RANGE_CLOEXEC) != 0 || first > last {
        return Err(Errno::EINVAL);
    }
    let dropped: Vec<(Arc<OpenFile>, bool)> = with(|b| {
        let keys: Vec<i32> = b
            .fds
            .keys()
            .copied()
            .filter(|&n| (first..=last).contains(&(n as u32)))
            .collect();
        let mut out = Vec::new();
        for k in keys {
            if flags & CLOSE_RANGE_CLOEXEC != 0 {
                if let Some(e) = b.fds.get_mut(&k) {
                    e.1 = true;
                }
            } else if let Some(e) = b.fds.remove(&k) {
                out.push(e);
            }
        }
        Ok(out)
    })?;
    drop(dropped);
    Ok(0)
}

fn sigaction(sig: i32, new: Option<KernelSigaction>, size: usize) -> SysResult<KernelSigaction> {
    use crate::linux::signal::{SIGKILL, SIGRTMAX, SIGSTOP};
    if size != 8 {
        return Err(Errno::EINVAL);
    }
    if !(1..=SIGRTMAX).contains(&sig) || (new.is_some() && (sig == SIGKILL || sig == SIGSTOP)) {
        return Err(Errno::EINVAL);
    }
    with(|b| {
        let old = b
            .actions
            .get(&sig)
            .copied()
            .unwrap_or_else(|| crate::signal::action(sig));
        if let Some(mut n) = new {
            n.mask &= !UNBLOCKABLE;
            b.actions.insert(sig, n);
        }
        Ok(old)
    })
}

fn sigprocmask(how: i32, set: Option<SigSet>, size: usize) -> SysResult<SigSet> {
    if size != 8 {
        return Err(Errno::EINVAL);
    }
    with(|b| {
        let old = b.mask;
        if let Some(s) = set {
            b.mask = match how {
                SIG_BLOCK => old | s,
                SIG_UNBLOCK => old & !s,
                SIG_SETMASK => s,
                _ => return Err(Errno::EINVAL),
            } & !UNBLOCKABLE;
        }
        Ok(old)
    })
}

fn chdir_to(abs: Vec<u8>) -> SysResult<i64> {
    let st = crate::fs::fstatat(AT_FDCWD, &abs, 0)?;
    if st.mode & crate::linux::stat::S_IFMT != crate::linux::stat::S_IFDIR {
        return Err(Errno::ENOTDIR);
    }
    let norm = crate::fs::path::normalize(b"/", &abs)?.to_bytes();
    with(|b| {
        b.cwd = norm;
        Ok(0)
    })
}

/// `execve` in the child: on success the program runs in its own process
/// and the child is over (the parent resumes, [`take_exec`]).
///
/// # Safety
///
/// `argv` and `envp` are null or arrays of strings.
unsafe fn execve(path: Vec<u8>, argv: usize, envp: usize) -> SysResult<i64> {
    // SAFETY: contract.
    let argv = unsafe { strings(argv) }?;
    // SAFETY: contract.
    let envp = unsafe { strings(envp) }?;
    let cwd = with(|b| Ok(b.cwd.clone()))?;
    let program = exec::resolve(&cwd, &path, argv, super::target_sdk())?;
    let process = with(|b| super::spawn::start(b, program, envp, None))?;
    EXECUTED.with(|e| e.set(Some(process.pid as i32)));
    // The child's descriptors are dropped now: the program has its own.
    drop(end());
    Ok(0)
}

/// A call that passes through to the process's dispatcher.
///
/// # Safety
///
/// As for [`syscall`].
unsafe fn plain(sysno: Sysno, a: [i64; 6]) -> SysResult<i64> {
    // SAFETY: forwarded from this function's contract.
    unsafe { crate::ffi::dispatch_plain(sysno, a) }
}

/// Copies a result to the caller.
///
/// # Safety
///
/// `buf` is writable for `data.len()` bytes when `data` is not empty.
unsafe fn copy_out(buf: usize, data: &[u8]) -> SysResult<()> {
    if data.is_empty() {
        return Ok(());
    }
    if buf == 0 {
        return Err(Errno::EFAULT);
    }
    // SAFETY: contract.
    crate::pipe::copy_to_user(unsafe { UserBuf::new(buf as *mut u8, data.len()) }, 0, data)
}

/// A system call of the child.
///
/// # Safety
///
/// Pointer arguments satisfy the contract of the call.
pub(super) unsafe fn syscall(sysno: Sysno, a: [i64; 6]) -> SysResult<i64> {
    let int = |i: usize| a[i] as i32;
    let uint = |i: usize| a[i] as u32;
    let ptr = |i: usize| a[i] as usize;
    // SAFETY: path arguments are NUL-terminated strings (contract).
    let path = |i: usize| unsafe { path_arg(a[i] as *const core::ffi::c_char) };
    // SAFETY: every call below forwards pointer arguments under this
    // function's contract.
    unsafe {
        match sysno {
            Sysno::Read => {
                let f = file(int(0))?;
                f.read(UserBuf::new(ptr(1) as *mut u8, ptr(2)))
                    .map(|n| n as i64)
            }
            Sysno::Write => {
                let f = file(int(0))?;
                f.write(UserBuf::new(ptr(1) as *mut u8, ptr(2)))
                    .map(|n| n as i64)
            }
            Sysno::Readv | Sysno::Writev => {
                let f = file(int(0))?;
                let mut total = 0usize;
                for (base, len) in iovecs(ptr(1), int(2))? {
                    if len == 0 {
                        continue;
                    }
                    let b = UserBuf::new(base as *mut u8, len);
                    let r = if sysno == Sysno::Writev {
                        f.write(b)
                    } else {
                        f.read(b)
                    };
                    match r {
                        Ok(n) => {
                            total += n;
                            if n < len {
                                break;
                            }
                        }
                        Err(e) if total == 0 => return Err(e),
                        Err(_) => break,
                    }
                }
                Ok(total as i64)
            }
            Sysno::Pread64 => {
                let f = file(int(0))?;
                f.pread(UserBuf::new(ptr(1) as *mut u8, ptr(2)), a[3])
                    .map(|n| n as i64)
            }
            Sysno::Lseek => file(int(0))?.seek(a[1], int(2)).map(|p| p as i64),
            Sysno::Fstat => {
                let st = file(int(0))?.stat()?;
                write_arg(ptr(1) as *mut Stat, Stat::from(&st)).map(|()| 0)
            }
            Sysno::Close => {
                let e = with(|b| b.fds.remove(&int(0)).ok_or(Errno::EBADF))?;
                drop(e);
                Ok(0)
            }
            Sysno::Dup => insert(file(int(0))?, false, 0).map(i64::from),
            Sysno::Dup2 => {
                if int(0) == int(1) {
                    file(int(0))?;
                    Ok(a[1])
                } else {
                    dup3(int(0), int(1), 0)
                }
            }
            Sysno::Dup3 => dup3(int(0), int(1), uint(2)),
            Sysno::Fcntl => fcntl(int(0), int(1), a[2] as u64),
            Sysno::CloseRange => close_range(uint(0), uint(1), uint(2)),
            Sysno::Ioctl => {
                use crate::linux::ioctl::{FIOCLEX, FIONCLEX};
                let cmd = uint(1);
                if cmd == FIOCLEX || cmd == FIONCLEX {
                    with(|b| {
                        let e = b.fds.get_mut(&int(0)).ok_or(Errno::EBADF)?;
                        e.1 = cmd == FIOCLEX;
                        Ok(0)
                    })
                } else {
                    let f = file(int(0))?;
                    f.ops().ioctl(&f, cmd, ptr(2))
                }
            }
            Sysno::Getdents64 => {
                let f = file(int(0))?;
                let mut out = Vec::new();
                f.getdents(&mut out, uint(2) as usize)?;
                copy_out(ptr(1), &out)?;
                Ok(out.len() as i64)
            }
            Sysno::Openat => openat(int(0), path(1)?, uint(2), uint(3)),
            Sysno::Open => openat(AT_FDCWD, path(0)?, uint(1), uint(2)),
            Sysno::Newfstatat => {
                let p = path(1)?;
                let st = if p.is_empty() && uint(3) & AT_EMPTY_PATH != 0 && int(0) != AT_FDCWD {
                    file(int(0))?.stat()?
                } else {
                    crate::fs::fstatat(AT_FDCWD, &absolute(int(0), p)?, uint(3))?
                };
                write_arg(ptr(2) as *mut Stat, Stat::from(&st)).map(|()| 0)
            }
            Sysno::Stat | Sysno::Lstat => {
                let flags = if sysno == Sysno::Lstat {
                    crate::linux::fcntl::AT_SYMLINK_NOFOLLOW
                } else {
                    0
                };
                let st = crate::fs::fstatat(AT_FDCWD, &absolute(AT_FDCWD, path(0)?)?, flags)?;
                write_arg(ptr(1) as *mut Stat, Stat::from(&st)).map(|()| 0)
            }
            Sysno::Faccessat | Sysno::Faccessat2 => {
                let flags = if sysno == Sysno::Faccessat2 {
                    uint(3)
                } else {
                    0
                };
                let p = absolute(int(0), path(1)?)?;
                crate::fs::faccessat(AT_FDCWD, &p, int(2), flags).map(|()| 0)
            }
            Sysno::Access => {
                let p = absolute(AT_FDCWD, path(0)?)?;
                crate::fs::faccessat(AT_FDCWD, &p, int(1), 0).map(|()| 0)
            }
            Sysno::Readlinkat | Sysno::Readlink => {
                let (dirfd, p, buf, size) = if sysno == Sysno::Readlinkat {
                    (int(0), path(1)?, ptr(2), a[3])
                } else {
                    (AT_FDCWD, path(0)?, ptr(1), a[2])
                };
                if size <= 0 {
                    return Err(Errno::EINVAL);
                }
                let t = crate::fs::readlinkat(AT_FDCWD, &absolute(dirfd, p)?, size as usize)?;
                if buf == 0 {
                    return Err(Errno::EFAULT);
                }
                copy_out(buf, &t)?;
                Ok(t.len() as i64)
            }
            Sysno::Chdir => chdir_to(absolute(AT_FDCWD, path(0)?)?),
            Sysno::Fchdir => {
                let dir = file(int(0))?
                    .ops()
                    .dir_path()
                    .ok_or(Errno::ENOTDIR)?
                    .to_vec();
                chdir_to(dir)
            }
            Sysno::Getcwd => {
                let mut c = with(|b| Ok(b.cwd.clone()))?;
                c.push(0);
                if ptr(1) < c.len() {
                    return Err(Errno::ERANGE);
                }
                copy_out(ptr(0), &c)?;
                Ok(c.len() as i64)
            }
            Sysno::Umask => with(|b| {
                let old = b.umask;
                b.umask = uint(0) & 0o777;
                Ok(i64::from(old))
            }),
            Sysno::RtSigaction => {
                let new = if ptr(1) == 0 {
                    None
                } else {
                    Some(read_arg(ptr(1) as *const KernelSigaction)?)
                };
                let old = sigaction(int(0), new, ptr(3))?;
                if ptr(2) != 0 {
                    write_arg(ptr(2) as *mut KernelSigaction, old)?;
                }
                Ok(0)
            }
            Sysno::RtSigprocmask => {
                let set = if ptr(1) == 0 {
                    None
                } else {
                    Some(read_arg(ptr(1) as *const SigSet)?)
                };
                let old = sigprocmask(int(0), set, ptr(3))?;
                if ptr(2) != 0 {
                    write_arg(ptr(2) as *mut SigSet, old)?;
                }
                Ok(0)
            }
            Sysno::Getpid | Sysno::Gettid => with(|b| Ok(i64::from(b.pid))),
            Sysno::Getppid => Ok(i64::from(crate::process::getpid())),
            Sysno::Getpgrp => with(|b| Ok(i64::from(b.pgid))),
            Sysno::Getpgid | Sysno::Getsid => with(|b| {
                let me = int(0) == 0 || int(0) == b.pid;
                if !me {
                    return Err(Errno::ESRCH);
                }
                Ok(i64::from(if sysno == Sysno::Getpgid {
                    b.pgid
                } else {
                    b.sid
                }))
            }),
            Sysno::Setpgid => with(|b| {
                if !(int(0) == 0 || int(0) == b.pid) {
                    return Err(Errno::ESRCH);
                }
                if int(1) < 0 {
                    return Err(Errno::EINVAL);
                }
                if b.sid == b.pid {
                    return Err(Errno::EPERM);
                }
                b.pgid = if int(1) == 0 { b.pid } else { int(1) };
                Ok(0)
            }),
            Sysno::Setsid => with(|b| {
                if b.pgid == b.pid {
                    return Err(Errno::EPERM);
                }
                b.pgid = b.pid;
                b.sid = b.pid;
                Ok(i64::from(b.pid))
            }),
            Sysno::Prctl => {
                const PR_SET_PDEATHSIG: i32 = 1;
                const PR_SET_NAME: i32 = 15;
                match int(0) {
                    // The child is in the app's job and ends with it; its
                    // name is its program's once it runs one.
                    PR_SET_PDEATHSIG | PR_SET_NAME => Ok(0),
                    _ => Err(Errno::EINVAL),
                }
            }
            Sysno::Execve => execve(path(0)?.to_vec(), ptr(1), ptr(2)),
            Sysno::Execveat => {
                let p = path(1)?;
                let target = if p.is_empty() && uint(4) & AT_EMPTY_PATH != 0 {
                    file(int(0))?.ops().path().ok_or(Errno::ENOENT)?
                } else {
                    absolute(int(0), p)?
                };
                execve(target, ptr(2), ptr(3))
            }
            Sysno::Prlimit64 if ptr(2) != 0 => Err(Errno::ENOSYS),
            // Time, memory and futexes act on what the child shares with
            // the parent anyway; signals sent by the child go to others.
            Sysno::ClockGettime
            | Sysno::ClockGetres
            | Sysno::Gettimeofday
            | Sysno::Nanosleep
            | Sysno::ClockNanosleep
            | Sysno::SchedYield
            | Sysno::SchedGetaffinity
            | Sysno::SchedGetscheduler
            | Sysno::SchedGetparam
            | Sysno::SchedGetPriorityMax
            | Sysno::SchedGetPriorityMin
            | Sysno::Uname
            | Sysno::Getrlimit
            | Sysno::Prlimit64
            | Sysno::Getgroups
            | Sysno::Mmap
            | Sysno::Munmap
            | Sysno::Mprotect
            | Sysno::Madvise
            | Sysno::Mremap
            | Sysno::Futex
            | Sysno::Kill
            | Sysno::Tgkill
            | Sysno::Tkill => plain(sysno, a),
            _ => Err(Errno::ENOSYS),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provisional_pids_are_odd_and_below_pid_max() {
        for _ in 0..3 {
            let p = provisional_pid();
            assert_eq!(p % 2, 1);
            assert!((p as u32) < crate::sysinfo::PID_MAX);
        }
    }

    #[test]
    fn the_child_has_its_own_descriptors_cwd_mask_and_actions() {
        let (r, w) = {
            let p = crate::pipe::pipe2(0).unwrap();
            (p[0], p[1])
        };
        let parent_mask = crate::signal::current().blocked();
        let parent_cwd = crate::fs::getcwd();
        begin().unwrap();
        assert!(active());
        // SAFETY: no pointer arguments.
        unsafe {
            // close and dup2 in the child.
            assert_eq!(syscall(Sysno::Close, [i64::from(r), 0, 0, 0, 0, 0]), Ok(0));
            assert_eq!(
                syscall(Sysno::Dup3, [i64::from(w), 1000, 0, 0, 0, 0]),
                Ok(1000)
            );
            assert_eq!(
                syscall(Sysno::Fcntl, [1000, i64::from(F_GETFD), 0, 0, 0, 0]),
                Ok(0)
            );
            assert_eq!(
                syscall(Sysno::Umask, [0o022, 0, 0, 0, 0, 0]),
                Ok(i64::from(crate::fs::modes::current_umask()))
            );
            // A call the child has no use for.
            assert_eq!(
                syscall(Sysno::Socket, [2, 1, 0, 0, 0, 0]),
                Err(Errno::ENOSYS)
            );
        }
        let mut set: SigSet = 1 << 9;
        let mut old: SigSet = 0;
        // SAFETY: valid pointers to sigsets.
        unsafe {
            syscall(
                Sysno::RtSigprocmask,
                [
                    i64::from(SIG_BLOCK),
                    &mut set as *mut SigSet as i64,
                    &mut old as *mut SigSet as i64,
                    8,
                    0,
                    0,
                ],
            )
            .unwrap();
        }
        assert_eq!(old, parent_mask);
        let pid = exit(3);
        assert!(!active());
        // The parent's table, mask and directory are unchanged.
        assert!(FDS.get(r).is_ok());
        assert!(FDS.get(1000).is_err());
        assert_eq!(crate::signal::current().blocked(), parent_mask);
        assert_eq!(crate::fs::getcwd(), parent_cwd);
        // The child is a zombie with status 3.
        let mut st = 0i32;
        // SAFETY: a valid out pointer.
        let got = unsafe {
            super::super::syscall(
                Sysno::Wait4,
                [i64::from(pid), &mut st as *mut i32 as i64, 0, 0, 0, 0],
            )
        };
        assert_eq!(got, Some(Ok(i64::from(pid))));
        assert_eq!(st, 3 << 8);
        FDS.close(r).unwrap();
        FDS.close(w).unwrap();
    }
}
