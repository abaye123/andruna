//! Signal tests. Handlers are guest-style functions (System V on x86_64),
//! entered through lx's real delivery path: the vectored exception hook,
//! the Linux frame, and `rt_sigreturn` through lx's restorer.

use core::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use windows::Win32::System::Diagnostics::Debug::CONTEXT;

use super::*;
use crate::linux::mman::*;

/// Actions are process-wide: signal tests run one at a time.
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    install_handler();
    lock(&SERIAL)
}

macro_rules! handler {
    ($name:ident, |$sig:ident, $info:ident, $uc:ident| $body:block) => {
        #[cfg(target_arch = "x86_64")]
        extern "sysv64" fn $name($sig: i32, $info: *mut SigInfo, $uc: *mut c_void) $body
        #[cfg(target_arch = "aarch64")]
        extern "C" fn $name($sig: i32, $info: *mut SigInfo, $uc: *mut c_void) $body
    };
}

fn set_action(sig: i32, h: usize, flags: u64) -> KernelSigaction {
    let a = KernelSigaction {
        handler: h as u64,
        flags: flags | SA_SIGINFO,
        restorer: 0,
        mask: 0,
    };
    sigaction(sig, Some(a), 8).unwrap()
}

fn restore(sig: i32, old: KernelSigaction) {
    sigaction(sig, Some(old), 8).unwrap();
}

fn uc_pc(uc: *mut c_void) -> u64 {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: the handler's ucontext.
    unsafe {
        (*(uc as *mut x86_64::UContext)).gregs[x86_64::REG_RIP] as u64
    }
    #[cfg(target_arch = "aarch64")]
    // SAFETY: the handler's ucontext.
    unsafe {
        (*(uc as *mut aarch64::UContext)).pc
    }
}

fn uc_sp(uc: *mut c_void) -> u64 {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: the handler's ucontext.
    unsafe {
        (*(uc as *mut x86_64::UContext)).gregs[x86_64::REG_RSP] as u64
    }
    #[cfg(target_arch = "aarch64")]
    // SAFETY: the handler's ucontext.
    unsafe {
        (*(uc as *mut aarch64::UContext)).sp
    }
}

fn uc_set_pc(uc: *mut c_void, pc: u64) {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: the handler's ucontext.
    unsafe {
        (*(uc as *mut x86_64::UContext)).gregs[x86_64::REG_RIP] = pc as i64
    }
    #[cfg(target_arch = "aarch64")]
    // SAFETY: the handler's ucontext.
    unsafe {
        (*(uc as *mut aarch64::UContext)).pc = pc
    }
}

fn uc_stack(uc: *mut c_void) -> StackT {
    // SAFETY: uc_stack is at offset 16 in both layouts.
    unsafe { ((uc as u64 + 16) as *const StackT).read() }
}

fn here() -> u64 {
    let m = 0u8;
    core::hint::black_box(&m) as *const u8 as u64
}

fn anon(len: usize, prot: u32) -> usize {
    crate::mem::mmap(0, len, prot, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0).unwrap()
}

#[test]
fn sigaction_rules() {
    let _g = serial();
    assert_eq!(
        sigaction(SIGKILL, Some(KernelSigaction::default()), 8),
        Err(Errno::EINVAL)
    );
    assert_eq!(sigaction(SIGSTOP, None, 8).map(|a| a.handler), Ok(SIG_DFL));
    assert_eq!(sigaction(0, None, 8), Err(Errno::EINVAL));
    assert_eq!(sigaction(65, None, 8), Err(Errno::EINVAL));
    assert_eq!(sigaction(SIGUSR1, None, 4), Err(Errno::EINVAL));
    let a = KernelSigaction {
        handler: 0x1234,
        flags: SA_SIGINFO | SA_RESTART,
        restorer: 0x5678,
        mask: sigbit(SIGUSR2) | sigbit(SIGKILL),
    };
    let old = sigaction(SIGPWR, Some(a), 8).unwrap();
    let got = sigaction(SIGPWR, Some(old), 8).unwrap();
    assert_eq!(got.handler, 0x1234);
    assert_eq!(got.restorer, 0x5678);
    // SIGKILL can never be in a handler mask.
    assert_eq!(got.mask, sigbit(SIGUSR2));
}

#[test]
fn procmask_and_altstack_rules() {
    let _g = serial();
    std::thread::spawn(|| {
        let full = !0u64;
        assert_eq!(sigprocmask(SIG_SETMASK, Some(full), 8), Ok(0));
        let m = sigprocmask(SIG_BLOCK, None, 8).unwrap();
        assert_eq!(m, full & !UNBLOCKABLE);
        assert_eq!(sigprocmask(SIG_UNBLOCK, Some(sigbit(SIGUSR1)), 8), Ok(m));
        assert_eq!(
            sigprocmask(SIG_BLOCK, None, 8).unwrap() & sigbit(SIGUSR1),
            0
        );
        assert_eq!(sigprocmask(7, Some(0), 8), Err(Errno::EINVAL));
        assert_eq!(sigprocmask(SIG_SETMASK, Some(0), 1), Err(Errno::EINVAL));

        let old = sigaltstack(None, here()).unwrap();
        assert_eq!(old.ss_flags, SS_DISABLE);
        let small = StackT {
            ss_sp: 0x10000,
            ss_flags: 0,
            _pad: 0,
            ss_size: 100,
        };
        assert_eq!(sigaltstack(Some(small), here()), Err(Errno::ENOMEM));
        let bad = StackT {
            ss_flags: 77,
            ss_size: 65536,
            ..small
        };
        assert_eq!(sigaltstack(Some(bad), here()), Err(Errno::EINVAL));
        let ok = StackT {
            ss_size: 65536,
            ss_flags: SS_AUTODISARM,
            ..small
        };
        assert!(sigaltstack(Some(ok), here()).is_ok());
        let cur = sigaltstack(None, here()).unwrap();
        assert_eq!(
            (cur.ss_sp, cur.ss_size, cur.ss_flags),
            (0x10000, 65536, SS_AUTODISARM)
        );
        // Being on the stack is reported and prevents changes.
        let on = sigaltstack(None, 0x10000 + 100).unwrap();
        assert_eq!(on.ss_flags, SS_ONSTACK);
        assert_eq!(sigaltstack(Some(ok), 0x10000 + 100), Err(Errno::EPERM));
        let off = StackT {
            ss_flags: SS_DISABLE,
            ..small
        };
        sigaltstack(Some(off), here()).unwrap();
        assert_eq!(sigaltstack(None, here()).unwrap().ss_flags, SS_DISABLE);
    })
    .join()
    .unwrap();
}

