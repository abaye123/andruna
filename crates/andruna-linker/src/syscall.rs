//! `__andruna_syscall`: the system call entry of guest code.
//!
//! bionic's system call stubs (generated from `SYSCALLS.TXT` by
//! `aosp/tools/gensyscalls_andruna.py`) call this function instead of
//! executing `syscall`/`svc`: the arguments are in the C argument registers
//! (x64: `rdi rsi rdx rcx r8 r9`; arm64: `x0`-`x5`), the number in `rax`
//! (x64) or `x8` (arm64), and the result is the raw kernel value
//! (`-errno` on failure). The stubs then set bionic's `errno` themselves.
//!
//! The calls that concern threads, the thread pointer and the process's
//! lifetime are the loader's ([`crate::thread`], [`crate::tls`]), and
//! `getrandom` is implemented here until lx has it; everything else
//! goes to andruna-lx's `syscall` export, which reports `ENOSYS` for calls
//! it does not implement.

use andruna_lx::linux::errno::*;

/// Linux system call numbers the loader handles itself.
#[cfg(target_arch = "x86_64")]
pub mod nr {
    pub const READ: i64 = 0;
    pub const WRITE: i64 = 1;
    pub const READV: i64 = 19;
    pub const WRITEV: i64 = 20;
    pub const MPROTECT: i64 = 10;
    pub const MADVISE: i64 = 28;
    pub const CLONE: i64 = 56;
    pub const FORK: i64 = 57;
    pub const VFORK: i64 = 58;
    pub const EXIT: i64 = 60;
    pub const GETUID: i64 = 102;
    pub const GETGID: i64 = 104;
    pub const GETEUID: i64 = 107;
    pub const GETEGID: i64 = 108;
    pub const ARCH_PRCTL: i64 = 158;
    pub const SET_TID_ADDRESS: i64 = 218;
    pub const EXIT_GROUP: i64 = 231;
    pub const GETRANDOM: i64 = 318;
    pub const CLONE3: i64 = 435;
}

#[cfg(target_arch = "aarch64")]
pub mod nr {
    pub const READ: i64 = 63;
    pub const WRITE: i64 = 64;
    pub const READV: i64 = 65;
    pub const WRITEV: i64 = 66;
    pub const MADVISE: i64 = 233;
    pub const EXIT: i64 = 93;
    pub const EXIT_GROUP: i64 = 94;
    pub const SET_TID_ADDRESS: i64 = 96;
    pub const GETUID: i64 = 174;
    pub const GETEUID: i64 = 175;
    pub const GETGID: i64 = 176;
    pub const GETEGID: i64 = 177;
    pub const CLONE: i64 = 220;
    pub const GETRANDOM: i64 = 278;
    pub const CLONE3: i64 = 435;
}

#[cfg(target_arch = "x86_64")]
const ARCH_SET_FS: i64 = 0x1002;
#[cfg(target_arch = "x86_64")]
const ARCH_GET_FS: i64 = 0x1003;
const GRND_NONBLOCK: i64 = 1;
const GRND_RANDOM: i64 = 2;
const GRND_INSECURE: i64 = 4;

/// Calls andruna-lx's dispatcher and returns the raw kernel value. Queued
/// signals are not delivered here: `__andruna_syscall` delivers them once
/// the guest's stack is back (`deliver_signals`).
///
/// # Safety
///
/// The pointer arguments satisfy the contract of system call `n`.
pub unsafe fn lx_raw(n: i64, a: [i64; 6]) -> i64 {
    andruna_lx::errno::set_errno(andruna_lx::errno::Errno(0));
    // SAFETY: forwarded from this function's contract.
    let r = unsafe { andruna_lx::syscall_without_delivery(n, a) };
    if r == -1 {
        let e = andruna_lx::errno::errno();
        if e != 0 {
            return -i64::from(e);
        }
    }
    r
}

