//! Signals for guest arm64 code.
//!
//! - `sigaction`/`signal` from guest code register guest handlers here; the
//!   host (andruna-lx, through x64 bionic) gets [`relay`], an x64 handler
//!   that calls the guest handler through the JIT with an arm64 `siginfo`
//!   and `ucontext`. Default and ignore actions go to the host unchanged.
//! - A fault inside translated code (a guest load or store that faults)
//!   stops the JIT. With a guest handler for the signal, the handler runs
//!   with the guest registers in its `ucontext`, and execution resumes
//!   from the (possibly changed) context, as on Linux. Without one, the
//!   fault is reported with its guest location and repeated in host code,
//!   so the process ends the way the host ends any fault (crash report,
//!   signal exit code).
//! - That handler runs on the alternate signal stack if its action has
//!   `SA_ONSTACK`, so it also runs when the fault is the end of the arm64
//!   stack (ADR 0232). When there is no stack for its frame, the process
//!   ends by SIGSEGV, as on Linux.
//! - A signal sent to the thread (`tgkill`, `raise`, a timer) arrives while
//!   guest code waits for a host function or a system call. Its handler
//!   runs as a nested call, on the alternate stack for `SA_ONSTACK` as
//!   above, with the guest registers of that call in its `ucontext`:
//!   a garbage collector finds there what only registers hold, and Go's
//!   runtime ends the process when such a handler is on another stack than
//!   it asked for. The host's own part ([`relay`]) stays on the host's
//!   stack, so that the guest has the alternate one for itself.
//! - `brk` and undefined instructions become SIGTRAP and SIGILL the same way,
//!   and a misaligned emulated atomic (ADR 0216) SIGBUS with `BUS_ADRALN`.
//! - A fault inside a host function that guest code called (x64 `memcpy`
//!   or `strlen` given a bad pointer) reaches [`relay`] through the host's
//!   signal path. The host function's frames are given up
//!   ([`abandon_host_call`]) and the guest handler runs in the run loop,
//!   as for a fault of translated code, with the registers of the call
//!   and the PC at the host function. A handler that leaves with
//!   `siglongjmp` (crash reporters and memory probes do) then leaves
//!   nothing behind; run as a nested call it left the host frames of the
//!   fault and a parked JIT on the thread's stack each time, until the
//!   stack ran out and Windows ended the process with
//!   `STATUS_ACCESS_VIOLATION` and no report (issue 136). A handler that
//!   returns makes the call again.
//!
//! The registers a handler sees are exact at the faulting instruction with
//! `ANDRUNA_XLATE_PRECISE=1`; otherwise they are those at the start of the
//! translated block (ADR 0118).

use std::sync::Mutex;

use crate::cpu::{self, Cpu};
use crate::ffi::{self, XlCallRegs, XlState};
use crate::{intrinsics, registry};

pub const SIGILL: i32 = 4;
pub const SIGTRAP: i32 = 5;
pub const SIGBUS: i32 = 7;
const SIGFPE: i32 = 8;
pub const SIGSEGV: i32 = 11;
const SA_SIGINFO: u32 = 4;
const SA_ONSTACK: u32 = 0x0800_0000;
const SA_RESETHAND: u32 = 0x8000_0000;
const NSIG: usize = 65;

/// bionic's LP64 `struct sigaction` (the same on arm64 and x86_64).
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct SigAction {
    pub flags: u32,
    pub pad: u32,
    pub handler: u64,
    pub mask: u64,
    pub restorer: u64,
}

const _: () = assert!(core::mem::size_of::<SigAction>() == 32);

static GUEST: Mutex<[Option<SigAction>; NSIG]> = Mutex::new([None; NSIG]);

fn guest_action(sig: i32) -> Option<SigAction> {
    let g = GUEST.lock().unwrap_or_else(|e| e.into_inner());
    g.get(sig as usize).copied().flatten()
}

/// `sigaction(sig, act, oact)` from guest code.
pub fn sigaction_override(cpu: &mut Cpu, c: &XlCallRegs) {
    let (sig, act, oact) = (c.x[0] as i32, c.x[1], c.x[2]);
    let r = sigaction_impl(sig, act, oact);
    intrinsics::ret(cpu, c, r as u64);
}