// ---- synchronous faults -------------------------------------------------------

static SEGV_ADDR: AtomicU64 = AtomicU64::new(0);
static SEGV_CODE: AtomicI32 = AtomicI32::new(0);
static SEGV_HANDLER_SP: AtomicU64 = AtomicU64::new(0);
static SEGV_UC_FLAGS: AtomicI32 = AtomicI32::new(0);
static SEGV_MASK: AtomicU64 = AtomicU64::new(0);
static FIX_PAGE: AtomicU64 = AtomicU64::new(0);

handler!(segv_fix, |sig, info, uc| {
    assert_eq!(sig, SIGSEGV);
    // SAFETY: the frame's siginfo.
    let i = unsafe { &*info };
    SEGV_ADDR.store(i.addr(), Ordering::SeqCst);
    SEGV_CODE.store(i.si_code, Ordering::SeqCst);
    SEGV_HANDLER_SP.store(here(), Ordering::SeqCst);
    SEGV_UC_FLAGS.store(uc_stack(uc).ss_flags, Ordering::SeqCst);
    SEGV_MASK.store(current().blocked(), Ordering::SeqCst);
    // Make the page accessible; returning re-executes the access.
    crate::mem::mprotect(
        FIX_PAGE.load(Ordering::SeqCst) as usize,
        PAGE_SIZE,
        PROT_READ | PROT_WRITE,
    )
    .unwrap();
});

#[test]
fn segv_on_alternate_stack_and_resume() {
    let _g = serial();
    let old = set_action(SIGSEGV, segv_fix as usize, SA_ONSTACK);
    std::thread::spawn(|| {
        let alt = anon(64 << 10, PROT_READ | PROT_WRITE);
        sigaltstack(
            Some(StackT {
                ss_sp: alt as u64,
                ss_flags: 0,
                _pad: 0,
                ss_size: 64 << 10,
            }),
            here(),
        )
        .unwrap();
        let page = anon(PAGE_SIZE, PROT_READ);
        FIX_PAGE.store(page as u64, Ordering::SeqCst);
        let mask_before = current().blocked();
        // SAFETY: the page is mapped; the write faults (read-only) and the
        // handler makes it writable.
        unsafe { core::ptr::write_volatile((page + 8) as *mut u64, 42) };
        // SAFETY: as above, now writable.
        let v = unsafe { core::ptr::read_volatile((page + 8) as *const u64) };
        assert_eq!(v, 42);
        assert_eq!(SEGV_ADDR.load(Ordering::SeqCst), page as u64 + 8);
        assert_eq!(SEGV_CODE.load(Ordering::SeqCst), SEGV_ACCERR);
        // The fault is kept for the report of an end that may follow,
        // with the code at the faulting instruction.
        let n = super::last_fault().expect("the fault is noted");
        assert_eq!(
            (n.sig, n.code, n.addr, n.write),
            (SIGSEGV, SEGV_ACCERR, page as u64 + 8, true)
        );
        assert!(super::code_at(n.pc).is_some(), "code at {:#x}", n.pc);
        assert_eq!(super::code_at(0), None, "unmapped");
        let hsp = SEGV_HANDLER_SP.load(Ordering::SeqCst);
        assert!(
            hsp > alt as u64 && hsp < alt as u64 + (64 << 10),
            "handler ran on the alternate stack"
        );
        assert_eq!(SEGV_UC_FLAGS.load(Ordering::SeqCst), 0);
        // The signal is blocked inside its handler and unblocked after.
        assert_ne!(SEGV_MASK.load(Ordering::SeqCst) & sigbit(SIGSEGV), 0);
        assert_eq!(current().blocked(), mask_before);
        crate::mem::munmap(page, PAGE_SIZE).unwrap();

        // Unmapped memory: SEGV_MAPERR, handler on the same stack without
        // SA_ONSTACK.
        set_action(SIGSEGV, segv_fix as usize, 0);
        let page = anon(PAGE_SIZE, PROT_NONE);
        FIX_PAGE.store(page as u64, Ordering::SeqCst);
        // SAFETY: a PROT_NONE lx mapping (reserved, not committed); the
        // handler makes it accessible.
        unsafe { core::ptr::write_volatile(page as *mut u64, 1) };
        assert_eq!(
            SEGV_CODE.load(Ordering::SeqCst),
            SEGV_ACCERR,
            "PROT_NONE mapping is mapped"
        );
        let hsp = SEGV_HANDLER_SP.load(Ordering::SeqCst);
        assert!(!(hsp > alt as u64 && hsp < alt as u64 + (64 << 10)));
        crate::mem::munmap(page, PAGE_SIZE).unwrap();
        crate::mem::munmap(alt, 64 << 10).unwrap();
    })
    .join()
    .unwrap();
    restore(SIGSEGV, old);
}

