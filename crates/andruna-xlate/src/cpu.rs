//! The guest CPU of a thread: one dynarmic JIT, a guest stack, and the run
//! loop that turns the JIT's stops into host calls, intrinsics and signals.
//!
//! Calls in both directions nest on one thread: guest code calls a host
//! function, which calls back into guest code (a `qsort` comparator, a
//! JNI method calling Java calling native code again). Each entry saves
//! the register file of the level below and restores it on return.

use core::ffi::c_void;
use std::cell::Cell;

use windows::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_PROTECTION_FLAGS, PAGE_READWRITE,
    VirtualAlloc, VirtualFree, VirtualProtect,
};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

use crate::asm::{self, HostFrame};
use crate::ffi::{self, XlCallRegs, XlEvent, XlState};
use crate::{intrinsics, registry, signal};

/// Words of the guest stack passed to a host call beyond x6 and x7
/// (arguments 9 and later of calls without a known signature).
const HOST_STACK_WORDS: usize = 14;
/// Padding above the initial guest stack pointer, so stack argument reads
/// of the outermost frame stay inside the mapping.
const STACK_TOP_PAD: u64 = 512;
pub(crate) const GUARD: u64 = 64 * 1024;

/// The results of a guest function: x0, x1, v0, v1.
#[derive(Default, Clone, Copy, Debug)]
pub struct GuestRet {
    pub x0: u64,
    pub x1: u64,
    pub v0: [u64; 2],
    pub v1: [u64; 2],
}

/// A JIT with what its translated code refers to: its thread pointer cells
/// and its exclusive monitor slot. Not tied to a thread: the warm pool
/// (warm.rs) translates into one on its worker thread and hands it to a
/// thread's CPU.
pub struct JitParts {
    pub(crate) jit: *mut c_void,
    tpidr: Box<u64>,
    tpidrro: Box<u64>,
    slot: usize,
    /// How many entries of the warm list (warm.rs) are translated in it.
    pub(crate) warm: usize,
    /// Counted among the warm JITs that threads hold (warm.rs).
    pub(crate) lent: bool,
}

// SAFETY: a JIT that is not running may be used from any one thread at a
// time; JitParts is owned by one thread (a CPU or the warm worker) at once.
unsafe impl Send for JitParts {}

impl JitParts {
    pub fn new() -> JitParts {
        let slot = registry::take_slot().expect("andruna-xlate: too many guest threads");
        let mut p = JitParts {
            jit: core::ptr::null_mut(),
            tpidr: Box::new(0),
            tpidrro: Box::new(0),
            slot,
            warm: 0,
            lent: false,
        };
        let cb = ffi::XlCallbacks {
            ctx: core::ptr::null_mut(),
            is_code: cb_is_code,
            read: cb_read,
            write: cb_write,
            cmpxchg: cb_cmpxchg,
            icache_invalidate: cb_icache,
            counter: cb_counter,
            block_translated: cb_block_translated,
            host_call: cb_host_call,
            interpret: cb_interpret,
        };
        let cfg = ffi::XlConfig {
            processor_id: slot as u64,
            cntfrq: counter_frequency() as u32,
            code_cache_mb: code_cache_mb(),
            tpidr_el0: &mut *p.tpidr,
            tpidrro_el0: &*p.tpidrro,
            precise_faults: u32::from(precise_faults()),
            inexact_nans: u32::from(
                std::env::var("ANDRUNA_XLATE_INEXACT_NANS").is_ok_and(|v| v == "1"),
            ),
        };
        // SAFETY: valid configuration and callbacks (they use no context);
        // the cells the JIT points at are boxed and live as long as it.
        p.jit = unsafe { ffi::xl_jit_new(&cfg, &cb) };
        registry::add_jit(p.jit);
        p
    }

    /// Translates the block at `pc` without running it.
    pub fn precompile(&mut self, pc: u64) {
        // SAFETY: a live JIT that is not running.
        unsafe { ffi::xl_jit_precompile(self.jit, pc) };
    }
}

