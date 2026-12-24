//! `long syscall(long number, ...)` with the Linux numbering of the build's
//! architecture ([`crate::linux::syscall_nr`]).
//!
//! Each argument is converted to the type the kernel declares for it (for
//! example `int` for a descriptor), so the unspecified upper bits of 32-bit
//! arguments passed through the variadic call are ignored, as the kernel
//! ignores them. Unknown numbers fail with `ENOSYS`.
//!
//! # Safety
//!
//! The pointer arguments must satisfy the contract of the system call named
//! by `number`, as for the corresponding exports.

use core::ffi::c_char;
use core::sync::atomic::AtomicU32;

use super::fs::{sys_fstat, sys_fstatat, sys_openat, sys_pread, sys_pwrite, sys_read, sys_write};
use super::mem::sys_mmap;
use super::time::{sys_clock_getres, sys_clock_gettime, sys_clock_nanosleep, sys_nanosleep};
use super::{guard, read_arg, write_arg};
use crate::errno::{Errno, SysResult};
use crate::fd::FDS;
use crate::linux::fcntl::{AT_FDCWD, AT_SYMLINK_NOFOLLOW};
use crate::linux::signal::{KernelSigaction, SigInfo, SigSet, StackT};
use crate::linux::syscall_nr::{NATIVE, Sysno};
use crate::linux::time::Timespec;
use crate::{fs, futex, mem, process, sched, signal};

/// Dispatches one system call. Arguments are the raw 64-bit values.
///
/// # Safety
///
/// See the module documentation.
pub(crate) unsafe fn dispatch(nr: i64, a: [i64; 6]) -> SysResult<i64> {
    let sysno = NATIVE.lookup(nr).ok_or(Errno::ENOSYS)?;
    // A vfork child's calls act on its own state (ADR 0225).
    // SAFETY: forwarded from this function's contract.
    if let Some(r) = unsafe { crate::child::intercept(sysno, a) } {
        return r;
    }
    // SAFETY: as above.
    unsafe { dispatch_plain(sysno, a) }
}