/// `signal(sig, handler)` / `bsd_signal` from guest code.
pub fn signal_override(cpu: &mut Cpu, c: &XlCallRegs) {
    let act = SigAction {
        flags: 0x1000_0000, // SA_RESTART, as bionic's signal()
        handler: c.x[1],
        ..SigAction::default()
    };
    let mut old = SigAction::default();
    let r = sigaction_impl(
        c.x[0] as i32,
        &act as *const SigAction as u64,
        &mut old as *mut SigAction as u64,
    );
    let v = if r == 0 { old.handler } else { u64::MAX }; // SIG_ERR
    intrinsics::ret(cpu, c, v);
}

/// `sigaction` with bionic's LP64 structures (the same on both
/// architectures): guest handlers go through [`relay`].
pub(crate) fn sigaction_impl(sig: i32, act: u64, oact: u64) -> i32 {
    let Some(host) = registry::host_symbol("sigaction") else {
        return -1;
    };
    if sig <= 0 || sig as usize >= NSIG {
        return host_call3(host, sig as u64, act, oact) as i32;
    }
    let prev_guest = guest_action(sig);
    let mut host_old = SigAction::default();
    let r = if act != 0 {
        // SAFETY: the guest passes a struct sigaction (layouts match).
        let a = unsafe { (act as *const SigAction).read_unaligned() };
        if a.handler <= 1 {
            // SIG_DFL, SIG_IGN: the host's own.
            GUEST.lock().unwrap_or_else(|e| e.into_inner())[sig as usize] = None;
            host_call3(host, sig as u64, act, &mut host_old as *mut _ as u64)
        } else {
            let mut h = a;
            h.handler = relay as usize as u64;
            h.flags |= SA_SIGINFO;
            if !raised_by_faults(sig) {
                // The alternate stack is for the guest's handler. Only a
                // fault can come where the host's stack has no room left.
                h.flags &= !SA_ONSTACK;
            }
            let r = host_call3(
                host,
                sig as u64,
                &h as *const _ as u64,
                &mut host_old as *mut _ as u64,
            );
            if r == 0 {
                GUEST.lock().unwrap_or_else(|e| e.into_inner())[sig as usize] = Some(a);
            }
            r
        }
    } else {
        host_call3(host, sig as u64, 0, &mut host_old as *mut _ as u64)
    };
    if r == 0 && oact != 0 {
        let old = if host_old.handler == relay as usize as u64 {
            prev_guest.unwrap_or(host_old)
        } else {
            host_old
        };
        // SAFETY: the guest passes room for a struct sigaction.
        unsafe { (oact as *mut SigAction).write_unaligned(old) };
    }
    r as i32
}

fn host_call3(f: u64, a: u64, b: u64, c: u64) -> u64 {
    cpu::call_host_ints(f, &[a, b, c])
}

/// The x64 handler installed for signals with a guest handler: calls the
/// guest handler through the JIT.
extern "sysv64" fn relay(sig: i32, info: *const u8, uc: *mut u8) {
    let r = std::panic::catch_unwind(|| {
        let Some(a) = guest_action(sig) else { return };
        let cpu = cpu::current();
        let mut si = [0u8; 128];
        if !info.is_null() {
            // SAFETY: the host passes its siginfo (128 bytes, the same
            // generic layout on arm64).
            unsafe { core::ptr::copy_nonoverlapping(info, si.as_mut_ptr(), 128) };
        }
        if tracing() {
            trace_relay(sig, &si, host_pc(uc), cpu.pc(), &a);
        }
        // SAFETY: `uc` is null or the ucontext of the host's signal frame
        // of this thread, which the host resumes from when this returns.
        if unsafe { abandon_host_call(cpu, sig, &si, uc, &a) } {
            return;
        }
        deliver_nested(cpu, sig, &a, &si);
    });
    if r.is_err() {
        std::process::abort();
    }
}

/// The signal of a fault in a host function that guest code called, to
/// be delivered at the call once the function's frames are given up.
#[derive(Clone, Copy)]
pub(crate) struct Abandoned {
    sig: i32,
    si: [u8; 128],
    action: SigAction,
}

/// Whether a fault of an instruction raises signal `sig`.
fn raised_by_faults(sig: i32) -> bool {
    matches!(sig, SIGSEGV | SIGBUS | SIGILL | SIGFPE | SIGTRAP)
}

/// Whether siginfo `si` of signal `sig` is a fault of the interrupted
/// instruction (sent by the kernel with a positive `si_code`), not a
/// signal sent with `kill`, `tgkill` or `sigqueue`.
fn is_fault(sig: i32, si: &[u8; 128]) -> bool {
    let code = i32::from_ne_bytes([si[8], si[9], si[10], si[11]]);
    raised_by_faults(sig) && code > 0
}