impl Drop for JitParts {
    fn drop(&mut self) {
        registry::free_jit(self.jit);
        registry::release_slot(self.slot);
        crate::warm::dropped(self);
    }
}

pub struct Cpu {
    pub(crate) parts: JitParts,
    stack_alloc: u64,
    stack_top: u64,
    pub(crate) depth: u32,
    /// Host calls in progress inside the JIT (`cb_host_call`): the JIT is
    /// running, so a guest call made meanwhile uses another JIT.
    inline_depth: u32,
    /// JITs of such nested guest calls: the parked outer ones, and spares.
    parked: Vec<JitParts>,
    spares: Vec<JitParts>,
    /// The guest frame of the host call in progress (setjmp needs the
    /// caller's callee-saved registers).
    pub(crate) last_event: XlEvent,
    /// The stack of a handler run as a nested call
    /// (`signal::deliver_nested`): its lowest address (0 if it is not the
    /// alternate one) and the signal frame's.
    pub(crate) nested_handler: Option<(u64, u64)>,
}

thread_local! {
    static CPU: CpuSlot = const { CpuSlot(Cell::new(core::ptr::null_mut())) };
}

// What the signal path reads and writes while a host function runs. Not in
// `Cpu`: the caller of that function has the `&mut Cpu`, by which the
// compiler knows that nothing else reads or writes the CPU's fields during
// the call, and an optimized build leaves such a store out.
thread_local! {
    /// The innermost host call guest code made on this thread
    /// ([`Cpu::call_host_with`]) and the call depth it was made at (null
    /// outside one).
    static HOST_CALL: Cell<(*const HostFrame, u32)> =
        const { Cell::new((core::ptr::null(), 0)) };
    /// The signal of a fault in that call's host function, whose frames
    /// were given up for the guest's handler (`signal::abandon_host_call`):
    /// the run loop delivers it at the call.
    static ABANDONED: Cell<Option<signal::Abandoned>> = const { Cell::new(None) };
}

/// Leaves the signal `a` to the run loop, which delivers it at the host call
/// in progress on this thread.
pub(crate) fn set_abandoned(a: signal::Abandoned) {
    ABANDONED.set(Some(a));
}

/// Whether the host call just made was given up.
fn is_abandoned() -> bool {
    ABANDONED.get().is_some()
}

struct CpuSlot(Cell<*mut Cpu>);

impl Drop for CpuSlot {
    fn drop(&mut self) {
        let p = self.0.replace(core::ptr::null_mut());
        if !p.is_null() {
            // SAFETY: created by Box::into_raw in `current`, owned by this
            // thread's slot only.
            drop(unsafe { Box::from_raw(p) });
        }
    }
}

/// Whether precise faults are on (`ANDRUNA_XLATE_PRECISE=1`).
fn precise_faults() -> bool {
    static P: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *P.get_or_init(|| std::env::var("ANDRUNA_XLATE_PRECISE").is_ok_and(|v| v == "1"))
}

fn counter_frequency() -> u64 {
    static F: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *F.get_or_init(|| {
        let mut f = 0i64;
        // SAFETY: writes the frequency into `f`.
        let _ = unsafe { QueryPerformanceFrequency(&mut f) };
        f.max(1) as u64
    })
}

/// The calling thread's CPU, created on first use.
pub fn current() -> &'static mut Cpu {
    CPU.with(|s| {
        let mut p = s.0.get();
        if p.is_null() {
            p = Box::into_raw(Cpu::new());
            s.0.set(p);
        }
        // SAFETY: the CPU lives until the thread's slot is dropped; it is
        // only used from this thread. Nested entries take it again, but
        // the outer level does not touch it while the inner one runs.
        unsafe { &mut *p }
    })
}

/// The calling thread's CPU while guest code runs on it (it called into
/// the host, which is where the caller is); `None` otherwise.
pub fn running() -> Option<&'static mut Cpu> {
    CPU.with(|s| {
        let p = s.0.get();
        // SAFETY: as in `current`; only this thread uses it.
        (!p.is_null()).then(|| unsafe { &mut *p })
    })
    .filter(|c| c.depth > 0)
}

