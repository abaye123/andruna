//! Guest stacks as Windows sees them, and stack overflow in native code
//! (ADR 0232).
//!
//! Windows writes the record of a fault onto the stack of the faulting
//! thread, below its stack pointer, and calls the exception handlers there.
//! When a thread has run into the `PROT_NONE` guard below its stack there is
//! no writable memory at that place, so Windows ends the process without
//! calling anything. Linux writes the signal frame to the alternate stack
//! and needs nothing of the exhausted one.
//!
//! So the guard of a thread's stack (its *zone*: the `PROT_NONE` pages
//! directly below the accessible ones) is *armed*: its pages are committed
//! with `PAGE_GUARD`, and the TEB describes the zone as the end of a Windows
//! stack. The first access still faults, but Windows then opens the zone and
//! raises `STATUS_STACK_OVERFLOW`, whose record and handlers fit in it.
//! [`handle_exception`] moves to the thread's Windows stack at once, sets up
//! the signal's handler on the alternate stack, and the handler starts
//! through a trampoline that arms the zone again, after the last use of the
//! exhausted stack. A handler may thus return, change the context or
//! `siglongjmp`, and the next overflow finds a guard.
//!
//! For the guest nothing changes: lx's table, `/proc/self/maps` and bionic's
//! attributes still say `PROT_NONE`, and an access to the zone that is not an
//! overflow (a probe from a stack with room, another thread's access) arms
//! the page again at once and is an ordinary `SEGV_ACCERR`.
//!
//! An exception of any other kind can also find too little room: near the
//! end of the stack its record or its handlers reach the zone, and so can
//! host code the guest called. Windows opens the zone for them too. The
//! first time, only its lowest part is armed again ([`keep`]) and the thread
//! goes on (the zone is *lowered*); reaching that part is an overflow. All of
//! it is armed again when that exception is over, or at the next system call
//! made with the stack pointer clear of the zone ([`settle`]).
//!
//! # Undocumented parts
//!
//! The layout of the TEB beyond `NT_TIB` ([`Bounds`]), and what the kernel
//! does with it when a guard page is touched: between `DeallocationStack`
//! and `StackBase` it treats the page as the thread's own stack guard, and
//! when less than `GuaranteedStackBytes` are left it makes the rest
//! accessible and raises `STATUS_STACK_OVERFLOW` (see [`guarantee`]). It
//! can do so only within one Windows allocation, so the zone is made one
//! ([`mem::arm_guard`]). Where that is not possible it opens only the page
//! touched, and the dispatch opens the next ones as it reaches them, if it
//! can.

use core::cell::Cell;
use core::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering};

use windows::Win32::System::Diagnostics::Debug::{CONTEXT, EXCEPTION_POINTERS, RtlRestoreContext};

use crate::linux::mman::PAGE_SIZE;
use crate::{mem, sys};

const STATUS_GUARD_PAGE_VIOLATION: u32 = 0x8000_0001;
const STATUS_STACK_OVERFLOW: u32 = 0xC000_00FD;
const STATUS_ACCESS_VIOLATION: u32 = 0xC000_0005;

/// The part of a guard that is armed: the 64 KiB next to the stack.
pub const MAX_ZONE: usize = 64 << 10;

/// Stack that must be left above the zone for a fault in it to be handled
/// where it is (a probe, not an overflow).
const ROOM: u64 = 8 << 10;

/// The part of the zone that stays armed when a dispatch or host code used
/// the part above it: reaching it is an overflow, whose record and first
/// handler must fit in it. With the vector registers of AVX-512, 8 KiB do;
/// what the processor saves beyond that (AMX: 8 KiB) comes on top.
fn keep() -> usize {
    const KEEP: usize = 8 << 10;
    #[cfg(target_arch = "x86_64")]
    {
        /// The state up to AVX-512 and the protection keys, rounded up.
        const KEPT_STATE: usize = 2816;
        // SAFETY: every x86_64 processor has CPUID. Leaf 0xD is the bytes
        // of all state Windows enabled; every one Windows 11 runs on has it.
        let state = unsafe { core::arch::x86_64::__cpuid_count(0xD, 0) }.ebx as usize;
        KEEP + state.saturating_sub(KEPT_STATE).next_multiple_of(PAGE_SIZE)
    }
    #[cfg(target_arch = "aarch64")]
    KEEP
}

/// The farthest below the stack pointer that the kernel writes when it
/// dispatches an exception (11.7 KiB with AMX). ART's probes lie beyond:
/// 20 KiB (x86_64) and 16 KiB (arm64) below.
#[cfg(target_arch = "x86_64")]
const DISPATCH: u64 = 14 << 10;
#[cfg(target_arch = "aarch64")]
const DISPATCH: u64 = 12 << 10;

/// How far below its stack pointer code uses memory (the x86_64 red zone).
const RED_ZONE: u64 = 128;

/// Bytes kept free below the saved Windows stack pointer.
const HOST_RED_ZONE: u64 = 256;

// ---- the TEB -----------------------------------------------------------------

/// The fields of the TEB that describe the current stack. `base` and
/// `limit` are `NT_TIB.StackBase` and `StackLimit`; `dealloc`
/// (`DeallocationStack`, the start of the stack's reservation) and
/// `guarantee` (`GuaranteedStackBytes`, set by `SetThreadStackGuarantee`)
/// have no public declaration, but their offsets are the same in every
/// 64-bit Windows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Bounds {
    pub base: u64,
    pub limit: u64,
    pub dealloc: u64,
    pub guarantee: u32,
}