/// Dispatches one system call for the process (not a vfork child).
///
/// # Safety
///
/// See the module documentation.
pub(crate) unsafe fn dispatch_plain(sysno: Sysno, a: [i64; 6]) -> SysResult<i64> {
    let int = |i: usize| a[i] as i32;
    // SAFETY: path arguments are NUL-terminated strings (contract).
    let path = |p: usize| unsafe { super::path_arg(p as *const c_char) };
    let uint = |i: usize| a[i] as u32;
    let ptr = |i: usize| a[i] as usize;
    // SAFETY: for every call below, the pointer arguments are forwarded
    // under the contract of this function.
    unsafe {
        match sysno {
            Sysno::Read => sys_read(int(0), ptr(1) as _, ptr(2)),
            Sysno::Write => sys_write(int(0), ptr(1) as _, ptr(2)),
            Sysno::Pread64 => sys_pread(int(0), ptr(1) as _, ptr(2), a[3]),
            Sysno::Pwrite64 => sys_pwrite(int(0), ptr(1) as _, ptr(2), a[3]),
            Sysno::Open => sys_openat(AT_FDCWD, ptr(0) as *const c_char, uint(1), uint(2)),
            Sysno::Openat => sys_openat(int(0), ptr(1) as *const c_char, uint(2), uint(3)),
            Sysno::Close => fs::close(int(0)).map(|()| 0),
            Sysno::Lseek => fs::lseek(int(0), a[1], int(2)),
            Sysno::Fstat => sys_fstat(int(0), ptr(1) as _),
            Sysno::Newfstatat => sys_fstatat(int(0), ptr(1) as _, ptr(2) as _, uint(3)),
            Sysno::Stat => sys_fstatat(AT_FDCWD, ptr(0) as _, ptr(1) as _, 0),
            Sysno::Lstat => sys_fstatat(AT_FDCWD, ptr(0) as _, ptr(1) as _, AT_SYMLINK_NOFOLLOW),
            Sysno::Dup => FDS.dup_min(int(0), 0, false).map(i64::from),
            Sysno::Dup2 => FDS.dup2(int(0), int(1)).map(i64::from),
            Sysno::Dup3 => FDS.dup3(int(0), int(1), uint(2)).map(i64::from),
            Sysno::Fcntl => FDS.fcntl(int(0), int(1), a[2] as u64).map(i64::from),
            Sysno::Flock => crate::fs::locks::flock(int(0), int(1)).map(|()| 0),
            Sysno::Ioctl => crate::fd::ioctl(int(0), uint(1), ptr(2)),
            Sysno::Mmap => sys_mmap(ptr(0), ptr(1), uint(2), uint(3), int(4), a[5]),
            Sysno::Munmap => mem::munmap(ptr(0), ptr(1)).map(|()| 0),
            Sysno::Mprotect => mem::mprotect(ptr(0), ptr(1), uint(2)).map(|()| 0),
            Sysno::Madvise => mem::madvise(ptr(0), ptr(1), int(2)).map(|()| 0),
            Sysno::SchedYield => {
                process::sched_yield();
                Ok(0)
            }
            Sysno::Getpid => Ok(i64::from(process::getpid())),
            Sysno::Gettid => Ok(i64::from(process::gettid())),
            Sysno::Nanosleep => sys_nanosleep(ptr(0) as _, ptr(1) as _),
            Sysno::ClockGettime => sys_clock_gettime(int(0), ptr(1) as _),
            Sysno::ClockGetres => sys_clock_getres(int(0), ptr(1) as _),
            Sysno::ClockNanosleep => {
                sys_clock_nanosleep(int(0), int(1), ptr(2) as _, ptr(3) as _).map(|()| 0)
            }
            Sysno::Futex => sys_futex(ptr(0), int(1), uint(2), ptr(3), ptr(4), uint(5)),
            Sysno::Mremap => mem::mremap(ptr(0), ptr(1), ptr(2), uint(3)).map(|a| a as i64),
            Sysno::Getcwd => sys_getcwd(ptr(0) as *mut u8, ptr(1)),
            Sysno::Chdir => fs::chdir(super::path_arg(ptr(0) as *const c_char)?).map(|()| 0),
            Sysno::RtSigaction => sys_rt_sigaction(int(0), ptr(1) as _, ptr(2) as _, ptr(3)),
            Sysno::RtSigprocmask => sys_rt_sigprocmask(int(0), ptr(1) as _, ptr(2) as _, ptr(3)),
            Sysno::RtSigreturn => sys_rt_sigreturn(a[0] as u64),
            Sysno::RtSigpending => {
                if ptr(1) != 8 {
                    return Err(Errno::EINVAL);
                }
                write_arg(ptr(0) as *mut SigSet, signal::sigpending()).map(|()| 0)
            }
            Sysno::RtSigtimedwait => {
                sys_rt_sigtimedwait(ptr(0) as _, ptr(1) as _, ptr(2) as _, ptr(3))
            }
            Sysno::RtSigqueueinfo => {
                let info = queue_info(int(1), ptr(2) as _)?;
                signal::kill(int(0), int(1), Some(info)).map(|()| 0)
            }
            Sysno::RtTgsigqueueinfo => {
                let info = queue_info(int(2), ptr(3) as _)?;
                signal::tgkill(Some(int(0)), int(1), int(2), Some(info)).map(|()| 0)
            }
            Sysno::RtSigsuspend => {
                let m = read_arg(ptr(0) as *const SigSet)?;
                signal::sigsuspend(m, ptr(1)).map(|()| 0)
            }
            Sysno::Pause => signal::sigsuspend(signal::current().blocked(), 8).map(|()| 0),
            Sysno::Sigaltstack => sys_sigaltstack(ptr(0) as _, ptr(1) as _),
            Sysno::Kill => signal::kill(int(0), int(1), None).map(|()| 0),
            Sysno::Tkill => signal::tgkill(None, int(0), int(1), None).map(|()| 0),
            Sysno::Tgkill => signal::tgkill(Some(int(0)), int(1), int(2), None).map(|()| 0),
            Sysno::Getdents64 => sys_getdents64(int(0), ptr(1) as *mut u8, uint(2) as usize),
            Sysno::Unlinkat => fs::unlinkat(int(0), path(ptr(1))?, uint(2)).map(|()| 0),
            Sysno::Unlink => fs::unlinkat(AT_FDCWD, path(ptr(0))?, 0).map(|()| 0),
            Sysno::Rmdir => fs::unlinkat(AT_FDCWD, path(ptr(0))?, fs::AT_REMOVEDIR).map(|()| 0),
            Sysno::Mkdirat => fs::mkdirat(int(0), path(ptr(1))?, uint(2)).map(|()| 0),
            Sysno::Mkdir => fs::mkdirat(AT_FDCWD, path(ptr(0))?, uint(1)).map(|()| 0),
            Sysno::Mknodat => fs::mknodat(int(0), path(ptr(1))?, uint(2)).map(|()| 0),
            Sysno::Mknod => fs::mknodat(AT_FDCWD, path(ptr(0))?, uint(1)).map(|()| 0),
            Sysno::Renameat => {
                fs::renameat2(int(0), path(ptr(1))?, int(2), path(ptr(3))?, 0).map(|()| 0)
            }
            Sysno::Renameat2 => {
                fs::renameat2(int(0), path(ptr(1))?, int(2), path(ptr(3))?, uint(4)).map(|()| 0)
            }
            Sysno::Rename => {
                fs::renameat2(AT_FDCWD, path(ptr(0))?, AT_FDCWD, path(ptr(1))?, 0).map(|()| 0)
            }
            Sysno::Symlinkat => fs::symlinkat(path(ptr(0))?, int(1), path(ptr(2))?).map(|()| 0),
            Sysno::Symlink => fs::symlinkat(path(ptr(0))?, AT_FDCWD, path(ptr(1))?).map(|()| 0),
            Sysno::Readlinkat => sys_readlinkat(int(0), path(ptr(1))?, ptr(2) as *mut u8, a[3]),
            Sysno::Readlink => sys_readlinkat(AT_FDCWD, path(ptr(0))?, ptr(1) as *mut u8, a[2]),
            Sysno::Ftruncate => fs::ftruncate(int(0), a[1]).map(|()| 0),
            Sysno::Truncate => fs::truncate(path(ptr(0))?, a[1]).map(|()| 0),
            Sysno::Fsync | Sysno::Fdatasync => fs::fsync(int(0)).map(|()| 0),
            Sysno::Faccessat => fs::faccessat(int(0), path(ptr(1))?, int(2), 0).map(|()| 0),
            Sysno::Faccessat2 => fs::faccessat(int(0), path(ptr(1))?, int(2), uint(3)).map(|()| 0),
            Sysno::Access => fs::faccessat(AT_FDCWD, path(ptr(0))?, int(1), 0).map(|()| 0),
            Sysno::Prctl => {
                crate::process::prctl(int(0), a[1] as u64, a[2] as u64, a[3] as u64, a[4] as u64)
            }
            Sysno::SchedGetscheduler => sched::getscheduler(int(0)).map(i64::from),
            Sysno::SchedSetscheduler => {
                let prio = read_arg(ptr(2) as *const i32)?;
                sched::setscheduler(int(0), int(1), prio).map(|()| 0)
            }
            Sysno::SchedGetparam => {
                let prio = sched::getparam(int(0))?;
                write_arg(ptr(1) as *mut i32, prio).map(|()| 0)
            }
            Sysno::SchedSetparam => {
                let prio = read_arg(ptr(1) as *const i32)?;
                sched::setparam(int(0), prio).map(|()| 0)
            }
            Sysno::SchedGetPriorityMax => sched::priority_max(int(0)).map(i64::from),
            Sysno::SchedGetPriorityMin => sched::priority_min(int(0)).map(i64::from),
            Sysno::SchedGetaffinity => {
                let m = sched::getaffinity(int(0), ptr(1))?;
                if ptr(2) == 0 {
                    return Err(Errno::EFAULT);
                }
                core::ptr::copy_nonoverlapping(m.as_ptr(), ptr(2) as *mut u8, m.len());
                Ok(m.len() as i64)
            }
            Sysno::SchedSetaffinity => {
                if ptr(2) == 0 {
                    return Err(Errno::EFAULT);
                }
                let m = core::slice::from_raw_parts(ptr(2) as *const u8, ptr(1).min(1024));
                sched::setaffinity(int(0), m).map(|()| 0)
            }
            // Pipes, polling, timers, sockets, limits and modes.
            _ => super::syscall_ext::dispatch(sysno, a),
        }
    }
}