impl Cpu {
    fn new() -> Box<Cpu> {
        let parts = crate::warm::take().unwrap_or_else(JitParts::new);
        crate::profile::thread_started();
        let size = stack_size();
        let total = size + GUARD;
        // SAFETY: a fresh private mapping, freed in Drop.
        let base = unsafe {
            VirtualAlloc(
                None,
                total as usize,
                MEM_RESERVE | MEM_COMMIT,
                PAGE_READWRITE,
            )
        };
        if base.is_null() {
            tell_no_memory(total);
            panic!("andruna-xlate: no memory for a guest stack");
        }
        let mut old = PAGE_PROTECTION_FLAGS(0);
        // SAFETY: the guard at the bottom of the mapping above.
        let _ = unsafe { VirtualProtect(base, GUARD as usize, PAGE_NOACCESS, &mut old) };
        Box::new(Cpu {
            parts,
            stack_alloc: base as u64,
            stack_top: base as u64 + total - STACK_TOP_PAD,
            depth: 0,
            inline_depth: 0,
            parked: Vec::new(),
            spares: Vec::new(),
            last_event: XlEvent::default(),
            nested_handler: None,
        })
    }

    pub fn state(&self) -> XlState {
        let mut s = XlState::default();
        // SAFETY: a live JIT, not running.
        unsafe { ffi::xl_jit_get_state(self.parts.jit, &mut s) };
        s
    }

    pub fn set_state(&mut self, s: &XlState) {
        // SAFETY: a live JIT, not running.
        unsafe { ffi::xl_jit_set_state(self.parts.jit, s) };
    }

    /// The host call a fault on this thread interrupts, if it is one guest
    /// code made: the innermost such call, provided no guest code was
    /// entered since (that code's own calls would be the innermost).
    pub(crate) fn host_call_in_progress(&self) -> Option<*const HostFrame> {
        let (f, depth) = HOST_CALL.get();
        (!f.is_null() && depth == self.depth).then_some(f)
    }

    /// The registers at the guest's call of host function `f` with the
    /// call registers `c` (taken before the call): the state a signal of
    /// the call's fault reports, at `f` itself, so that a handler that
    /// returns makes the call again.
    fn state_at_call(&self, f: u64, c: &XlCallRegs) -> XlState {
        let mut s = self.state();
        s.x[..8].copy_from_slice(&c.x);
        s.x[8] = c.x8;
        s.x[30] = c.lr;
        s.sp = c.sp;
        s.v[..16].copy_from_slice(&c.v);
        s.pc = f;
        s
    }

    /// The registers of the guest code that waits for the host on this
    /// thread: at the host function it called, or after its system call.
    /// Without guest code, only the stack pointer of the free guest stack.
    pub(crate) fn waiting_state(&self) -> XlState {
        if self.depth == 0 {
            return XlState {
                sp: self.stack_top,
                ..XlState::default()
            };
        }
        let mut s = self.state();
        if let Some(f) = self.host_call_in_progress() {
            // SAFETY: the frame of a call in progress on this thread is
            // live (`call_host_with`).
            s.pc = unsafe { (*f).func };
        }
        s
    }

    /// Delivers the signal of an abandoned host call ([`ABANDONED`]) with
    /// the guest registers `s` of the call.
    fn deliver_abandoned(&mut self, s: XlState) {
        if let Some(a) = ABANDONED.take() {
            signal::deliver_abandoned(self, a, s);
        }
    }

    pub fn reg(&self, i: u32) -> u64 {
        // SAFETY: a live JIT; 31 is SP.
        unsafe { ffi::xl_jit_get_reg(self.parts.jit, i) }
    }

    pub fn set_reg(&mut self, i: u32, v: u64) {
        // SAFETY: as above.
        unsafe { ffi::xl_jit_set_reg(self.parts.jit, i, v) }
    }

