//! Measurement aid (docs/plan/memory-baseline.md): the host's live Rust
//! heap by allocation site.
//!
//! `andruna-app`'s global allocator is [`Tracking`], which forwards to the
//! system allocator. With `ANDRUNA_MEMORY_SITES` set when the process
//! starts, every allocation also records its call stack (a hash of its
//! return addresses picks a slot in a fixed table) and keeps a 16-byte
//! header in front of the block naming its slot, so that a free subtracts
//! from the same slot. [`report`] lists the slots by live bytes, with the
//! return addresses as `module+offset` for `llvm-symbolizer`.
//!
//! Without the variable the allocator is the system allocator plus one
//! relaxed load per call. The decision is taken at the first allocation,
//! before any other thread exists, and never changes: blocks with and
//! without a header are never mixed.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicI64, AtomicU8, AtomicU64, AtomicUsize, Ordering};

/// Return addresses kept per site.
pub const FRAMES: usize = 14;
/// Sites in the table; slot 0 also takes what does not fit.
const SLOTS: usize = 1 << 14;
/// Bytes in front of every block while tracking.
const HEADER: usize = 16;

const UNKNOWN: u8 = 0;
const OFF: u8 = 1;
const ON: u8 = 2;

static STATE: AtomicU8 = AtomicU8::new(UNKNOWN);
static TABLE: AtomicUsize = AtomicUsize::new(0);

/// One allocation site.
pub struct Site {
    key: AtomicU64,
    frames: [AtomicUsize; FRAMES],
    live_bytes: AtomicI64,
    live_blocks: AtomicI64,
    allocs: AtomicU64,
}

/// A fixed table of sites, filled without allocating.
pub struct Sites {
    slots: *mut Site,
    len: usize,
}

// SAFETY: every field of a Site is atomic; the table is never freed.
unsafe impl Sync for Sites {}
// SAFETY: as above.
unsafe impl Send for Sites {}

impl Sites {
    /// A zeroed table of `len` sites from the system (not the heap).
    pub fn new(len: usize) -> Option<Sites> {
        let bytes = len * std::mem::size_of::<Site>();
        let p = sys::zeroed_pages(bytes)?;
        Some(Sites {
            slots: p.cast(),
            len,
        })
    }

    fn slot(&self, i: usize) -> &Site {
        // SAFETY: i < len, and the pages are zeroed atomics (all-zero is a
        // valid Site) that live for the rest of the process.
        unsafe { &*self.slots.add(i) }
    }

    /// The slot of the call stack `frames`, claimed if new.
    pub fn index(&self, frames: &[usize]) -> usize {
        let key = hash(frames);
        let mut i = (key as usize) % self.len;
        for _ in 0..64 {
            if i == 0 {
                i = 1;
            }
            let s = self.slot(i);
            match s
                .key
                .compare_exchange(0, key, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => {
                    for (d, f) in s.frames.iter().zip(frames) {
                        d.store(*f, Ordering::Relaxed);
                    }
                    return i;
                }
                Err(k) if k == key => return i,
                Err(_) => i = (i + 1) % self.len,
            }
        }
        0
    }

    pub fn add(&self, i: usize, bytes: usize) {
        let s = self.slot(i);
        s.live_bytes.fetch_add(bytes as i64, Ordering::Relaxed);
        s.live_blocks.fetch_add(1, Ordering::Relaxed);
        s.allocs.fetch_add(1, Ordering::Relaxed);
    }

    pub fn sub(&self, i: usize, bytes: usize) {
        let s = self.slot(i);
        s.live_bytes.fetch_sub(bytes as i64, Ordering::Relaxed);
        s.live_blocks.fetch_sub(1, Ordering::Relaxed);
    }