/// `getdents64(int, void*, unsigned int)`.
///
/// # Safety
///
/// `buf` is NULL or writable for `count` bytes.
unsafe fn sys_getdents64(fd: i32, buf: *mut u8, count: usize) -> SysResult<i64> {
    let data = fs::getdents64(fd, count)?;
    if !data.is_empty() {
        if buf.is_null() {
            return Err(Errno::EFAULT);
        }
        // SAFETY: the caller's buffer, `count` bytes (contract); the data
        // is at most `count` bytes.
        unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), buf, data.len()) };
    }
    Ok(data.len() as i64)
}

/// `readlinkat(int, const char*, char*, size_t)`.
///
/// # Safety
///
/// `buf` is NULL or writable for `size` bytes.
unsafe fn sys_readlinkat(dirfd: i32, path: &[u8], buf: *mut u8, size: i64) -> SysResult<i64> {
    if size <= 0 {
        return Err(Errno::EINVAL);
    }
    let t = fs::readlinkat(dirfd, path, size as usize)?;
    if buf.is_null() {
        return Err(Errno::EFAULT);
    }
    // SAFETY: the caller's buffer (contract); `t` is at most `size` bytes.
    unsafe { core::ptr::copy_nonoverlapping(t.as_ptr(), buf, t.len()) };
    Ok(t.len() as i64)
}