    pub fn pc(&self) -> u64 {
        // SAFETY: a live JIT.
        unsafe { ffi::xl_jit_get_pc(self.parts.jit) }
    }

    /// This thread's guest stack below its guard page: (lowest usable
    /// address, size), what `pthread_getattr_np` reports for the thread.
    pub fn guest_stack(&self) -> (u64, u64) {
        let lo = self.stack_alloc + GUARD;
        (lo, self.stack_top + STACK_TOP_PAD - lo)
    }

    /// For the report of a fault: says so if the guest stack pointer `sp`
    /// is at the end of this thread's guest stack.
    pub(crate) fn overflow_note(&self, sp: u64) -> String {
        let (lo, size) = self.guest_stack();
        if sp >= self.stack_alloc && sp <= lo + 256 {
            format!(
                ", stack overflow: the thread's {} KiB arm64 stack is exhausted",
                size >> 10
            )
        } else {
            String::new()
        }
    }

    pub fn call_regs(&self) -> XlCallRegs {
        let mut c = XlCallRegs::default();
        // SAFETY: a live JIT, not running.
        unsafe { ffi::xl_jit_get_call(self.parts.jit, &mut c) };
        c
    }

    /// Returns from a host call: x0, x1, v0, v1 and the PC.
    pub fn set_return(&mut self, r: &GuestRet, pc: u64) {
        // SAFETY: a live JIT; the vectors are two words each.
        unsafe {
            ffi::xl_jit_set_return(self.parts.jit, r.x0, r.x1, r.v0.as_ptr(), r.v1.as_ptr(), pc)
        };
    }

    /// Calls the guest function at `target` with integer arguments `x`,
    /// vector arguments `v` and stack arguments `stack`, and runs it to its
    /// return.
    pub fn call(
        &mut self,
        target: u64,
        x: &[u64; 8],
        v: &[[u64; 2]; 8],
        stack: &[u64],
    ) -> GuestRet {
        self.call_below(target, x, v, stack, None)
    }

    /// [`Self::call`] with the guest stack starting below `top` (a signal
    /// frame already placed there) instead of below the free stack.
    pub fn call_below(
        &mut self,
        target: u64,
        x: &[u64; 8],
        v: &[[u64; 2]; 8],
        stack: &[u64],
        top: Option<u64>,
    ) -> GuestRet {
        if self.depth == 0 {
            // No guest state is live: a warmer JIT may take over.
            crate::warm::refresh(&mut self.parts);
        }
        // Below the interrupted guest frame (no red zone in AAPCS64, but
        // signal frames may sit there).
        let below = (self.depth > 0).then(|| self.reg(31).saturating_sub(128));
        // Called from a host function the JIT is running (cb_host_call):
        // that JIT cannot run again until it returns, so this call runs in
        // another one.
        let nested = self.inline_depth > 0;
        if nested {
            let spare = self.spares.pop().unwrap_or_else(JitParts::new);
            self.parked.push(core::mem::replace(&mut self.parts, spare));
        }
        let saved = (self.depth > 0 && !nested).then(|| self.state());
        let mut st = saved.unwrap_or_default();
        let mut sp = match (top, below) {
            (Some(t), _) => t,
            (None, Some(b)) => b,
            (None, None) => self.stack_top,
        };
        // Guest code can be on a stack of its own: the alternate signal
        // stack, or a coroutine's.
        let own = sp > self.stack_alloc && sp <= self.stack_top;
        sp -= (stack.len() as u64 * 8 + 15) & !15;
        sp &= !15;
        assert!(
            !own || sp > self.stack_alloc + GUARD,
            "andruna-xlate: guest stack exhausted by nested calls"
        );
        for (i, w) in stack.iter().enumerate() {
            // SAFETY: `sp` lies inside this thread's guest stack (checked
            // above), or on the stack the guest runs on now, below the live
            // frames; the words fit (reserved above).
            unsafe { ((sp + i as u64 * 8) as *mut u64).write(*w) };
        }
        st.x[..8].copy_from_slice(x);
        st.x[30] = intrinsics::return_address();
        st.sp = sp;
        st.pc = target;
        for (i, r) in v.iter().enumerate() {
            st.v[2 * i] = r[0];
            st.v[2 * i + 1] = r[1];
        }
        if saved.is_none() {
            st.fpcr = 0;
            st.pstate = 0;
        }
        *self.parts.tpidr = registry::thread_pointer();
        self.set_state(&st);
        self.depth += 1;
        self.run();
        self.depth -= 1;
        let c = self.call_regs();
        let ret = GuestRet {
            x0: c.x[0],
            x1: c.x[1],
            v0: [c.v[0], c.v[1]],
            v1: [c.v[2], c.v[3]],
        };
        if let Some(s) = saved {
            self.set_state(&s);
        }
        if nested {
            let outer = self.parked.pop().expect("parked JIT");
            let spare = core::mem::replace(&mut self.parts, outer);
            self.spares.push(spare);
        }
        ret
    }