static ILL_PC: AtomicU64 = AtomicU64::new(0);

handler!(ill_skip, |sig, _info, uc| {
    assert_eq!(sig, SIGILL);
    let pc = uc_pc(uc);
    ILL_PC.store(pc, Ordering::SeqCst);
    // ud2 is 2 bytes, udf 4.
    let len = if cfg!(target_arch = "x86_64") { 2 } else { 4 };
    uc_set_pc(uc, pc + len);
});

#[test]
fn sigill_handler_changes_the_context() {
    let _g = serial();
    let old = set_action(SIGILL, ill_skip as usize, 0);
    let r: u64;
    #[cfg(target_arch = "x86_64")]
    // SAFETY: ud2 raises SIGILL; the handler skips it.
    unsafe {
        core::arch::asm!("mov eax, 7", "ud2", "add eax, 1", out("rax") r)
    };
    #[cfg(target_arch = "aarch64")]
    // SAFETY: udf raises SIGILL; the handler skips it.
    unsafe {
        core::arch::asm!("mov x0, #7", "udf #0", "add x0, x0, #1", out("x0") r)
    };
    assert_eq!(r, 8);
    assert_ne!(ILL_PC.load(Ordering::SeqCst), 0);
    restore(SIGILL, old);
}

// ---- queued signals ---------------------------------------------------------

static USR_COUNT: AtomicI32 = AtomicI32::new(0);
static USR_INFO_PID: AtomicI32 = AtomicI32::new(0);

handler!(usr_count, |_sig, info, _uc| {
    // SAFETY: the frame's siginfo.
    USR_INFO_PID.store(unsafe { (*info).fields[0] } as u32 as i32, Ordering::SeqCst);
    USR_COUNT.fetch_add(1, Ordering::SeqCst);
});

#[test]
fn tgkill_self_runs_handler_at_syscall_exit() {
    let _g = serial();
    let old = set_action(SIGUSR1, usr_count as usize, 0);
    std::thread::spawn(|| {
        USR_COUNT.store(0, Ordering::SeqCst);
        let me = crate::process::gettid();
        // Blocked: stays pending.
        sigprocmask(SIG_BLOCK, Some(sigbit(SIGUSR1)), 8).unwrap();
        tgkill(Some(crate::process::getpid()), me, SIGUSR1, None).unwrap();
        deliver_at_syscall_exit();
        assert_eq!(USR_COUNT.load(Ordering::SeqCst), 0);
        assert_eq!(sigpending(), sigbit(SIGUSR1));
        // A second instance of a standard signal does not queue.
        tgkill(None, me, SIGUSR1, None).unwrap();
        sigprocmask(SIG_UNBLOCK, Some(sigbit(SIGUSR1)), 8).unwrap();
        deliver_at_syscall_exit();
        assert_eq!(USR_COUNT.load(Ordering::SeqCst), 1);
        assert_eq!(
            USR_INFO_PID.load(Ordering::SeqCst),
            crate::process::getpid()
        );
        assert_eq!(sigpending(), 0);
        assert_eq!(current().blocked() & sigbit(SIGUSR1), 0);
        // Errors.
        assert_eq!(tgkill(Some(1), me, SIGUSR1, None), Err(Errno::ESRCH));
        assert_eq!(tgkill(None, me, 99, None), Err(Errno::EINVAL));
        assert_eq!(kill(1, 0, None), Err(Errno::ESRCH));
        assert_eq!(kill(crate::process::getpid(), 0, None), Ok(()));
    })
    .join()
    .unwrap();
    restore(SIGUSR1, old);
}

/// At the end of a system call on a stack with no room for an exception,
/// the handler's registers take the place of the caller's: the frame is on
/// the alternate stack, and the caller's stack is not touched.
#[test]
fn a_handler_is_prepared_for_a_caller_on_another_stack() {
    use windows::Win32::System::Diagnostics::Debug::RtlCaptureContext;

    #[repr(C, align(64))]
    struct Record(CONTEXT);
    fn at(ctx: &mut CONTEXT) -> (&mut u64, &mut u64) {
        #[cfg(target_arch = "x86_64")]
        return (&mut ctx.Rip, &mut ctx.Rsp);
        #[cfg(target_arch = "aarch64")]
        return (&mut ctx.Pc, &mut ctx.Sp);
    }

    let _g = serial();
    let old = set_action(SIGUSR1, usr_count as usize, SA_ONSTACK);
    std::thread::spawn(|| {
        const LEN: usize = 64 << 10;
        let rw = PROT_READ | PROT_WRITE;
        let (alternate, own) = (anon(LEN, rw) as u64, anon(LEN, rw) as u64);
        let ss = StackT {
            ss_sp: alternate,
            ss_flags: 0,
            _pad: 0,
            ss_size: LEN as u64,
        };
        sigaltstack(Some(ss), 0).unwrap();
        let b = crate::stack::bounds();
        let mut r = Record(CONTEXT::default());
        // SAFETY: a context record.
        unsafe { RtlCaptureContext(&mut r.0) };
        let sp = own + 2048;
        *at(&mut r.0).1 = sp;
        // SAFETY: the record of this thread, with another stack.
        assert!(unsafe { start_handler(&mut r.0, b) }.is_none());
        let me = crate::process::gettid();
        tgkill(None, me, SIGUSR1, None).unwrap();
        assert!(waiting());
        // SAFETY: as before.
        let next = unsafe { start_handler(&mut r.0, b) }.expect("a handler");
        let (pc, frame) = at(&mut r.0);
        assert_eq!(*pc, usr_count as usize as u64);
        let on_alternate = alternate..alternate + LEN as u64;
        assert!(on_alternate.contains(frame), "{frame:#x}");
        assert!(next.base >= on_alternate.end && next.limit <= alternate);
        assert_eq!(crate::stack::bounds(), b, "until the thread goes on");
        assert_ne!(current().blocked() & sigbit(SIGUSR1), 0);
        // SAFETY: the mapping made above.
        let written = unsafe { core::slice::from_raw_parts(own as *const u8, LEN) }
            .iter()
            .filter(|&&b| b != 0)
            .count();
        assert_eq!(written, 0, "bytes on the caller's stack");
        assert_eq!(sigpending(), 0);
        for m in [alternate, own] {
            crate::mem::munmap(m as usize, LEN).unwrap();
        }
    })
    .join()
    .unwrap();
    restore(SIGUSR1, old);
}

