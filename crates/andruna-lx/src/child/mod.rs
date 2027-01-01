//! Child processes (ADR 0225).
//!
//! A Windows process cannot be copied, so `fork` stays `ENOSYS`. What
//! apps use to run programs is `vfork` followed by `execve` (libcore's
//! `ProcessBuilder` and `Runtime.exec`, bionic's `posix_spawn`), and that
//! is emulated:
//!
//! - **`vfork`.** andruna-linker's `__andruna_vfork` returns twice on one
//!   thread ([`vfork_begin`]). While the thread runs the child, the
//!   child's system calls see their own descriptor table, working
//!   directory, umask, signal actions and mask, process group and a pid of
//!   their own (a provisional one, odd, so it is never a Windows pid);
//!   what the child changes does not touch the parent ([`vfork`]). Calls
//!   a `vfork` child has no business making fail with `ENOSYS`.
//! - **`execve`** in the child resolves the program (the policy of
//!   [`exec`]: system programs yes, the app's own files only up to target
//!   SDK 28, shared storage never) and starts it in a new `andruna-app
//!   --child` process: the same executable, so the same AppContainer
//!   token, job and capabilities, which the child inherits from this
//!   process. The new process gets a start record ([`start`]) with the
//!   program, its arguments and environment, the mount table, the
//!   properties, the ids, the signal state and the child's descriptors
//!   (files and streams as Windows handles; lx pipes through a Windows
//!   pipe and a copy thread here, [`pump`]). The parent then resumes with
//!   the new process's id as the child's pid.
//! - **The child table** ([`table`]): `wait4`/`waitid` (with `WNOHANG`,
//!   `WNOWAIT`, by pid, group or any), `SIGCHLD` when a child ends, `kill`
//!   to a child or a group, `/proc/<pid>` of a child, process groups and
//!   sessions as far as this process and its children go.
//!
//! # Deviations from Linux
//!
//! - `fork` (and clone without `CLONE_VM`) is `ENOSYS`.
//! - `execve` outside a `vfork` child runs the program in a new process
//!   too, and this one stays in its place until it ends ([`replace`]): the
//!   program sees another pid than its parent. In an app's process, and
//!   with other threads running, it is `ENOSYS`.
//! - The pid a `vfork` child sees for itself before `execve` is not the
//!   pid its parent gets (the program's process does not exist yet).
//! - Only descriptors of files, directories, devices, standard streams and
//!   lx pipes reach the program; others (sockets, eventfd, epoll, binder)
//!   are closed in it.
//! - A signal sent to a child takes its default action there (it ends,
//!   stops or continues the child), whatever handler the program set; a
//!   signal whose default action is to ignore it does nothing.
//! - `wait4` and `waitid` report ends only: stops and continues
//!   (`WUNTRACED`, `WCONTINUED`, `WSTOPPED`) are never reported.
//! - `rusage` of a child has its CPU times; the other fields are 0.

mod adopt;
pub mod exec;
mod pump;
mod replace;
mod spawn;
pub mod start;
pub mod status;
pub mod table;
mod vfork;

use std::path::PathBuf;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Mutex, RwLock};

use crate::errno::{Errno, SysResult};
use crate::ffi::path_arg;
use crate::linux::info::{Rusage, Timeval};
use crate::linux::signal::{SA_NOCLDWAIT, SIG_IGN, SIGCHLD, SIGCONT, SigInfo};
use crate::linux::syscall_nr::Sysno;
use crate::util::lock;

pub use adopt::{Adopted, adopt};
pub use status::End;
use status::*;
pub use table::Selector;
use table::{Child, Found, State, Table};

/// The children of this process.
static TABLE: Mutex<Table> = Mutex::new(Table::new());

/// Before this process ends: what it wrote to pipes its children read
/// reaches them, as it would on Linux. Waits 2 s at most, for a child that
/// does not read.
pub fn flush_pipes() {
    pump::drain(std::time::Duration::from_secs(2));
}

/// The app's target SDK (0 until the framework sets it).
static TARGET_SDK: AtomicI32 = AtomicI32::new(0);

/// The loader's library directories, handed to children.
static SEARCH: RwLock<Vec<PathBuf>> = RwLock::new(Vec::new());