    /// Runs until the guest returns to `intrinsics::return_address()`.
    fn run(&mut self) {
        loop {
            let mut ev = XlEvent::default();
            // SAFETY: a live JIT owned by this thread, not running.
            let r = unsafe { ffi::xl_jit_run(self.parts.jit, &mut ev) };
            crate::profile::RUNS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            self.last_event = ev;
            if r & ffi::HALT_FAULT != 0 {
                if ev.fault_write == 3 {
                    signal::guest_alignment_fault(self, ev.fault_addr);
                } else {
                    signal::guest_fault(self, ev.fault_addr, ev.fault_write == 1);
                }
                continue;
            }
            if r & ffi::HALT_EXCEPTION != 0 {
                signal::guest_exception(self, ev.exception_pc, ev.exception);
                continue;
            }
            if r & ffi::HALT_SVC != 0 {
                let site = self.pc().wrapping_sub(4);
                if ev.svc == ffi::SVC_HOST_CALL {
                    if site == intrinsics::return_address() {
                        return;
                    }
                    if is_abandoned() {
                        // A host call from inside the JIT faulted
                        // (`cb_host_call`): the registers are still
                        // those of the call.
                        let mut s = self.state();
                        s.pc = site;
                        self.deliver_abandoned(s);
                        continue;
                    }
                    let c = self.call_regs();
                    if let Some(f) = intrinsics::at(site) {
                        f(self, &c);
                    } else {
                        self.host_call(site, &c);
                    }
                    if is_abandoned() {
                        let s = self.state_at_call(site, &c);
                        self.deliver_abandoned(s);
                    }
                } else {
                    crate::syscall::raw_svc(self, ev.svc);
                }
            }
        }
    }

    /// Calls the host function `f` with the generic argument mapping:
    /// x0-x5 to rdi..r9, x6, x7 and the guest's stack words to the stack,
    /// v0-v7 to xmm0-xmm7; results from rax, rdx, xmm0, xmm1.
    fn host_call(&mut self, f: u64, c: &XlCallRegs) {
        crate::profile::HOST_CALLS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        match target(f, c.x[0]) {
            Target::Override(h, name) => {
                crate::overrides::run_handler(self, h, name, c);
                return;
            }
            Target::Jni(idx) => {
                if crate::jni::run_index(self, f, idx, c) {
                    return;
                }
            }
            Target::Plain => {}
        }
        let ret = self.call_host_with(f, c);
        if !is_abandoned() {
            self.set_return(&ret, c.lr);
        }
    }