/// Dispatches one system call; returns the raw kernel value.
///
/// # Safety
///
/// The pointer arguments satisfy the contract of system call `n`, as for
/// the Linux kernel.
pub unsafe fn dispatch(n: i64, a: [i64; 6]) -> i64 {
    let t0 = crate::profile::start();
    andruna_lx::stack::settle();
    // SAFETY: forwarded from this function's contract.
    let r = unsafe { dispatch_inner(n, a) };
    // A child's execve that started its program ends the child (ADR 0225).
    crate::vfork::after_child_syscall();
    // SAFETY: the arguments the call was made with (contract).
    unsafe { crate::profile::syscall(n, &a, t0) };
    if traced(n) {
        crate::debug::report(format_args!(
            "syscall {n}({:#x}, {:#x}, {:#x}, {:#x}) = {r}{}",
            a[0],
            a[1],
            a[2],
            a[3],
            traced_path(n, a)
        ));
    }
    r
}

/// `ANDRUNA_STRACE`: report guest system calls on standard error; with
/// `ANDRUNA_STRACE_ONLY` (comma-separated numbers, such as `62,234`) only
/// those calls, which keeps a busy app at speed.
fn traced(n: i64) -> bool {
    static T: std::sync::OnceLock<Option<Vec<i64>>> = std::sync::OnceLock::new();
    let t = T.get_or_init(|| {
        std::env::var_os("ANDRUNA_STRACE")?;
        Some(strace_only(
            std::env::var("ANDRUNA_STRACE_ONLY").ok().as_deref(),
        ))
    });
    match t {
        None => false,
        Some(only) => only.is_empty() || only.contains(&n),
    }
}

/// The path that a traced call names, as ` "path"`; empty for other calls.
#[cfg(target_arch = "x86_64")]
fn traced_path(n: i64, a: [i64; 6]) -> String {
    let at = match n {
        // open, stat, lstat, access, readlink.
        2 | 4 | 6 | 21 | 89 => a[0],
        // openat, newfstatat, readlinkat, faccessat, faccessat2.
        257 | 262 | 267 | 269 | 439 => a[1],
        _ => return String::new(),
    } as u64;
    // Up to the end of the page, then on into the next one.
    let page = crate::image::PAGE - at % crate::image::PAGE;
    let Some(mut b) = crate::debug::read_bytes(at, page.min(256) as usize) else {
        return " (unreadable path)".into();
    };
    if page < 256
        && !b.contains(&0)
        && let Some(next) = at.checked_add(page)
    {
        b.extend(crate::debug::read_bytes(next, 256).unwrap_or_default());
    }
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    format!(" {:?}", String::from_utf8_lossy(&b[..end]))
}

#[cfg(not(target_arch = "x86_64"))]
fn traced_path(_: i64, _: [i64; 6]) -> &'static str {
    ""
}

/// The numbers of `ANDRUNA_STRACE_ONLY`; empty: every call.
fn strace_only(v: Option<&str>) -> Vec<i64> {
    v.unwrap_or("")
        .split(',')
        .filter_map(|p| p.trim().parse().ok())
        .collect()
}

#[cfg(test)]
#[test]
fn strace_only_reads_numbers() {
    assert_eq!(strace_only(None), Vec::<i64>::new());
    assert_eq!(strace_only(Some("62, 234")), vec![62, 234]);
}

#[cfg(all(test, target_arch = "x86_64"))]
#[test]
fn a_trace_names_paths() {
    let p = c"/data/x".as_ptr() as i64;
    assert_eq!(traced_path(257, [-100, p, 0, 0, 0, 0]), " \"/data/x\"");
    assert_eq!(traced_path(89, [p, 0, 0, 0, 0, 0]), " \"/data/x\"");
    assert_eq!(
        traced_path(257, [-100, 1, 0, 0, 0, 0]),
        " (unreadable path)"
    );
    assert_eq!(traced_path(3, [p, 0, 0, 0, 0, 0]), "");
}

