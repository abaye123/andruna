//! Process-wide state: where guest arm64 code lies, the live JITs (for
//! cache invalidation), processor slots of the exclusive monitor, and the
//! hooks the loader installs.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use crate::ffi;

/// A guest arm64 code range `[start, end)`, with the module it belongs to
/// and the address its offsets count from (the module's first page, or
/// the start of code registered on its own). Ranges never overlap.
#[derive(Clone, Debug)]
pub struct CodeRange {
    pub start: u64,
    pub end: u64,
    pub name: Arc<str>,
    pub origin: u64,
}

/// Sorted by start, without overlaps.
static CODE: RwLock<Vec<CodeRange>> = RwLock::new(Vec::new());

/// Loaded guest modules (start, end, name): names for code that appears
/// inside them later (a packer that makes its own pages executable).
static MODULES: RwLock<Vec<(u64, u64, Arc<str>)>> = RwLock::new(Vec::new());

/// The name of code at `[start, end)` made executable at run time: the
/// module it lies in, else `anonymous`, with the address its offsets
/// count from.
fn run_time_name(start: u64) -> (Arc<str>, u64) {
    let m = MODULES.read().unwrap_or_else(|e| e.into_inner());
    match m.iter().find(|(s, e, _)| (*s..*e).contains(&start)) {
        Some((s, _, n)) => (n.clone(), *s),
        None => (Arc::from("anonymous"), start),
    }
}

pub fn add_module(start: u64, end: u64, name: &str) {
    let mut m = MODULES.write().unwrap_or_else(|e| e.into_inner());
    m.retain(|r| r.0 != start);
    m.push((start, end, Arc::from(name)));
}

pub fn remove_module(start: u64) {
    MODULES
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|r| r.0 != start);
}

/// Takes `[start, end)` out of the ranges, cutting those that overlap it;
/// true when any code was there.
fn cut(v: &mut Vec<CodeRange>, start: u64, end: u64) -> bool {
    let mut hit = false;
    let mut out = Vec::with_capacity(v.len() + 1);
    for r in v.drain(..) {
        if r.end <= start || r.start >= end {
            out.push(r);
            continue;
        }
        hit = true;
        if r.start < start {
            out.push(CodeRange {
                end: start,
                ..r.clone()
            });
        }
        if r.end > end {
            out.push(CodeRange { start: end, ..r });
        }
    }
    *v = out;
    hit
}

/// Registers guest arm64 code `[start, end)` of module `name` whose
/// offsets count from `origin`, replacing what was registered there;
/// translations of the range (as code or as host calls) are dropped.
pub fn register_code_from(start: u64, end: u64, name: &str, origin: u64) {
    if end <= start {
        return;
    }
    {
        let mut v = CODE.write().unwrap_or_else(|e| e.into_inner());
        cut(&mut v, start, end);
        let i = v.partition_point(|r| r.start < start);
        v.insert(
            i,
            CodeRange {
                start,
                end,
                name: Arc::from(name),
                origin,
            },
        );
    }
    invalidate_all(start, end - start);
}

/// Registers guest arm64 code (offsets count from `start`).
pub fn register_code(start: u64, end: u64, name: &str) {
    register_code_from(start, end, name, start);
}

/// Registers code that became executable at run time (a guest `mmap` or
/// `mprotect` with `PROT_EXEC`), named after the module it lies in.
pub fn register_run_time_code(start: u64, end: u64) {
    let (name, origin) = run_time_name(start);
    register_code_from(start, end, &name, origin);
}

/// Unregisters the guest code in `[start, end)` and drops its
/// translations. Returns true when there was any.
pub fn remove_code(start: u64, end: u64) -> bool {
    if end <= start {
        return false;
    }
    let hit = cut(
        &mut CODE.write().unwrap_or_else(|e| e.into_inner()),
        start,
        end,
    );
    if hit {
        invalidate_all(start, end - start);
    }
    hit
}

/// True when any guest code lies in `[start, end)`.
pub fn any_code_in(start: u64, end: u64) -> bool {
    let v = CODE.read().unwrap_or_else(|e| e.into_inner());
    let i = v.partition_point(|r| r.end <= start);
    i < v.len() && v[i].start < end
}

