//! `andruna-xlate`: runs arm64-only Android native code in an x64 process
//! (ADR 0118).
//!
//! - Guest arm64 code runs in a dynarmic JIT (A64 frontend, x64 backend),
//!   one per thread, on the process's own memory: guest addresses are host
//!   addresses (`cpu.rs`, `cpp/xlate_jit.cpp`).
//! - A jump from guest code to an address outside guest code is a call to
//!   a host function: system libraries (libc, liblog, libandroid, GLES,
//!   the JNI function table...) are never translated; their x64
//!   implementations run with the AAPCS64 arguments mapped to System V.
//!   The few functions whose interfaces differ between the two
//!   architectures have overrides (`overrides.rs`, `vararg.rs`,
//!   `syscall.rs`, `signal.rs`).
//! - x64 code calling guest code (initializers, `JNI_OnLoad`, native
//!   methods, callbacks, thread start routines) faults on the
//!   non-executable guest page and is redirected into the JIT (`entry.rs`).
//! - Guest faults become guest signals (`signal.rs`).
//! - Per library build id, entry points are kept on disk for
//!   ahead-of-time translation (`cache.rs`).
//!
//! On targets without the JIT (arm64 Windows runs arm64 code natively;
//! MSVC builds; builds with `ANDRUNA_XLATE_SKIP`) the same API exists and
//! [`available`] is false.

#[cfg(xlate_jit)]
mod asm;
#[cfg(xlate_jit)]
pub mod cache;
#[cfg(xlate_jit)]
mod cpu;
#[cfg(xlate_jit)]
mod emulate;
#[cfg(xlate_jit)]
mod entry;
#[cfg(xlate_jit)]
mod ffi;
#[cfg(xlate_jit)]
mod intrinsics;
#[cfg(xlate_jit)]
mod jni;
#[cfg(xlate_jit)]
mod memory;
#[cfg(xlate_jit)]
mod overrides;
#[cfg(xlate_jit)]
mod profile;
#[cfg(xlate_jit)]
mod registry;
#[cfg(xlate_jit)]
mod signal;
#[cfg(xlate_jit)]
mod stubs;
#[cfg(xlate_jit)]
mod syscall;
#[cfg(xlate_jit)]
mod vararg;
#[cfg(xlate_jit)]
mod warm;

#[cfg(xlate_jit)]
pub use cpu::GuestRet;

/// What the caller of [`handle_exception`] does next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Disposition {
    /// Continue at the (changed) context.
    Continue,
    /// Let the system search the frame-based handlers (a fault in the
    /// JIT's code, which its own handler resolves). Other vectored
    /// handling, such as Linux signal delivery, must not take it.
    Search,
    /// Not the translator's.
    NotMine,
}

/// The guest CPU's `AT_HWCAP`: only what the JIT runs (FP, ASIMD, AES,
/// PMULL, SHA1, SHA2, CRC32; `tests/jit.rs` runs an instruction of each),
/// and CPUID (bit 11), which Linux always reports: `mrs` of the EL0-visible
/// ID registers is emulated with values that describe the same features
/// (`emulate.rs`, ADR 0216).
///
/// Not reported, because the pinned dynarmic's A64 decoder has no
/// implementation, or only part of one (an instruction it lacks ends the
/// process with SIGILL): ASIMDRDM (bit 12, SQRDMLAH/SQRDMLSH), FPHP and
/// ASIMDHP (half precision), ASIMDDP (part of SDOT/UDOT), JSCVT, FHM and
/// SVE. ATOMICS (bit 8, the ARMv8.1 LSE instructions LDADD, CAS, SWP and
/// the rest) and LRCPC (LDAPR) are emulated one instruction at a time for
/// code that uses them without asking, but not yet reported: code that
/// asks (compiler-rt's outline atomics) keeps the LDXR/STXR path it took
/// before ADR 0216, until reporting them is decided. SHA3, SHA512, SM3
/// and SM4 are decoded but not reported until a test runs them.
pub const HWCAP: u64 = HWCAP_FP
    | HWCAP_ASIMD
    | HWCAP_AES
    | HWCAP_PMULL
    | HWCAP_SHA1
    | HWCAP_SHA2
    | HWCAP_CRC32
    | HWCAP_CPUID;
/// `AT_HWCAP2`: none of its features (DCPODP, SVE2, FRINT, BTI, ...) is
/// reported.
pub const HWCAP2: u64 = 0;

/// The `AT_HWCAP` bits of Linux's arm64 `asm/hwcap.h`.
pub const HWCAP_FP: u64 = 1 << 0;
pub const HWCAP_ASIMD: u64 = 1 << 1;
pub const HWCAP_AES: u64 = 1 << 3;
pub const HWCAP_PMULL: u64 = 1 << 4;
pub const HWCAP_SHA1: u64 = 1 << 5;
pub const HWCAP_SHA2: u64 = 1 << 6;
pub const HWCAP_CRC32: u64 = 1 << 7;
pub const HWCAP_ATOMICS: u64 = 1 << 8;
pub const HWCAP_CPUID: u64 = 1 << 11;
pub const HWCAP_ASIMDRDM: u64 = 1 << 12;

