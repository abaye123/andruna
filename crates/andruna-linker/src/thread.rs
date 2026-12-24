//! Guest threads on Windows threads.
//!
//! bionic creates threads itself (`pthread_create` allocates the stack and
//! the static TLS, then calls `__bionic_clone`); in Andruna's build
//! `__bionic_clone` calls [`clone_thread`] (`__andruna_clone_thread`),
//! which starts a Windows thread that sets the thread pointer, switches to
//! bionic's stack and calls bionic's `__start_thread(fn, arg)`. The kernel
//! parts of `clone` are done here: `CLONE_PARENT_SETTID`,
//! `CLONE_CHILD_SETTID`, `CLONE_SETTLS`, and at exit
//! `CLONE_CHILD_CLEARTID` (store 0, futex wake), which `pthread_join`
//! waits on.
//!
//! While a thread runs on a guest stack, the TEB's stack bounds describe
//! that stack, so Windows exception dispatch and stack walks accept it.
//! Guest stacks are fully committed memory: Linux code does not probe the
//! stack page by page, so a lazily committed Windows stack could be skipped
//! by a large frame. The guard below a stack is made one Windows handles
//! ([`andruna_lx::stack`], ADR 0232), so that native code which exhausts the
//! stack gets its `SIGSEGV`.

use core::ffi::c_void;
use std::cell::Cell;
use std::sync::atomic::{AtomicI32, Ordering};

use andruna_lx::linux::errno::*;
use andruna_lx::stack::{self, Bounds};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
use windows::Win32::System::Threading::{
    CREATE_SUSPENDED, CreateThread, ExitThread, GetThreadId, ResumeThread,
    STACK_SIZE_PARAM_IS_A_RESERVATION, THREAD_CREATION_FLAGS,
};

pub const CLONE_VM: i32 = 0x100;
pub const CLONE_THREAD: i32 = 0x10000;
pub const CLONE_SETTLS: i32 = 0x80000;
pub const CLONE_PARENT_SETTID: i32 = 0x100000;
pub const CLONE_CHILD_CLEARTID: i32 = 0x200000;
pub const CLONE_CHILD_SETTID: i32 = 0x1000000;

/// Windows stack of a guest thread's host side (the guest runs on its own
/// stack; this one only holds the start frame).
const HOST_STACK: usize = 256 << 10;

thread_local! {
    /// `CLONE_CHILD_CLEARTID` / `set_tid_address` word.
    static CLEAR_TID: Cell<u64> = const { Cell::new(0) };
    /// Stack pointer on the Windows stack, saved when switching to the
    /// guest stack.
    static HOST_SP: Cell<u64> = const { Cell::new(0) };
    /// The TEB's stack before switching.
    static SAVED_BOUNDS: Cell<Option<Bounds>> = const { Cell::new(None) };
    /// The TEB's stack of the guest while a system call runs on the Windows
    /// stack (`None`: not in a system call).
    static IN_SYSCALL: Cell<Option<Bounds>> = const { Cell::new(None) };
}

/// Bytes kept free below the saved Windows stack pointer.
const HOST_STACK_RED_ZONE: u64 = 256;

/// Moves a system call of a guest thread to its Windows stack (see
/// `__andruna_syscall`): sets the TEB bounds to that stack and returns the
/// stack pointer to use, or 0 when the thread has no Windows stack saved
/// or is already in a system call (nested calls stay where they are).
pub(crate) fn enter_host_stack() -> u64 {
    // A call from the guest stack is not nested in the one before: that one
    // never came back here (`rt_sigreturn`, or a handler of its fault that
    // left with `siglongjmp`).
    enter_host_stack_if(|_| stack::on_guest_stack()).unwrap_or(0)
}

/// [`enter_host_stack`] for a call whose caller's stack pointer is `sp`,
/// maybe on a stack the caller made itself (Go's goroutines). A call nested
/// in another one comes from a signal handler, on the alternate stack or on
/// the Windows stack below that call. `None`: the call stays where it is.
#[cfg(target_arch = "x86_64")]
pub(crate) fn enter_host_stack_from(sp: u64) -> Option<u64> {
    enter_host_stack_if(|host| {
        let on_alternate = andruna_lx::signal::alternate_stack()
            .is_some_and(|(lo, size)| (lo..lo + size).contains(&sp));
        if on_alternate || (host.dealloc..host.base).contains(&sp) {
            return None;
        }
        stack::guest_bounds(None)
    })
}

/// The part both have: `when_in_call` is asked for the bounds of the
/// caller's stack, given those of the Windows stack, if a call did not
/// come back; `None` when that one is still going on.
fn enter_host_stack_if(when_in_call: impl FnOnce(Bounds) -> Option<Bounds>) -> Option<u64> {
    let sp = HOST_SP.with(|c| c.get());
    let host = SAVED_BOUNDS.with(|c| c.get())?;
    if sp == 0 {
        return None;
    }
    let guest = if IN_SYSCALL.with(|c| c.get()).is_some() {
        when_in_call(host)?
    } else {
        stack::bounds()
    };
    stack::entering_host_stack();
    IN_SYSCALL.with(|c| c.set(Some(guest)));
    stack::set_bounds(host);
    Some(sp - HOST_STACK_RED_ZONE)
}