/// The code range containing `addr`.
pub fn code_at(addr: u64) -> Option<CodeRange> {
    let v = CODE.read().unwrap_or_else(|e| e.into_inner());
    let i = v.partition_point(|r| r.start <= addr);
    (i > 0 && addr < v[i - 1].end).then(|| v[i - 1].clone())
}

pub fn is_code(addr: u64) -> bool {
    let v = CODE.read().unwrap_or_else(|e| e.into_inner());
    let i = v.partition_point(|r| r.start <= addr);
    i > 0 && addr < v[i - 1].end
}

// ---- function entry points -------------------------------------------------

/// Known guest function entry points, sorted; replaced as a whole, so a
/// thread can keep a snapshot (an Arc) and only check the generation.
static FUNCTIONS: RwLock<Option<Arc<Vec<u64>>>> = RwLock::new(None);
/// Changes with every change of FUNCTIONS.
pub static FUNCTION_GENERATION: AtomicU64 = AtomicU64::new(0);
/// Changes with every change of the host symbols (override table).
pub static HOST_GENERATION: AtomicU64 = AtomicU64::new(0);

fn update_functions(f: impl FnOnce(&mut Vec<u64>)) {
    let mut g = FUNCTIONS.write().unwrap_or_else(|e| e.into_inner());
    let mut v = g.as_deref().cloned().unwrap_or_default();
    f(&mut v);
    *g = Some(Arc::new(v));
    FUNCTION_GENERATION.fetch_add(1, Ordering::Release);
}

pub fn register_functions(starts: &[u64]) {
    update_functions(|v| {
        v.extend_from_slice(starts);
        v.sort_unstable();
        v.dedup();
    });
}

pub fn unregister_functions(start: u64, end: u64) {
    update_functions(|v| v.retain(|a| !(start..end).contains(a)));
}

/// The current function entry points (a snapshot).
pub fn functions() -> Arc<Vec<u64>> {
    FUNCTIONS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_default()
}

// ---- live JITs -----------------------------------------------------------

struct JitPtr(*mut core::ffi::c_void, u64, u64);
// SAFETY: dynarmic's InvalidateCacheRange, ClearCache and HaltExecution
// may be called from any thread; the pointer is removed from the list
// (under the lock) before the JIT is freed.
unsafe impl Send for JitPtr {}

static JITS: Mutex<Vec<JitPtr>> = Mutex::new(Vec::new());

pub fn add_jit(j: *mut core::ffi::c_void) {
    let (mut start, mut size) = (0u64, 0u64);
    // SAFETY: a live JIT; writes the two words.
    unsafe { ffi::xl_jit_code_range(j, &mut start, &mut size) };
    JITS.lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(JitPtr(j, start, start + size));
    JIT_RANGES
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .push((start, start + size));
}

/// Host code regions of the JITs (read by the exception hook, which must
/// not wait for the JIT list lock held around invalidations).
static JIT_RANGES: RwLock<Vec<(u64, u64)>> = RwLock::new(Vec::new());

/// The first JIT and the start of its code region (profiling).
pub fn first_jit() -> Option<(*mut core::ffi::c_void, u64)> {
    JITS.lock()
        .unwrap_or_else(|e| e.into_inner())
        .first()
        .map(|j| (j.0, j.1))
}

/// The start of the JIT code region holding `rip`.
pub fn jit_code_start(rip: u64) -> Option<u64> {
    let v = JIT_RANGES.read().unwrap_or_else(|e| e.into_inner());
    v.iter().find(|&&(s, e)| (s..e).contains(&rip)).map(|r| r.0)
}

/// True when `rip` lies in a JIT's generated code.
pub fn in_jit_code(rip: u64) -> bool {
    match JIT_RANGES.try_read() {
        Ok(v) => v.iter().any(|&(s, e)| (s..e).contains(&rip)),
        Err(_) => false,
    }
}