/// True when this build can run arm64 code (and `ANDRUNA_XLATE` is not
/// `0`).
pub fn available() -> bool {
    cfg!(xlate_jit) && std::env::var("ANDRUNA_XLATE").map_or(true, |v| v != "0")
}

/// Host symbols the translator calls or overrides: the loader passes
/// their addresses with [`set_host_symbols`].
pub fn host_symbol_names() -> Vec<&'static str> {
    #[cfg(xlate_jit)]
    {
        overrides::needed_names()
    }
    #[cfg(not(xlate_jit))]
    {
        Vec::new()
    }
}

/// Functions of library `soname` the translator overrides though they are
/// not in the global scope: the loader passes their addresses with
/// [`set_host_symbols`] when it loads the library.
pub fn library_symbol_names(soname: &str) -> Vec<&'static str> {
    #[cfg(xlate_jit)]
    {
        overrides::library_names(soname)
    }
    #[cfg(not(xlate_jit))]
    {
        let _ = soname;
        Vec::new()
    }
}

/// The addresses of host symbols (see [`host_symbol_names`]).
pub fn set_host_symbols(symbols: &[(&str, u64)]) {
    #[cfg(xlate_jit)]
    registry::set_host_symbols(symbols);
    #[cfg(not(xlate_jit))]
    let _ = symbols;
}

/// The loader linked the host (x64) library `soname` at `[start, end)`.
pub fn host_library(soname: &str, start: u64, end: u64) {
    #[cfg(xlate_jit)]
    overrides::host_library(soname, start, end);
    #[cfg(not(xlate_jit))]
    let _ = (soname, start, end);
}

/// The function that returns the calling thread's x64 guest thread
/// pointer (the guest's TPIDR_EL0).
pub fn set_thread_pointer_fn(f: fn() -> u64) {
    #[cfg(xlate_jit)]
    registry::set_thread_pointer_fn(f);
    #[cfg(not(xlate_jit))]
    let _ = f;
}

/// What the translator needs from the host to set up signal frames.
#[derive(Clone, Copy)]
pub struct SignalHost {
    /// The calling thread's alternate signal stack, (start, size).
    pub alternate_stack: fn() -> Option<(u64, u64)>,
    /// Whether the page at an address is committed on its first access.
    pub is_lazy: fn(u64) -> bool,
    /// Ends the process as the default action of the signal does, with
    /// the host's crash report.
    pub terminate: fn(i32) -> !,
}

/// The host's side of signal delivery (see [`SignalHost`]).
pub fn set_signal_host(h: SignalHost) {
    #[cfg(xlate_jit)]
    registry::set_signal_host(h);
    #[cfg(not(xlate_jit))]
    let _ = h;
}

/// The loader's description of a host code address (module+offset and
/// symbol), used by the `ANDRUNA_TRACE` signal lines. It must not block:
/// it may run in a signal handler.
pub fn set_host_describe_fn(f: fn(u64) -> Option<String>) {
    #[cfg(xlate_jit)]
    registry::set_host_describe_fn(f);
    #[cfg(not(xlate_jit))]
    let _ = f;
}

/// The function told of an allocation of the translator's that failed, with
/// its size, before the translator fails.
pub fn set_no_memory_hook(f: fn(u64)) {
    #[cfg(xlate_jit)]
    cpu::set_no_memory_hook(f);
    #[cfg(not(xlate_jit))]
    let _ = f;
}

/// Registers a loaded guest library: its executable ranges (which become
/// guest code) and its build id (the cache key). Returns the entry points
/// known from earlier runs.
pub fn register_module(
    name: &str,
    build_id: &str,
    start: u64,
    end: u64,
    code: &[(u64, u64)],
) -> Vec<u64> {
    #[cfg(xlate_jit)]
    {
        registry::add_module(start, end, name);
        for &(s, e) in code {
            registry::register_code_from(s, e, name, start);
        }
        let known = cache::module_loaded(start, end, build_id);
        warm::add(&known.blocks);
        known.entries
    }
    #[cfg(not(xlate_jit))]
    {
        let _ = (name, build_id, start, end, code);
        Vec::new()
    }
}

/// Records entry points of guest functions (symbols, unwind tables): such
/// values passed to host functions become entry stubs, so that host code
/// calls them back without the execute fault.
pub fn register_functions(starts: &[u64]) {
    #[cfg(xlate_jit)]
    registry::register_functions(starts);
    #[cfg(not(xlate_jit))]
    let _ = starts;
}

/// Unregisters a guest library being unmapped.
pub fn unregister_module(start: u64, code: &[(u64, u64)]) {
    #[cfg(xlate_jit)]
    {
        for &(s, e) in code {
            registry::remove_code(s, e);
            registry::unregister_functions(s, e);
        }
        registry::remove_module(start);
        cache::module_unloaded(start);
    }
    #[cfg(not(xlate_jit))]
    let _ = (start, code);
}