/// Back to the guest stack after [`enter_host_stack`].
pub(crate) fn leave_host_stack() {
    if let Some(b) = take_caller() {
        stack::set_bounds(b);
    }
}

/// The end of a system call that [`enter_host_stack`] moved: the bounds of
/// the caller's stack. The TEB still describes the Windows stack.
pub(crate) fn take_caller() -> Option<Bounds> {
    let b = IN_SYSCALL.with(|c| c.take())?;
    // The call may have changed the guard below the stack.
    Some(stack::guest_bounds(Some(b)).unwrap_or(b))
}

/// The TEB stack bounds `(base, limit)` for a guest stack whose top is
/// `top`: the Windows allocation that holds it, from its start
/// (`AllocationBase`, which includes a guard region at the bottom) to the
/// end of the pages above `top - 16` that share their state.
///
/// `VirtualQuery`'s `BaseAddress` is the queried page itself, not the start
/// of the region, so it cannot serve as the limit: with it the bounds
/// covered only the top page of the stack. x64 never checks the bounds
/// when a vectored handler resumes a thread, but Windows ARM64 does
/// (`RtlGuardRestoreContext` ends the process with
/// `FAST_FAIL_INVALID_SET_OF_CONTEXT` when the stack pointer of the
/// resumed context lies outside them), so every emulated instruction on a
/// guest thread ended the process there.
///
/// A stack lx mapped is described by lx's own table
/// ([`andruna_lx::mem::stack_region`]): a stack mapped over address space
/// that earlier unmaps split is several Windows allocations, and the
/// allocation holding the top can be a few pages long. With bounds that
/// small the stack pointer soon left them, and Windows code that reads
/// them (exception dispatch, stack checks in system libraries such as the
/// shader compiler ANGLE calls) then misbehaved. `AllocationBase` is the
/// fallback for memory lx does not own.
fn region_of(top: u64) -> (u64, u64) {
    if let Some((start, end)) = andruna_lx::mem::stack_region((top - 16) as usize) {
        return (end as u64, start as u64);
    }
    let mut mbi = MEMORY_BASIC_INFORMATION::default();
    // SAFETY: queries the address space only.
    let n = unsafe {
        VirtualQuery(
            Some((top - 16) as *const c_void),
            &mut mbi,
            core::mem::size_of_val(&mbi),
        )
    };
    if n == 0 {
        return (top, top - 4096);
    }
    let hi = mbi.BaseAddress as u64 + mbi.RegionSize as u64;
    let lo = mbi.AllocationBase as u64;
    (hi, if lo == 0 || lo >= hi { top - 4096 } else { lo })
}

/// Switches the current thread to the guest stack `top` and calls the
/// guest function `entry(a0, a1)`; never returns.
fn enter_stack(top: u64, entry: u64, a0: u64, a1: u64) -> ! {
    // Above the saved stack pointer, for as long as the thread runs.
    #[cfg(target_arch = "x86_64")]
    let mut gate = crate::rawsys::Gate::new();
    #[cfg(target_arch = "x86_64")]
    gate.open();
    SAVED_BOUNDS.with(|c| c.set(Some(stack::bounds())));
    let (base, limit) = region_of(top);
    let host_sp = HOST_SP.with(|c| c.as_ptr());
    // SAFETY: the thread-local outlives the thread's guest code, and from
    // `switch_and_call` on only system calls use the Windows stack, which
    // are over whenever code runs on the guest stack.
    let bounds = unsafe { stack::attach(top, base, limit, host_sp) };
    stack::set_bounds(bounds);
    // SAFETY: `top` is the top of a committed stack owned by this thread
    // from now on; `entry` is a guest function with two arguments that does
    // not return (it ends the thread or the process).
    unsafe { switch_and_call(top, entry, a0, a1, host_sp) }
}

#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
unsafe extern "sysv64" fn switch_and_call(
    top: u64,
    entry: u64,
    a0: u64,
    a1: u64,
    save: *mut u64,
) -> ! {
    core::arch::naked_asm!(
        "mov [r8], rsp",
        "mov rsp, rdi",
        "and rsp, -16",
        "xor ebp, ebp",
        "mov rax, rsi",
        "mov rdi, rdx",
        "mov rsi, rcx",
        "call rax",
        "ud2",
    )
}

/// On arm64 the entry starts 16 bytes below the top, and with a zero link
/// register. Windows ARM64 exception dispatch accepts a frame only when its
/// establisher frame (the stack pointer at the function's entry) lies
/// strictly below the TEB stack base, which is the top here: with `sp` at
/// the top, the entry function's own frame (the one that catches, in a
/// thread's start routine) was rejected and every exception it should
/// have handled went unhandled. x64 gets the room from `call`, which pushes
/// the return address. With `br` and a zero `x30`, a stack walk ends at the
/// entry function (pc 0) instead of looping on this trampoline, which has
/// no unwind information.
#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
unsafe extern "C" fn switch_and_call(top: u64, entry: u64, a0: u64, a1: u64, save: *mut u64) -> ! {
    core::arch::naked_asm!(
        "mov x9, sp",
        "str x9, [x4]",
        "and x9, x0, #-16",
        "sub x9, x9, #16",
        "mov sp, x9",
        "mov x16, x1",
        "mov x0, x2",
        "mov x1, x3",
        "mov x29, xzr",
        "mov x30, xzr",
        // The entry never returns; a return would branch to 0 and fault.
        "br x16",
    )
}