#[test]
fn sigtimedwait_takes_a_signal_from_another_thread() {
    let _g = serial();
    let (tx, rx) = std::sync::mpsc::channel();
    let waiter = std::thread::spawn(move || {
        sigprocmask(SIG_BLOCK, Some(sigbit(SIGUSR2)), 8).unwrap();
        tx.send(crate::process::gettid()).unwrap();
        let i = sigtimedwait(sigbit(SIGUSR2), None, 8).unwrap();
        let none = sigtimedwait(sigbit(SIGUSR2), Some(&Timespec::default()), 8);
        (i.si_signo, i.si_code, none)
    });
    let tid = rx.recv().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(50));
    tgkill(None, tid, SIGUSR2, None).unwrap();
    let (sig, code, none) = waiter.join().unwrap();
    assert_eq!((sig, code), (SIGUSR2, SI_TKILL));
    assert_eq!(none, Err(Errno::EAGAIN));
}

#[test]
fn futex_wait_is_interrupted() {
    let _g = serial();
    let old = set_action(SIGUSR1, usr_count as usize, 0);
    USR_COUNT.store(0, Ordering::SeqCst);
    let (tx, rx) = std::sync::mpsc::channel();
    let waiter = std::thread::spawn(move || {
        let _ = current();
        tx.send(crate::process::gettid()).unwrap();
        let w = std::sync::atomic::AtomicU32::new(0);
        let r = crate::futex::wait(&w, 0, None);
        deliver_at_syscall_exit();
        r
    });
    let tid = rx.recv().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(50));
    tgkill(None, tid, SIGUSR1, None).unwrap();
    assert_eq!(waiter.join().unwrap(), Err(Errno::EINTR));
    assert_eq!(USR_COUNT.load(Ordering::SeqCst), 1);
    restore(SIGUSR1, old);
}

/// A process-directed signal interrupts one of the threads that can take
/// it, not every one a sender woke: the bionic test
/// `time.timer_create_SIGEV_SIGNAL` saw its `usleep` end at once with no
/// handler run when another thread took the timer's signal.
///
/// A process-directed signal may go to any thread of the process that does
/// not block it, as on Linux; in this test binary other tests' threads
/// sleep in lx too and took it now and then. So the test runs alone, in a
/// copy of this test process.
#[test]
fn process_signal_interrupts_one_sleeping_thread() {
    const CHILD: &str = "ANDRUNA_LX_TEST_ALONE";
    if std::env::var_os(CHILD).is_none() {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "signal::tests::process_signal_interrupts_one_sleeping_thread",
                "--exact",
                "--test-threads=1",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success() && text.contains("1 passed"), "{text}");
        return;
    }
    let _g = serial();
    let old = set_action(SIGUSR1, usr_count as usize, 0);
    USR_COUNT.store(0, Ordering::SeqCst);
    let word = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    let (tx, rx) = std::sync::mpsc::channel();
    // One thread in a futex wait, one in a timed sleep (nanosleep's path).
    let w = word.clone();
    let tx1 = tx.clone();
    let futex_waiter = std::thread::spawn(move || {
        let _ = current();
        tx1.send(()).unwrap();
        // As a futex user does: wait until the word changes (a wake-up
        // without a change is allowed to be spurious).
        let mut eintr = false;
        while w.load(Ordering::SeqCst) == 0 {
            if crate::futex::wait(&w, 0, None) == Err(Errno::EINTR) {
                eintr = true;
            }
            deliver_at_syscall_exit();
        }
        eintr
    });
    let sleeper = std::thread::spawn(move || {
        let _ = current();
        tx.send(()).unwrap();
        let t0 = std::time::Instant::now();
        let r = crate::time::nanosleep(&Timespec {
            tv_sec: 1,
            tv_nsec: 0,
        });
        deliver_at_syscall_exit();
        (r.is_err(), t0.elapsed())
    });
    rx.recv().unwrap();
    rx.recv().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(50));
    // The sender blocks the signal, so it is queued for the process.
    let mask = sigprocmask(SIG_BLOCK, Some(sigbit(SIGUSR1)), 8).unwrap();
    kill(crate::process::getpid(), SIGUSR1, None).unwrap();
    sigprocmask(SIG_SETMASK, Some(mask), 8).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(200));
    word.store(1, Ordering::SeqCst);
    crate::futex::wake(word.as_ptr() as usize, 1);
    let futex_eintr = futex_waiter.join().unwrap();
    let (slept_eintr, slept) = sleeper.join().unwrap();
    assert_eq!(USR_COUNT.load(Ordering::SeqCst), 1);
    assert!(futex_eintr != slept_eintr, "{futex_eintr} {slept_eintr}");
    if futex_eintr {
        // The futex waiter took it; the sleeper slept its whole second.
        assert!(slept >= std::time::Duration::from_millis(990), "{slept:?}");
    } else {
        assert!(slept < std::time::Duration::from_millis(900), "{slept:?}");
    }
    restore(SIGUSR1, old);
}