/// Removes and frees a JIT.
pub fn free_jit(j: *mut core::ffi::c_void) {
    let mut v = JITS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(p) = v.iter().find(|p| p.0 == j) {
        let r = (p.1, p.2);
        JIT_RANGES
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|x| *x != r);
    }
    v.retain(|p| p.0 != j);
    // SAFETY: the JIT was created by xl_jit_new, is not running (its thread
    // is ending) and is no longer reachable from the list.
    unsafe { ffi::xl_jit_free(j) };
}

/// Drops translations of `[start, start + len)` in every JIT; `len` 0
/// clears every cache.
pub fn invalidate_all(start: u64, len: u64) {
    let v = JITS.lock().unwrap_or_else(|e| e.into_inner());
    for j in v.iter() {
        // SAFETY: a live JIT (see JitPtr); both calls are thread-safe in
        // dynarmic and take effect when the JIT next stops.
        unsafe {
            if len == 0 {
                ffi::xl_jit_clear_cache(j.0);
            } else {
                ffi::xl_jit_invalidate(j.0, start, len);
            }
        }
    }
}

// ---- processor slots -----------------------------------------------------

/// Concurrent guest threads (exclusive monitor slots).
pub const PROCESSORS: usize = 1024;

static SLOTS: Mutex<Vec<bool>> = Mutex::new(Vec::new());

pub fn take_slot() -> Option<usize> {
    let mut v = SLOTS.lock().unwrap_or_else(|e| e.into_inner());
    if v.is_empty() {
        v.resize(PROCESSORS, false);
        // SAFETY: creates the monitor once, before the first JIT.
        unsafe { ffi::xl_monitor_init(PROCESSORS as u64) };
    }
    let i = v.iter().position(|b| !b)?;
    v[i] = true;
    Some(i)
}

pub fn release_slot(i: usize) {
    if let Some(b) = SLOTS.lock().unwrap_or_else(|e| e.into_inner()).get_mut(i) {
        *b = false;
    }
}

// ---- hooks ---------------------------------------------------------------

/// Host (x64) symbols the loader resolved for the translator: functions
/// it calls and functions it overrides.
static HOST_SYMBOLS: RwLock<Vec<(String, u64)>> = RwLock::new(Vec::new());

/// Records host symbols (later values replace earlier ones) and rebuilds
/// the override table.
pub fn set_host_symbols(symbols: &[(&str, u64)]) {
    {
        let mut v = HOST_SYMBOLS.write().unwrap_or_else(|e| e.into_inner());
        for &(n, a) in symbols {
            if a == 0 {
                continue;
            }
            match v.iter_mut().find(|e| e.0 == n) {
                Some(e) => e.1 = a,
                None => v.push((n.to_string(), a)),
            }
        }
    }
    crate::overrides::rebuild();
}

pub fn host_symbol(name: &str) -> Option<u64> {
    HOST_SYMBOLS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|e| e.0 == name)
        .map(|e| e.1)
}

static HOST_DESCRIBE: OnceLock<fn(u64) -> Option<String>> = OnceLock::new();

/// The loader's description of a host (x64) code address for traces:
/// the module and offset, with the symbol when known.
pub fn set_host_describe_fn(f: fn(u64) -> Option<String>) {
    let _ = HOST_DESCRIBE.set(f);
}

pub fn host_describe(addr: u64) -> Option<String> {
    HOST_DESCRIBE.get().and_then(|f| f(addr))
}

static SIGNAL_HOST: OnceLock<crate::SignalHost> = OnceLock::new();

pub fn set_signal_host(h: crate::SignalHost) {
    let _ = SIGNAL_HOST.set(h);
}

/// The host's side of signal delivery (`None` without a loader).
pub fn signal_host() -> Option<&'static crate::SignalHost> {
    SIGNAL_HOST.get()
}

static THREAD_POINTER: OnceLock<fn() -> u64> = OnceLock::new();

pub fn set_thread_pointer_fn(f: fn() -> u64) {
    let _ = THREAD_POINTER.set(f);
}

/// The calling thread's x64 guest thread pointer (0 without a loader).
pub fn thread_pointer() -> u64 {
    THREAD_POINTER.get().map_or(0, |f| f())
}