/// Records the app's target SDK, on which what it may execute depends
/// (andruna-linker calls it when the framework sets it).
pub fn set_target_sdk(v: i32) {
    TARGET_SDK.store(v, Ordering::Relaxed);
}

pub(crate) fn target_sdk() -> i32 {
    TARGET_SDK.load(Ordering::Relaxed)
}

/// Records the loader's library directories (the host process sets them
/// once), so that a child's program finds the same libraries.
pub fn set_loader_search(dirs: &[PathBuf]) {
    *crate::util::write(&SEARCH) = dirs.to_vec();
}

pub(crate) fn loader_search() -> Vec<PathBuf> {
    crate::util::read(&SEARCH).clone()
}

/// What `/proc/<pid>` shows of a child.
#[derive(Clone, Debug)]
pub struct View {
    pub pid: i32,
    pub pgid: i32,
    pub sid: i32,
    pub exe: Vec<u8>,
    pub argv: Vec<Vec<u8>>,
    /// Ended and not waited for (a zombie).
    pub ended: bool,
}

/// The children's pids.
pub fn pids() -> Vec<i32> {
    lock(&TABLE).pids()
}

/// A child's `/proc` view.
pub fn view(pid: i32) -> Option<View> {
    let t = lock(&TABLE);
    let c = t.get(pid)?;
    Some(View {
        pid: c.pid,
        pgid: c.pgid,
        sid: c.sid,
        exe: c.exe.clone(),
        argv: c.argv.clone(),
        ended: matches!(c.state, State::Ended(_)),
    })
}

/// Whether a child leads or belongs to process group `pgid` in session
/// `sid` (a group this process may join with `setpgid`).
pub(crate) fn group_in_session(pgid: i32, sid: i32) -> bool {
    let t = lock(&TABLE);
    t.pids()
        .into_iter()
        .filter_map(|p| t.get(p))
        .any(|c| c.pgid == pgid && c.sid == sid)
}

pub(crate) fn add(c: Child) {
    lock(&TABLE).add(c);
}

pub(crate) fn forget(pid: i32) {
    lock(&TABLE).remove(pid);
}

/// Clock ticks (`USER_HZ`, 100 per second) of a time in 100 ns units.
fn ticks(t: u64) -> u64 {
    t / 100_000
}

/// Records that child `pid` ended: it becomes a zombie (or is reaped at
/// once when `SIGCHLD` is ignored or has `SA_NOCLDWAIT`), `SIGCHLD` is
/// sent, and waiters wake up. Nothing happens for a pid that is not a
/// child (one whose start failed and was forgotten).
pub(crate) fn ended(pid: i32, end: End, times: (u64, u64)) {
    let a = crate::signal::action(SIGCHLD);
    let auto_reap = a.handler == SIG_IGN || a.flags & SA_NOCLDWAIT != 0;
    {
        let mut t = lock(&TABLE);
        if !t.set_ended(pid, end, times) {
            return;
        }
        if auto_reap {
            t.remove(pid);
        }
    }
    crate::signal::queue_process(chld_info(
        pid,
        crate::process::uid(),
        end,
        ticks(times.0),
        ticks(times.1),
    ));
    crate::waitq::notify();
}

/// Sends `sig` to the children `sel` selects; returns how many it
/// selected (0: `ESRCH` for the caller unless it reached itself).
pub(crate) fn kill(sel: Selector, sig: i32) -> SysResult<usize> {
    let targets: Vec<(i32, Option<std::sync::Arc<crate::sys::child::Process>>)> = {
        let t = lock(&TABLE);
        t.pids()
            .into_iter()
            .filter_map(|p| t.get(p))
            .filter(|c| match sel {
                Selector::Any => true,
                Selector::Pid(p) => c.pid == p,
                Selector::Group(g) => c.pgid == g,
            })
            .map(|c| (c.pid, c.process.clone()))
            .collect()
    };
    if sig == 0 {
        return Ok(targets.len());
    }
    for (_, p) in &targets {
        // A zombie or a child that never had a process: nothing to do.
        let Some(p) = p else { continue };
        if sig == SIGCONT {
            let _ = p.resume();
        } else if crate::signal::stops_by_default(sig) {
            let _ = p.suspend();
        } else if crate::signal::ignored_by_default(sig) {
            // The default action ignores it.
        } else {
            // The child ends as the signal's default action ends it; its
            // exit code says so ([`crate::signal::signal_exit_code`]).
            let _ = p.resume();
            p.terminate(crate::signal::signal_exit_code(sig));
        }
    }
    Ok(targets.len())
}

