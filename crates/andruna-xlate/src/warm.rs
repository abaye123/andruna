//! Background translation from the cache (ADR 0118, amendment): the blocks
//! a library's earlier runs translated (cache.rs, per build id) are
//! translated again in the background, on a low-priority worker thread,
//! into spare JITs. A thread's CPU takes a warm JIT when it starts and
//! whenever a warmer one is ready while no guest call is in progress on it
//! (its old JIT goes back to the worker), so code that ran before does not
//! wait for the JIT on later runs.
//!
//! dynarmic's code cannot be saved to disk (it refers to the live JIT), so
//! what persists is the list of block addresses; the translation itself
//! is redone, off the threads that run guest code. `ANDRUNA_XLATE_WARM=0`
//! turns this off; `ANDRUNA_XLATE_WARM_POOL` sets the number of spare JITs
//! (default 1).
//!
//! A warm JIT holds everything the app ever ran, over 100 MiB in a large
//! one, so at most `ANDRUNA_XLATE_WARM_THREADS` threads (default 4, the
//! first to ask) hold one at a time. The others translate what they run.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, Once};

use crate::cpu::JitParts;

/// At most this many blocks are translated ahead into one JIT.
const MAX_BLOCKS: usize = 200_000;

struct State {
    /// Guest addresses of blocks to translate ahead, in the order learned.
    list: Vec<u64>,
    /// Warm spare JITs.
    pool: Vec<JitParts>,
    /// JITs given back by CPUs that took a warmer one.
    returned: Vec<JitParts>,
}

static STATE: Mutex<State> = Mutex::new(State {
    list: Vec::new(),
    pool: Vec::new(),
    returned: Vec::new(),
});
static WAKE: Condvar = Condvar::new();
/// The warmth of the warmest spare JIT (entries of `list` translated).
static READY: AtomicUsize = AtomicUsize::new(0);
static WORKER: Once = Once::new();
/// Warm JITs that threads hold. Grows only under `STATE`'s lock.
static LENT: AtomicUsize = AtomicUsize::new(0);

fn max_lent() -> usize {
    static MAX: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *MAX.get_or_init(|| {
        std::env::var("ANDRUNA_XLATE_WARM_THREADS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(4)
    })
}

/// Whether one more thread may hold a warm JIT.
fn may_lend() -> bool {
    LENT.load(Ordering::Acquire) < max_lent()
}

/// A JIT is freed; its thread's place goes to another one.
pub fn dropped(parts: &JitParts) {
    if parts.lent {
        LENT.fetch_sub(1, Ordering::AcqRel);
    }
}

fn enabled() -> bool {
    std::env::var("ANDRUNA_XLATE_WARM").map_or(true, |v| v != "0")
}

fn pool_size() -> usize {
    std::env::var("ANDRUNA_XLATE_WARM_POOL")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1)
}

fn lock() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Adds blocks (guest addresses) known from earlier runs.
pub fn add(blocks: &[u64]) {
    if blocks.is_empty() || !enabled() {
        return;
    }
    {
        let mut s = lock();
        let room = MAX_BLOCKS.saturating_sub(s.list.len());
        s.list.extend(blocks.iter().take(room));
    }
    WORKER.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("andruna-xlate-warm".into())
            .spawn(worker);
    });
    WAKE.notify_all();
}

/// A warm spare JIT for a new CPU, if one is ready.
pub fn take() -> Option<JitParts> {
    if READY.load(Ordering::Acquire) == 0 || !may_lend() {
        return None;
    }
    let mut s = lock();
    if !may_lend() {
        return None;
    }
    let best = (0..s.pool.len()).max_by_key(|&i| s.pool[i].warm)?;
    let mut p = s.pool.swap_remove(best);
    p.lent = true;
    LENT.fetch_add(1, Ordering::AcqRel);
    update_ready(&s);
    drop(s);
    WAKE.notify_all();
    Some(p)
}