// ---- stack overflow ---------------------------------------------------------

/// ART's implicit check: every frame probes `GAP` bytes below its stack
/// pointer; the protected region at the stack bottom makes the probe fault.
/// The values are ART's build settings (`ART_STACK_OVERFLOW_GAP_*` in
/// aosp/modules/libartbase.cmake; ADR 0205 for x86_64).
#[cfg(target_arch = "x86_64")]
const GAP: u64 = 20 << 10;
/// ART's arm64 gap must be raised for Windows (S1: dispatch uses 7.1 KiB).
#[cfg(target_arch = "aarch64")]
const GAP: u64 = 16 << 10;

/// What must stay free of the gap: the host's own frames around lx's
/// handler (andruna-linker) and Windows versions with larger frames.
const MARGIN: u64 = 2 << 10;

/// Overflows of one measurement.
const OVERFLOWS: usize = 100;

static STOP: AtomicBool = AtomicBool::new(false);
static PROTECTED: AtomicU64 = AtomicU64::new(0);
static FAULT_SP: AtomicU64 = AtomicU64::new(0);
static FAULT_ADDR: AtomicU64 = AtomicU64::new(0);
static OVERFLOW_HANDLER_SP: AtomicU64 = AtomicU64::new(0);
/// The address of Windows' context record of the overflow.
static FAULT_CONTEXT: AtomicU64 = AtomicU64::new(0);
/// The size of the extended processor state in it (`CONTEXT_EX.XState`).
static FAULT_XSTATE: AtomicU64 = AtomicU64::new(0);
/// The distance the recursion probes below its stack pointer.
static PROBE: AtomicU64 = AtomicU64::new(GAP);
const PROTECTED_LEN: usize = 16 << 10;

handler!(overflow, |_sig, info, uc| {
    FAULT_SP.store(uc_sp(uc), Ordering::SeqCst);
    // SAFETY: the frame's siginfo.
    FAULT_ADDR.store(unsafe { (*info).addr() }, Ordering::SeqCst);
    OVERFLOW_HANDLER_SP.store(here(), Ordering::SeqCst);
    // SAFETY: the running handler's frame.
    let context = unsafe { super::frame::exception_context(uc as u64) };
    FAULT_CONTEXT.store(context, Ordering::SeqCst);
    // SAFETY: the dispatcher places a CONTEXT_EX right after the CONTEXT;
    // its last word is the length of the XState chunk.
    let xstate =
        unsafe { ((context as usize + size_of::<CONTEXT>() + 20) as *const u32).read_unaligned() };
    FAULT_XSTATE.store(u64::from(xstate), Ordering::SeqCst);
    STOP.store(true, Ordering::SeqCst);
    crate::mem::mprotect(
        PROTECTED.load(Ordering::SeqCst) as usize,
        PROTECTED_LEN,
        PROT_READ | PROT_WRITE,
    )
    .unwrap();
});

#[inline(never)]
extern "C" fn recurse(depth: u64) -> u64 {
    let mut pad = [0u8; 192];
    let probe = PROBE.load(Ordering::Relaxed);
    #[cfg(target_arch = "x86_64")]
    // SAFETY: reads the stack `probe` bytes below rsp, as ART's probe does.
    unsafe {
        core::arch::asm!("neg {p}", "test qword ptr [rsp + {p}], rax", p = inout(reg) probe => _)
    };
    #[cfg(target_arch = "aarch64")]
    // SAFETY: as above.
    unsafe {
        core::arch::asm!("sub {p}, sp, {p}", "ldr {p}, [{p}]", p = inout(reg) probe => _)
    };
    if STOP.load(Ordering::SeqCst) {
        return depth;
    }
    pad[(depth % 192) as usize] = depth as u8;
    let r = recurse(core::hint::black_box(depth + 1));
    core::hint::black_box(&pad);
    r
}

extern "C" fn run_recursion(_: u64) {
    #[cfg(target_arch = "x86_64")]
    use_wide_registers();
    recurse(0);
}

/// XCR0, the processor state Windows enabled (0 without XSAVE).
#[cfg(target_arch = "x86_64")]
fn enabled_xstate() -> u64 {
    use core::arch::x86_64::{__cpuid, _xgetbv};
    #[target_feature(enable = "xsave")]
    fn xcr0() -> u64 {
        // SAFETY: the caller checked OSXSAVE; register 0 always exists.
        unsafe { _xgetbv(0) }
    }
    // SAFETY: every x86-64 processor has CPUID.
    if unsafe { __cpuid(1) }.ecx & (1 << 27) == 0 {
        return 0;
    }
    // SAFETY: OSXSAVE is set, so `xgetbv` is usable.
    unsafe { xcr0() }
}

/// Leaves the AVX and AVX-512 registers in use, so that the exception
/// context carries all the state this processor can put there.
#[cfg(target_arch = "x86_64")]
fn use_wide_registers() {
    #[unsafe(naked)]
    extern "C" fn avx() {
        core::arch::naked_asm!("vcmptrueps ymm0, ymm0, ymm0", "ret")
    }
    // zmm0, zmm16 and k1 are volatile in the Windows convention and lie in
    // the three AVX-512 state components.
    #[unsafe(naked)]
    extern "C" fn avx512() {
        core::arch::naked_asm!(
            "vpternlogd zmm0, zmm0, zmm0, 0xff",
            "vpternlogd zmm16, zmm16, zmm16, 0xff",
            "kxnorw k1, k1, k1",
            "ret",
        )
    }
    let x = enabled_xstate();
    if x & 0x6 == 0x6 {
        avx();
    }
    if x & 0xe6 == 0xe6 {
        avx512();
    }
}