/// Whether the calling thread runs a `vfork` child.
pub fn in_vfork_child() -> bool {
    vfork::active()
}

/// Starts a `vfork` child on the calling thread (andruna-linker's
/// `__andruna_vfork`).
pub fn vfork_begin() -> SysResult<()> {
    vfork::begin()
}

/// The `vfork` child on the calling thread exits with `code` before it
/// executed a program; returns its pid for the parent.
pub fn vfork_exit(code: i32) -> i32 {
    vfork::exit(code)
}

/// The pid of the program the `vfork` child on the calling thread just
/// started with `execve`, once; the child is then over.
pub fn take_exec() -> Option<i32> {
    vfork::take_exec()
}

/// System calls of a `vfork` child (`None`: not one; the call goes the
/// usual way).
///
/// # Safety
///
/// As for the system call dispatcher: pointer arguments satisfy the
/// contract of the call.
pub(crate) unsafe fn intercept(sysno: Sysno, a: [i64; 6]) -> Option<SysResult<i64>> {
    if !vfork::active() {
        return None;
    }
    // SAFETY: forwarded from this function's contract.
    Some(unsafe { vfork::syscall(sysno, a) })
}

/// The system calls of this module for a process (not a `vfork` child).
///
/// # Safety
///
/// As for [`intercept`].
pub(crate) unsafe fn syscall(sysno: Sysno, a: [i64; 6]) -> Option<SysResult<i64>> {
    let int = |i: usize| a[i] as i32;
    let ptr = |i: usize| a[i] as usize;
    // SAFETY: forwarded from this function's contract.
    Some(unsafe {
        match sysno {
            Sysno::Wait4 => wait4(int(0), ptr(1) as *mut i32, int(2), ptr(3) as *mut Rusage),
            Sysno::Waitid => waitid(
                int(0),
                int(1),
                ptr(2) as *mut SigInfo,
                int(3),
                ptr(4) as *mut Rusage,
            ),
            Sysno::Setpgid => setpgid(int(0), int(1)).map(|()| 0),
            Sysno::Getpgid => getpgid(int(0)).map(i64::from),
            Sysno::Getpgrp => Ok(i64::from(crate::process::pgid())),
            Sysno::Setsid => crate::process::setsid().map(i64::from),
            Sysno::Getsid => getsid(int(0)).map(i64::from),
            Sysno::Execve => path_arg(a[0] as *const core::ffi::c_char)
                .and_then(|p| replace::execve(p, ptr(1), ptr(2))),
            Sysno::Execveat => Err(Errno::ENOSYS),
            Sysno::Fchdir => fchdir(int(0)).map(|()| 0),
            Sysno::CloseRange => crate::fd::FDS
                .close_range(a[0] as u32, a[1] as u32, a[2] as u32)
                .map(|()| 0),
            _ => return None,
        }
    })
}

/// `fchdir`: the directory an open descriptor names.
fn fchdir(fd: i32) -> SysResult<()> {
    let f = crate::fd::FDS.get(fd)?;
    let dir = f.ops().dir_path().ok_or(Errno::ENOTDIR)?.to_vec();
    crate::fs::chdir(&dir)
}

/// The children `pid` selects for `wait4` and `kill`-like calls.
fn selector(pid: i32) -> Selector {
    match pid {
        -1 => Selector::Any,
        0 => Selector::Group(crate::process::pgid()),
        p if p < 0 => Selector::Group(p.checked_neg().unwrap_or(i32::MAX)),
        p => Selector::Pid(p),
    }
}

/// An ended child as wait reports it: pid, how it ended, CPU times.
type Reaped = (i32, End, (u64, u64));