impl Bounds {
    const NONE: Bounds = Bounds {
        base: 0,
        limit: 0,
        dealloc: 0,
        guarantee: 0,
    };
}

const TEB_STACK_BASE: usize = 0x8;
const TEB_STACK_LIMIT: usize = 0x10;
const TEB_DEALLOCATION_STACK: usize = 0x1478;
const TEB_GUARANTEED_STACK_BYTES: usize = 0x1748;

fn teb() -> *mut u8 {
    let t: *mut u8;
    #[cfg(target_arch = "x86_64")]
    // SAFETY: gs:[0x30] is the TEB's self pointer on x64 Windows.
    unsafe {
        core::arch::asm!("mov {}, gs:[0x30]", out(reg) t, options(nostack, readonly, preserves_flags))
    };
    #[cfg(target_arch = "aarch64")]
    // SAFETY: x18 holds the TEB in user mode on Windows ARM64.
    unsafe {
        core::arch::asm!("mov {}, x18", out(reg) t, options(nomem, nostack, preserves_flags))
    };
    t
}

/// The calling thread's stack as its TEB describes it.
pub fn bounds() -> Bounds {
    let t = teb();
    // SAFETY: aligned fields of the calling thread's TEB, which is larger
    // than the highest offset.
    unsafe {
        Bounds {
            base: t.add(TEB_STACK_BASE).cast::<u64>().read_volatile(),
            limit: t.add(TEB_STACK_LIMIT).cast::<u64>().read_volatile(),
            dealloc: t.add(TEB_DEALLOCATION_STACK).cast::<u64>().read_volatile(),
            guarantee: t
                .add(TEB_GUARANTEED_STACK_BYTES)
                .cast::<u32>()
                .read_volatile(),
        }
    }
}

/// Makes the calling thread's TEB describe the stack `b`. The thread must
/// have its own Windows stack there again when it ends: Windows frees the
/// memory at `dealloc` then.
pub fn set_bounds(b: Bounds) {
    let t = teb();
    // SAFETY: as in `bounds`; a thread writes only its own TEB.
    unsafe {
        t.add(TEB_STACK_BASE).cast::<u64>().write_volatile(b.base);
        t.add(TEB_STACK_LIMIT).cast::<u64>().write_volatile(b.limit);
        t.add(TEB_DEALLOCATION_STACK)
            .cast::<u64>()
            .write_volatile(b.dealloc);
        t.add(TEB_GUARANTEED_STACK_BYTES)
            .cast::<u32>()
            .write_volatile(b.guarantee);
    }
}

// ---- the thread's stacks -----------------------------------------------------

struct Thread {
    /// An address in the guest stack (0: not attached).
    probe: Cell<usize>,
    /// The guest stack, as the TEB describes it while the guest runs.
    guest: Cell<Bounds>,
    /// The armed pages below it, `[lo, hi)`; empty when there are none.
    zone: Cell<(usize, usize)>,
    /// The thread's Windows stack, and where its saved stack pointer is.
    host: Cell<Bounds>,
    host_sp: Cell<*const u64>,
    /// The zone is open: an overflow is being handled.
    exhausted: Cell<bool>,
    /// The zone is lowered: part of the guard is open.
    lowered: Cell<bool>,
    /// The guest's stack pointer, about, at its last system call made with
    /// the zone lowered.
    guest_sp: Cell<u64>,
    /// While an exception is handled on the Windows stack, or a signal after
    /// a system call ([`prepare`]): the lowest frame on the guest stack, and
    /// the bounds to set afterwards.
    floor: Cell<u64>,
    resume: Cell<Bounds>,
    /// The signal handler the trampoline goes on to.
    handler: Cell<u64>,
    /// The context record and bounds [`continue_entry`] goes on with.
    continue_at: Cell<(u64, Bounds)>,
    /// The copy of a context record that lay in the zone, the overflow's (a Windows allocation).
    context: Cell<usize>,
}

thread_local! {
    static THREAD: Thread = const {
        Thread {
            probe: Cell::new(0),
            guest: Cell::new(Bounds::NONE),
            zone: Cell::new((0, 0)),
            host: Cell::new(Bounds::NONE),
            host_sp: Cell::new(core::ptr::null()),
            exhausted: Cell::new(false),
            lowered: Cell::new(false),
            guest_sp: Cell::new(0),
            floor: Cell::new(0),
            resume: Cell::new(Bounds::NONE),
            handler: Cell::new(0),
            continue_at: Cell::new((0, Bounds::NONE)),
            context: Cell::new(0),
        }
    };
}

/// Threads whose zone is open. Meanwhile no thread arms a page of another
/// thread's stack again.
static OPEN: AtomicU32 = AtomicU32::new(0);

/// Tells lx that the calling thread, on its Windows stack now, goes on to
/// the guest stack `[limit, base)`: arms the guard below it and returns the
/// bounds to put in the TEB. The thread starts at `top`; from there to `base`
/// may be another mapping that happens to follow the stack. `host_sp` points
/// to the stack pointer the thread leaves its Windows stack with.
///
/// # Safety
///
/// `host_sp` stays valid until [`detach`], and the Windows stack below the
/// stack pointer stored there stays free while the thread runs on the guest
/// stack.
pub unsafe fn attach(top: u64, base: u64, limit: u64, host_sp: *const u64) -> Bounds {
    THREAD.with(|t| {
        t.host.set(bounds());
        t.host_sp.set(host_sp);
        t.probe.set(top as usize - 1);
        let (b, zone) = describe(
            base,
            limit,
            mem::arm_guard(limit as usize, false, false).unwrap_or(None),
        );
        t.zone.set(zone);
        t.guest.set(b);
        b
    })
}