/// # Safety
///
/// As for [`dispatch`].
unsafe fn dispatch_inner(n: i64, a: [i64; 6]) -> i64 {
    match n {
        // The end of a vfork child (ADR 0225): the parent resumes after
        // this call instead of the thread or process ending.
        nr::EXIT | nr::EXIT_GROUP if crate::vfork::in_child() => {
            crate::vfork::child_exit(a[0] as i32);
            0
        }
        nr::EXIT => crate::thread::exit_current(a[0] as i32, None),
        nr::EXIT_GROUP => crate::process::exit_process(a[0] as i32),
        nr::SET_TID_ADDRESS => crate::thread::set_tid_address(a[0] as u64),
        #[cfg(target_arch = "x86_64")]
        nr::ARCH_PRCTL => match a[0] {
            ARCH_SET_FS => {
                crate::tls::set_thread_pointer(a[1] as u64);
                0
            }
            ARCH_GET_FS => {
                let p = a[1] as *mut u64;
                if p.is_null() {
                    return -i64::from(EFAULT);
                }
                // SAFETY: the caller passes a writable u64 (contract).
                unsafe { p.write_unaligned(crate::tls::current()) };
                0
            }
            _ => -i64::from(EINVAL),
        },
        // Raw clone from `syscall(SYS_clone, ...)` cannot return twice on
        // Windows; threads come through `__andruna_clone_thread`, vfork
        // through `__andruna_vfork` (ADR 0225), and processes cannot be
        // forked.
        nr::CLONE | nr::CLONE3 => -i64::from(ENOSYS),
        #[cfg(target_arch = "x86_64")]
        nr::FORK | nr::VFORK => -i64::from(ENOSYS),
        nr::GETUID | nr::GETEUID => i64::from(andruna_lx::process::uid()),
        nr::GETGID | nr::GETEGID => i64::from(andruna_lx::process::gid()),
        nr::GETRANDOM => getrandom(a[0] as *mut u8, a[1] as usize, a[2]),
        #[cfg(target_arch = "x86_64")]
        nr::MPROTECT if a[2] as u32 & andruna_lx::linux::mman::PROT_EXEC != 0 => {
            // SAFETY: forwarded from this function's contract.
            let r = unsafe { forward(n, a) };
            if r == 0 {
                crate::rawsys::code_became_executable(a[0] as u64, a[1] as u64, a[2] as u32);
            }
            r
        }
        nr::MADVISE if matches!(a[2], 4 | 8) => {
            // SAFETY: forwarded from this function's contract.
            unsafe { discard_below_sp(a) }
        }
        // SAFETY: forwarded from this function's contract.
        _ => unsafe { forward(n, a) },
    }
}

/// Sends a call to lx.
///
/// # Safety
///
/// As for [`dispatch`].
unsafe fn forward(n: i64, a: [i64; 6]) -> i64 {
    // SAFETY: forwarded from this function's contract.
    let r = unsafe { lx_raw(n, a) };
    if r == -i64::from(ENOSYS) {
        report_enosys(n, a);
    }
    r
}

/// `ANDRUNA_ENOSYS`: report every system call that ends with `ENOSYS`.
fn report_enosys(n: i64, a: [i64; 6]) {
    static T: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *T.get_or_init(|| std::env::var_os("ANDRUNA_ENOSYS").is_some()) {
        crate::debug::report(format_args!(
            "system call {n}({:#x}, {:#x}, {:#x}, {:#x}) = -ENOSYS",
            a[0], a[1], a[2], a[3]
        ));
    }
}

/// Host code below a guest frame that `madvise(MADV_DONTNEED / MADV_FREE)`
/// is called from must keep its stack. System calls normally run on the
/// thread's Windows stack (`__andruna_syscall`), but nested ones and those
/// of threads the loader did not start run on the current stack. Threads release the
/// unused part of their stack this way (ART does, below the stack
/// pointer), and lx implements the advice by decommitting the pages, which
/// would free the host frames handling the call. The pages from 64 KiB
/// below the current stack pointer up are kept (their contents stay, which
/// only matters to code reading its own stack below the stack pointer).
///
/// # Safety
///
/// As for [`dispatch`].
unsafe fn discard_below_sp(mut a: [i64; 6]) -> i64 {
    const MARGIN: u64 = 64 << 10;
    let local = 0u8;
    let sp = (&local as *const u8 as u64) & !(crate::image::PAGE - 1);
    let (keep_lo, keep_hi) = (sp.saturating_sub(MARGIN), sp + MARGIN);
    let start = a[0] as u64;
    let end = start.saturating_add(a[1] as u64);
    if end <= keep_lo || start >= keep_hi {
        // SAFETY: forwarded from this function's contract.
        return unsafe { forward(nr::MADVISE, a) };
    }
    // The parts below and above the kept range.
    for (lo, hi) in [(start, keep_lo.min(end)), (keep_hi.max(start), end)] {
        if lo < hi {
            a[0] = lo as i64;
            a[1] = (hi - lo) as i64;
            // SAFETY: as above, on a part of the caller's range.
            let r = unsafe { forward(nr::MADVISE, a) };
            if r < 0 {
                return r;
            }
        }
    }
    0
}