/// `rt_sigaction(int, const struct sigaction*, struct sigaction*, size_t)`.
///
/// # Safety
///
/// `act` and `old` are NULL or valid kernel `struct sigaction` pointers.
unsafe fn sys_rt_sigaction(
    sig: i32,
    act: *const KernelSigaction,
    old: *mut KernelSigaction,
    size: usize,
) -> SysResult<i64> {
    let new = if act.is_null() {
        None
    } else {
        // SAFETY: contract.
        Some(unsafe { read_arg(act) }?)
    };
    let prev = signal::sigaction(sig, new, size)?;
    if !old.is_null() {
        // SAFETY: contract.
        unsafe { write_arg(old, prev) }?;
    }
    Ok(0)
}

/// # Safety
///
/// `set` and `old` are NULL or valid `sigset_t` pointers.
unsafe fn sys_rt_sigprocmask(
    how: i32,
    set: *const SigSet,
    old: *mut SigSet,
    size: usize,
) -> SysResult<i64> {
    let new = if set.is_null() {
        None
    } else {
        // SAFETY: contract.
        Some(unsafe { read_arg(set) }?)
    };
    let prev = signal::sigprocmask(how, new, size)?;
    if !old.is_null() {
        // SAFETY: contract.
        unsafe { write_arg(old, prev) }?;
    }
    Ok(0)
}

/// `rt_sigreturn`: on x86_64 the Andruna `__restore_rt` passes the frame's
/// `ucontext_t` as the first argument. arm64 frames return through the lx
/// restorer, which needs no system call.
///
/// # Safety
///
/// `uc` is the `ucontext_t` of the calling thread's current signal frame.
unsafe fn sys_rt_sigreturn(uc: u64) -> SysResult<i64> {
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: contract.
        Err(unsafe { signal::sigreturn(uc) })
    }
    #[cfg(target_arch = "aarch64")]
    {
        let _ = uc;
        Err(Errno::ENOSYS)
    }
}