/// For a fault inside a host function that guest code called on this
/// thread: makes the host resume at the call's return instead of at the
/// fault (the function's frames are given up, as a `siglongjmp` out of
/// the handler would give them up on Linux) and records the signal for
/// the run loop, which delivers it at the call ([`deliver_abandoned`]).
/// Returns false, changing nothing, for any other signal.
///
/// # Safety
///
/// `uc` is null or the writable ucontext of the host's signal frame of
/// the calling thread.
unsafe fn abandon_host_call(
    cpu: &mut Cpu,
    sig: i32,
    si: &[u8; 128],
    uc: *mut u8,
    a: &SigAction,
) -> bool {
    if uc.is_null() || !is_fault(sig, si) || registry::in_jit_code(host_pc(uc)) {
        return false;
    }
    let Some(frame) = cpu.host_call_in_progress() else {
        return false;
    };
    // SAFETY: `uc` as in this function's contract; `frame` is the host
    // call in progress on this thread.
    if !unsafe { crate::asm::abandon(uc, frame) } {
        return false;
    }
    if tracing() {
        eprintln!(
            "[andruna-xlate] signal {sig} in a host function called from guest code: the call \
             is given up and the guest handler runs at it"
        );
    }
    cpu::set_abandoned(Abandoned {
        sig,
        si: *si,
        action: *a,
    });
    true
}

/// Delivers the signal of an abandoned host call with the guest registers
/// `state` of the call (PC at the host function).
pub(crate) fn deliver_abandoned(cpu: &mut Cpu, a: Abandoned, state: XlState) {
    deliver_in_loop(cpu, a.sig, &a.action, &a.si, state);
}

/// Runs the guest handler `a` for an asynchronous signal (from the host):
/// a nested call. The guest code that waits for the host is not resumed
/// from the handler's `ucontext`: changes there have no effect.
fn deliver_nested(cpu: &mut Cpu, sig: i32, a: &SigAction, si: &[u8; 128]) {
    let state = cpu.waiting_state();
    let Some((stack, sp)) = frame_address(a, state.sp) else {
        no_stack(cpu, sig, &state, "sent to the thread");
    };
    reset_if_oneshot(sig, a);
    let mut frame = vec![0u8; FRAME];
    frame[..128].copy_from_slice(si);
    write_mcontext(&mut frame[128..], &state, 0);
    // SAFETY: writable memory (checked by `frame_address`) at the top of the
    // unused alternate stack or below the current guest stack pointer, where
    // AAPCS64 code keeps nothing.
    unsafe { core::ptr::copy_nonoverlapping(frame.as_ptr(), sp as *mut u8, FRAME) };
    let mut x = [0u64; 8];
    x[0] = sig as u64;
    x[1] = sp;
    x[2] = sp + 128;
    // The handler's stack starts below the frame. A longjmp out of it is
    // noticed by the longjmp override (`left_nested_handler`).
    let outer = cpu.nested_handler.replace((stack, sp));
    let _ = cpu.call_below(a.handler, &x, &[[0; 2]; 8], &[], Some(sp));
    cpu.nested_handler = outer;
}

/// Ends the process: signal `sig` has a handler and no stack to run it on.
fn no_stack(cpu: &Cpu, sig: i32, state: &XlState, at: &str) -> ! {
    report(
        state,
        &format!(
            "SIGSEGV: no stack for the handler of signal {sig} ({at}){}",
            cpu.overflow_note(state.sp)
        ),
    );
    terminate(SIGSEGV)
}

/// Called by the longjmp override with the guest stack pointer it goes
/// to: a jump out of the stack of a handler run as a nested call
/// ([`deliver_nested`]) leaves that handler without returning, so the
/// host frames below it stay on the thread's stack and the guest code
/// goes on inside the nested call. Not supported (docs/plan/quality-debt.md,
/// "arm64 translation gaps"); said once per process, since a thread that
/// does it repeatedly runs out of stack and ends with no report.
pub(crate) fn left_nested_handler(cpu: &Cpu, target_sp: u64) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static TOLD: AtomicBool = AtomicBool::new(false);
    if cpu
        .nested_handler
        .is_some_and(|(stack, sp)| !(stack..=sp).contains(&target_sp))
        && !TOLD.swap(true, Ordering::Relaxed)
    {
        eprintln!(
            "[andruna-xlate] a guest signal handler run from host code left with longjmp: \
             the host frames below it stay on the stack"
        );
    }
}