/// Runs `f(a0, a1)` on the saved Windows stack of this thread; never
/// returns.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
unsafe extern "sysv64" fn on_host_stack(sp: u64, f: u64, a0: u64, a1: u64) -> ! {
    core::arch::naked_asm!(
        "mov rsp, rdi",
        "and rsp, -16",
        "mov rax, rsi",
        "mov rdi, rdx",
        "mov rsi, rcx",
        "call rax",
        "ud2",
    )
}

#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
unsafe extern "C" fn on_host_stack(sp: u64, f: u64, a0: u64, a1: u64) -> ! {
    core::arch::naked_asm!(
        "and x9, x0, #-16",
        "mov sp, x9",
        "mov x16, x1",
        "mov x0, x2",
        "mov x1, x3",
        "blr x16",
        "brk #0",
    )
}

gfn! {
    /// The end of a guest thread, on its Windows stack: unmaps the guest
    /// stack if asked, then clears the tid word and wakes the joiner. As
    /// with the kernel, the word is cleared only once the thread no longer
    /// uses its guest stack, because the joiner may free that stack.
    unsafe fn teardown(stack: u64, size: u64) -> () {
        if size != 0 {
            let _ = andruna_lx::mem::munmap(stack as usize, size as usize);
        }
        clear_tid();
        // SAFETY: ends the current thread; nothing on the guest stack is
        // used afterwards.
        unsafe { ExitThread(0) }
    }
}

fn clear_tid() {
    let ctid = CLEAR_TID.with(|c| c.replace(0));
    if ctid != 0 && ctid.is_multiple_of(4) {
        // SAFETY: the word registered by clone or set_tid_address, an
        // aligned i32 the thread's owner keeps alive until it is cleared.
        unsafe { (*(ctid as *const AtomicI32)).store(0, Ordering::Release) };
        andruna_lx::futex::wake(ctid as usize, 1);
    }
}

/// `set_tid_address`: remembers the word to clear at exit.
pub fn set_tid_address(p: u64) -> i64 {
    CLEAR_TID.with(|c| c.set(p));
    i64::from(andruna_lx::process::gettid())
}

/// Ends the current thread (`exit`, `_exit_with_stack_teardown`).
pub fn exit_current(status: i32, unmap: Option<(u64, u64)>) -> ! {
    let host_sp = HOST_SP.with(|c| c.get());
    if let Some(b) = SAVED_BOUNDS.with(|c| c.get()) {
        stack::set_bounds(b);
    }
    stack::detach();
    if host_sp != 0 {
        let (stack, size) = unmap.unwrap_or((0, 0));
        // SAFETY: `host_sp` is this thread's Windows stack, unused since the
        // switch; `teardown` never returns.
        unsafe { on_host_stack(host_sp, teardown as usize as u64, stack, size) }
    }
    clear_tid();
    // SAFETY: ends the current thread.
    unsafe { ExitThread(status as u32) }
}

struct Start {
    flags: i32,
    stack: u64,
    tls: u64,
    ctid: u64,
    entry: u64,
    func: u64,
    arg: u64,
}

unsafe extern "system" fn thread_start(p: *mut c_void) -> u32 {
    // SAFETY: `p` is the Box made by `clone_thread`, passed once.
    let s = unsafe { Box::from_raw(p as *mut Start) };
    let Start {
        flags,
        stack,
        tls,
        ctid,
        entry,
        func,
        arg,
    } = *s;
    if flags & CLONE_SETTLS != 0 {
        crate::tls::set_thread_pointer(tls);
    }
    if flags & CLONE_CHILD_CLEARTID != 0 {
        CLEAR_TID.with(|c| c.set(ctid));
    }
    enter_stack(stack, entry, func, arg)
}