/// Waits for an ended child: `Some((pid, end, times))`, or `None` for
/// `WNOHANG` with no ended child.
fn wait_for(sel: Selector, options: i32, exits: bool) -> SysResult<Option<Reaped>> {
    let reap = options & WNOWAIT == 0;
    crate::waitq::wait_until(None, || {
        let found = if exits {
            lock(&TABLE).find(sel, reap)
        } else if lock(&TABLE).any(sel) {
            // Only stops or continues were asked for, which are never
            // reported.
            Found::Running
        } else {
            Found::None
        };
        match found {
            Found::Ended { pid, end, times } => Ok(Some(Some((pid, end, times)))),
            Found::Running if options & WNOHANG != 0 => Ok(Some(None)),
            Found::Running => Ok(None),
            Found::None => Err(Errno::ECHILD),
        }
    })
}

fn rusage(times: (u64, u64)) -> Rusage {
    let tv = |t: u64| Timeval {
        tv_sec: (t / 10_000_000) as i64,
        tv_usec: ((t % 10_000_000) / 10) as i64,
    };
    Rusage {
        utime: tv(times.0),
        stime: tv(times.1),
        ..Rusage::default()
    }
}

/// `wait4(pid, wstatus, options, rusage)`.
///
/// # Safety
///
/// `status` and `ru` are null or writable.
unsafe fn wait4(pid: i32, status: *mut i32, options: i32, ru: *mut Rusage) -> SysResult<i64> {
    if options & !(WNOHANG | WUNTRACED | WCONTINUED | WLINUX) != 0 || pid == i32::MIN {
        return Err(Errno::EINVAL);
    }
    let Some((child, end, times)) = wait_for(selector(pid), options, true)? else {
        return Ok(0);
    };
    if !status.is_null() {
        // SAFETY: contract.
        unsafe { crate::ffi::write_arg(status, end.wait_status()) }?;
    }
    if !ru.is_null() {
        // SAFETY: contract.
        unsafe { crate::ffi::write_arg(ru, rusage(times)) }?;
    }
    Ok(i64::from(child))
}

/// `waitid(idtype, id, infop, options, rusage)`.
///
/// # Safety
///
/// `info` and `ru` are null or writable.
unsafe fn waitid(
    idtype: i32,
    id: i32,
    info: *mut SigInfo,
    options: i32,
    ru: *mut Rusage,
) -> SysResult<i64> {
    let known = WNOHANG | WUNTRACED | WEXITED | WCONTINUED | WNOWAIT | WLINUX;
    if options & !known != 0 || options & (WEXITED | WUNTRACED | WCONTINUED) == 0 {
        return Err(Errno::EINVAL);
    }
    let sel = match idtype {
        P_ALL => Selector::Any,
        P_PID if id > 0 => Selector::Pid(id),
        P_PGID if id > 0 => Selector::Group(id),
        P_PGID if id == 0 => Selector::Group(crate::process::pgid()),
        // There are no pidfds of children.
        P_PIDFD => return Err(Errno::EINVAL),
        _ => return Err(Errno::EINVAL),
    };
    let found = wait_for(sel, options, options & WEXITED != 0)?;
    let (si, times) = match found {
        Some((pid, end, times)) => (
            chld_info(
                pid,
                crate::process::uid(),
                end,
                ticks(times.0),
                ticks(times.1),
            ),
            times,
        ),
        // WNOHANG and nothing to report: Linux clears the structure.
        None => (SigInfo::default(), (0, 0)),
    };
    if !info.is_null() {
        // SAFETY: contract.
        unsafe { crate::ffi::write_arg(info, si) }?;
    }
    if !ru.is_null() {
        // SAFETY: contract.
        unsafe { crate::ffi::write_arg(ru, rusage(times)) }?;
    }
    Ok(0)
}

/// `setpgid(pid, pgid)` for this process or a child.
fn setpgid(pid: i32, pgid: i32) -> SysResult<()> {
    if pgid < 0 {
        return Err(Errno::EINVAL);
    }
    let me = crate::process::getpid();
    if pid == 0 || pid == me {
        return crate::process::setpgid_self(pgid);
    }
    // A child: Linux allows it until the child executes a program, which
    // every child here has done already.
    let t = lock(&TABLE);
    if t.get(pid).is_some() {
        Err(Errno::EACCES)
    } else {
        Err(Errno::ESRCH)
    }
}