/// Sets up the guest handler `a` for a synchronous signal of the code the
/// run loop stopped in (`state`), as the kernel does: a frame with the
/// siginfo and the ucontext below the interrupted stack pointer, the
/// handler's arguments, and a return to `__xlate_sigreturn`, which
/// resumes from the (possibly changed) ucontext. A handler that leaves
/// with longjmp simply abandons the frame.
fn deliver_in_loop(cpu: &mut Cpu, sig: i32, a: &SigAction, si: &[u8; 128], state: XlState) {
    if tracing() {
        eprintln!(
            "[andruna-xlate] signal {sig} at {:#x} {} to the guest handler {:#x} {}",
            state.pc,
            describe(state.pc),
            a.handler,
            describe(a.handler)
        );
    }
    let Some((_, sp)) = frame_address(a, state.sp) else {
        no_stack(cpu, sig, &state, &format!("address {:#x}", fault_addr(si)));
    };
    reset_if_oneshot(sig, a);
    let mut frame = vec![0u8; FRAME];
    frame[..128].copy_from_slice(si);
    write_mcontext(&mut frame[128..], &state, fault_addr(si));
    // SAFETY: writable memory (checked by `frame_address`) at the top of the
    // unused alternate stack or, as in deliver_nested, below the interrupted
    // stack pointer.
    unsafe { core::ptr::copy_nonoverlapping(frame.as_ptr(), sp as *mut u8, FRAME) };
    let mut s = state;
    s.x[0] = sig as u64;
    s.x[1] = sp;
    s.x[2] = sp + 128;
    s.x[30] = intrinsics::address("__xlate_sigreturn").expect("intrinsic");
    s.sp = sp;
    s.pc = a.handler;
    cpu.set_state(&s);
}

/// Ends the process as the default action of `sig` does.
fn terminate(sig: i32) -> ! {
    match registry::signal_host() {
        Some(h) => (h.terminate)(sig),
        None => std::process::abort(),
    }
}

/// Where the frame of a signal goes that interrupts guest code with the
/// stack pointer `sp`: the top of the alternate stack for an `SA_ONSTACK`
/// action, unless the guest or (for a handler run from host code) the host
/// is on it already, else below `sp`. Returns the lowest address of the
/// alternate stack (0 for the other one) and the frame's; `None` without
/// writable memory there, or when both are on the alternate stack: the host's
/// frames start right below `sp` then (andruna-lx's `guest_on`) and grow on
/// while the handler runs, so there is no place for its own.
fn frame_address(a: &SigAction, sp: u64) -> Option<(u64, u64)> {
    let marker = 0u8;
    let host_sp = &marker as *const u8 as u64;
    let alternate = registry::signal_host().and_then(|h| (h.alternate_stack)());
    if alternate.is_some_and(|(lo, size)| [sp, host_sp].iter().all(|p| (lo..lo + size).contains(p)))
    {
        return None;
    }
    let alt = alternate
        .filter(|_| a.flags & SA_ONSTACK != 0)
        .filter(|&(lo, size)| !(lo..lo + size).contains(&sp))
        .filter(|&(lo, size)| !(lo..lo + size).contains(&host_sp));
    let (stack, at) = match alt {
        Some((lo, size)) => {
            let at = (lo + size).checked_sub(FRAME as u64)? & !15;
            if at < lo {
                return None;
            }
            (lo, at)
        }
        None => (0, sp.checked_sub(256 + FRAME as u64)? & !15),
    };
    // A frame spans at most three pages.
    (at..at + FRAME as u64)
        .step_by(4096)
        .chain([at + FRAME as u64 - 1])
        .all(is_writable)
        .then_some((stack, at))
}

/// Whether the page at `addr` takes writes, or will on its first touch (lx
/// commits large mappings then).
fn is_writable(addr: u64) -> bool {
    use windows::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READWRITE, PAGE_GUARD, PAGE_READWRITE,
        PAGE_WRITECOPY, VirtualQuery,
    };
    if registry::signal_host().is_some_and(|h| (h.is_lazy)(addr)) {
        return true;
    }
    let mut mbi = MEMORY_BASIC_INFORMATION::default();
    // SAFETY: queries the address; writes only `mbi`.
    let n = unsafe {
        VirtualQuery(
            Some(addr as *const core::ffi::c_void),
            &mut mbi,
            core::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
        )
    };
    let writable = PAGE_READWRITE.0 | PAGE_WRITECOPY.0 | PAGE_EXECUTE_READWRITE.0;
    n != 0
        && mbi.State == MEM_COMMIT
        && mbi.Protect.0 & writable != 0
        && mbi.Protect.0 & PAGE_GUARD.0 == 0
}