/// The processor and its state, for the measurement's report.
fn processor() -> String {
    #[cfg(target_arch = "x86_64")]
    {
        use core::arch::x86_64::{__cpuid, __cpuid_count};
        let mut name = Vec::new();
        for leaf in 0x8000_0002..=0x8000_0004u32 {
            // SAFETY: every x86-64 processor has these leaves.
            let r = unsafe { __cpuid(leaf) };
            for w in [r.eax, r.ebx, r.ecx, r.edx] {
                name.extend(w.to_le_bytes());
            }
        }
        let name = String::from_utf8_lossy(&name);
        // SAFETY: leaf 13 reads as zero where it does not exist.
        let area = unsafe { __cpuid_count(13, 0) }.ebx;
        format!(
            "{}, XCR0 {:#x}, XSAVE area {area} bytes",
            name.trim_matches(['\0', ' ']),
            enabled_xstate()
        )
    }
    #[cfg(not(target_arch = "x86_64"))]
    "arm64".to_string()
}

#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
unsafe extern "C" fn on_stack(top: u64, f: extern "C" fn(u64), arg: u64) {
    core::arch::naked_asm!(
        "push rbp",
        "mov rbp, rsp",
        "mov rsp, rcx",
        "sub rsp, 32",
        "mov rcx, r8",
        "call rdx",
        "mov rsp, rbp",
        "pop rbp",
        "ret",
    )
}

#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
unsafe extern "C" fn on_stack(top: u64, f: extern "C" fn(u64), arg: u64) {
    core::arch::naked_asm!(
        "stp x29, x30, [sp, #-16]!",
        "mov x29, sp",
        "mov sp, x0",
        "mov x0, x2",
        "blr x1",
        "mov sp, x29",
        "ldp x29, x30, [sp], #16",
        "ret",
    )
}

const PATTERN: u64 = 0x5a5a_a5a5_5a5a_a5a5;

/// Runs the recursion on a committed 512 KiB stack whose lowest 16 KiB are
/// protected, as ART lays out a thread stack, with probes `gap` below the
/// stack pointer, and returns the bytes of the faulting stack used below the
/// faulting stack pointer: in all, and down to Windows' context record.
fn overflow_once(gap: u64) -> (u64, u64) {
    const LEN: usize = 512 << 10;
    PROBE.store(gap, Ordering::SeqCst);
    let old = set_action(SIGSEGV, overflow as usize, SA_ONSTACK);
    let stack = anon(LEN, PROT_READ | PROT_WRITE);
    let alt = anon(64 << 10, PROT_READ | PROT_WRITE);
    sigaltstack(
        Some(StackT {
            ss_sp: alt as u64,
            ss_flags: 0,
            _pad: 0,
            ss_size: 64 << 10,
        }),
        here(),
    )
    .unwrap();
    let low = stack + PROTECTED_LEN;
    let top = (stack + LEN) as u64;
    for p in (low..stack + LEN).step_by(8) {
        // SAFETY: the new stack mapping, not in use yet.
        unsafe { (p as *mut u64).write(PATTERN) };
    }
    crate::mem::mprotect(stack, PROTECTED_LEN, PROT_NONE).unwrap();
    PROTECTED.store(stack as u64, Ordering::SeqCst);
    STOP.store(false, Ordering::SeqCst);
    let bounds = crate::stack::bounds();
    crate::stack::set_bounds(crate::stack::Bounds {
        base: top,
        limit: stack as u64,
        ..bounds
    });
    // SAFETY: `top` is the 16-byte aligned top of a committed stack that
    // nothing else uses; `run_recursion` returns normally.
    unsafe { on_stack(top, run_recursion, 0) };
    crate::stack::set_bounds(bounds);
    let mut lowest = low as u64;
    // SAFETY: the stack mapping, readable again.
    while unsafe { ((lowest) as *const u64).read() } == PATTERN {
        lowest += 8;
    }
    let fault_sp = FAULT_SP.load(Ordering::SeqCst);
    let addr = FAULT_ADDR.load(Ordering::SeqCst);
    let hsp = OVERFLOW_HANDLER_SP.load(Ordering::SeqCst);
    assert!(
        addr >= stack as u64 && addr < low as u64,
        "fault in the protected region"
    );
    assert_eq!(fault_sp - gap, addr, "the probe faulted");
    assert!(
        hsp > alt as u64 && hsp < alt as u64 + (64 << 10),
        "the handler ran on the alternate stack"
    );
    sigaltstack(
        Some(StackT {
            ss_flags: SS_DISABLE,
            ..StackT::default()
        }),
        here(),
    )
    .unwrap();
    crate::mem::munmap(stack, LEN).unwrap();
    crate::mem::munmap(alt, 64 << 10).unwrap();
    restore(SIGSEGV, old);
    (
        fault_sp - lowest,
        fault_sp - FAULT_CONTEXT.load(Ordering::SeqCst),
    )
}