fn getrandom(buf: *mut u8, len: usize, flags: i64) -> i64 {
    if flags & !(GRND_NONBLOCK | GRND_RANDOM | GRND_INSECURE) != 0 {
        return -i64::from(EINVAL);
    }
    if len == 0 {
        return 0;
    }
    if buf.is_null() {
        return -i64::from(EFAULT);
    }
    let len = len.min(i32::MAX as usize);
    // SAFETY: the caller passes a writable buffer of `len` bytes (contract).
    let b = unsafe { core::slice::from_raw_parts_mut(buf, len) };
    crate::tls::random_bytes(b);
    len as i64
}

gfn! {
    /// The Rust side of `__andruna_syscall`: the number arrives as the
    /// seventh argument (pushed by the x64 entry, moved to x6 on arm64).
    pub(crate) unsafe fn raw_entry(a1: i64, a2: i64, a3: i64, a4: i64, a5: i64, a6: i64, n: i64) -> i64 {
        crate::host::guard(-i64::from(EIO), || {
            // SAFETY: guest code calls with the kernel's contract.
            unsafe { dispatch(n, [a1, a2, a3, a4, a5, a6]) }
        })
    }
}

gfn! {
    /// Before a system call: on a guest thread that is not already in one,
    /// switches the TEB to the thread's Windows stack and returns its top
    /// (the entry moves the stack pointer there); otherwise 0.
    unsafe fn stack_enter() -> u64 {
        crate::thread::enter_host_stack()
    }
}

gfn! {
    /// After every system call, on the guest's stack with the TEB bounds
    /// of that stack: delivers the signals queued for the thread, so that
    /// handlers run (and may `siglongjmp`) as they would after a Linux
    /// system call, not on the Windows stack the call ran on. Returns 0,
    /// or the context the entry resumes a `vfork` parent from (the call
    /// ended the child, [`crate::vfork`]); a `vfork` child gets no signals.
    unsafe fn deliver_signals() -> u64 {
        match crate::vfork::after_syscall() {
            crate::vfork::After::Normal => {
                andruna_lx::signal::deliver_after_syscall();
                0
            }
            crate::vfork::After::Child => 0,
            crate::vfork::After::Resume(ctx) => ctx as u64,
        }
    }
}

gfn! {
    /// After a system call that [`stack_enter`] moved to the Windows stack.
    unsafe fn stack_leave() -> () {
        crate::thread::leave_host_stack()
    }
}

/// `__andruna_syscall` (x64): number in `rax`, arguments in the System V
/// argument registers.
///
/// The call runs on the thread's Windows stack, as a kernel runs on its
/// own stack: guest code leaves little stack below its frames in places
/// (ART's stack overflow handling, a thread discarding its unused stack
/// with `madvise`), and host code must not depend on it.
///
/// # Safety
///
/// Called only by guest code with that convention and the kernel's
/// contract for the call.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
pub unsafe extern "sysv64" fn andruna_syscall() {
    core::arch::naked_asm!(
        "push rbp",
        "mov rbp, rsp",
        "push rbx",
        "push rax",
        "push rdi",
        "push rsi",
        "push rdx",
        "push rcx",
        "push r8",
        "push r9",
        // Guest code may call with the stack at any alignment, as a kernel
        // allows (bionic's x86_64 sigsetjmp calls sigprocmask with it 0
        // mod 16): align it for the host code. Everything saved above is
        // read through rbp.
        "and rsp, -16",
        "call {enter}",
        "mov rbx, rax",
        "mov rdi, [rbp - 24]",
        "mov rsi, [rbp - 32]",
        "mov rdx, [rbp - 40]",
        "mov rcx, [rbp - 48]",
        "mov r8, [rbp - 56]",
        "mov r9, [rbp - 64]",
        "mov r10, [rbp - 16]",
        "test rbx, rbx",
        "jz 2f",
        "mov rsp, rbx",
        "and rsp, -16",
        "2:",
        // The number becomes the seventh (stack) argument; aligned at the
        // call.
        "sub rsp, 8",
        "push r10",
        "call {entry}",
        "test rbx, rbx",
        "jz 3f",
        "mov [rbp - 16], rax",
        "add rsp, 16",
        "call {leave}",
        "mov rax, [rbp - 16]",
        "3:",
        // Back on the guest stack, below the saved registers and aligned.
        "mov [rbp - 16], rax",
        "lea rsp, [rbp - 64]",
        "and rsp, -16",
        "call {deliver}",
        "test rax, rax",
        "jnz 4f",
        "mov rax, [rbp - 16]",
        "lea rsp, [rbp - 8]",
        "pop rbx",
        "pop rbp",
        "ret",
        // The call ended a vfork child.
        "4:",
        "jmp {resume}",
        ".globl andruna_syscall_end",
        "andruna_syscall_end:",
        enter = sym stack_enter,
        leave = sym stack_leave,
        deliver = sym deliver_signals,
        entry = sym raw_entry,
        resume = sym resume_parent,
    )
}