/// The return of a handler set up by `deliver_in_loop` (SP is back at the
/// frame): resume from the frame's ucontext.
pub fn sigreturn(cpu: &mut Cpu, c: &XlCallRegs) {
    let mut uc = vec![0u8; UC_SIZE];
    // SAFETY: the frame written by deliver_in_loop at the handler's SP.
    unsafe { core::ptr::copy_nonoverlapping((c.sp + 128) as *const u8, uc.as_mut_ptr(), UC_SIZE) };
    let mut s = cpu.state();
    read_mcontext(&uc, &mut s);
    cpu.set_state(&s);
}

fn reset_if_oneshot(sig: i32, a: &SigAction) {
    if a.flags & SA_RESETHAND != 0 {
        GUEST.lock().unwrap_or_else(|e| e.into_inner())[sig as usize] = None;
    }
}

fn fault_addr(si: &[u8; 128]) -> u64 {
    u64::from_ne_bytes(si[16..24].try_into().expect("8 bytes"))
}

// arm64 ucontext_t: uc_flags, uc_link, uc_stack (24), uc_sigmask (8),
// padding to 128 bytes of mask, then mcontext (struct sigcontext) at 176:
// fault_address, regs[31], sp, pc, pstate, then __reserved (16-aligned)
// with an fpsimd_context record.
const MC: usize = 176;
const RESERVED: usize = MC + 8 + 31 * 8 + 24 + 8;
const UC_SIZE: usize = RESERVED + 4096;
/// A signal frame: siginfo, then the ucontext.
const FRAME: usize = 128 + UC_SIZE;
const FPSIMD_MAGIC: u32 = 0x4650_8001;

fn put64(b: &mut [u8], off: usize, v: u64) {
    b[off..off + 8].copy_from_slice(&v.to_ne_bytes());
}

fn get64(b: &[u8], off: usize) -> u64 {
    u64::from_ne_bytes(b[off..off + 8].try_into().expect("8 bytes"))
}

fn write_mcontext(uc: &mut [u8], s: &XlState, fault: u64) {
    put64(uc, MC, fault);
    for i in 0..31 {
        put64(uc, MC + 8 + i * 8, s.x[i]);
    }
    put64(uc, MC + 8 + 31 * 8, s.sp);
    put64(uc, MC + 16 + 31 * 8, s.pc);
    put64(uc, MC + 24 + 31 * 8, u64::from(s.pstate));
    let r = RESERVED;
    uc[r..r + 4].copy_from_slice(&FPSIMD_MAGIC.to_ne_bytes());
    uc[r + 4..r + 8].copy_from_slice(&528u32.to_ne_bytes());
    uc[r + 8..r + 12].copy_from_slice(&s.fpsr.to_ne_bytes());
    uc[r + 12..r + 16].copy_from_slice(&s.fpcr.to_ne_bytes());
    for i in 0..64 {
        put64(uc, r + 16 + i * 8, s.v[i]);
    }
}

fn read_mcontext(uc: &[u8], s: &mut XlState) {
    for i in 0..31 {
        s.x[i] = get64(uc, MC + 8 + i * 8);
    }
    s.sp = get64(uc, MC + 8 + 31 * 8);
    s.pc = get64(uc, MC + 16 + 31 * 8);
    s.pstate = get64(uc, MC + 24 + 31 * 8) as u32;
    let r = RESERVED;
    if u32::from_ne_bytes(uc[r..r + 4].try_into().expect("4")) == FPSIMD_MAGIC {
        s.fpsr = u32::from_ne_bytes(uc[r + 8..r + 12].try_into().expect("4"));
        s.fpcr = u32::from_ne_bytes(uc[r + 12..r + 16].try_into().expect("4"));
        for i in 0..64 {
            s.v[i] = get64(uc, r + 16 + i * 8);
        }
    }
}