/// The overflow runs in a process of its own: when the dispatch does not
/// fit in the gap, Windows ends the process, and that is then this test's
/// failure, with the measured numbers, not the end of the test run.
#[test]
fn stack_overflow_is_delivered_on_the_alternate_stack() {
    const CHILD: &str = "ANDRUNA_LX_TEST_OVERFLOW_PROBE";
    if let Ok(gap) = std::env::var(CHILD) {
        let gap = gap.parse().unwrap();
        let _g = serial();
        let (used, least, to_context) = std::thread::spawn(move || {
            let (mut most, mut least, mut to_context) = (0, u64::MAX, 0);
            for round in 0..OVERFLOWS {
                let (used, context) = overflow_once(gap);
                most = most.max(used);
                least = least.min(used);
                to_context = to_context.max(context);
                // Moves the process heap through its states: an allocation
                // of the fault path must not find it warm every time.
                for size in (16..1024).step_by(16) {
                    for _ in 0..round % 7 {
                        std::mem::forget(Vec::<u8>::with_capacity(size));
                    }
                }
            }
            (most, least, to_context)
        })
        .join()
        .unwrap();
        println!(
            "\nUSED={used} LEAST={least} CONTEXT={to_context} XSTATE={}",
            FAULT_XSTATE.load(Ordering::SeqCst)
        );
        return;
    }
    let run = |gap: u64| {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "signal::tests::stack_overflow_is_delivered_on_the_alternate_stack",
                "--exact",
                "--test-threads=1",
                "--nocapture",
            ])
            .env(CHILD, gap.to_string())
            .output()
            .unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status, text)
    };
    // Measured with room to spare first.
    let (status, text) = run(64 << 10);
    assert!(status.success(), "{status}\n{text}");
    let numbers = text.lines().find(|l| l.starts_with("USED=")).unwrap();
    let used: u64 = numbers["USED=".len()..]
        .split(' ')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let report = format!(
        "stack overflow, SA_ONSTACK: {numbers} bytes of the faulting stack below the faulting \
         sp, gap {GAP}, {}",
        processor()
    );
    eprintln!("{report}");
    // Then with ART's gap, as in an app.
    let (status, text) = run(GAP);
    assert!(status.success(), "{report}\n{status}\n{text}");
    assert!(
        used + MARGIN <= GAP,
        "less than {MARGIN} bytes left: {report}"
    );
}

static TRANSIENT_SEGVS: AtomicU64 = AtomicU64::new(0);

handler!(segv_count, |_sig, _info, _uc| {
    // The page is accessible again when the handler runs: returning retries
    // the access.
    TRANSIENT_SEGVS.fetch_add(1, Ordering::SeqCst);
});

/// `madvise(MADV_DONTNEED)` decommits and recommits pages. A thread writing
/// to them meanwhile faults inside the window or just after it, again and
/// again on the same page (a GC clearing its card table while mutators mark
/// cards): none of those faults is a signal.
#[test]
fn faults_in_madvise_windows_are_not_signals() {
    let _g = serial();
    let old = set_action(SIGSEGV, segv_count as usize, 0);
    TRANSIENT_SEGVS.store(0, Ordering::SeqCst);
    let page = anon(PAGE_SIZE, PROT_READ | PROT_WRITE);
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let count = std::sync::Arc::new(AtomicU64::new(0));
    let writer = {
        let (stop, count) = (stop.clone(), count.clone());
        std::thread::spawn(move || {
            let mut n = 0u64;
            while !stop.load(Ordering::Relaxed) {
                // SAFETY: an lx read-write mapping, unmapped only after the
                // thread is joined.
                unsafe { core::ptr::write_volatile((page + 64) as *mut u64, n) };
                n += 1;
                count.store(n, Ordering::Relaxed);
            }
            n
        })
    };
    // The writer must run while the pages are discarded. Under load it may
    // not be scheduled before the discards start, or get no time slice
    // during them: both are waited for (bounded), instead of assuming.
    let t = std::time::Instant::now();
    while count.load(Ordering::Relaxed) == 0 && t.elapsed().as_secs() < 30 {
        std::thread::yield_now();
    }
    let before = count.load(Ordering::Relaxed);
    let mut discards = 0u64;
    while discards < 20_000
        || (count.load(Ordering::Relaxed) < before + 1_000 && t.elapsed().as_secs() < 30)
    {
        crate::mem::madvise(page, PAGE_SIZE, MADV_DONTNEED).unwrap();
        discards += 1;
    }
    stop.store(true, Ordering::SeqCst);
    let writes = writer.join().unwrap();
    assert!(
        writes >= before + 1_000,
        "{writes} writes ({before} before the {discards} discards)"
    );
    assert_eq!(TRANSIENT_SEGVS.load(Ordering::SeqCst), 0);
    crate::mem::munmap(page, PAGE_SIZE).unwrap();
    restore(SIGSEGV, old);
}

// ---- lazily committed memory (ADR 0143) ---------------------------------------

static BUS_ADDR: AtomicU64 = AtomicU64::new(0);
static BUS_CODE: AtomicI32 = AtomicI32::new(0);

handler!(bus_allow, |sig, info, _uc| {
    assert_eq!(sig, SIGBUS);
    // SAFETY: the frame's siginfo.
    let i = unsafe { &*info };
    BUS_ADDR.store(i.addr(), Ordering::SeqCst);
    BUS_CODE.store(i.si_code, Ordering::SeqCst);
    // Memory is available again: returning retries the first touch.
    crate::mem::lazy::REFUSE_TOUCHES.store(false, Ordering::SeqCst);
});

/// A first touch Windows cannot commit is a SIGBUS at the address, never a
/// silent retry or a zero page that is not there.
#[test]
fn a_first_touch_without_memory_is_sigbus() {
    let _g = serial();
    let old = set_action(SIGBUS, bus_allow as usize, 0);
    let len = 4 << 20;
    let a = anon(len, PROT_READ | PROT_WRITE);
    let p = a + (1 << 20) + 24;
    BUS_ADDR.store(0, Ordering::SeqCst);
    crate::mem::lazy::REFUSE_TOUCHES.store(true, Ordering::SeqCst);
    // SAFETY: an lx read-write mapping; the first touch fails once, the
    // handler lets the retry commit it.
    unsafe { core::ptr::write_volatile(p as *mut u64, 77) };
    assert_eq!(BUS_ADDR.load(Ordering::SeqCst), p as u64);
    assert_eq!(BUS_CODE.load(Ordering::SeqCst), BUS_ADRERR);
    // SAFETY: as above, committed now.
    assert_eq!(unsafe { core::ptr::read_volatile(p as *const u64) }, 77);
    crate::mem::munmap(a, len).unwrap();
    restore(SIGBUS, old);
}