fn getpgid(pid: i32) -> SysResult<i32> {
    if pid == 0 || pid == crate::process::getpid() {
        return Ok(crate::process::pgid());
    }
    lock(&TABLE).get(pid).map(|c| c.pgid).ok_or(Errno::ESRCH)
}

fn getsid(pid: i32) -> SysResult<i32> {
    if pid == 0 || pid == crate::process::getpid() {
        return Ok(crate::process::sid());
    }
    lock(&TABLE).get(pid).map(|c| c.sid).ok_or(Errno::ESRCH)
}

#[cfg(test)]
mod tests {
    use super::*;

    // The table is process-wide; these tests use pids no Windows process
    // has (odd, above any provisional pid).
    const A: i32 = 4_194_305;
    const B: i32 = 4_194_307;

    #[test]
    fn wait4_and_waitid_report_an_ended_child() {
        add(Child::without_process(A, 77, 77, State::Running));
        let mut st = -1i32;
        // SAFETY: valid out pointers.
        let r = unsafe { wait4(A, &mut st, WNOHANG, core::ptr::null_mut()) };
        assert_eq!(r, Ok(0));
        ended(A, End::Exited(7), (25_000_000, 0));
        let mut ru = Rusage::default();
        // SAFETY: as above.
        let r = unsafe { wait4(A, &mut st, 0, &mut ru) };
        assert_eq!(r, Ok(i64::from(A)));
        assert_eq!(st, 7 << 8);
        assert_eq!(ru.utime.tv_sec, 2);
        assert_eq!(ru.utime.tv_usec, 500_000);
        // Reaped: ECHILD from here on.
        // SAFETY: as above.
        let r = unsafe { wait4(A, &mut st, WNOHANG, core::ptr::null_mut()) };
        assert_eq!(r, Err(Errno::ECHILD));

        add(Child::without_process(B, 79, 79, State::Running));
        ended(
            B,
            End::Signaled {
                sig: crate::linux::signal::SIGTERM,
                core: false,
            },
            (0, 0),
        );
        let mut si = SigInfo::default();
        // WNOWAIT leaves the zombie.
        // SAFETY: as above.
        let r = unsafe {
            waitid(
                P_PGID,
                79,
                &mut si,
                WEXITED | WNOWAIT,
                core::ptr::null_mut(),
            )
        };
        assert_eq!(r, Ok(0));
        assert_eq!(si.si_code, CLD_KILLED);
        assert_eq!(si.fields[0] as u32 as i32, B);
        assert!(view(B).is_some_and(|v| v.ended));
        // SAFETY: as above.
        let r = unsafe { waitid(P_PID, B, &mut si, WEXITED, core::ptr::null_mut()) };
        assert_eq!(r, Ok(0));
        assert!(view(B).is_none());
        // Options without WEXITED, WSTOPPED or WCONTINUED are invalid.
        // SAFETY: as above.
        let r = unsafe { waitid(P_ALL, 0, &mut si, WNOHANG, core::ptr::null_mut()) };
        assert_eq!(r, Err(Errno::EINVAL));
    }

    #[test]
    fn selectors_of_wait4() {
        assert_eq!(selector(-1), Selector::Any);
        assert_eq!(selector(5), Selector::Pid(5));
        assert_eq!(selector(-9), Selector::Group(9));
        assert_eq!(selector(0), Selector::Group(crate::process::pgid()));
    }

    #[test]
    fn a_child_without_a_process_is_signaled_without_effect() {
        const C: i32 = 4_194_309;
        add(Child::without_process(C, 81, 81, State::Running));
        assert_eq!(kill(Selector::Pid(C), 0), Ok(1));
        assert_eq!(
            kill(Selector::Group(81), crate::linux::signal::SIGTERM),
            Ok(1)
        );
        assert_eq!(kill(Selector::Pid(C + 2), 0), Ok(0));
        forget(C);
        assert_eq!(kill(Selector::Pid(C), 0), Ok(0));
    }
}