    /// The generic host call of `f` with the guest call registers `c`.
    pub fn call_host_with(&mut self, f: u64, c: &XlCallRegs) -> GuestRet {
        // Guest functions passed as arguments (callbacks: comparators,
        // thread routines, destructors, frame callbacks) become entry
        // stubs, so that the host calls them without the execute fault.
        // Not in arguments that are read as an address (memcpy of code,
        // dladdr); asked only when an argument is a function's address.
        let mut stubbed = *c;
        with_functions(|starts| {
            let (lo, hi) = match (starts.first(), starts.last()) {
                (Some(&lo), Some(&hi)) => (lo, hi),
                _ => return,
            };
            let mut stubs = None;
            for (i, x) in stubbed.x.iter_mut().enumerate() {
                if (lo..=hi).contains(x)
                    && starts.binary_search(x).is_ok()
                    && *stubs.get_or_insert_with(|| crate::overrides::stub_arguments(f)) >> i & 1
                        != 0
                {
                    *x = crate::stubs::entry_stub(*x);
                }
            }
        });
        let c = &stubbed;
        let mut words = [0u64; 2 + HOST_STACK_WORDS];
        words[0] = c.x[6];
        words[1] = c.x[7];
        let need = HOST_STACK_WORDS as u64 * 8;
        if c.sp >= self.stack_alloc + GUARD && c.sp + need <= self.stack_top + STACK_TOP_PAD {
            // SAFETY: the words lie inside this thread's guest stack
            // mapping (checked above), which stays mapped while it runs.
            let src = unsafe { core::slice::from_raw_parts(c.sp as *const u64, HOST_STACK_WORDS) };
            words[2..].copy_from_slice(src);
        } else {
            for (i, w) in words[2..].iter_mut().enumerate() {
                let mut b = [0u8; 8];
                if asm::load(c.sp + i as u64 * 8, &mut b) {
                    *w = u64::from_ne_bytes(b);
                }
            }
        }
        let mut xmm = [[0u64; 2]; 8];
        for (i, r) in xmm.iter_mut().enumerate() {
            *r = [c.v[2 * i], c.v[2 * i + 1]];
        }
        let mut hf = HostFrame {
            func: f,
            gpr: [c.x[0], c.x[1], c.x[2], c.x[3], c.x[4], c.x[5]],
            nstack: words.len() as u64,
            stack: words.as_ptr() as u64,
            xmm,
            ..HostFrame::default()
        };
        // The signal path may give up the host function's frames if it
        // faults (`signal::abandon_host_call`): it finds the call here.
        let p: *mut HostFrame = &mut hf;
        let outer = HOST_CALL.replace((p.cast_const(), self.depth));
        // SAFETY: guest code called `f`, which is not guest code: a host
        // function with the System V convention, given the arguments of the
        // guest call; `p` is the frame above, live for the call.
        unsafe { asm::call_host(p) };
        HOST_CALL.set(outer);
        GuestRet {
            x0: hf.rax,
            x1: hf.rdx,
            v0: hf.xmm0,
            v1: hf.xmm1,
        }
    }
}