/// A guest load or store faulted at `addr`.
pub fn guest_fault(cpu: &mut Cpu, addr: u64, write: bool) {
    let state = cpu.state();
    if let Some(a) = guest_action(SIGSEGV) {
        let mut si = [0u8; 128];
        si[0..4].copy_from_slice(&SIGSEGV.to_ne_bytes());
        // si_code: SEGV_MAPERR (1), or SEGV_ACCERR (2) for a mapped page.
        let code: i32 = if is_mapped(addr) { 2 } else { 1 };
        si[8..12].copy_from_slice(&code.to_ne_bytes());
        si[16..24].copy_from_slice(&addr.to_ne_bytes());
        deliver_in_loop(cpu, SIGSEGV, &a, &si, state);
        return;
    }
    let overflow = cpu.overflow_note(state.sp);
    report(
        &state,
        &format!(
            "SIGSEGV: guest {} at {addr:#x} ({}){overflow}",
            if write { "write" } else { "read" },
            host_view(addr),
        ),
    );
    if !overflow.is_empty() {
        terminate(SIGSEGV);
    }
    // Repeat the fault in host code: the host's signal path (other
    // handlers, then the default action) takes it from here.
    // SAFETY: deliberately faulting access to end the process as the host
    // ends a fault; reached only for an address that just faulted.
    unsafe {
        if write {
            core::ptr::write_volatile(addr as *mut u8, core::ptr::read_volatile(addr as *const u8));
        } else {
            let _ = core::ptr::read_volatile(addr as *const u8);
        }
    }
    // The access succeeded after all (the mapping changed): retry.
}

/// A misaligned atomic access at `addr` (an emulated LSE instruction,
/// `emulate.rs`): SIGBUS with `BUS_ADRALN`, as Linux on a CPU without
/// LSE2.
pub fn guest_alignment_fault(cpu: &mut Cpu, addr: u64) {
    let state = cpu.state();
    let mut si = [0u8; 128];
    si[0..4].copy_from_slice(&SIGBUS.to_ne_bytes());
    si[8..12].copy_from_slice(&1i32.to_ne_bytes());
    si[16..24].copy_from_slice(&addr.to_ne_bytes());
    if let Some(a) = guest_action(SIGBUS) {
        deliver_in_loop(cpu, SIGBUS, &a, &si, state);
        return;
    }
    report(
        &state,
        &format!("SIGBUS: misaligned atomic access at {addr:#x}"),
    );
    match registry::host_symbol("raise") {
        Some(f) => {
            cpu::call_host_ints(f, &[SIGBUS as u64]);
        }
        None => std::process::abort(),
    }
}

/// `brk` (SIGTRAP) or an instruction the JIT cannot run (SIGILL).
pub fn guest_exception(cpu: &mut Cpu, pc: u64, exception: u32) {
    let sig = if exception == ffi::EXC_BREAKPOINT {
        SIGTRAP
    } else {
        SIGILL
    };
    let mut state = cpu.state();
    state.pc = pc;
    if let Some(a) = guest_action(sig) {
        let mut si = [0u8; 128];
        si[0..4].copy_from_slice(&sig.to_ne_bytes());
        // si_code as Linux sets it for these faults: ILL_ILLOPC (1) or
        // TRAP_BRKPT (1). A handler that sees 0 (SI_USER) takes the
        // signal for one sent with kill and re-raises it.
        si[8..12].copy_from_slice(&1i32.to_ne_bytes());
        si[16..24].copy_from_slice(&pc.to_ne_bytes());
        deliver_in_loop(cpu, sig, &a, &si, state);
        return;
    }
    let insn = if registry::is_code(pc) {
        // SAFETY: reads the instruction word at a guest code address.
        unsafe { (pc as *const u32).read_unaligned() }
    } else {
        0
    };
    // Code made executable at run time outside every arm64 module, yet
    // inside an object the loader knows: an x64 library's bytes taken for
    // arm64 ones (memory.rs).
    let x64 = match registry::code_at(pc) {
        Some(r) if &*r.name == "anonymous" => registry::host_describe(pc)
            .map(|d| format!(", in {d}, which is no arm64 module"))
            .unwrap_or_default(),
        _ => String::new(),
    };
    report(
        &state,
        &format!(
            "{}: instruction {insn:#010x} at {pc:#x}{x64}",
            if sig == SIGTRAP { "SIGTRAP" } else { "SIGILL" }
        ),
    );
    match registry::host_symbol("raise") {
        Some(f) => {
            cpu::call_host_ints(f, &[sig as u64]);
        }
        None => std::process::abort(),
    }
}