    /// `(live bytes, live blocks, allocations, frames)` of every used
    /// slot, largest first.
    pub fn snapshot(&self) -> Vec<(i64, i64, u64, Vec<usize>)> {
        let mut v: Vec<_> = (0..self.len)
            .map(|i| self.slot(i))
            .filter(|s| s.allocs.load(Ordering::Relaxed) > 0)
            .map(|s| {
                (
                    s.live_bytes.load(Ordering::Relaxed),
                    s.live_blocks.load(Ordering::Relaxed),
                    s.allocs.load(Ordering::Relaxed),
                    s.frames
                        .iter()
                        .map(|f| f.load(Ordering::Relaxed))
                        .take_while(|f| *f != 0)
                        .collect(),
                )
            })
            .collect();
        v.sort_by(|a, b| b.0.cmp(&a.0));
        v
    }
}

fn hash(frames: &[usize]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for f in frames {
        h ^= *f as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h.max(1)
}

fn table() -> Option<&'static Sites> {
    let p = TABLE.load(Ordering::Acquire);
    // SAFETY: set once to a leaked Box that is never freed.
    (p != 0).then(|| unsafe { &*(p as *const Sites) })
}

/// Decides, once, whether to track.
#[cold]
fn decide() -> u8 {
    let on = sys::env_set("ANDRUNA_MEMORY_SITES");
    let state = if on {
        match Sites::new(SLOTS) {
            Some(t) => {
                // The table's header lives in system pages too, so that
                // deciding allocates nothing from the heap.
                match sys::zeroed_pages(std::mem::size_of::<Sites>()) {
                    Some(p) => {
                        let p = p.cast::<Sites>();
                        // SAFETY: fresh, aligned, large enough pages.
                        unsafe { p.write(t) };
                        TABLE.store(p as usize, Ordering::Release);
                        ON
                    }
                    None => OFF,
                }
            }
            None => OFF,
        }
    } else {
        OFF
    };
    match STATE.compare_exchange(UNKNOWN, state, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => state,
        Err(s) => s,
    }
}

#[inline]
fn tracking() -> bool {
    match STATE.load(Ordering::Acquire) {
        OFF => false,
        ON => true,
        _ => decide() == ON,
    }
}

/// Whether allocations are being recorded.
pub fn enabled() -> bool {
    STATE.load(Ordering::Acquire) == ON
}

/// The header in front of a tracked block: its slot and its size.
fn outer(layout: Layout) -> Option<(Layout, usize)> {
    let front = HEADER.max(layout.align());
    let l = Layout::from_size_align(layout.size().checked_add(front)?, layout.align()).ok()?;
    Some((l, front))
}

/// The process's global allocator (see the module documentation).
pub struct Tracking;

// SAFETY: forwards to System; while tracking, every block has a header of
// `front` bytes that is added on allocation and removed on free with the
// same layout arithmetic.
unsafe impl GlobalAlloc for Tracking {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if !tracking() {
            // SAFETY: the caller's contract.
            return told(unsafe { System.alloc(layout) }, layout.size());
        }
        // SAFETY: the caller's contract.
        unsafe { tracked(layout, false) }
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if !tracking() {
            // SAFETY: the caller's contract.
            return told(unsafe { System.alloc_zeroed(layout) }, layout.size());
        }
        // SAFETY: the caller's contract.
        unsafe { tracked(layout, true) }
    }

    #[inline]
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if !enabled() {
            // SAFETY: the caller's contract.
            return unsafe { System.dealloc(ptr, layout) };
        }
        let Some((l, front)) = outer(layout) else {
            return;
        };
        // SAFETY: a tracked block: its header is `front` bytes before it.
        unsafe {
            let base = ptr.sub(front);
            let slot = (ptr.sub(HEADER) as *const usize).read();
            if let Some(t) = table() {
                t.sub(slot, layout.size());
            }
            System.dealloc(base, l);
        }
    }

    #[inline]
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if !enabled() {
            // SAFETY: the caller's contract.
            return told(unsafe { System.realloc(ptr, layout, new_size) }, new_size);
        }
        // SAFETY: the caller's contract; the same steps as the trait's
        // default realloc.
        unsafe {
            let new = Layout::from_size_align_unchecked(new_size, layout.align());
            let p = self.alloc(new);
            if !p.is_null() {
                std::ptr::copy_nonoverlapping(ptr, p, layout.size().min(new_size));
                self.dealloc(ptr, layout);
            }
            p
        }
    }
}