/// The calling thread leaves its guest stack for good: the guard is a plain
/// `PROT_NONE` mapping again.
pub fn detach() {
    THREAD.with(|t| {
        if t.probe.replace(0) == 0 {
            return;
        }
        let (lo, hi) = t.zone.replace((0, 0));
        if lo < hi {
            // Up to the stack: the part above a lowered zone is open.
            mem::disarm_guard(lo, t.guest.get().limit as usize);
        }
        t.lowered.set(false);
        let c = t.context.replace(0);
        if c != 0 {
            let _ = sys::mem::release(c);
        }
    })
}

/// The `GuaranteedStackBytes` with which the kernel opens all of the zone
/// `[lo, hi)` at the first access. It opens that many bytes and one page
/// more, from `lo` on. If that reaches beyond the zone into another Windows
/// allocation it fails, and only the page touched is open: the dispatch of
/// the exception runs into the next one when it uses a little more stack than
/// usual (it waits for a lock), and Windows ends the process.
fn guarantee(lo: usize, hi: usize) -> u32 {
    (hi - lo).saturating_sub(PAGE_SIZE) as u32
}

/// The bounds for a stack with the armed `zone` below it.
fn describe(base: u64, limit: u64, zone: Option<(usize, usize)>) -> (Bounds, (usize, usize)) {
    match zone {
        // The kernel keeps the lowest page of a stack's reservation
        // inaccessible: one page below the zone, so that it opens it all.
        Some((lo, hi)) => (
            Bounds {
                base,
                limit,
                dealloc: (lo - PAGE_SIZE) as u64,
                guarantee: guarantee(lo, hi),
            },
            (lo, hi),
        ),
        // No guard: nothing between this thread's bounds may look like its
        // guard page, above all no armed page of another thread.
        None => (
            Bounds {
                base,
                limit,
                dealloc: limit,
                guarantee: 0,
            },
            (0, 0),
        ),
    }
}

/// The guest stack's bounds, when the calling thread has one. With `seen`,
/// bounds it ran with before (a signal handler on the alternate stack
/// widens them), the result covers those too.
pub fn guest_bounds(seen: Option<Bounds>) -> Option<Bounds> {
    THREAD.with(|t| {
        if t.probe.get() == 0 {
            return None;
        }
        let g = t.guest.get();
        Some(match seen {
            Some(s) => Bounds {
                base: s.base.max(g.base),
                limit: s.limit.min(g.limit),
                ..g
            },
            None => g,
        })
    })
}

/// The guest stack's bounds if the caller runs on that stack.
pub fn on_guest_stack() -> Option<Bounds> {
    let here = frame_address();
    guest_bounds(None).filter(|g| here >= g.limit && here < g.base)
}

/// The bounds to go on with where the TEB said `b` before (a signal frame
/// keeps them): a guest stack's guard may have changed since.
pub(crate) fn renewed(b: Bounds) -> Bounds {
    let on_host = THREAD.with(|t| b.dealloc == t.host.get().dealloc);
    if on_host {
        b
    } else {
        guest_bounds(Some(b)).unwrap_or(b)
    }
}

/// The protection or the mappings of `[start, end)` changed: if that can
/// concern the calling thread's guard (a runtime protects the end of its
/// own stack, or opens it for a while), the guard is found and armed again.
pub(crate) fn changed(start: usize, end: usize) {
    THREAD.with(|t| {
        let g = t.guest.get();
        if t.probe.get() == 0
            || t.exhausted.get()
            || t.lowered.get()
            || end <= (g.limit as usize).saturating_sub(MAX_ZONE)
            || start >= g.base as usize
        {
            return;
        }
        let (lo, hi) = t.zone.get();
        renew(t, start < hi && end > lo, false, false);
    })
}

/// The calling thread is about to leave its guest stack for a system call.
pub fn entering_host_stack() {
    THREAD.with(|t| {
        if t.lowered.get() {
            // From another stack (a signal handler's), the guest stack may
            // be in use down to anywhere.
            t.guest_sp.set(if on_guest_stack().is_some() {
                frame_address()
            } else {
                0
            });
        }
    })
}

/// Called in a system call, on the Windows stack: arms all of the guard
/// again if it was lowered and the guest does not use any of it now.
pub fn settle() {
    THREAD.with(|t| {
        if t.lowered.get()
            && !t.exhausted.get()
            && t.guest_sp.get() >= t.guest.get().limit + PAGE_SIZE as u64
        {
            t.lowered.set(false);
            renew(t, true, true, false);
        }
    })
}