/// `__andruna_clone_thread`: the thread part of `clone` (the kernel's
/// argument list).
#[allow(clippy::too_many_arguments)]
fn clone_thread(
    flags: i32,
    stack: u64,
    ptid: *mut i32,
    tls: u64,
    ctid: *mut i32,
    entry: u64,
    func: u64,
    arg: u64,
) -> i32 {
    if flags & (CLONE_VM | CLONE_THREAD) != (CLONE_VM | CLONE_THREAD) {
        // A new process: Windows cannot fork.
        return -ENOSYS;
    }
    if crate::vfork::in_child() {
        // A vfork child borrows the parent's thread until it executes a
        // program; it has no threads of its own (ADR 0225).
        return -ENOSYS;
    }
    if stack == 0 || entry == 0 {
        return -EINVAL;
    }
    // Windows writes exception records onto the stack a thread runs on and
    // cannot fault in lazily committed pages for that (ADR 0143).
    if andruna_lx::mem::commit_stack(stack as usize).is_err() {
        return -ENOMEM;
    }
    let start = Box::into_raw(Box::new(Start {
        flags,
        stack,
        tls,
        ctid: ctid as u64,
        entry,
        func,
        arg,
    }));
    let mut tid = 0u32;
    // SAFETY: a valid start routine and parameter; the thread starts
    // suspended so the ids are stored before it runs.
    let h = unsafe {
        CreateThread(
            None,
            HOST_STACK,
            Some(thread_start),
            Some(start as *const c_void),
            THREAD_CREATION_FLAGS(CREATE_SUSPENDED.0 | STACK_SIZE_PARAM_IS_A_RESERVATION.0),
            Some(&mut tid),
        )
    };
    let h: HANDLE = match h {
        Ok(h) => h,
        Err(_) => {
            // SAFETY: the thread was not created; the Box is still ours.
            drop(unsafe { Box::from_raw(start) });
            return -EAGAIN;
        }
    };
    // SAFETY: querying the new thread's id.
    let tid = unsafe { GetThreadId(h) } as i32;
    if flags & CLONE_PARENT_SETTID != 0 && !ptid.is_null() {
        // SAFETY: the caller's tid word (bionic's pthread_internal_t).
        unsafe { ptid.write_volatile(tid) };
    }
    if flags & CLONE_CHILD_SETTID != 0 && !ctid.is_null() {
        // SAFETY: as above.
        unsafe { ctid.write_volatile(tid) };
    }
    // The new thread starts with the creator's signal mask, as on Linux.
    andruna_lx::signal::inherit_to(tid);
    // SAFETY: resumes and releases the thread handle.
    unsafe {
        ResumeThread(h);
        let _ = CloseHandle(h);
    }
    tid
}

gfn! {
    #[allow(clippy::too_many_arguments)]
    unsafe fn h_clone_thread(
        flags: i32,
        stack: u64,
        ptid: *mut i32,
        tls: u64,
        ctid: *mut i32,
        entry: u64,
        func: u64,
        arg: u64,
    ) -> i32 {
        crate::host::guard(-EAGAIN, || clone_thread(flags, stack, ptid, tls, ctid, entry, func, arg))
    }
}

gfn! {
    unsafe fn h_exit_with_stack_teardown(stack: u64, size: u64) -> () {
        exit_current(0, Some((stack, size)))
    }
}

gfn! {
    unsafe fn h_set_tls(tp: u64) -> () {
        crate::tls::set_thread_pointer(tp)
    }
}

/// The guard below a stack the loader makes. Windows handles a stack
/// overflow in it (ADR 0232): its record takes 1.8 to 11.7 KiB, below a
/// stack pointer that can lie some way into the guard.
const GUARD: u64 = 32 << 10;

/// A committed guest stack for a thread the loader starts itself.
pub struct GuestStack {
    pub base: u64,
    pub size: u64,
}

impl GuestStack {
    /// Maps `size` bytes read-write with a `PROT_NONE` guard below
    /// ([`GUARD`]).
    pub fn new(size: u64) -> crate::Result<Self> {
        use andruna_lx::linux::mman::*;
        let g = GUARD;
        let a = andruna_lx::mem::mmap(
            0,
            (size + g) as usize,
            PROT_READ | PROT_WRITE,
            MAP_PRIVATE | MAP_ANONYMOUS,
            -1,
            0,
        )? as u64;
        andruna_lx::mem::mprotect(a as usize, g as usize, PROT_NONE)?;
        Ok(Self { base: a + g, size })
    }

    pub fn top(&self) -> u64 {
        self.base + self.size
    }
}

/// Starts a Windows thread that switches to `stack` (top `top`, which
/// may be below data the caller placed on it) and calls the host function
/// `f(arg)` there; `f` never returns (it enters guest code or ends the
/// process). Returns once the thread runs.
pub fn spawn_on_stack(top: u64, f: u64, arg: u64) -> crate::Result<()> {
    // As in `clone_thread`.
    andruna_lx::mem::commit_stack(top as usize)?;
    let start = Box::into_raw(Box::new(Start {
        flags: 0,
        stack: top,
        tls: 0,
        ctid: 0,
        entry: f,
        func: arg,
        arg: 0,
    }));
    // SAFETY: as in `clone_thread`.
    let h = unsafe {
        CreateThread(
            None,
            HOST_STACK,
            Some(thread_start),
            Some(start as *const c_void),
            STACK_SIZE_PARAM_IS_A_RESERVATION,
            None,
        )
    }
    .map_err(|e| crate::Error::new(format!("CreateThread failed: {e}")))?;
    // SAFETY: releases the handle; the thread keeps running.
    let _ = unsafe { CloseHandle(h) };
    Ok(())
}