/// Reports a failed allocation of `size` bytes ([`andruna_linker::debug`]).
#[inline]
fn told(p: *mut u8, size: usize) -> *mut u8 {
    #[cold]
    fn failed(size: usize) {
        andruna_linker::debug::no_memory(size);
    }
    if p.is_null() {
        failed(size);
    }
    p
}

/// # Safety
/// The contract of `GlobalAlloc::alloc`.
unsafe fn tracked(layout: Layout, zeroed: bool) -> *mut u8 {
    let Some((l, front)) = outer(layout) else {
        return std::ptr::null_mut();
    };
    // SAFETY: l has a non-zero size.
    let base = unsafe {
        if zeroed {
            System.alloc_zeroed(l)
        } else {
            System.alloc(l)
        }
    };
    if base.is_null() {
        return base;
    }
    let slot = match table() {
        Some(t) => {
            let mut frames = [0usize; FRAMES];
            let n = sys::backtrace(&mut frames);
            let i = t.index(&frames[..n]);
            t.add(i, layout.size());
            i
        }
        None => 0,
    };
    // SAFETY: base has `front` >= HEADER bytes before the caller's block.
    unsafe {
        let p = base.add(front);
        (p.sub(HEADER) as *mut usize).write(slot);
        p
    }
}

/// The table as text: a totals line, then one line per site, largest
/// live bytes first: `live_bytes live_blocks allocations frame...`, each
/// frame `module+0xoffset`. Empty when not tracking.
pub fn report() -> String {
    use std::fmt::Write as _;
    let Some(t) = table() else {
        return String::new();
    };
    let snap = t.snapshot();
    let live: i64 = snap.iter().map(|s| s.0).sum();
    let blocks: i64 = snap.iter().map(|s| s.1).sum();
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# rust heap: live_bytes={live} live_blocks={blocks} sites={}",
        snap.len()
    );
    let mut modules = sys::Modules::default();
    for (bytes, n, allocs, frames) in snap {
        if bytes <= 0 {
            continue;
        }
        let _ = write!(out, "{bytes} {n} {allocs}");
        for f in frames {
            let _ = write!(out, " {}", modules.name(f));
        }
        out.push('\n');
    }
    out
}