/// Marks `[start, end)` as guest code. Code the guest makes executable
/// itself (`mmap`, `mprotect`) is registered by the translator's own
/// overrides of those calls (ADR 0216); this is for code placed by other
/// means.
pub fn register_code(start: u64, end: u64, name: &str) {
    #[cfg(xlate_jit)]
    registry::register_code(start, end, name);
    #[cfg(not(xlate_jit))]
    let _ = (start, end, name);
}

/// An x64-callable entry for guest function `target`: a stub that enters
/// the translator without the execute fault. `target` itself when it is
/// not guest code.
pub fn entry_stub(target: u64) -> u64 {
    #[cfg(xlate_jit)]
    {
        stubs::entry_stub(target)
    }
    #[cfg(not(xlate_jit))]
    {
        target
    }
}

/// True when `addr` lies in guest arm64 code.
pub fn is_guest_code(addr: u64) -> bool {
    #[cfg(xlate_jit)]
    {
        registry::is_code(addr)
    }
    #[cfg(not(xlate_jit))]
    {
        let _ = addr;
        false
    }
}

/// The arm64 TLS descriptor resolvers for the loader: static TLS,
/// dynamic TLS (argument: the loader's `[generation, module, offset]`
/// block) and undefined weak symbols.
pub fn tlsdesc_resolvers() -> Option<(u64, u64, u64)> {
    #[cfg(xlate_jit)]
    {
        let a = |n| intrinsics::address(n).expect("intrinsic");
        Some((
            a("__xlate_tlsdesc_static"),
            a("__xlate_tlsdesc_dynamic"),
            a("__xlate_tlsdesc_undefined_weak"),
        ))
    }
    #[cfg(not(xlate_jit))]
    {
        None
    }
}

/// Classifies and, where it is the translator's, handles an exception.
/// The loader's first vectored handler calls it before anything else.
///
/// # Safety
///
/// `ep` is the exception information Windows passed to a vectored
/// exception handler, and the call is made from that handler.
pub unsafe fn handle_exception(
    ep: *mut windows::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS,
) -> Disposition {
    #[cfg(xlate_jit)]
    {
        // SAFETY: forwarded from the caller.
        unsafe { entry::handle_exception(ep) }
    }
    #[cfg(not(xlate_jit))]
    {
        let _ = ep;
        Disposition::NotMine
    }
}

/// Calls guest function `target` with integer arguments `x` and vector
/// arguments `v` on this thread.
#[cfg(xlate_jit)]
pub fn call(target: u64, x: &[u64; 8], v: &[[u64; 2]; 8]) -> GuestRet {
    entry::call(target, x, v)
}

/// Installs a first vectored exception handler that runs
/// [`handle_exception`], for processes without the loader's handler
/// (tests, tools).
pub fn install_handler() {
    #[cfg(xlate_jit)]
    {
        use std::sync::Once;
        use windows::Win32::System::Diagnostics::Debug::{
            AddVectoredExceptionHandler, EXCEPTION_POINTERS,
        };
        static ONCE: Once = Once::new();
        unsafe extern "system" fn veh(ep: *mut EXCEPTION_POINTERS) -> i32 {
            // SAFETY: called by the system with valid records.
            match unsafe { handle_exception(ep) } {
                Disposition::Continue => -1,
                _ => 0,
            }
        }
        ONCE.call_once(|| {
            // SAFETY: a valid handler that is never removed.
            let h = unsafe { AddVectoredExceptionHandler(1, Some(veh)) };
            assert!(!h.is_null());
        });
    }
}

/// Diagnostics at process exit (the loader calls it with `ANDRUNA_TRACE`):
/// when translated arm64 code on this thread made the exit, prints the
/// code and the guest's return address and frames, as library and
/// offset.
pub fn report_exit(code: i32) {
    #[cfg(xlate_jit)]
    signal::report_exit(code);
    #[cfg(not(xlate_jit))]
    let _ = code;
}

/// Where translated arm64 code called the host function the calling thread
/// is in, one line each, for the report of a fault in that function (a
/// `memmove` of an app's library faults in the host's libc). Empty when
/// there is no such call.
pub fn host_call_lines() -> Vec<String> {
    #[cfg(xlate_jit)]
    return signal::host_call_lines();
    #[cfg(not(xlate_jit))]
    Vec::new()
}

/// The stack pointer of the translated arm64 code that waits for the host on
/// the calling thread, or `None` when none does.
pub fn guest_stack_pointer() -> Option<u64> {
    #[cfg(xlate_jit)]
    return cpu::running().map(|c| c.reg(31));
    #[cfg(not(xlate_jit))]
    None
}

/// Saves the translation cache's records (at process exit).
pub fn flush_cache() {
    #[cfg(xlate_jit)]
    {
        cache::flush();
        profile::report();
    }
}