pub fn symbols() -> Vec<(&'static str, u64)> {
    vec![
        ("__andruna_clone_thread", h_clone_thread as usize as u64),
        (
            "__andruna_exit_with_stack_teardown",
            h_exit_with_stack_teardown as usize as u64,
        ),
        ("__andruna_set_tls", h_set_tls as usize as u64),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    static SEEN: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn stack_bounds_cover_the_whole_guest_stack() {
        let st = GuestStack::new(1 << 20).unwrap();
        // A stack pointer anywhere in the stack must lie inside the bounds
        // the thread gets (Windows ARM64 checks them on every resume from
        // a vectored handler).
        let (base, limit) = region_of(st.top());
        assert!(base >= st.top(), "{base:#x} below the top {:#x}", st.top());
        assert!(
            limit <= st.base,
            "{limit:#x} above the bottom {:#x}",
            st.base
        );
        assert!(
            st.base - limit <= 64 << 10,
            "only the guard below the stack"
        );
    }

    /// A stack mapped where earlier unmaps split the address space, as a
    /// new thread's stack lands where freed stacks were: Windows holds it
    /// as several allocations, and the bounds must still cover all of it
    /// (with the top allocation only, the stack pointer of a thread deep in
    /// a call left them; seen as a crash inside the shader compiler).
    #[test]
    fn stack_bounds_cover_a_stack_mapped_over_split_address_space() {
        let (a, len, bottom, top) = split_stack();

        // The precondition: Windows sees an allocation that starts well
        // above the bottom of the stack.
        let mut mbi = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: queries the address space only.
        let n = unsafe {
            VirtualQuery(
                Some((top - 16) as *const c_void),
                &mut mbi,
                core::mem::size_of_val(&mbi),
            )
        };
        assert_ne!(n, 0);
        assert!(
            mbi.AllocationBase as u64 > bottom,
            "the stack is one Windows allocation; the test does not split it"
        );

        let (base, limit) = region_of(top);
        assert!(base >= top, "{base:#x} below the top {top:#x}");
        assert_eq!(
            limit, bottom,
            "the bounds end above the bottom of the stack"
        );
        // Every page of the stack is usable down to the bottom.
        // SAFETY: the stack is mapped read-write and committed.
        unsafe { (bottom as *mut u8).write_volatile(1) };
        andruna_lx::mem::munmap(a, len).unwrap();
    }

    /// A 1 MiB stack with a guard page below, mapped where earlier unmaps
    /// split the address space into 16 KiB pieces, committed as
    /// `clone_thread` commits a stack: `(mapping, its length, bottom, top)`.
    fn split_stack() -> (usize, usize, u64, u64) {
        use andruna_lx::linux::mman::*;
        use andruna_lx::mem::{mmap, mprotect, munmap};
        let g = PAGE_SIZE;
        let size = 1usize << 20;
        let piece = 0x4000;
        let rw = PROT_READ | PROT_WRITE;
        let anon = MAP_PRIVATE | MAP_ANONYMOUS;
        let a = mmap(0, size + g, rw, anon, -1, 0).unwrap();
        for k in (1..size / piece).step_by(2) {
            munmap(a + g + k * piece, piece).unwrap();
        }
        let b = mmap(a, size + g, rw, anon | MAP_FIXED | MAP_NORESERVE, -1, 0).unwrap();
        assert_eq!(b, a);
        mprotect(a, g, PROT_NONE).unwrap();
        let bottom = (a + g) as u64;
        let top = bottom + size as u64;
        andruna_lx::mem::commit_stack(top as usize).unwrap();
        (a, size + g, bottom, top)
    }

    /// What `unwinding_child` saw: 1 when the exception deep in its stack
    /// was caught.
    static CAUGHT: AtomicU64 = AtomicU64::new(0);

    #[inline(never)]
    fn deep(n: u32) -> u32 {
        // 8 KiB of stack per level, kept by black_box.
        let mut frame = [0u8; 8192];
        frame[0] = n as u8;
        std::hint::black_box(&mut frame);
        if n == 0 {
            // Unwinding here is a Windows exception (RaiseException): the
            // dispatcher walks the frames and accepts only those inside
            // the TEB stack bounds.
            std::panic::resume_unwind(Box::new(7u32));
        }
        deep(n - 1) + u32::from(frame[1])
    }

    gfn! {
        unsafe fn unwinding_child(_func: u64, _arg: u64) -> () {
            let r = std::panic::catch_unwind(|| deep(24));
            CAUGHT.store(u64::from(r.is_err()), Ordering::SeqCst);
            exit_current(0, None)
        }
    }

    /// An exception raised 200 KiB down a guest thread's stack, in host
    /// code with its own handler, reaches that handler (here the thread's
    /// start routine, whose frame begins at the top of the stack: on arm64
    /// that frame must lie below the TEB stack base, see `switch_and_call`). With bounds that
    /// covered only the top of a split stack, Windows found no valid frame
    /// and ended the process with the raw exception code: the app crash in
    /// the shader compiler (0xC0000094, handled inside D3DCompile when the
    /// bounds are right).
    #[test]
    fn exceptions_deep_in_a_split_guest_stack_reach_their_handler() {
        let (a, len, _bottom, top) = split_stack();
        let tid = Box::new(AtomicI32::new(-1));
        let tls = Box::new([0u64; 8]);
        let ctid = tid.as_ptr();
        let flags =
            CLONE_VM | CLONE_THREAD | CLONE_SETTLS | CLONE_PARENT_SETTID | CLONE_CHILD_CLEARTID;
        let r = clone_thread(
            flags,
            top,
            ctid,
            tls.as_ptr() as u64,
            ctid,
            unwinding_child as usize as u64,
            0,
            0,
        );
        assert!(r > 0);
        for _ in 0..5000 {
            if tid.load(Ordering::Acquire) == 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(tid.load(Ordering::Acquire), 0, "the thread did not end");
        assert_eq!(CAUGHT.load(Ordering::SeqCst), 1);
        andruna_lx::mem::munmap(a, len).unwrap();
    }

    gfn! {
        unsafe fn child(func: u64, arg: u64) -> () {
            // Runs on the guest stack with the thread pointer set.
            let local = 0u8;
            let sp = &local as *const u8 as u64;
            SEEN.store(func ^ arg ^ crate::tls::current(), Ordering::SeqCst);
            assert!(sp < arg && sp > arg - (1 << 20));
            assert!(stack::bounds().base >= arg);
            exit_current(0, None)
        }
    }

    #[test]
    fn clone_runs_on_the_given_stack_and_clears_tid() {
        let stack = GuestStack::new(1 << 20).unwrap();
        let tls = Box::new([0u64; 8]);
        let tid = Box::new(AtomicI32::new(-1));
        let ctid = tid.as_ptr();
        let flags =
            CLONE_VM | CLONE_THREAD | CLONE_SETTLS | CLONE_PARENT_SETTID | CLONE_CHILD_CLEARTID;
        let r = clone_thread(
            flags,
            stack.top(),
            ctid,
            tls.as_ptr() as u64,
            ctid,
            child as usize as u64,
            0x55,
            stack.top(),
        );
        assert!(r > 0);
        // Wait for CLONE_CHILD_CLEARTID.
        for _ in 0..2000 {
            if tid.load(Ordering::Acquire) == 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(tid.load(Ordering::Acquire), 0);
        assert_eq!(
            SEEN.load(Ordering::SeqCst),
            0x55 ^ stack.top() ^ tls.as_ptr() as u64
        );
    }

    /// Where the signal handler of `queued_signal_runs_on_the_guest_stack`
    /// ran: its stack pointer and the TEB stack base at that time.
    static HANDLER_SP: AtomicU64 = AtomicU64::new(0);
    static HANDLER_BASE: AtomicU64 = AtomicU64::new(0);
    static GUEST_DONE: AtomicU64 = AtomicU64::new(0);

    gfn! {
        unsafe fn on_signal(_sig: i32, _info: *mut c_void, _uc: *mut c_void) -> () {
            let local = 0u8;
            HANDLER_SP.store(&local as *const u8 as u64, Ordering::SeqCst);
            HANDLER_BASE.store(stack::bounds().base, Ordering::SeqCst);
        }
    }

    gfn! {
        unsafe fn signalling_child(_func: u64, top: u64) -> () {
            use andruna_lx::linux::signal::{KernelSigaction, SA_SIGINFO, SIGUSR2};
            let act = KernelSigaction {
                handler: on_signal as usize as u64,
                flags: SA_SIGINFO,
                restorer: 0,
                mask: 0,
            };
            let old = andruna_lx::signal::sigaction(SIGUSR2, Some(act), 8).unwrap();
            #[cfg(target_arch = "x86_64")]
            let tgkill = 234;
            #[cfg(target_arch = "aarch64")]
            let tgkill = 131;
            let pid = i64::from(andruna_lx::process::getpid());
            let tid = i64::from(andruna_lx::process::gettid());
            // The signal is queued for this thread and delivered when the
            // call returns, after `__andruna_syscall` left the Windows stack.
            let r = crate::syscall::tests::call(tgkill, [pid, tid, i64::from(SIGUSR2), 0, 0, 0]);
            andruna_lx::signal::sigaction(SIGUSR2, Some(old), 8).unwrap();
            GUEST_DONE.store(if r == 0 { top } else { 1 }, Ordering::SeqCst);
            exit_current(0, None)
        }
    }

    #[test]
    fn queued_signal_runs_on_the_guest_stack() {
        crate::debug::install_handler();
        let stack = GuestStack::new(1 << 20).unwrap();
        let tls = Box::new([0u64; 8]);
        let tid = Box::new(AtomicI32::new(-1));
        let ctid = tid.as_ptr();
        let flags =
            CLONE_VM | CLONE_THREAD | CLONE_SETTLS | CLONE_PARENT_SETTID | CLONE_CHILD_CLEARTID;
        let top = stack.top();
        let r = clone_thread(
            flags,
            top,
            ctid,
            tls.as_ptr() as u64,
            ctid,
            signalling_child as usize as u64,
            top,
            top,
        );
        assert!(r > 0);
        for _ in 0..5000 {
            if tid.load(Ordering::Acquire) == 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(GUEST_DONE.load(Ordering::SeqCst), top, "tgkill failed");
        let sp = HANDLER_SP.load(Ordering::SeqCst);
        assert!(
            sp < top && sp > top - (1 << 20),
            "handler ran off the guest stack: {sp:#x}"
        );
        // The TEB describes the guest stack while the handler runs.
        assert!(HANDLER_BASE.load(Ordering::SeqCst) >= top);
        assert!(HANDLER_BASE.load(Ordering::SeqCst) - top < (1 << 20));
    }

    /// Overflows of `overflowing_child` so far, where its stack ends, and
    /// what the handler saw wrong.
    static OVERFLOWS: AtomicU64 = AtomicU64::new(0);
    static STACK_LOW: AtomicU64 = AtomicU64::new(0);
    static WRONG: AtomicU64 = AtomicU64::new(0);

    #[inline(never)]
    fn endless(n: u64) -> u64 {
        let mut pad = [0u64; 24];
        pad[(n % 24) as usize] = n;
        if std::hint::black_box(&mut pad)[5] == u64::MAX {
            return n;
        }
        endless(n + 1) + std::hint::black_box(&pad)[3]
    }

    gfn! {
        /// The handler of `overflowing_child`: goes on at the start of the
        /// thread's function again, on its nearly empty stack.
        unsafe fn on_overflow(_sig: i32, info: *mut c_void, uc: *mut c_void) -> () {
            let low = STACK_LOW.load(Ordering::SeqCst);
            // SAFETY: the siginfo and ucontext of the running handler.
            let addr = unsafe { *(info as *const u64).add(2) };
            if addr >= low || addr < low - (64 << 10) {
                WRONG.store(addr, Ordering::SeqCst);
            }
            // The stack pointer of the code that ran out of stack: not one
            // of the host's own, met while it handled the overflow.
            #[cfg(target_arch = "x86_64")]
            let sp_at = 5 + 15;
            #[cfg(target_arch = "aarch64")]
            let sp_at = 23 + 31;
            // SAFETY: a register in the ucontext of the running handler.
            let sp = unsafe { *(uc as *const u64).add(sp_at) };
            if sp >= low + (8 << 10) || sp < low - (64 << 10) {
                WRONG.store(sp, Ordering::SeqCst);
            }
            OVERFLOWS.fetch_add(1, Ordering::SeqCst);
            let top = low + (512 << 10);
            #[cfg(target_arch = "x86_64")]
            // SAFETY: gregs start at 40; rsp is the 16th register, rip the
            // 17th, rdi the 9th.
            unsafe {
                let g = (uc as *mut u64).add(5);
                g.add(15).write(top - 8);
                g.add(16).write(overflowing_child as usize as u64);
            }
            #[cfg(target_arch = "aarch64")]
            // SAFETY: regs start at 184; sp and pc follow the 31 of them.
            unsafe {
                let r = (uc as *mut u64).add(23);
                r.add(31).write(top);
                r.add(32).write(overflowing_child as usize as u64);
            }
        }
    }

    gfn! {
        unsafe fn overflowing_child(_func: u64, _arg: u64) -> () {
            use andruna_lx::linux::signal::StackT;
            if OVERFLOWS.load(Ordering::SeqCst) == 0 {
                let alt = GuestStack::new(64 << 10).unwrap();
                andruna_lx::signal::sigaltstack(
                    Some(StackT { ss_sp: alt.base, ss_flags: 0, _pad: 0, ss_size: alt.size }),
                    0,
                )
                .unwrap();
            }
            if OVERFLOWS.load(Ordering::SeqCst) < 10 {
                endless(0);
            }
            exit_current(0, None)
        }
    }

    /// Overflows at which the kernel had opened all of the guard, and others.
    static OPENED: AtomicU64 = AtomicU64::new(0);
    static NOT_OPENED: AtomicU64 = AtomicU64::new(0);
    static GUARD_SIZE: AtomicU64 = AtomicU64::new(0);

    /// Runs before lx's handler, on the exhausted stack.
    unsafe extern "system" fn look_at_the_guard(
        ep: *mut windows::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS,
    ) -> i32 {
        use windows::Win32::System::Memory::*;
        // SAFETY: the system's record.
        let rec = unsafe { &*(*ep).ExceptionRecord };
        let low = STACK_LOW.load(Ordering::SeqCst) as usize;
        // Other tests' exceptions come here too.
        if rec.ExceptionCode == windows::Win32::Foundation::EXCEPTION_STACK_OVERFLOW
            && low != 0
            && (low - 0x1000..low).contains(&rec.ExceptionInformation[1])
        {
            let lo = low - GUARD_SIZE.load(Ordering::SeqCst) as usize;
            let mut q = MEMORY_BASIC_INFORMATION::default();
            // SAFETY: `q` is a valid out buffer of the size passed.
            unsafe { VirtualQuery(Some(lo as *const c_void), &mut q, size_of_val(&q)) };
            let all = q.Protect == PAGE_READWRITE && lo + q.RegionSize >= low;
            if all { &OPENED } else { &NOT_OPENED }.fetch_add(1, Ordering::SeqCst);
        }
        0
    }

    /// Tells the test's log, also when the process then ends, how much
    /// Windows writes for an exception here: with AMX (bits 17 and 18 of the
    /// enabled state) 14.3 KiB of stack, else under 7 (ADR 0205).
    fn tell_the_processor(stage: &str) {
        use std::io::Write as _;
        #[cfg(target_arch = "x86_64")]
        let state = {
            use core::arch::x86_64::{__cpuid, _xgetbv};
            #[target_feature(enable = "xsave")]
            fn xcr0() -> u64 {
                // SAFETY: the caller checked OSXSAVE; register 0 always exists.
                unsafe { _xgetbv(0) }
            }
            // SAFETY: every x86-64 processor has CPUID.
            if unsafe { __cpuid(1) }.ecx & (1 << 27) == 0 {
                0
            } else {
                // SAFETY: OSXSAVE is set, so `xgetbv` is usable.
                unsafe { xcr0() }
            }
        };
        #[cfg(not(target_arch = "x86_64"))]
        let state = 0;
        let cpu = std::env::var("PROCESSOR_IDENTIFIER").unwrap_or_default();
        // Not the print macros, whose output the test harness keeps.
        let _ = writeln!(
            std::io::stderr(),
            "stack overflow test: {stage}, enabled state {state:#x}, {cpu}"
        );
    }

    /// Host code that exhausts a guest thread's stack (here Rust code; the
    /// guest programs of tests/guest.rs do it in guest code): the handler
    /// runs on the alternate stack, ten times in a row, also when the stack
    /// and its guard are spread over several Windows allocations. The kernel
    /// opens all of the guard each time: what it leaves armed would end the
    /// process now and then, when the dispatch needs more stack than usual.
    #[test]
    fn stack_overflow_runs_the_handler_on_the_alternate_stack() {
        use andruna_lx::linux::mman::*;
        use andruna_lx::linux::signal::{KernelSigaction, SA_ONSTACK, SA_SIGINFO, SIGSEGV};
        use andruna_lx::mem::{mmap, mprotect, munmap};
        crate::debug::install_handler();
        let act = KernelSigaction {
            handler: on_overflow as usize as u64,
            flags: SA_SIGINFO | SA_ONSTACK,
            restorer: 0,
            mask: 0,
        };
        let old = andruna_lx::signal::sigaction(SIGSEGV, Some(act), 8).unwrap();
        // SAFETY: a handler that only looks, removed below.
        let look = unsafe {
            windows::Win32::System::Diagnostics::Debug::AddVectoredExceptionHandler(
                1,
                Some(look_at_the_guard),
            )
        };
        for (split, guard) in [
            (false, 32usize << 10),
            (true, 32 << 10),
            (false, 16 << 10),
            (true, 16 << 10),
            (true, 64 << 10),
        ] {
            tell_the_processor(&format!("split {split}, guard {guard:#x}"));
            let size = 1usize << 20;
            GUARD_SIZE.store(guard as u64, Ordering::SeqCst);
            OPENED.store(0, Ordering::SeqCst);
            let rw = PROT_READ | PROT_WRITE;
            let anon = MAP_PRIVATE | MAP_ANONYMOUS;
            let a = mmap(0, guard + size, rw, anon, -1, 0).unwrap();
            if split {
                // The guard and the end of the stack are mapped in pieces.
                for k in 0..16 {
                    let at = a + k * 0x3000;
                    assert_eq!(mmap(at, 0x3000, rw, anon | MAP_FIXED, -1, 0), Ok(at));
                }
            }
            mprotect(a, guard, PROT_NONE).unwrap();
            let low = (a + guard) as u64;
            STACK_LOW.store(low, Ordering::SeqCst);
            OVERFLOWS.store(0, Ordering::SeqCst);
            let tls = Box::new([0u64; 8]);
            let tid = Box::new(AtomicI32::new(-1));
            let ctid = tid.as_ptr();
            let r = clone_thread(
                CLONE_VM | CLONE_THREAD | CLONE_SETTLS | CLONE_PARENT_SETTID | CLONE_CHILD_CLEARTID,
                low + size as u64,
                ctid,
                tls.as_ptr() as u64,
                ctid,
                overflowing_child as usize as u64,
                0,
                0,
            );
            assert!(r > 0);
            for _ in 0..10_000 {
                if tid.load(Ordering::Acquire) == 0 {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            assert_eq!(OVERFLOWS.load(Ordering::SeqCst), 10, "split: {split}");
            assert_eq!(NOT_OPENED.load(Ordering::SeqCst), 0, "split: {split}");
            assert_eq!(OPENED.load(Ordering::SeqCst), 10, "split: {split}");
            assert_eq!(WRONG.load(Ordering::SeqCst), 0);
            assert_eq!(tid.load(Ordering::Acquire), 0);
            // The guard is the program's plain memory again.
            mprotect(a, guard, rw).unwrap();
            // SAFETY: the mapping, readable and writable now.
            unsafe { core::ptr::write_bytes(a as *mut u8, 1, guard + size) };
            munmap(a, guard + size).unwrap();
        }
        // SAFETY: the handler added above.
        unsafe { windows::Win32::System::Diagnostics::Debug::RemoveVectoredExceptionHandler(look) };
        andruna_lx::signal::sigaction(SIGSEGV, Some(old), 8).unwrap();
    }

    #[test]
    fn processes_cannot_be_cloned() {
        assert_eq!(
            clone_thread(
                0,
                1,
                core::ptr::null_mut(),
                0,
                core::ptr::null_mut(),
                1,
                0,
                0
            ),
            -ENOSYS
        );
    }
}
