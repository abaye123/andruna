//! `__andruna_vfork`: `vfork` for guest code (ADR 0225).
//!
//! A Windows process cannot be copied, but `vfork` does not copy one: the
//! child borrows the parent's memory and thread until it executes a
//! program or exits, and the parent waits. The host does the same on one
//! thread. `__andruna_vfork` (called by bionic's `vfork`, replaced in
//! `aosp/bionic/arch-*/vfork.S`) saves the parent's callee-saved registers,
//! stack pointer and return address, tells andruna-lx that the thread now
//! runs a child ([`andruna_lx::child::vfork_begin`]) and returns 0: the
//! caller goes on as the child, on the same thread and stack. lx gives the
//! child its own descriptor table, working directory, signal actions and
//! mask while it runs, so what it changes before `execve` does not touch
//! the parent.
//!
//! The child ends with `execve`, which starts the program in a new
//! process (lx), or with `_exit`/`exit_group`. The system call entry then
//! does not return to the child: after the call, back on the guest stack,
//! it restores the registers saved at the `vfork` and returns from
//! `__andruna_vfork` a second time, with the child's pid, as the parent
//! ([`after_syscall`], used by `__andruna_syscall`). The child's frames,
//! all below the caller's, are abandoned, as on Linux.
//!
//! Signals are not delivered while the thread runs the child (they stay
//! pending and reach the parent after it resumes). A thread runs at most
//! one child: `vfork` in a child fails with `ENOSYS`, as does creating a
//! thread there.

use core::cell::{Cell, UnsafeCell};
use core::sync::atomic::{AtomicUsize, Ordering};

use andruna_lx::linux::errno::{EIO, ENOSYS};

/// The registers `__andruna_vfork` saves on entry, in the order its entry
/// code stores them.
#[cfg(target_arch = "x86_64")]
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Saved {
    /// The stack pointer at entry (it points to the return address into
    /// `vfork`).
    sp: u64,
    /// `vfork`'s own return address, which `vfork` keeps in `rdi`.
    rdi: u64,
    r15: u64,
    r14: u64,
    r13: u64,
    r12: u64,
    rbp: u64,
    rbx: u64,
}

/// The registers `__andruna_vfork` saves on entry, in the order its entry
/// code stores them.
#[cfg(target_arch = "aarch64")]
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Saved {
    /// x19 to x30 (x30: the return address into `vfork`).
    x: [u64; 12],
    /// d8 to d15.
    d: [u64; 8],
    /// The stack pointer at entry.
    sp: u64,
    /// `vfork`'s own return address, which `vfork` keeps in x2.
    x2: u64,
}

/// What the parent resumes with.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Context {
    saved: Saved,
    /// Where `__andruna_vfork` returns to (into `vfork`); arm64 has it in
    /// the saved x30.
    #[cfg_attr(target_arch = "aarch64", allow(dead_code))]
    ret: u64,
    /// Its second return value: the child's pid.
    result: i64,
}

#[cfg(target_arch = "x86_64")]
const _: () = assert!(core::mem::size_of::<Saved>() == 64);
#[cfg(target_arch = "aarch64")]
const _: () = assert!(core::mem::size_of::<Saved>() == 176);

/// Offsets for the resume code in `__andruna_syscall`.
#[cfg(target_arch = "x86_64")]
pub(crate) mod off {
    use super::{Context, Saved};
    use core::mem::offset_of;
    pub const RBX: usize = offset_of!(Context, saved) + offset_of!(Saved, rbx);
    pub const RBP: usize = offset_of!(Context, saved) + offset_of!(Saved, rbp);
    pub const R12: usize = offset_of!(Context, saved) + offset_of!(Saved, r12);
    pub const R13: usize = offset_of!(Context, saved) + offset_of!(Saved, r13);
    pub const R14: usize = offset_of!(Context, saved) + offset_of!(Saved, r14);
    pub const R15: usize = offset_of!(Context, saved) + offset_of!(Saved, r15);
    pub const RDI: usize = offset_of!(Context, saved) + offset_of!(Saved, rdi);
    pub const SP: usize = offset_of!(Context, saved) + offset_of!(Saved, sp);
    pub const RET: usize = offset_of!(Context, ret);
    pub const RESULT: usize = offset_of!(Context, result);
}

/// Offsets for the resume code in `__andruna_syscall`.
#[cfg(target_arch = "aarch64")]
pub(crate) mod off {
    use super::{Context, Saved};
    use core::mem::offset_of;
    pub const X19: usize = offset_of!(Context, saved) + offset_of!(Saved, x);
    pub const D8: usize = offset_of!(Context, saved) + offset_of!(Saved, d);
    pub const SP: usize = offset_of!(Context, saved) + offset_of!(Saved, sp);
    pub const X2: usize = offset_of!(Context, saved) + offset_of!(Saved, x2);
    pub const RESULT: usize = offset_of!(Context, result);
}