/// Prints the guest location of a fatal guest signal.
fn report(s: &XlState, what: &str) {
    use std::io::Write;
    let mut e = std::io::stderr().lock();
    let _ = writeln!(e, "[andruna-xlate] {what} (translated arm64 code)");
    let _ = writeln!(e, "[andruna-xlate]   pc {:#x} {}", s.pc, describe(s.pc));
    let _ = writeln!(
        e,
        "[andruna-xlate]   lr {:#x} {}",
        s.x[30],
        describe(s.x[30])
    );
    let _ = writeln!(e, "[andruna-xlate]   sp {:#x}", s.sp);
    for i in (0..31).step_by(4) {
        let mut line = String::new();
        for j in i..(i + 4).min(31) {
            line.push_str(&format!(" x{j:<2} {:016x}", s.x[j]));
        }
        let _ = writeln!(e, "[andruna-xlate]  {line}");
    }
}

/// Prints where the calling thread's guest code is when the process
/// exits with `code`: the return address into it and the frame-pointer
/// chain above, as library and offset. The loader calls it with
/// `ANDRUNA_TRACE`, so that an `exit(n)` or `exit_group(n)` made by
/// translated code can be traced to its caller. Nothing is printed when
/// no guest code runs on the thread.
pub fn report_exit(code: i32) {
    use std::io::Write;
    let Some(cpu) = crate::cpu::running() else {
        return;
    };
    let s = cpu.state();
    let mut e = std::io::stderr().lock();
    let _ = writeln!(e, "[andruna-xlate] exit({code}) from translated arm64 code");
    for l in guest_frames(&s) {
        let _ = writeln!(e, "[andruna-xlate]   {l}");
    }
}

/// Where translated code called the host function the calling thread is in,
/// for the report of a fault in it: the function with its first arguments,
/// and the guest's frames. Empty outside such a call.
pub fn host_call_lines() -> Vec<String> {
    let Some(cpu) = crate::cpu::running() else {
        return Vec::new();
    };
    let Some(call) = cpu.host_call_in_progress() else {
        return Vec::new();
    };
    // SAFETY: the frame of a call in progress on this thread, live on its
    // stack until the call returns.
    let (func, args) = unsafe { ((*call).func, (*call).gpr) };
    let name = registry::host_describe(func).unwrap_or_default();
    let args: Vec<String> = args.iter().map(|a| format!("{a:#x}")).collect();
    let mut out = vec![format!(
        "called from translated arm64 code: {func:#x} {name} ({})",
        args.join(", ")
    )];
    out.extend(guest_frames(&cpu.state()));
    out
}

/// The guest's return address and the frame-pointer chain above it, as
/// library and offset.
fn guest_frames(s: &XlState) -> Vec<String> {
    let mut out = vec![format!("#0 lr {:#x} {}", s.x[30], describe(s.x[30]))];
    // AAPCS64 frame records: [fp] = the caller's fp, [fp + 8] = its lr.
    let mut fp = s.x[29];
    for i in 1..32 {
        if fp == 0 || !fp.is_multiple_of(8) || !is_mapped(fp) || !is_mapped(fp + 8) {
            break;
        }
        // SAFETY: both words are in committed memory (checked above).
        let (next, ret) = unsafe { (*(fp as *const u64), *((fp + 8) as *const u64)) };
        if ret == 0 {
            break;
        }
        out.push(format!("#{i} {ret:#x} {}", describe(ret)));
        if next <= fp {
            break;
        }
        fp = next;
    }
    out
}

/// `ANDRUNA_TRACE` (the loader's progress trace): signal deliveries too.
fn tracing() -> bool {
    static T: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *T.get_or_init(|| std::env::var_os("ANDRUNA_TRACE").is_some())
}

/// The interrupted x64 instruction of a host signal: `gregs[REG_RIP]` of
/// the Linux x86_64 ucontext (gregs at byte 40, RIP is register 16), as
/// andruna-lx writes it.
fn host_pc(uc: *const u8) -> u64 {
    crate::asm::interrupted_pc(uc)
}

/// The ANDRUNA_TRACE line of a host signal relayed to a guest handler:
/// the signal, si_code, si_addr, the interrupted host instruction (in
/// translated code or a module the linker registered), the guest PC the
/// thread last entered translated code at, and the handler.
fn trace_relay(sig: i32, si: &[u8; 128], rip: u64, guest_pc: u64, a: &SigAction) {
    eprintln!(
        "[andruna-xlate] {}",
        relay_line(sig, si, rip, guest_pc, a.handler)
    );
}