/// Finds the guard below the thread's stack again and arms it, unless it is
/// where it was and not `touched`. With `clear`, its pages are zero again,
/// as they are for the guest (an overflow's dispatch wrote to them). `now`:
/// an exception interrupted the thread, so it does not wait for lx's table;
/// while another thread uses that, the guard is armed where it was.
fn renew(t: &Thread, touched: bool, clear: bool, now: bool) {
    let old = t.guest.get();
    let limit = match mem::stack_region_or_busy(t.probe.get(), now) {
        Ok(Some((lo, _))) => lo as u64,
        // The stack itself is gone.
        Ok(None) => return,
        Err(mem::Busy) => old.limit,
    };
    if limit == old.limit && !touched {
        return;
    }
    let guard = mem::arm_guard(limit as usize, clear, now).unwrap_or_else(|mem::Busy| {
        let (lo, hi) = t.zone.get();
        (lo < hi).then(|| {
            // Up to the stack: a lowered zone ends below it.
            mem::arm_pages(lo, limit as usize);
            (lo, limit as usize)
        })
    });
    let (b, zone) = describe(old.base, limit, guard);
    t.zone.set(zone);
    t.guest.set(b);
    let now = bounds();
    if now.dealloc == old.dealloc {
        set_bounds(Bounds {
            base: now.base,
            limit: if now.limit == old.limit {
                b.limit
            } else {
                now.limit.min(b.limit)
            },
            ..b
        });
    }
}

// ---- running on the Windows stack --------------------------------------------

#[inline(always)]
fn frame_address() -> u64 {
    let marker = 0u8;
    core::hint::black_box(&marker as *const u8) as u64
}

/// Runs `f` on the thread's Windows stack, with the TEB describing it.
///
/// # Safety
///
/// The calling thread is attached and is not using its Windows stack.
unsafe fn on_host_stack<F: FnOnce()>(f: F) {
    extern "C" fn run<F: FnOnce()>(p: *mut c_void) {
        // SAFETY: `p` is the Option below, taken once.
        if let Some(f) = unsafe { (*p.cast::<Option<F>>()).take() } {
            f()
        }
    }
    let mut f = Some(f);
    // SAFETY: the pointer given to `attach` (contract).
    let (host, sp) = THREAD.with(|t| (t.host.get(), unsafe { t.host_sp.get().read() }));
    let saved = bounds();
    set_bounds(host);
    // SAFETY: the Windows stack below the saved stack pointer is free
    // (contract); `run` takes the pointer to `f`, which outlives the call,
    // and does not unwind (its callers catch panics).
    unsafe {
        call_on(
            (sp - HOST_RED_ZONE) & !15,
            run::<F>,
            core::ptr::addr_of_mut!(f).cast(),
        )
    };
    set_bounds(saved);
}