/// # Safety
///
/// `set` is a readable `sigset_t`, `info` NULL or a writable `siginfo_t`,
/// `timeout` NULL or a readable `struct timespec`.
unsafe fn sys_rt_sigtimedwait(
    set: *const SigSet,
    info: *mut SigInfo,
    timeout: *const Timespec,
    size: usize,
) -> SysResult<i64> {
    // SAFETY: contract.
    let s = unsafe { read_arg(set) }?;
    let t = if timeout.is_null() {
        None
    } else {
        // SAFETY: contract.
        Some(unsafe { read_arg(timeout) }?)
    };
    let got = signal::sigtimedwait(s, t.as_ref(), size)?;
    if !info.is_null() {
        // SAFETY: contract.
        unsafe { write_arg(info, got) }?;
    }
    Ok(i64::from(got.si_signo))
}

/// Reads the `siginfo_t` of `rt_sigqueueinfo` and `rt_tgsigqueueinfo`.
///
/// # Safety
///
/// `info` is NULL or a readable `siginfo_t`.
unsafe fn queue_info(sig: i32, info: *const SigInfo) -> SysResult<SigInfo> {
    // SAFETY: contract.
    let mut i = unsafe { read_arg(info) }?;
    signal::check_queue_info(&i)?;
    i.si_signo = sig;
    Ok(i)
}

/// # Safety
///
/// `ss` and `old` are NULL or valid `stack_t` pointers.
unsafe fn sys_sigaltstack(ss: *const StackT, old: *mut StackT) -> SysResult<i64> {
    // The caller's stack pointer: lx runs on the caller's stack.
    let marker = 0u8;
    let sp = core::ptr::addr_of!(marker) as u64;
    let new = if ss.is_null() {
        None
    } else {
        // SAFETY: contract.
        Some(unsafe { read_arg(ss) }?)
    };
    let prev = signal::sigaltstack(new, sp)?;
    if !old.is_null() {
        // SAFETY: contract.
        unsafe { write_arg(old, prev) }?;
    }
    Ok(0)
}

/// The `getcwd` system call: the path with its NUL, `ERANGE` if it does
/// not fit; returns the length written including the NUL.
///
/// # Safety
///
/// `buf` is NULL or writable for `size` bytes.
unsafe fn sys_getcwd(buf: *mut u8, size: usize) -> SysResult<i64> {
    let mut p = fs::getcwd();
    p.push(0);
    if buf.is_null() {
        return Err(Errno::EFAULT);
    }
    if p.len() > size {
        return Err(Errno::ERANGE);
    }
    // SAFETY: the caller's buffer, at least `p.len()` bytes (checked).
    unsafe { core::ptr::copy_nonoverlapping(p.as_ptr(), buf, p.len()) };
    Ok(p.len() as i64)
}

/// `futex(uint32_t* uaddr, int op, uint32_t val, const struct timespec*
/// timeout, uint32_t* uaddr2, uint32_t val3)`.
///
/// # Safety
///
/// `uaddr` is a futex word the caller owns, or NULL / misaligned (which is
/// rejected); `timeout` is NULL or a readable `struct timespec` for the wait
/// operations.
unsafe fn sys_futex(
    uaddr: usize,
    op: i32,
    val: u32,
    timeout: usize,
    uaddr2: usize,
    val3: u32,
) -> SysResult<i64> {
    use crate::linux::futex::{FUTEX_CMP_REQUEUE, FUTEX_REQUEUE, FUTEX_WAKE_OP};
    futex::check_uaddr(uaddr)?;
    // SAFETY: `uaddr` is non-NULL and 4-byte aligned, and the caller passes
    // a live futex word, which C code accesses atomically like `AtomicU32`.
    let word = unsafe { &*(uaddr as *const AtomicU32) };
    let cmd = op & crate::linux::futex::FUTEX_CMD_MASK;
    if matches!(cmd, FUTEX_REQUEUE | FUTEX_CMP_REQUEUE | FUTEX_WAKE_OP) {
        futex::check_uaddr(uaddr2)?;
        // SAFETY: as for `uaddr`.
        let word2 = unsafe { &*(uaddr2 as *const AtomicU32) };
        // The timeout argument carries `val2` for these operations.
        let val2 = timeout as u32;
        return match cmd {
            FUTEX_REQUEUE => futex::requeue(word, word2, val, val2, None),
            FUTEX_CMP_REQUEUE => futex::requeue(word, word2, val, val2, Some(val3)),
            _ => futex::wake_op(word, word2, val, val2, val3),
        };
    }
    let waits = matches!(
        cmd,
        crate::linux::futex::FUTEX_WAIT
            | crate::linux::futex::FUTEX_WAIT_BITSET
            | crate::linux::futex::FUTEX_LOCK_PI
            | crate::linux::futex::FUTEX_LOCK_PI2
    );
    let t = if waits && timeout != 0 {
        // SAFETY: a non-NULL timeout is a readable timespec (contract).
        Some(unsafe { read_arg(timeout as *const Timespec) }?)
    } else {
        None
    };
    futex::futex(word, op, val, t.as_ref(), val3)
}