fn relay_line(sig: i32, si: &[u8; 128], rip: u64, guest_pc: u64, handler: u64) -> String {
    let code = i32::from_ne_bytes([si[8], si[9], si[10], si[11]]);
    let rip_is = if registry::in_jit_code(rip) {
        "(translated code)".to_string()
    } else if let Some(d) = registry::host_describe(rip).or_else(|| windows_module(rip)) {
        format!("({d})")
    } else {
        describe(rip)
    };
    format!(
        "signal {sig} (si_code {code}) addr {:#x} at host {rip:#x} {rip_is} guest pc {guest_pc:#x} {} to the guest handler {handler:#x} {}",
        fault_addr(si),
        describe(guest_pc),
        describe(handler)
    )
}

/// `module.dll+offset` of a Windows module's code address (the host
/// executable, a system DLL), or None.
fn windows_module(addr: u64) -> Option<String> {
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleFileNameW, GetModuleHandleExW,
    };
    let mut m = HMODULE::default();
    // SAFETY: FROM_ADDRESS takes the address as the name argument, and
    // UNCHANGED_REFCOUNT leaves nothing to release.
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            windows::core::PCWSTR(addr as *const u16),
            &mut m,
        )
    }
    .ok()?;
    let mut buf = [0u16; 260];
    // SAFETY: `m` is a loaded module; the buffer's length is passed.
    let n = unsafe { GetModuleFileNameW(Some(m), &mut buf) } as usize;
    let path = String::from_utf16_lossy(&buf[..n]);
    let name = path.rsplit('\\').next().unwrap_or(&path).to_string();
    Some(format!("{name}+{:#x}", addr - m.0 as u64))
}

fn describe(addr: u64) -> String {
    match registry::code_at(addr) {
        Some(r) => format!("({}+{:#x})", r.name, addr - r.origin),
        None => String::new(),
    }
}

/// What the host says about the page at `addr`, for a fault report: its
/// state, protection and kind, the allocation it belongs to, and the
/// object the loader knows there.
fn host_view(addr: u64) -> String {
    use windows::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    let mut mbi = MEMORY_BASIC_INFORMATION::default();
    // SAFETY: queries the address; writes only `mbi`.
    let n = unsafe {
        VirtualQuery(
            Some(addr as *const core::ffi::c_void),
            &mut mbi,
            core::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
        )
    };
    let mut s = if n == 0 {
        "host: no region".to_string()
    } else {
        format!(
            "host: state {:#x} protect {:#x} type {:#x}, allocation {:#x} protect {:#x}, region {:#x}+{:#x}",
            mbi.State.0,
            mbi.Protect.0,
            mbi.Type.0,
            mbi.AllocationBase as u64,
            mbi.AllocationProtect.0,
            mbi.BaseAddress as u64,
            mbi.RegionSize
        )
    };
    if let Some(d) = registry::host_describe(addr) {
        s.push_str(&format!(", in {d}"));
    }
    s
}

fn is_mapped(addr: u64) -> bool {
    use windows::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, VirtualQuery};
    let mut mbi = MEMORY_BASIC_INFORMATION::default();
    // SAFETY: queries the address; writes only `mbi`.
    let n = unsafe {
        VirtualQuery(
            Some(addr as *const core::ffi::c_void),
            &mut mbi,
            core::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
        )
    };
    n != 0 && mbi.State == MEM_COMMIT
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_trace_names_the_fault_address_and_both_pcs() {
        let mut si = [0u8; 128];
        si[8..12].copy_from_slice(&1i32.to_ne_bytes());
        si[16..24].copy_from_slice(&0x18u64.to_ne_bytes());
        registry::register_code(0x7000_0000, 0x7000_1000, "libtrace.so");
        let line = relay_line(11, &si, 0x1234, 0x7000_0040, 0x7000_0800);
        registry::remove_code(0x7000_0000, 0x7000_1000);
        assert_eq!(
            line,
            "signal 11 (si_code 1) addr 0x18 at host 0x1234  guest pc 0x70000040 \
             (libtrace.so+0x40) to the guest handler 0x70000800 (libtrace.so+0x800)"
        );
    }

    #[test]
    fn host_pc_reads_rip_from_the_x64_ucontext() {
        let mut uc = [0u8; 256];
        uc[168..176].copy_from_slice(&0xdead_beefu64.to_ne_bytes());
        assert_eq!(host_pc(uc.as_ptr()), 0xdead_beef);
        assert_eq!(host_pc(core::ptr::null()), 0);
    }
}