mod sys {
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
    use windows::Win32::System::Environment::GetEnvironmentVariableW;
    use windows::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleFileNameW, GetModuleHandleExW,
    };
    use windows::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
    use windows::core::PCWSTR;

    /// Zeroed read-write pages from VirtualAlloc, never freed.
    pub fn zeroed_pages(bytes: usize) -> Option<*mut u8> {
        // SAFETY: a fresh private allocation.
        let p = unsafe { VirtualAlloc(None, bytes, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
        (!p.is_null()).then_some(p.cast())
    }

    /// Whether the variable is set, without allocating.
    pub fn env_set(name: &str) -> bool {
        let mut w = [0u16; 64];
        let room = w.len() - 1;
        for (d, c) in w[..room].iter_mut().zip(name.encode_utf16()) {
            *d = c;
        }
        let mut buf = [0u16; 8];
        // SAFETY: w is NUL-terminated; buf is a valid output buffer.
        unsafe { GetEnvironmentVariableW(PCWSTR(w.as_ptr()), Some(&mut buf)) > 0 }
    }

    /// The caller's return addresses, skipping the allocator's frames.
    pub fn backtrace(out: &mut [usize]) -> usize {
        let mut raw = [std::ptr::null_mut(); super::FRAMES];
        // SAFETY: raw is a valid output buffer.
        let n = unsafe { RtlCaptureStackBackTrace(2, &mut raw, None) } as usize;
        for (o, r) in out.iter_mut().zip(&raw[..n]) {
            *o = *r as usize;
        }
        n.min(out.len())
    }

    /// Module names by base, cached.
    #[derive(Default)]
    pub struct Modules {
        known: Vec<(usize, String)>,
    }

    impl Modules {
        /// `module+0xoffset` of an address.
        pub fn name(&mut self, addr: usize) -> String {
            let mut h = HMODULE::default();
            // SAFETY: a lookup by address that keeps the module's
            // reference count unchanged.
            let ok = unsafe {
                GetModuleHandleExW(
                    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                        | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                    PCWSTR(addr as *const u16),
                    &mut h,
                )
            }
            .is_ok();
            if !ok {
                return format!("?+{addr:#x}");
            }
            let base = h.0 as usize;
            let name = match self.known.iter().find(|(b, _)| *b == base) {
                Some((_, n)) => n.clone(),
                None => {
                    let mut buf = [0u16; 512];
                    // SAFETY: buf is a valid output buffer.
                    let len = unsafe { GetModuleFileNameW(Some(h), &mut buf) } as usize;
                    let full = String::from_utf16_lossy(&buf[..len.min(buf.len())]);
                    let n = full.rsplit(['\\', '/']).next().unwrap_or("?").to_string();
                    self.known.push((base, n.clone()));
                    n
                }
            };
            format!("{name}+{:#x}", addr - base)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sites_count_live_bytes_per_stack() {
        let t = Sites::new(64).unwrap();
        let a = t.index(&[1, 2, 3]);
        let b = t.index(&[1, 2, 4]);
        assert_ne!(a, b);
        assert_ne!(a, 0);
        assert_eq!(t.index(&[1, 2, 3]), a);
        t.add(a, 100);
        t.add(a, 50);
        t.add(b, 7);
        t.sub(a, 100);
        let s = t.snapshot();
        assert_eq!(s[0], (50, 1, 2, vec![1, 2, 3]));
        assert_eq!(s[1], (7, 1, 1, vec![1, 2, 4]));
    }

    #[test]
    fn a_full_table_falls_back_to_slot_zero() {
        let t = Sites::new(4).unwrap();
        let mut seen = std::collections::BTreeSet::new();
        for i in 0..10usize {
            seen.insert(t.index(&[i + 1]));
        }
        assert!(seen.contains(&0));
        assert!(seen.len() <= 4);
    }

    #[test]
    fn the_header_keeps_alignment() {
        let (l, front) = outer(Layout::from_size_align(10, 64).unwrap()).unwrap();
        assert_eq!(front, 64);
        assert_eq!(l.size(), 74);
        let (l, front) = outer(Layout::from_size_align(10, 8).unwrap()).unwrap();
        assert_eq!(front, HEADER);
        assert_eq!(l.size(), 26);
    }

    /// The cost of the wrapper with tracking off (the shipped default):
    /// 10 million allocate-free pairs of 32 bytes through `System` and
    /// through `Tracking`, best of five rounds each, interleaved.
    #[test]
    #[ignore = "benchmark: cargo test --release -p andruna-app --lib alloc_cost -- --ignored --nocapture"]
    fn alloc_cost_with_tracking_off() {
        assert!(!sys::env_set("ANDRUNA_MEMORY_SITES"));
        const N: u32 = 10_000_000;
        let l = Layout::from_size_align(32, 8).unwrap();
        let time = |a: &dyn GlobalAlloc| {
            let t = std::time::Instant::now();
            for _ in 0..N {
                // SAFETY: a non-zero layout; the block is freed at once.
                unsafe {
                    let p = std::hint::black_box(a.alloc(l));
                    a.dealloc(p, l);
                }
            }
            t.elapsed()
        };
        let (mut system, mut tracking) = (Vec::new(), Vec::new());
        for _ in 0..5 {
            system.push(time(&System));
            tracking.push(time(&Tracking));
        }
        assert!(!enabled());
        let s = system.iter().min().unwrap().as_secs_f64() * 1e9 / N as f64;
        let t = tracking.iter().min().unwrap().as_secs_f64() * 1e9 / N as f64;
        println!(
            "alloc+free of 32 bytes: System {s:.2} ns, Tracking (off) {t:.2} ns, difference {:.2} ns ({:+.1}%)",
            t - s,
            (t / s - 1.0) * 100.0
        );
    }

    #[test]
    fn module_names_resolve_this_binary() {
        let mut m = sys::Modules::default();
        let f = sites_count_live_bytes_per_stack as fn() as usize;
        let n = m.name(f);
        assert!(n.contains(".exe+0x"), "{n}");
    }
}