const IDLE: u8 = 0;
/// The thread runs a child.
const CHILD: u8 = 1;
/// The child is done; the parent resumes after the current system call.
const RESUME: u8 = 2;

thread_local! {
    static STATE: Cell<u8> = const { Cell::new(IDLE) };
    static CONTEXT: UnsafeCell<Context> = const {
        UnsafeCell::new(Context {
            saved: zero_saved(),
            ret: 0,
            result: 0,
        })
    };
    /// The thread's cached pid word and its value before the `vfork`.
    static PID_WORD: Cell<(usize, u32)> = const { Cell::new((0, 0)) };
}

const fn zero_saved() -> Saved {
    #[cfg(target_arch = "x86_64")]
    {
        Saved {
            sp: 0,
            rdi: 0,
            r15: 0,
            r14: 0,
            r13: 0,
            r12: 0,
            rbp: 0,
            rbx: 0,
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        Saved {
            x: [0; 12],
            d: [0; 8],
            sp: 0,
            x2: 0,
        }
    }
}

/// Threads that run a child or are about to resume as the parent: while
/// there are none, the check after every system call is one load.
static ACTIVE: AtomicUsize = AtomicUsize::new(0);

/// bionic's `vforked_` bit in the cached pid word, with a cached pid of 0
/// (`getpid` then asks the kernel, which answers for the child).
const VFORKED: u32 = 0x8000_0000;

/// Whether the calling thread runs a `vfork` child.
pub(crate) fn in_child() -> bool {
    ACTIVE.load(Ordering::Relaxed) != 0 && STATE.with(Cell::get) == CHILD
}

/// Starts the child. `block` holds the registers the entry code saved.
///
/// # Safety
///
/// `block` points to a [`Saved`]; `pid_word` is null or the thread's
/// cached pid word.
unsafe fn begin_inner(block: *const Saved, pid_word: *mut u32) -> i64 {
    if STATE.with(Cell::get) != IDLE {
        // vfork in a vfork child.
        return -i64::from(ENOSYS);
    }
    if let Err(e) = andruna_lx::child::vfork_begin() {
        return -i64::from(e.0);
    }
    // SAFETY: the entry code's block (contract).
    let saved = unsafe { block.read() };
    #[cfg(target_arch = "x86_64")]
    // SAFETY: the entry stack pointer points to the return address the
    // `call` pushed; read now, before the child reuses the slot.
    let ret = unsafe { (saved.sp as *const u64).read() };
    #[cfg(target_arch = "aarch64")]
    let ret = saved.x[11];
    // SAFETY: the thread's own context, not referenced elsewhere now.
    CONTEXT.with(|c| unsafe {
        *c.get() = Context {
            saved,
            ret,
            result: 0,
        }
    });
    if !pid_word.is_null() {
        // SAFETY: the thread's pthread_internal_t word (contract), only
        // used by this thread.
        let old = unsafe { pid_word.read_volatile() };
        // SAFETY: as above.
        unsafe { pid_word.write_volatile(VFORKED) };
        PID_WORD.with(|w| w.set((pid_word as usize, old)));
    } else {
        PID_WORD.with(|w| w.set((0, 0)));
    }
    STATE.with(|s| s.set(CHILD));
    ACTIVE.fetch_add(1, Ordering::SeqCst);
    0
}

gfn! {
    /// The Rust side of `__andruna_vfork`.
    unsafe fn begin(block: *const Saved, pid_word: *mut u32) -> i64 {
        crate::host::guard(-i64::from(EIO), || {
            // SAFETY: called by the entry code with its block (contract).
            unsafe { begin_inner(block, pid_word) }
        })
    }
}

/// Ends the child: the parent resumes after the current system call with
/// `pid` as `vfork`'s result.
pub(crate) fn finish(pid: i64) {
    let (word, old) = PID_WORD.with(Cell::get);
    if word != 0 {
        // SAFETY: the word recorded by `begin_inner`; the parent's value
        // comes back.
        unsafe { (word as *mut u32).write_volatile(old) };
    }
    // SAFETY: the thread's own context.
    CONTEXT.with(|c| unsafe { (*c.get()).result = pid });
    STATE.with(|s| s.set(RESUME));
}

/// `_exit` / `exit_group` in a child: it ends with `code`, the parent
/// resumes.
pub(crate) fn child_exit(code: i32) {
    let pid = andruna_lx::child::vfork_exit(code);
    finish(i64::from(pid));
}

/// After a system call made by a child: an `execve` that started its
/// program ends the child.
pub(crate) fn after_child_syscall() {
    if in_child()
        && let Some(pid) = andruna_lx::child::take_exec()
    {
        finish(i64::from(pid));
    }
}

/// What `__andruna_syscall` does after a system call, back on the guest
/// stack.
pub(crate) enum After {
    /// Deliver signals and return to the caller.
    Normal,
    /// The thread runs a child: return without delivering signals.
    Child,
    /// Resume the parent from this context.
    Resume(*const Context),
}

pub(crate) fn after_syscall() -> After {
    if ACTIVE.load(Ordering::Relaxed) == 0 {
        return After::Normal;
    }
    match STATE.with(Cell::get) {
        CHILD => After::Child,
        RESUME => {
            STATE.with(|s| s.set(IDLE));
            ACTIVE.fetch_sub(1, Ordering::SeqCst);
            After::Resume(CONTEXT.with(|c| c.get() as *const Context))
        }
        _ => After::Normal,
    }
}

/// `__andruna_vfork` (x64): `rdi` is `vfork`'s return address, `rsi` the
/// cached pid word. Returns 0 as the child; later, through
/// `__andruna_syscall`, the child's pid as the parent. `rdi` is kept on
/// both returns.
///
/// # Safety
///
/// Called only by bionic's `vfork` (`aosp/bionic/arch-x86_64/vfork.S`).
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
pub unsafe extern "sysv64" fn andruna_vfork() {
    core::arch::naked_asm!(
        "mov rax, rsp",
        "push rbx",
        "push rbp",
        "push r12",
        "push r13",
        "push r14",
        "push r15",
        "push rdi",
        "push rax",
        // The block (`Saved`) is at rsp; rsi stays the second argument.
        "mov rdi, rsp",
        // Entry rsp is 8 mod 16, and still is after eight pushes.
        "sub rsp, 8",
        "call {begin}",
        "add rsp, 8",
        "pop rcx",
        "pop rdi",
        "pop r15",
        "pop r14",
        "pop r13",
        "pop r12",
        "pop rbp",
        "pop rbx",
        "ret",
        begin = sym begin,
    )
}

/// `__andruna_vfork` (arm64): x1 is the cached pid word, x2 `vfork`'s
/// return address. Returns 0 as the child; later, through
/// `__andruna_syscall`, the child's pid as the parent. x2 is kept on both
/// returns.
///
/// # Safety
///
/// Called only by bionic's `vfork` (`aosp/bionic/arch-arm64/vfork.S`).
#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
pub unsafe extern "C" fn andruna_vfork() {
    core::arch::naked_asm!(
        "sub sp, sp, #176",
        "stp x19, x20, [sp, #0]",
        "stp x21, x22, [sp, #16]",
        "stp x23, x24, [sp, #32]",
        "stp x25, x26, [sp, #48]",
        "stp x27, x28, [sp, #64]",
        "stp x29, x30, [sp, #80]",
        "stp d8, d9, [sp, #96]",
        "stp d10, d11, [sp, #112]",
        "stp d12, d13, [sp, #128]",
        "stp d14, d15, [sp, #144]",
        "add x9, sp, #176",
        "stp x9, x2, [sp, #160]",
        // The block (`Saved`) is at sp; x1 stays the second argument.
        "mov x0, sp",
        "bl {begin}",
        "ldr x2, [sp, #168]",
        "ldp x29, x30, [sp, #80]",
        "add sp, sp, #176",
        "ret",
        begin = sym begin,
    )
}

pub fn symbols() -> Vec<(&'static str, u64)> {
    vec![("__andruna_vfork", andruna_vfork as usize as u64)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_matches_the_entry_code() {
        #[cfg(target_arch = "x86_64")]
        {
            // Pushed rbx first, the entry rsp last.
            assert_eq!(core::mem::offset_of!(Saved, sp), 0);
            assert_eq!(core::mem::offset_of!(Saved, rdi), 8);
            assert_eq!(core::mem::offset_of!(Saved, rbx), 56);
            assert_eq!(off::RET, 64);
            assert_eq!(off::RESULT, 72);
        }
        #[cfg(target_arch = "aarch64")]
        {
            assert_eq!(off::X19, 0);
            assert_eq!(off::D8, 96);
            assert_eq!(off::SP, 160);
            assert_eq!(off::X2, 168);
            assert_eq!(off::RESULT, 184);
        }
    }

    #[test]
    fn a_thread_without_a_child_is_normal() {
        assert!(!in_child());
        assert!(matches!(after_syscall(), After::Normal));
    }
}