/// [`syscall`] without delivering queued signals when the call returns:
/// for a host whose system call entry switches stacks, which delivers them
/// itself with [`signal::deliver_after_syscall`] once the caller's stack
/// is back in place. Returns -1 with `errno` set on failure, as
/// [`syscall`].
///
/// # Safety
///
/// See the module documentation.
pub unsafe fn syscall_without_delivery(number: i64, a: [i64; 6]) -> i64 {
    // SAFETY: forwarded from this function's contract.
    guard(|| unsafe { dispatch(number, a) })
}

/// `long syscall(long number, ...)`.
///
/// # Safety
///
/// See the module documentation.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn syscall(
    number: i64,
    a1: i64,
    a2: i64,
    a3: i64,
    a4: i64,
    a5: i64,
    a6: i64,
) -> i64 {
    // SAFETY: forwarded from this function's contract.
    let r = guard(|| unsafe { dispatch(number, [a1, a2, a3, a4, a5, a6]) });
    // Signals queued for this thread are delivered when the call returns.
    signal::deliver_at_syscall_exit();
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linux::futex::{FUTEX_PRIVATE_FLAG, FUTEX_WAKE};
    use crate::linux::mman::*;
    use crate::linux::syscall_nr::NATIVE;

    fn nr(s: Sysno) -> i64 {
        NATIVE.number(s).unwrap()
    }

    fn call(s: Sysno, a: [i64; 6]) -> SysResult<i64> {
        // SAFETY: the tests pass valid pointers or none.
        unsafe { dispatch(nr(s), a) }
    }

    #[test]
    fn unknown_number_is_enosys() {
        // SAFETY: no pointers are involved.
        assert_eq!(unsafe { dispatch(100_000, [0; 6]) }, Err(Errno::ENOSYS));
        // SAFETY: as above.
        assert_eq!(unsafe { syscall(-1, 0, 0, 0, 0, 0, 0) }, -1);
        assert_eq!(crate::errno::errno(), crate::linux::errno::ENOSYS);
    }

    #[test]
    fn identity_and_upper_bits_ignored() {
        assert_eq!(
            call(Sysno::Getpid, [0; 6]),
            Ok(i64::from(process::getpid()))
        );
        assert_eq!(
            call(Sysno::Gettid, [0; 6]),
            Ok(i64::from(process::gettid()))
        );
        // A descriptor with garbage in the upper 32 bits is still -1 -> EBADF.
        let fd = 0x1234_5678_ffff_ffffu64 as i64;
        assert_eq!(call(Sysno::Close, [fd, 0, 0, 0, 0, 0]), Err(Errno::EBADF));
    }

    #[test]
    fn futex_and_memory_through_syscall() {
        let w = AtomicU32::new(0);
        let op = i64::from(FUTEX_WAKE | FUTEX_PRIVATE_FLAG);
        let a = w.as_ptr() as i64;
        assert_eq!(call(Sysno::Futex, [a, op, 1, 0, 0, 0]), Ok(0));
        assert_eq!(call(Sysno::Futex, [0, op, 1, 0, 0, 0]), Err(Errno::EFAULT));
        assert_eq!(
            call(Sysno::Futex, [a + 1, op, 1, 0, 0, 0]),
            Err(Errno::EINVAL)
        );

        let len = 2 * PAGE_SIZE as i64;
        let flags = i64::from(MAP_PRIVATE | MAP_ANONYMOUS);
        let prot = i64::from(PROT_READ | PROT_WRITE);
        let p = call(Sysno::Mmap, [0, len, prot, flags, -1, 0]).unwrap();
        assert_eq!(call(Sysno::Mprotect, [p, len, 1, 0, 0, 0]), Ok(0));
        assert_eq!(call(Sysno::Madvise, [p, len, 4, 0, 0, 0]), Ok(0));
        // Grow in place or move, then shrink.
        assert_eq!(call(Sysno::Mprotect, [p, len, prot, 0, 0, 0]), Ok(0));
        let q = call(Sysno::Mremap, [p, len, 2 * len, 1, 0, 0]).unwrap();
        // SAFETY: the remapped range is readable and writable.
        unsafe { (q as *mut u8).add(2 * len as usize - 1).write(7) };
        assert_eq!(call(Sysno::Mremap, [q, 2 * len, len, 0, 0, 0]), Ok(q));
        assert_eq!(
            call(Sysno::Mremap, [q, len, len, 4, 0, 0]),
            Err(Errno::EINVAL)
        );
        let p = q;
        // Fork advice: no process is forked, nothing to do.
        assert_eq!(call(Sysno::Madvise, [p, len, 18, 0, 0, 0]), Ok(0));
        assert_eq!(call(Sysno::Madvise, [p, len, 19, 0, 0, 0]), Ok(0));
        assert_eq!(call(Sysno::Munmap, [p, len, 0, 0, 0, 0]), Ok(0));
    }

    #[test]
    fn clock_through_syscall() {
        let mut t = Timespec::default();
        let tp = &mut t as *mut Timespec as i64;
        assert_eq!(call(Sysno::ClockGettime, [1, tp, 0, 0, 0, 0]), Ok(0));
        assert!(t.tv_sec > 0 || t.tv_nsec > 0);
        assert_eq!(
            call(Sysno::ClockGettime, [1, 0, 0, 0, 0, 0]),
            Err(Errno::EFAULT)
        );
        assert_eq!(call(Sysno::ClockGetres, [1, 0, 0, 0, 0, 0]), Ok(0));
        let z = Timespec::default();
        let zp = &z as *const Timespec as i64;
        assert_eq!(call(Sysno::Nanosleep, [zp, 0, 0, 0, 0, 0]), Ok(0));
        assert_eq!(call(Sysno::ClockNanosleep, [1, 0, zp, 0, 0, 0]), Ok(0));
        assert_eq!(call(Sysno::SchedYield, [0; 6]), Ok(0));
    }

    /// The argument order of the calls that move file data.
    #[test]
    fn file_data_through_syscall() {
        use crate::linux::fcntl::{O_CREAT, O_RDWR};
        let d = fs::tests::test_dir("data-syscalls");
        let open = |n: &str| {
            let p = format!("{d}/{n}");
            fs::openat(AT_FDCWD, p.as_bytes(), O_RDWR | O_CREAT, 0o644).unwrap()
        };
        let (fa, fb) = (open("a"), open("b"));
        let (a, b) = (i64::from(fa), i64::from(fb));
        let (x, y) = (*b"0123", *b"456789");
        let iov = [[x.as_ptr() as i64, 4], [y.as_ptr() as i64, 6]];
        let v = iov.as_ptr() as i64;
        // The high half of the offset is only for 32-bit callers.
        assert_eq!(call(Sysno::Pwritev, [a, v, 2, 5, 7, 0]), Ok(10));
        assert_eq!(call(Sysno::Pwritev2, [a, v, 1, 0, 0, 0]), Ok(4));
        assert_eq!(
            call(Sysno::Pwritev, [a, v, 2, -1, 0, 0]),
            Err(Errno::EINVAL)
        );
        assert_eq!(
            call(Sysno::Pwritev2, [a, v, 2, 0, 0, 0x10]),
            Err(Errno::EOPNOTSUPP)
        );
        let (mut p, mut q) = ([0u8; 3], [0u8; 20]);
        let iov = [[p.as_mut_ptr() as i64, 3], [q.as_mut_ptr() as i64, 20]];
        let v = iov.as_ptr() as i64;
        assert_eq!(call(Sysno::Preadv, [a, v, 2, 4, 0, 0]), Ok(11));
        assert_eq!(&p, b"\x0001");
        assert_eq!(&q[..8], b"23456789");
        // Offset -1: the file's own, which the calls above left at 0.
        assert_eq!(call(Sysno::Preadv2, [a, v, 1, -1, -1, 0]), Ok(3));
        assert_eq!(&p, b"012");
        assert_eq!(fs::lseek(fa, 0, 1), Ok(3));

        let mut at = 5i64;
        let atp = &mut at as *mut i64 as i64;
        assert_eq!(call(Sysno::Sendfile, [b, a, atp, 4, 0, 0]), Ok(4));
        assert_eq!(at, 9);
        assert_eq!(call(Sysno::Sendfile, [b, a, 0, 1, 0, 0]), Ok(1));
        assert_eq!(fs::lseek(fa, 0, 1), Ok(4));
        let mut to = 20i64;
        let top = &mut to as *mut i64 as i64;
        assert_eq!(call(Sysno::CopyFileRange, [a, atp, b, top, 2, 0]), Ok(2));
        assert_eq!((at, to), (11, 22));
        let [r, w] = crate::pipe::pipe2(0).unwrap();
        let (rl, wl) = (i64::from(r), i64::from(w));
        assert_eq!(call(Sysno::Splice, [a, atp, wl, 0, 3, 0]), Ok(3));
        assert_eq!(call(Sysno::Splice, [rl, 0, b, top, 9, 0]), Ok(3));
        assert_eq!((at, to), (14, 25));

        assert_eq!(call(Sysno::Fallocate, [b, 0, 30, 20, 0, 0]), Ok(0));
        assert_eq!(fs::fstat(fb).unwrap().size, 50);
        assert_eq!(call(Sysno::Fadvise64, [b, 0, 0, 3, 0, 0]), Ok(0));
        assert_eq!(
            call(Sysno::Fadvise64, [b, 0, 0, 9, 0, 0]),
            Err(Errno::EINVAL)
        );
        assert_eq!(call(Sysno::Readahead, [b, 0, 10, 0, 0, 0]), Ok(0));
        assert_eq!(call(Sysno::SyncFileRange, [b, 0, 10, 2, 0, 0]), Ok(0));
        assert_eq!(call(Sysno::Syncfs, [b, 0, 0, 0, 0, 0]), Ok(0));
        assert_eq!(call(Sysno::Sync, [0; 6]), Ok(0));

        let p = std::ffi::CString::new(format!("{d}/fifo")).unwrap();
        let (at, p) = (i64::from(AT_FDCWD), p.as_ptr() as i64);
        assert_eq!(call(Sysno::Mknodat, [at, p, 0o010600, 0, 0, 0]), Ok(0));
        let mode = fs::fstatat(AT_FDCWD, format!("{d}/fifo").as_bytes(), 0);
        assert_eq!(mode.unwrap().mode, 0o010600);
        for fd in [fa, fb, r, w] {
            fs::close(fd).unwrap();
        }
    }

    #[test]
    fn getcwd_through_syscall() {
        let mut b = [0u8; 256];
        let n = call(Sysno::Getcwd, [b.as_mut_ptr() as i64, 256, 0, 0, 0, 0]).unwrap();
        assert!(n >= 2 && b[0] == b'/' && b[n as usize - 1] == 0);
        assert_eq!(
            call(Sysno::Getcwd, [b.as_mut_ptr() as i64, 1, 0, 0, 0, 0]),
            Err(Errno::ERANGE)
        );
        assert_eq!(
            call(Sysno::Getcwd, [0, 256, 0, 0, 0, 0]),
            Err(Errno::EFAULT)
        );
        assert_eq!(call(Sysno::Chdir, [0, 0, 0, 0, 0, 0]), Err(Errno::EFAULT));
    }
}