/// What a call to a host address runs.
#[derive(Clone, Copy)]
enum Target {
    Override(crate::intrinsics::Handler, &'static str),
    Jni(usize),
    Plain,
}

thread_local! {
    /// Per thread, so that host calls take no lock: (host generation,
    /// targets by host address).
    static TARGETS: core::cell::RefCell<(u64, std::collections::HashMap<u64, Target>)> =
        core::cell::RefCell::new((u64::MAX, std::collections::HashMap::new()));
    /// (function generation, entry points snapshot).
    static FUNCTIONS: core::cell::RefCell<(u64, std::sync::Arc<Vec<u64>>)> =
        core::cell::RefCell::new((u64::MAX, std::sync::Arc::new(Vec::new())));
}

/// The target of a call to host address `f` with first argument `x0`.
fn target(f: u64, x0: u64) -> Target {
    let generation = registry::HOST_GENERATION.load(core::sync::atomic::Ordering::Acquire);
    let cached = TARGETS.with(|t| {
        let mut t = t.borrow_mut();
        if t.0 != generation {
            t.0 = generation;
            t.1.clear();
        }
        t.1.get(&f).copied()
    });
    if let Some(t) = cached {
        return t;
    }
    let t = if let Some((h, name)) = crate::overrides::lookup(f) {
        Target::Override(h, name)
    } else if let Some(idx) = crate::jni::index(f, x0) {
        Target::Jni(idx)
    } else {
        Target::Plain
    };
    TARGETS.with(|c| c.borrow_mut().1.insert(f, t));
    t
}

/// Runs `f` with this thread's snapshot of the function entry points.
fn with_functions<R>(f: impl FnOnce(&[u64]) -> R) -> R {
    let generation = registry::FUNCTION_GENERATION.load(core::sync::atomic::Ordering::Acquire);
    FUNCTIONS.with(|s| {
        let mut s = s.borrow_mut();
        if s.0 != generation {
            *s = (generation, registry::functions());
        }
        f(&s.1)
    })
}

/// Calls host function `f` with System V integer arguments.
pub fn call_host_ints(f: u64, args: &[u64]) -> u64 {
    let mut hf = HostFrame {
        func: f,
        ..HostFrame::default()
    };
    for (i, a) in args.iter().take(6).enumerate() {
        hf.gpr[i] = *a;
    }
    let extra: Vec<u64> = args.iter().skip(6).copied().collect();
    hf.nstack = extra.len() as u64;
    hf.stack = extra.as_ptr() as u64;
    // SAFETY: the caller passes a host function taking these integer
    // arguments.
    unsafe { asm::call_host(&mut hf) };
    hf.rax
}

impl Drop for Cpu {
    fn drop(&mut self) {
        // The JIT goes with `parts`.
        // SAFETY: the guest stack mapping of this CPU, no longer used.
        let _ = unsafe { VirtualFree(self.stack_alloc as *mut c_void, 0, MEM_RELEASE) };
    }
}

/// The guest stack size: `ANDRUNA_XLATE_STACK_KB`, else the host thread's
/// stack size (at least 1 MiB, at most 64 MiB).
fn stack_size() -> u64 {
    if let Some(kb) = std::env::var("ANDRUNA_XLATE_STACK_KB")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
    {
        return (kb * 1024).next_multiple_of(65536);
    }
    let (base, limit) = teb_stack();
    base.saturating_sub(limit)
        .clamp(1 << 20, 64 << 20)
        .next_multiple_of(65536)
}

/// The TEB's stack base and the reservation's bottom.
fn teb_stack() -> (u64, u64) {
    let teb: u64;
    // SAFETY: reads the TEB self pointer (gs:[0x30]) of this thread.
    unsafe { core::arch::asm!("mov {}, gs:[0x30]", out(reg) teb, options(nostack, readonly)) };
    // SAFETY: StackBase is at +8; DeallocationStack at +0x1478 in the
    // x64 TEB of the calling thread.
    unsafe {
        (
            ((teb + 8) as *const u64).read(),
            ((teb + 0x1478) as *const u64).read(),
        )
    }
}

fn code_cache_mb() -> u32 {
    std::env::var("ANDRUNA_XLATE_CODE_CACHE_MB")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(64)
}

static NO_MEMORY: std::sync::OnceLock<fn(u64)> = std::sync::OnceLock::new();

pub fn set_no_memory_hook(f: fn(u64)) {
    if NO_MEMORY.set(f).is_ok() {
        // SAFETY: stores a function that lives as long as the process.
        unsafe { ffi::xl_set_no_memory_hook(cb_no_memory) };
    }
}

fn tell_no_memory(size: u64) {
    if let Some(f) = NO_MEMORY.get() {
        f(size);
    }
}

unsafe extern "C" fn cb_no_memory(size: u64) {
    // A panic must not cross the C++ frames.
    let _ = std::panic::catch_unwind(|| tell_no_memory(size));
}

// ---- callbacks from the JIT ----------------------------------------------

unsafe extern "C" fn cb_is_code(_: *mut c_void, va: u64) -> bool {
    registry::is_code(va)
}

unsafe extern "C" fn cb_read(_: *mut c_void, va: u64, out: *mut c_void, size: u32) -> bool {
    // SAFETY: the JIT passes a buffer of `size` bytes.
    let b = unsafe { core::slice::from_raw_parts_mut(out.cast::<u8>(), size as usize) };
    asm::load(va, b)
}

unsafe extern "C" fn cb_write(_: *mut c_void, va: u64, input: *const c_void, size: u32) -> bool {
    // SAFETY: the JIT passes a buffer of `size` bytes.
    let b = unsafe { core::slice::from_raw_parts(input.cast::<u8>(), size as usize) };
    asm::store(va, b)
}

unsafe extern "C" fn cb_cmpxchg(
    _: *mut c_void,
    va: u64,
    expected: *const c_void,
    desired: *const c_void,
    size: u32,
) -> i32 {
    // SAFETY: the JIT passes two buffers of `size` bytes.
    let (e, d) = unsafe {
        (
            core::slice::from_raw_parts(expected.cast::<u8>(), size as usize),
            core::slice::from_raw_parts(desired.cast::<u8>(), size as usize),
        )
    };
    asm::cmpxchg(va, e, d)
}

unsafe extern "C" fn cb_icache(_: *mut c_void, va: u64) {
    if va == u64::MAX {
        registry::invalidate_all(0, 0);
    } else {
        registry::invalidate_all(va & !63, 64);
    }
}

/// A host call from inside the JIT (see `XlCallbacks::host_call`): plain
/// host functions run here; intrinsics, overrides, JNI conversions and the
/// return of an entry need the run loop.
unsafe extern "C" fn cb_host_call(_: *mut c_void, pc: u64) -> bool {
    let site = pc.wrapping_sub(4);
    if site == intrinsics::return_address() || intrinsics::at(site).is_some() {
        return false;
    }
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let cpu = current();
        let c = cpu.call_regs();
        if !matches!(target(site, c.x[0]), Target::Plain) {
            return false;
        }
        crate::profile::HOST_CALLS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        cpu.inline_depth += 1;
        let ret = cpu.call_host_with(site, &c);
        cpu.inline_depth -= 1;
        if is_abandoned() {
            // The host function faulted and was given up: the run loop
            // delivers the signal, with the registers of the call.
            return false;
        }
        cpu.set_return(&ret, c.lr);
        true
    }));
    match r {
        Ok(done) => done,
        Err(_) => std::process::abort(),
    }
}