/// Calls `f(arg)` with the stack pointer at `top`, 16-byte aligned.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
unsafe extern "C" fn call_on(top: u64, f: extern "C" fn(*mut c_void), arg: *mut c_void) {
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
unsafe extern "C" fn call_on(top: u64, f: extern "C" fn(*mut c_void), arg: *mut c_void) {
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

// ---- exceptions --------------------------------------------------------------

/// What an exception is to the guard of a stack.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Hit {
    /// Nothing: the other handlers take it. If it was an access to an armed
    /// page, its record now says what that is for the guest, an access
    /// violation.
    None,
    /// The thread goes on where it was; the page is open now.
    Open,
    /// The same, and only the lowest part of the zone is armed from now on.
    Lower,
    /// The stack overflowed.
    Overflow,
}

/// Runs the exception handler `rest` with the stack it needs. The host's
/// first vectored exception handler does nothing but call this.
///
/// Near the end of a guest stack `rest` runs on the thread's Windows stack.
/// A stack overflow does not reach `rest`: its signal handler is set up, or
/// without one that can run the process ends.
///
/// This function and those it calls on the faulting stack are kept small:
/// what they use must fit in the guard, below what Windows put there.
///
/// # Safety
///
/// `ep` is the exception information Windows passed to a vectored exception
/// handler, the call is made from that handler, and `rest` is sound to call
/// with it.
pub unsafe fn handle_exception(
    ep: *mut EXCEPTION_POINTERS,
    rest: unsafe fn(*mut EXCEPTION_POINTERS) -> i32,
) -> i32 {
    const CONTINUE_EXECUTION: i32 = -1;
    let here = frame_address();
    let near = THREAD.with(|t| {
        // An armed page is at most MAX_ZONE below the limit.
        let g = t.guest.get();
        t.probe.get() != 0 && here > g.dealloc && here < g.limit + ROOM
    });
    if !near {
        // SAFETY: forwarded from this function's contract.
        return unsafe {
            if classify(ep, None) == Hit::Open {
                CONTINUE_EXECUTION
            } else {
                rest(ep)
            }
        };
    }
    let mut result = CONTINUE_EXECUTION;
    THREAD.with(|t| {
        t.resume.set(bounds());
        t.floor.set(here);
        // SAFETY: the thread is attached and `here` is on its guest stack,
        // so its Windows stack is free; the rest as in the contract. Both
        // handlers catch their panics.
        unsafe {
            on_host_stack(|| match classify(ep, Some(here)) {
                Hit::Open => {}
                Hit::Lower => lower(t, here),
                Hit::Overflow => {
                    t.exhausted.set(true);
                    OPEN.fetch_add(1, Ordering::SeqCst);
                    t.resume.set(t.guest.get());
                    crate::signal::handle_overflow(ep);
                }
                Hit::None => {
                    result = rest(ep);
                    if result == CONTINUE_EXECUTION && t.lowered.get() {
                        resume_through_host_stack(t, &mut *(*ep).ContextRecord);
                    }
                }
            })
        };
        t.floor.set(0);
        set_bounds(t.resume.get());
    });
    result
}

/// Looks at an exception raised by an armed page. `here`: how far down the
/// guest stack is in use, if it is near its end.
///
/// # Safety
///
/// As for [`handle_exception`].
unsafe fn classify(ep: *mut EXCEPTION_POINTERS, here: Option<u64>) -> Hit {
    // SAFETY: the system passes valid, writable records (contract).
    let (rec, ctx) = unsafe { (&mut *(*ep).ExceptionRecord, &*(*ep).ContextRecord) };
    let code = rec.ExceptionCode.0 as u32;
    if !matches!(code, STATUS_GUARD_PAGE_VIOLATION | STATUS_STACK_OVERFLOW)
        || rec.NumberParameters < 2
    {
        return Hit::None;
    }
    let addr = rec.ExceptionInformation[1];
    THREAD.with(|t| {
        let (lo, hi) = t.zone.get();
        if here.is_none() && t.floor.get() != 0 && addr >= lo && addr < t.guest.get().limit as usize
        {
            // The handling of an exception on this stack, which runs on the
            // Windows stack, uses what Windows wrote to the guard.
            return Hit::Open;
        }
        if addr < lo || addr >= hi {
            // Another thread's guard, or a guard page lx knows nothing of
            // (a Windows thread's own stack).
            if mem::is_prot_none(addr) {
                if OPEN.load(Ordering::SeqCst) == 0 {
                    let page = addr & !(PAGE_SIZE - 1);
                    mem::arm_pages(page, page + PAGE_SIZE);
                }
                as_access_violation(rec);
            }
            return Hit::None;
        }
        if t.exhausted.get() {
            // While the overflow is handled the zone is open. Only its
            // dispatch can touch pages the kernel left armed.
            return Hit::Open;
        }
        if here.is_some() {
            let (pc, sp) = registers(ctx);
            let host = crate::signal::host_code(pc);
            if host && in_dispatch(addr, hi) {
                return Hit::Open;
            }
            let by_kernel = addr as u64 + RED_ZONE < sp && sp - addr as u64 <= DISPATCH;
            if by_kernel && !host && sp < t.guest.get().limit {
                // Another exception of code that has made its frame beyond
                // the end of the stack and not touched it yet. Its next
                // access would fault: the overflow is now, at the slot a
                // push would write.
                as_access_violation(rec);
                rec.ExceptionInformation[0] = 1;
                rec.ExceptionInformation[1] = sp as usize - 8;
                return Hit::Overflow;
            }
            if (host || by_kernel) && !t.lowered.get() && hi - lo > keep() {
                return Hit::Lower;
            }
            as_access_violation(rec);
            return Hit::Overflow;
        }
        // A probe with room on the stack in use: guarded again, and an
        // ordinary fault from here on.
        as_access_violation(rec);
        mem::arm_pages(lo, hi);
        set_bounds(reset_limit(t, bounds()));
        Hit::None
    })
}

/// An exception with a lowered zone was handled, and the thread goes on at
/// `ctx`. If that is clear of the zone, it goes there by way of its Windows
/// stack, where the whole zone is armed first: the dispatch still uses it.
fn resume_through_host_stack(t: &Thread, ctx: &mut CONTEXT) {
    let sp = registers(ctx).1;
    let g = t.guest.get();
    if sp < g.limit + RED_ZONE || sp >= g.base {
        return;
    }
    let Some(copy) = copy_record(t, ctx) else {
        return;
    };
    t.continue_at.set((copy, t.resume.get()));
    t.resume.set(t.host.get());
    // SAFETY: the pointer given to `attach`.
    let host_sp = (unsafe { t.host_sp.get().read() } - HOST_RED_ZONE) & !15;
    #[cfg(target_arch = "x86_64")]
    {
        // As after a call, with the callee's 32 bytes above.
        ctx.Rsp = host_sp - 40;
        ctx.Rip = continue_entry as *const () as u64;
    }
    #[cfg(target_arch = "aarch64")]
    {
        ctx.Sp = host_sp;
        ctx.Pc = continue_entry as *const () as u64;
    }
}

/// Where [`resume_through_host_stack`] sends the thread.
extern "C" fn continue_entry() -> ! {
    let (copy, b) = THREAD.with(|t| {
        t.lowered.set(false);
        renew(t, true, true, true);
        t.continue_at.get()
    });
    set_bounds(renewed(b));
    // SAFETY: the copy of a complete context record of this thread, whose
    // stack nothing used since.
    unsafe { RtlRestoreContext(copy as *const CONTEXT, None) };
    unreachable!("RtlRestoreContext returned")
}

fn registers(ctx: &CONTEXT) -> (u64, u64) {
    #[cfg(target_arch = "x86_64")]
    return (ctx.Rip, ctx.Rsp);
    #[cfg(target_arch = "aarch64")]
    return (ctx.Pc, ctx.Sp);
}

/// For host code that hit the page of `addr`: whether it is the dispatch of
/// an overflow (ntdll, or the handler up to the change of stacks) whose
/// frames reached the next armed page, because the kernel opened only the
/// page above (the zone lies in two Windows allocations).
fn in_dispatch(addr: usize, hi: usize) -> bool {
    let above = (addr & !(PAGE_SIZE - 1)) + PAGE_SIZE;
    above < hi && mem::is_open(above)
}

/// Arms only the lowest part of the zone again, clear of the frames at
/// `here`, and opens the rest: when the zone lies in two Windows
/// allocations, the kernel opened only the pages touched.
fn lower(t: &Thread, here: u64) {
    let (lo, hi) = t.zone.get();
    // The way back through ntdll uses a little stack below `here`.
    let clear = (here as usize - 1024) & !(PAGE_SIZE - 1);
    let top = (lo + keep()).min(clear.max(lo));
    mem::arm_pages(lo, top);
    mem::open_pages(top, hi);
    t.lowered.set(true);
    t.zone.set((lo, top));
    t.guest.set(Bounds {
        guarantee: guarantee(lo, top),
        ..t.guest.get()
    });
    t.resume.set(reset_limit(t, t.resume.get()));
}

/// The bounds `b` after a hit on a stack that goes on: the kernel lowered
/// the limit when it opened the zone, and the zone may be a smaller one now.
fn reset_limit(t: &Thread, b: Bounds) -> Bounds {
    let g = t.guest.get();
    if b.dealloc != g.dealloc {
        return b;
    }
    let opened = b.limit == g.dealloc + PAGE_SIZE as u64;
    Bounds {
        base: b.base,
        limit: if opened { g.limit } else { b.limit },
        ..g
    }
}

fn as_access_violation(rec: &mut windows::Win32::System::Diagnostics::Debug::EXCEPTION_RECORD) {
    rec.ExceptionCode.0 = STATUS_ACCESS_VIOLATION as i32;
}

// ---- for the signal layer ----------------------------------------------------

/// Whether the calling thread is handling an overflow of its stack.
pub(crate) fn exhausted() -> bool {
    THREAD.with(|t| t.exhausted.get())
}

/// While an overflow is handled: the exhausted stack `[limit, base)`, if a
/// stack pointer `sp` means the stack itself ran out, and not that code with
/// a little stack left accessed the guard.
pub fn overflowed(sp: u64) -> Option<(u64, u64)> {
    THREAD.with(|t| {
        let g = t.guest.get();
        (t.exhausted.get() && sp <= g.limit + RED_ZONE && sp > g.dealloc)
            .then_some((g.limit, g.base))
    })
}

/// The lowest frame of the exception dispatch on the stack of the
/// interrupted code, if the handler runs on the Windows stack instead.
pub(crate) fn dispatch_frame() -> Option<u64> {
    let f = THREAD.with(|t| t.floor.get());
    (f != 0).then_some(f)
}

/// Near the end of a guest stack: whether `addr` lies beyond that end.
pub(crate) fn below_limit(addr: u64) -> bool {
    THREAD.with(|t| t.floor.get() != 0 && addr < t.guest.get().limit)
}

/// The bounds the interrupted code ran with.
pub(crate) fn interrupted_bounds() -> Bounds {
    THREAD.with(|t| {
        if t.floor.get() != 0 {
            t.resume.get()
        } else {
            bounds()
        }
    })
}

/// Runs `f` on the calling thread's Windows stack, which the TEB describes,
/// to prepare the registers with which the thread goes on on the stack `b`,
/// now at `sp`. Returns the bounds to set then, and what `f` returned.
pub(crate) fn prepare<R>(b: Bounds, sp: u64, f: impl FnOnce() -> R) -> (Bounds, R) {
    THREAD.with(|t| {
        t.resume.set(b);
        t.floor.set(sp);
    });
    let r = f();
    THREAD.with(|t| {
        t.floor.set(0);
        (t.resume.get(), r)
    })
}

/// Sets the bounds the thread continues with after the exception.
pub(crate) fn resume_with(b: Bounds) {
    THREAD.with(|t| {
        if t.floor.get() != 0 {
            t.resume.set(b)
        } else {
            set_bounds(b)
        }
    })
}

/// For the handler of an overflow: keeps a copy of the exception's context
/// record, which lies in the zone, for `rt_sigreturn`, and returns its
/// address and the entry point to start `handler` through, which arms the
/// zone first. `None` without memory for the copy.
pub(crate) fn prepare_handler(ctx: &CONTEXT, handler: u64) -> Option<(u64, u64)> {
    THREAD.with(|t| {
        let copy = copy_record(t, ctx)?;
        t.handler.set(handler);
        Some((copy, enter_handler as *const () as u64))
    })
}

/// Copies a context record with its extended state to the thread's own
/// buffer; returns the copy's address.
fn copy_record(t: &Thread, ctx: &CONTEXT) -> Option<u64> {
    let from = ctx as *const CONTEXT as usize;
    let len = record_len(ctx);
    if len + 64 > CONTEXT_COPY {
        return None;
    }
    if t.context.get() == 0 {
        t.context.set(sys::stack::allocate(CONTEXT_COPY)?);
    }
    // The extended state needs the alignment it has.
    let to = t.context.get() + (from & 63);
    // SAFETY: the record and its extended state, `len` bytes, are readable
    // (Windows made them for this exception); the copy fits in the thread's
    // own allocation.
    unsafe { core::ptr::copy_nonoverlapping(from as *const u8, to as *mut u8, len) };
    Some(to as u64)
}

/// Room for a context record with every extended state known today (with
/// AMX it takes 11.7 KiB).
const CONTEXT_COPY: usize = 32 << 10;

/// The size of a context record and, if it has one, of the extended state
/// after it, which the `CONTEXT_EX` behind the record describes.
pub(crate) fn record_len(ctx: &CONTEXT) -> usize {
    /// The bit of `CONTEXT_XSTATE` (AVX and later).
    #[cfg(target_arch = "x86_64")]
    const XSTATE: u32 = 0x40;
    /// The bit of `CONTEXT_ARM64_XSTATE` (SVE).
    #[cfg(target_arch = "aarch64")]
    const XSTATE: u32 = 0x20;
    let size = size_of::<CONTEXT>();
    if ctx.ContextFlags.0 & XSTATE == 0 {
        return size;
    }
    // CONTEXT_EX: (offset, length) of the whole, of the CONTEXT and of the
    // extended state, with offsets from the CONTEXT_EX.
    // SAFETY: the flag says the CONTEXT_EX follows the record.
    let ex = unsafe {
        (ctx as *const CONTEXT)
            .add(1)
            .cast::<[i32; 6]>()
            .read_unaligned()
    };
    (size + 24).max((size as i64 + i64::from(ex[4]) + i64::from(ex[5])).max(0) as usize)
}

/// Runs on the alternate stack before the signal handler, with nothing left
/// on the exhausted stack: arms the zone again. Returns the handler.
fn rearm() -> u64 {
    THREAD.with(|t| {
        // SAFETY: the thread is attached and left its Windows stack when the
        // exception handler returned. Nothing in the closure panics.
        unsafe { on_host_stack(|| renew(t, true, true, true)) };
        t.lowered.set(false);
        t.exhausted.set(false);
        OPEN.fetch_sub(1, Ordering::SeqCst);
        set_bounds(renewed(bounds()));
        t.handler.get()
    })
}

#[cfg(target_arch = "x86_64")]
extern "sysv64" fn rearm_entry() -> u64 {
    rearm()
}

#[cfg(target_arch = "aarch64")]
extern "C" fn rearm_entry() -> u64 {
    rearm()
}

/// The first code on the alternate stack: the registers are those of the
/// handler's entry, which are kept around [`rearm`].
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
unsafe extern "sysv64" fn enter_handler() {
    core::arch::naked_asm!(
        "push rdi",
        "push rsi",
        "push rdx",
        "call {f}",
        "pop rdx",
        "pop rsi",
        "pop rdi",
        "mov r11, rax",
        "xor eax, eax",
        "jmp r11",
        f = sym rearm_entry,
    )
}

#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
unsafe extern "C" fn enter_handler() {
    core::arch::naked_asm!(
        "stp x29, x30, [sp, #-48]!",
        "stp x0, x1, [sp, #16]",
        "str x2, [sp, #32]",
        "bl {f}",
        "mov x16, x0",
        "ldr x2, [sp, #32]",
        "ldp x0, x1, [sp, #16]",
        "ldp x29, x30, [sp], #48",
        "br x16",
        f = sym rearm_entry,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linux::mman::*;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    const GUARD: usize = 32 << 10;
    const SIZE: usize = 256 << 10;

    /// Whether every page of the guard below `stack` is armed.
    fn armed(stack: usize) -> bool {
        (stack - GUARD..stack)
            .step_by(PAGE_SIZE)
            .all(|p| !mem::is_open(p) && sys::mem::query(p).is_some_and(|q| mem::is_armed(&q)))
    }

    /// The mapping [`stack_in_pieces`] makes: whole reservations.
    const PIECES: usize = 8 * (64 << 10);

    /// A stack with its guard, in pieces of 12 KiB. Its guard begins 16 KiB
    /// below a 64 KiB boundary and lies in several allocations, and in two
    /// reservations. Returns the whole mapping, of [`PIECES`] bytes, and the
    /// start of the guard in it.
    fn stack_in_pieces() -> (usize, usize) {
        let rw = PROT_READ | PROT_WRITE;
        let anon = MAP_PRIVATE | MAP_ANONYMOUS;
        let block = 64 << 10;
        // Address space that was free, reserved again block by block.
        // Another test may take a part of it first.
        let start = (0..100)
            .find_map(|_| {
                let start = mem::mmap(0, PIECES, rw, anon, -1, 0).unwrap();
                mem::munmap(start, PIECES).unwrap();
                let fixed = anon | MAP_FIXED_NOREPLACE;
                let got = (start..start + PIECES)
                    .step_by(block)
                    .take_while(|at| mem::mmap(*at, block, rw, fixed, -1, 0).is_ok())
                    .count();
                if got * block == PIECES {
                    return Some(start);
                }
                if got > 0 {
                    mem::munmap(start, got * block).unwrap();
                }
                None
            })
            .unwrap();
        let a = start + block - (16 << 10);
        for at in (a..a + GUARD + 0x3000).step_by(0x3000) {
            mem::mmap(at, 0x3000, rw, anon | MAP_FIXED, -1, 0).unwrap();
        }
        mem::mprotect(a, GUARD, PROT_NONE).unwrap();
        (start, a)
    }

    fn allocations(a: usize) -> Vec<usize> {
        let mut v: Vec<usize> = (a..a + GUARD)
            .step_by(PAGE_SIZE)
            .map(|p| sys::mem::query(p).unwrap().alloc)
            .collect();
        v.dedup();
        v
    }

    /// Attaches a thread to the stack with its guard at `a`, runs `f` and
    /// detaches.
    fn attached(a: usize, f: impl FnOnce() + Send + 'static) {
        std::thread::spawn(move || {
            let low = a + GUARD;
            let host_sp = 0u64;
            // SAFETY: the thread stays on its Windows stack; nothing uses
            // `host_sp`.
            unsafe {
                attach(
                    (low + SIZE) as u64,
                    (low + SIZE) as u64,
                    low as u64,
                    &host_sp,
                )
            };
            f();
            detach();
        })
        .join()
        .unwrap();
    }

    /// A mapping that followed the stack when the thread started, and counts
    /// as part of it for Windows, goes away: the guard is still armed again.
    #[test]
    fn the_guard_does_not_depend_on_the_mapping_above_the_stack() {
        let rw = PROT_READ | PROT_WRITE;
        let anon = MAP_PRIVATE | MAP_ANONYMOUS;
        let next = 64 << 10;
        let a = mem::mmap(0, GUARD + SIZE + next, rw, anon, -1, 0).unwrap();
        mem::mprotect(a, GUARD, PROT_NONE).unwrap();
        std::thread::spawn(move || {
            let low = a + GUARD;
            let top = low + SIZE;
            let (limit, base) = mem::stack_region(top - 16).unwrap();
            assert!(limit == low && base >= top + next);
            let host_sp = 0u64;
            // SAFETY: the thread stays on its Windows stack; nothing uses
            // `host_sp`.
            unsafe { attach(top as u64, base as u64, limit as u64, &host_sp) };
            assert!(armed(low));
            mem::munmap(top, next).unwrap();
            // As after an overflow: the zone is open.
            mem::open_pages(a, low);
            THREAD.with(|t| renew(t, true, true, true));
            assert!(armed(low));
            detach();
        })
        .join()
        .unwrap();
        mem::munmap(a, GUARD + SIZE).unwrap();
    }

    /// The kernel opens a guard only within one allocation, and what stays
    /// armed ends the process when the dispatch reaches it.
    #[test]
    fn a_guard_in_pieces_becomes_one_allocation() {
        let (start, a) = stack_in_pieces();
        assert!(allocations(a).len() > 2);
        attached(a, move || {
            assert!(armed(a + GUARD));
            assert_eq!(allocations(a).len(), 1);
        });
        // The table can still change and unmap every part of it.
        let rw = PROT_READ | PROT_WRITE;
        mem::mprotect(a, GUARD, rw).unwrap();
        // SAFETY: the mapping, readable and writable now.
        unsafe { core::ptr::write_bytes(a as *mut u8, 1, GUARD + SIZE) };
        mem::munmap(start, a + 0x2000 - start).unwrap();
        // SAFETY: a page that is still mapped.
        assert_eq!(unsafe { *((a + 0x2000) as *const u8) }, 1);
        mem::munmap(a + 0x2000, start + PIECES - (a + 0x2000)).unwrap();
    }

    /// What the program left in the pages it protects is not lost.
    #[test]
    fn a_guard_in_pieces_keeps_its_contents() {
        let (start, a) = stack_in_pieces();
        let rw = PROT_READ | PROT_WRITE;
        mem::mprotect(a, GUARD, rw).unwrap();
        // SAFETY: the mapping, readable and writable now.
        unsafe { core::ptr::write_bytes(a as *mut u8, 7, GUARD) };
        mem::mprotect(a, GUARD, PROT_NONE).unwrap();
        attached(a, move || assert!(armed(a + GUARD)));
        mem::mprotect(a, GUARD, rw).unwrap();
        // SAFETY: as above.
        let bytes = unsafe { core::slice::from_raw_parts(a as *const u8, GUARD) };
        assert!(bytes.iter().all(|b| *b == 7));
        mem::munmap(start, PIECES).unwrap();
    }

    /// A thread that starts, and one that recovers from an overflow, while
    /// another thread maps memory get their guard all the same. Without it
    /// the next overflow would end the process without a word.
    #[test]
    fn the_guard_is_armed_while_another_thread_uses_the_table() {
        let rw = PROT_READ | PROT_WRITE;
        let a = mem::mmap(0, GUARD + SIZE, rw, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0).unwrap();
        mem::mprotect(a, GUARD, PROT_NONE).unwrap();
        let low = a + GUARD;

        let table = mem::hold_table();
        let (started, starts) = channel();
        let (attached, attach_done) = channel();
        let (again, go_on) = channel::<()>();
        let (renewed, renew_done) = channel();
        let t = std::thread::spawn(move || {
            let host_sp = 0u64;
            started.send(()).unwrap();
            // SAFETY: the thread stays on its Windows stack; nothing uses
            // `host_sp`.
            let b = unsafe {
                attach(
                    (low + SIZE) as u64,
                    (low + SIZE) as u64,
                    low as u64,
                    &host_sp,
                )
            };
            attached.send((b, armed(low))).unwrap();
            go_on.recv().unwrap();
            // As after an overflow: the zone is open.
            mem::open_pages(low - GUARD, low);
            THREAD.with(|t| renew(t, true, true, true));
            renewed.send((guest_bounds(None), armed(low))).unwrap();
            detach();
        });
        starts.recv().unwrap();
        // The thread waits for the table: it does not go on without a guard.
        assert!(
            attach_done
                .recv_timeout(Duration::from_millis(200))
                .is_err()
        );
        drop(table);
        let (b, is_armed) = attach_done.recv().unwrap();
        assert!(is_armed);
        assert_eq!(b.guarantee as usize, GUARD - PAGE_SIZE);

        // In an exception it does not wait, and arms what it had.
        let table = mem::hold_table();
        again.send(()).unwrap();
        let (b, is_armed) = renew_done.recv_timeout(Duration::from_secs(20)).unwrap();
        drop(table);
        t.join().unwrap();
        assert!(is_armed);
        assert_eq!(b.unwrap().guarantee as usize, GUARD - PAGE_SIZE);
        mem::munmap(a, GUARD + SIZE).unwrap();
    }
}