/// Accesses lazy memory does not allow are SIGSEGV (`SEGV_ACCERR`), as for
/// any mapping: a write to `PROT_NONE` or to read-only memory.
#[test]
fn forbidden_accesses_to_lazy_memory_are_sigsegv() {
    let _g = serial();
    let old = set_action(SIGSEGV, segv_fix as usize, 0);
    let len = 4 << 20;
    for prot in [PROT_NONE, PROT_READ] {
        let a = anon(len, prot);
        let p = a + (2 << 20) + 3 * PAGE_SIZE;
        FIX_PAGE.store(p as u64, Ordering::SeqCst);
        SEGV_CODE.store(0, Ordering::SeqCst);
        // SAFETY: an lx mapping without write access; the handler makes the
        // page writable and the write is retried.
        unsafe { core::ptr::write_volatile((p + 8) as *mut u64, 5) };
        assert_eq!(SEGV_ADDR.load(Ordering::SeqCst), p as u64 + 8);
        assert_eq!(SEGV_CODE.load(Ordering::SeqCst), SEGV_ACCERR);
        // SAFETY: now readable.
        let v = unsafe { core::ptr::read_volatile((p + 8) as *const u64) };
        assert_eq!(v, 5);
        crate::mem::munmap(a, len).unwrap();
    }
    // An unmapped part of lazy memory is SEGV_MAPERR.
    let a = anon(len, PROT_READ | PROT_WRITE);
    crate::mem::munmap(a + (1 << 20), 1 << 20).unwrap();
    let hole = a + (1 << 20) + 64;
    FIX_PAGE.store(0, Ordering::SeqCst);
    assert_eq!(
        crate::mem::fault_kind(hole),
        Some(crate::mem::FaultKind::Unmapped)
    );
    // Not the hole: a test on another thread may have it by now.
    crate::mem::munmap(a, 1 << 20).unwrap();
    crate::mem::munmap(a + (2 << 20), len - (2 << 20)).unwrap();
    restore(SIGSEGV, old);
}

/// Faults of threads racing to touch the same lazy blocks while another
/// thread discards them are never signals.
#[test]
fn racing_first_touches_and_discards_are_not_signals() {
    let _g = serial();
    let old = set_action(SIGSEGV, segv_count as usize, 0);
    TRANSIENT_SEGVS.store(0, Ordering::SeqCst);
    let len = 2 << 20;
    let a = anon(len, PROT_READ | PROT_WRITE);
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let passes = std::sync::Arc::new(AtomicU64::new(0));
    let writers: Vec<_> = (0..4usize)
        .map(|t| {
            let (stop, passes) = (stop.clone(), passes.clone());
            std::thread::spawn(move || {
                let mut n = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    for off in (0..len).step_by(16 * PAGE_SIZE) {
                        // SAFETY: an lx read-write mapping, unmapped only
                        // after the threads are joined.
                        unsafe { core::ptr::write_volatile((a + off + 8 * t) as *mut u64, n) };
                    }
                    n += 1;
                    passes.fetch_add(1, Ordering::Relaxed);
                }
            })
        })
        .collect();
    // The writers must run while the pages are discarded; under load they
    // may start late, which is waited for (bounded).
    let t = std::time::Instant::now();
    let mut discards = 0;
    while (discards < 2_000 || passes.load(Ordering::Relaxed) < 400) && t.elapsed().as_secs() < 30 {
        crate::mem::madvise(a, len, MADV_DONTNEED).unwrap();
        discards += 1;
    }
    stop.store(true, Ordering::SeqCst);
    for w in writers {
        w.join().unwrap();
    }
    assert!(passes.load(Ordering::Relaxed) >= 400);
    assert_eq!(TRANSIENT_SEGVS.load(Ordering::SeqCst), 0);
    crate::mem::munmap(a, len).unwrap();
    restore(SIGSEGV, old);
}

/// A process-directed signal nobody handles (SIGCHLD is ignored by
/// default) is queued for a thread that may wait for it, and does not end
/// other threads' waits: ART's `Object.wait` returns when its futex does.
#[test]
fn an_ignored_signal_does_not_end_a_wait() {
    let _g = serial();
    let (tx, rx) = std::sync::mpsc::channel();
    let waiter = std::thread::spawn(move || {
        let _ = current();
        tx.send(()).unwrap();
        let w = std::sync::atomic::AtomicU32::new(0);
        let start = std::time::Instant::now();
        let t = crate::futex::Deadline::relative(&Timespec {
            tv_sec: 0,
            tv_nsec: 300_000_000,
        })
        .unwrap();
        (crate::futex::wait(&w, 0, Some(t)), start.elapsed())
    });
    rx.recv().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(50));
    // Blocked by the sender, so that it stays queued.
    let mask = sigprocmask(SIG_BLOCK, Some(sigbit(SIGCHLD)), 8).unwrap();
    kill(crate::process::getpid(), SIGCHLD, None).unwrap();
    let (r, took) = waiter.join().unwrap();
    sigprocmask(SIG_SETMASK, Some(mask), 8).unwrap();
    deliver_at_syscall_exit();
    assert_eq!(r, Err(Errno::ETIMEDOUT));
    assert!(took >= std::time::Duration::from_millis(300), "{took:?}");
}