/// An instruction the JIT has no implementation of (`emulate.rs`), from
/// inside the JIT: its registers and PC are stored, and the JIT goes on at
/// the PC set here.
unsafe extern "C" fn cb_interpret(_: *mut c_void, pc: u64, insn: u32, fault: *mut u64) -> i32 {
    use crate::emulate::{self, Outcome};
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let cpu = current();
        let out = emulate::instruction(cpu, insn, || {
            // SAFETY: no context is used.
            unsafe { cb_counter(core::ptr::null_mut()) }
        });
        crate::profile::EMULATED.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        let (code, addr) = match out {
            Outcome::Done => {
                // SAFETY: the running JIT of this thread (inside its
                // callback, where dynarmic reads the PC back).
                unsafe { ffi::xl_jit_set_pc(cpu.parts.jit, pc + 4) };
                (1, 0)
            }
            Outcome::Undefined => (0, 0),
            Outcome::Fault { addr, write } => (if write { -2 } else { -1 }, addr),
            Outcome::Misaligned { addr } => (-3, addr),
        };
        // SAFETY: the JIT passes a word to write.
        unsafe { *fault = addr };
        code
    }));
    match r {
        Ok(code) => code,
        Err(_) => std::process::abort(),
    }
}

unsafe extern "C" fn cb_block_translated(_: *mut c_void, pc: u64) {
    crate::cache::record_block(pc);
}

unsafe extern "C" fn cb_counter(_: *mut c_void) -> u64 {
    let mut c = 0i64;
    // SAFETY: writes the counter into `c`.
    let _ = unsafe { QueryPerformanceCounter(&mut c) };
    c as u64
}