/// Returns from `__andruna_vfork` as the parent, with the registers saved
/// there (`rax`: the context).
///
/// # Safety
///
/// Jumped to at the end of the system call that ended the child.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
pub(crate) unsafe extern "sysv64" fn resume_parent() {
    core::arch::naked_asm!(
        "mov rbx, [rax + {c_rbx}]",
        "mov rbp, [rax + {c_rbp}]",
        "mov r12, [rax + {c_r12}]",
        "mov r13, [rax + {c_r13}]",
        "mov r14, [rax + {c_r14}]",
        "mov r15, [rax + {c_r15}]",
        "mov rdi, [rax + {c_rdi}]",
        "mov rcx, [rax + {c_ret}]",
        "mov rsp, [rax + {c_sp}]",
        "add rsp, 8",
        "mov rax, [rax + {c_result}]",
        "jmp rcx",
        c_rbx = const crate::vfork::off::RBX,
        c_rbp = const crate::vfork::off::RBP,
        c_r12 = const crate::vfork::off::R12,
        c_r13 = const crate::vfork::off::R13,
        c_r14 = const crate::vfork::off::R14,
        c_r15 = const crate::vfork::off::R15,
        c_rdi = const crate::vfork::off::RDI,
        c_ret = const crate::vfork::off::RET,
        c_sp = const crate::vfork::off::SP,
        c_result = const crate::vfork::off::RESULT,
    )
}

/// `__andruna_syscall` (arm64): number in `x8`, arguments in `x0`-`x5`.
///
/// # Safety
///
/// As for x64.
#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
pub unsafe extern "C" fn andruna_syscall() {
    core::arch::naked_asm!(
        "stp x29, x30, [sp, #-16]!",
        "mov x29, sp",
        "stp x19, x20, [sp, #-16]!",
        "sub sp, sp, #64",
        "stp x0, x1, [sp]",
        "stp x2, x3, [sp, #16]",
        "stp x4, x5, [sp, #32]",
        "str x8, [sp, #48]",
        "bl {enter}",
        "mov x19, x0",
        "ldp x0, x1, [sp]",
        "ldp x2, x3, [sp, #16]",
        "ldp x4, x5, [sp, #32]",
        "ldr x6, [sp, #48]",
        "cbz x19, 2f",
        "and x9, x19, #-16",
        "mov sp, x9",
        "2:",
        "bl {entry}",
        "cbz x19, 3f",
        "mov x20, x0",
        "bl {leave}",
        "mov x0, x20",
        "3:",
        // Back on the guest stack.
        "sub sp, x29, #80",
        "str x0, [sp, #56]",
        "bl {deliver}",
        "cbnz x0, 4f",
        "ldr x0, [sp, #56]",
        "sub sp, x29, #16",
        "ldp x19, x20, [sp], #16",
        "ldp x29, x30, [sp], #16",
        "ret",
        // The call ended a vfork child: return from `__andruna_vfork` as
        // the parent, with the registers saved there (x0: the context).
        "4:",
        "mov x16, x0",
        "ldp x19, x20, [x16, #({c_x} + 0)]",
        "ldp x21, x22, [x16, #({c_x} + 16)]",
        "ldp x23, x24, [x16, #({c_x} + 32)]",
        "ldp x25, x26, [x16, #({c_x} + 48)]",
        "ldp x27, x28, [x16, #({c_x} + 64)]",
        "ldp x29, x30, [x16, #({c_x} + 80)]",
        "ldp d8, d9, [x16, #({c_d} + 0)]",
        "ldp d10, d11, [x16, #({c_d} + 16)]",
        "ldp d12, d13, [x16, #({c_d} + 32)]",
        "ldp d14, d15, [x16, #({c_d} + 48)]",
        "ldr x2, [x16, #{c_x2}]",
        "ldr x9, [x16, #{c_sp}]",
        "mov sp, x9",
        "ldr x0, [x16, #{c_result}]",
        "ret",
        ".globl andruna_syscall_end",
        "andruna_syscall_end:",
        enter = sym stack_enter,
        leave = sym stack_leave,
        deliver = sym deliver_signals,
        entry = sym raw_entry,
        c_x = const crate::vfork::off::X19,
        c_d = const crate::vfork::off::D8,
        c_x2 = const crate::vfork::off::X2,
        c_sp = const crate::vfork::off::SP,
        c_result = const crate::vfork::off::RESULT,
    )
}