/// Swaps in a warmer spare JIT (called between guest calls, with no guest
/// state live in `parts`).
pub fn refresh(parts: &mut JitParts) {
    if READY.load(Ordering::Acquire) <= parts.warm || !(parts.lent || may_lend()) {
        return;
    }
    let mut s = lock();
    if !(parts.lent || may_lend()) {
        return;
    }
    let Some(best) = (0..s.pool.len()).max_by_key(|&i| s.pool[i].warm) else {
        return;
    };
    if s.pool[best].warm <= parts.warm {
        return;
    }
    let mut warm = s.pool.swap_remove(best);
    trace(format_args!(
        "swap in a JIT with {} blocks translated ahead",
        warm.warm
    ));
    warm.lent = true;
    let mut old = core::mem::replace(parts, warm);
    if !core::mem::take(&mut old.lent) {
        LENT.fetch_add(1, Ordering::AcqRel);
    }
    s.returned.push(old);
    update_ready(&s);
    drop(s);
    WAKE.notify_all();
}

fn update_ready(s: &State) {
    let r = s.pool.iter().map(|p| p.warm).max().unwrap_or(0);
    READY.store(r, Ordering::Release);
}

/// What the worker does next.
enum Job {
    /// Translate the rest of the list into this JIT.
    Warm(JitParts),
}

fn next_job(s: &mut State) -> Option<Job> {
    let len = s.list.len();
    if let Some(p) = s.returned.pop() {
        return Some(Job::Warm(p));
    }
    if let Some(i) = s.pool.iter().position(|p| p.warm < len) {
        return Some(Job::Warm(s.pool.swap_remove(i)));
    }
    if s.pool.len() < pool_size() && len > 0 {
        return Some(Job::Warm(JitParts::new()));
    }
    None
}

fn worker() {
    lower_priority();
    loop {
        let job = {
            let mut s = lock();
            loop {
                if let Some(j) = next_job(&mut s) {
                    update_ready(&s);
                    break j;
                }
                s = WAKE.wait(s).unwrap_or_else(|e| e.into_inner());
            }
        };
        let Job::Warm(mut parts) = job;
        loop {
            let batch: Vec<u64> = {
                let s = lock();
                s.list[parts.warm.min(s.list.len())..]
                    .iter()
                    .take(256)
                    .copied()
                    .collect()
            };
            if batch.is_empty() {
                break;
            }
            for pc in &batch {
                parts.precompile(*pc);
            }
            parts.warm += batch.len();
            trace(format_args!("translated ahead: {} blocks", parts.warm));
        }
        let mut s = lock();
        if s.pool.len() < pool_size() {
            s.pool.push(parts);
            update_ready(&s);
        }
        // Otherwise the JIT is not needed: dropped (freed) here.
    }
}

/// `ANDRUNA_XLATE_TRACE=1`: what translation ahead does, on stderr.
pub fn trace(what: std::fmt::Arguments<'_>) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ON.get_or_init(|| std::env::var("ANDRUNA_XLATE_TRACE").is_ok_and(|v| v == "1")) {
        eprintln!("[andruna-xlate] {what}");
    }
}

fn lower_priority() {
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
    };
    // SAFETY: changes the priority of the calling thread only.
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spare(warm: usize) {
        let mut s = lock();
        let mut p = JitParts::new();
        p.warm = warm;
        s.pool.push(p);
        update_ready(&s);
    }

    // One test: the state is the process's.
    #[test]
    fn only_so_many_threads_hold_a_warm_jit() {
        assert!(take().is_none(), "nothing is warm yet");
        let mut held = Vec::new();
        for _ in 0..max_lent() {
            spare(10);
            held.push(take().expect("a place is free"));
        }
        spare(10);
        assert!(take().is_none(), "every place is taken");
        let mut cold = JitParts::new();
        refresh(&mut cold);
        assert_eq!(cold.warm, 0, "nor by a swap");
        // One that holds a warm JIT may change it for a warmer one.
        spare(20);
        refresh(&mut held[0]);
        assert_eq!(held[0].warm, 20);
        assert_eq!(LENT.load(Ordering::Acquire), max_lent());
        // The end of a thread frees its place, for a swap too.
        held.pop();
        refresh(&mut cold);
        assert_eq!(cold.warm, 10);
        spare(10);
        assert!(take().is_none());
        drop((held, cold));
        assert_eq!(LENT.load(Ordering::Acquire), 0);
        // What was given back or is spare counts for nobody.
        assert!(take().is_some());
    }
}