unsafe extern "C" {
    /// The end of [`andruna_syscall`]'s code.
    static andruna_syscall_end: u8;
}

/// Whether `pc` is in `__andruna_syscall`, which has no unwind data but
/// keeps a frame record ([`crate::stack`]).
pub(crate) fn is_entry(pc: u64) -> bool {
    (andruna_syscall as usize as u64..&raw const andruna_syscall_end as u64).contains(&pc)
}

pub fn symbols() -> Vec<(&'static str, u64)> {
    vec![("__andruna_syscall", andruna_syscall as usize as u64)]
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Calls `__andruna_syscall` the way a bionic stub does.
    pub(crate) fn call(n: i64, a: [i64; 6]) -> i64 {
        let f = andruna_syscall as usize;
        let r: i64;
        #[cfg(target_arch = "x86_64")]
        // SAFETY: the entry's convention; the arguments are valid for `n`.
        unsafe {
            core::arch::asm!(
                "call {f}",
                f = in(reg) f,
                inout("rax") n => r,
                in("rdi") a[0], in("rsi") a[1], in("rdx") a[2],
                in("rcx") a[3], in("r8") a[4], in("r9") a[5],
                clobber_abi("sysv64"),
            )
        };
        #[cfg(target_arch = "aarch64")]
        // SAFETY: as above.
        unsafe {
            core::arch::asm!(
                "blr {f}",
                f = in(reg) f,
                in("x8") n,
                inout("x0") a[0] => r,
                in("x1") a[1], in("x2") a[2], in("x3") a[3], in("x4") a[4], in("x5") a[5],
                clobber_abi("C"),
            )
        };
        r
    }

    #[test]
    fn entry_routes_to_lx_with_raw_errors() {
        // getpid through lx.
        #[cfg(target_arch = "x86_64")]
        let getpid = 39;
        #[cfg(target_arch = "aarch64")]
        let getpid = 172;
        assert_eq!(call(getpid, [0; 6]), i64::from(std::process::id()));
        // close(-1): -EBADF, not -1.
        #[cfg(target_arch = "x86_64")]
        let close = 3;
        #[cfg(target_arch = "aarch64")]
        let close = 57;
        assert_eq!(call(close, [-1, 0, 0, 0, 0, 0]), -i64::from(EBADF));
        // Unknown numbers are ENOSYS.
        assert_eq!(call(100_000, [0; 6]), -i64::from(ENOSYS));
        // Raw clone is refused honestly.
        assert_eq!(call(nr::CLONE, [0; 6]), -i64::from(ENOSYS));
        // So are fork and the raw vfork system call: a Windows process
        // cannot be copied, and vfork goes through `__andruna_vfork`
        // (ADR 0225), never through the system call.
        #[cfg(target_arch = "x86_64")]
        {
            assert_eq!(call(nr::FORK, [0; 6]), -i64::from(ENOSYS));
            assert_eq!(call(nr::VFORK, [0; 6]), -i64::from(ENOSYS));
        }
        // clone(SIGCHLD), bionic's fork().
        assert_eq!(call(nr::CLONE, [17, 0, 0, 0, 0, 0]), -i64::from(ENOSYS));
        // execve outside a vfork child: this process cannot be replaced.
        #[cfg(target_arch = "x86_64")]
        let execve = 59;
        #[cfg(target_arch = "aarch64")]
        let execve = 221;
        let path = c"/system/bin/getprop";
        assert_eq!(
            call(execve, [path.as_ptr() as i64, 0, 0, 0, 0, 0]),
            -i64::from(ENOSYS)
        );
    }

    /// Guest code may make a system call with the stack at any alignment
    /// (a kernel does not care): bionic's x86_64 `sigsetjmp` pushes twice
    /// before it calls `sigprocmask`, so the stub enters with the stack 0
    /// mod 16 instead of 8. The entry aligns the stack for the host code
    /// itself; without that, host code using aligned SSE stores faulted
    /// (a general protection fault, reported at address `usize::MAX`) on
    /// threads whose calls stay on the guest stack, such as the main
    /// thread (the 2048 app in the app sweep, through libpng's setjmp).
    #[cfg(target_arch = "x86_64")]
    #[test]
    fn entry_from_a_misaligned_stack() {
        let f = andruna_syscall as usize;
        for (n, a) in [
            (39, [0i64; 6]),
            // rt_sigprocmask(how ignored, NULL, &old, 8), as sigsetjmp.
            (14, [0, 0, 0, 8, 0, 0]),
            (nr::GETUID, [0; 6]),
        ] {
            let mut old = 0u64;
            let mut a = a;
            if n == 14 {
                a[2] = &mut old as *mut u64 as i64;
            }
            for misaligned in [false, true] {
                let r: i64;
                if misaligned {
                    // SAFETY: the entry's convention with the stack moved
                    // down by 8 bytes around the call (restored after); the
                    // arguments are valid for `n`.
                    unsafe {
                        core::arch::asm!(
                            "sub rsp, 8",
                            "call {f}",
                            "add rsp, 8",
                            f = in(reg) f,
                            inout("rax") n => r,
                            in("rdi") a[0], in("rsi") a[1], in("rdx") a[2],
                            in("rcx") a[3], in("r8") a[4], in("r9") a[5],
                            clobber_abi("sysv64"),
                        )
                    };
                } else {
                    r = call(n, a);
                }
                match n {
                    39 => assert_eq!(r, i64::from(std::process::id())),
                    14 => assert_eq!(r, 0),
                    _ => assert_eq!(r, i64::from(andruna_lx::process::uid())),
                }
            }
        }
    }

    #[test]
    fn getrandom_fills_and_validates() {
        let mut b = [0u8; 64];
        assert_eq!(
            call(nr::GETRANDOM, [b.as_mut_ptr() as i64, 64, 0, 0, 0, 0]),
            64
        );
        assert!(b.iter().any(|&x| x != 0));
        assert_eq!(call(nr::GETRANDOM, [0, 8, 0, 0, 0, 0]), -i64::from(EFAULT));
        assert_eq!(
            call(nr::GETRANDOM, [b.as_mut_ptr() as i64, 8, 0x100, 0, 0, 0]),
            -i64::from(EINVAL)
        );
    }

    #[test]
    fn writev_to_a_bad_descriptor() {
        let data = *b"abc";
        let v = [[data.as_ptr() as u64, 3u64]];
        assert_eq!(
            call(nr::WRITEV, [-1, v.as_ptr() as i64, 1, 0, 0, 0]),
            -i64::from(EBADF)
        );
        assert_eq!(
            call(nr::WRITEV, [-1, v.as_ptr() as i64, -1, 0, 0, 0]),
            -i64::from(EINVAL)
        );
    }

    #[test]
    fn identity() {
        assert_eq!(
            call(nr::GETUID, [0; 6]),
            i64::from(andruna_lx::process::uid())
        );
    }
}
