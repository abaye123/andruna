//! `ANDRUNA_XLATE_PROFILE=1`: where translated threads spend their time.
//!
//! A sampling thread suspends each thread that runs guest code about every
//! millisecond and records its instruction pointer: in a JIT's generated
//! code (split into the JIT's fixed helpers at the start of its region,
//! such as the dispatcher, and translated blocks), in this executable
//! (the run loop, host-call trampolines, dynarmic's translator), or
//! elsewhere (the x64 guest libraries, Windows). Counters of JIT runs and
//! host calls go with it. The report goes to stderr at exit
//! (`flush_cache`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, Once, OnceLock};

use windows::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
use windows::Win32::System::Diagnostics::Debug::{CONTEXT, CONTEXT_FLAGS, GetThreadContext};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::ProcessStatus::{GetModuleInformation, MODULEINFO};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, ResumeThread, SuspendThread,
};

pub static RUNS: AtomicU64 = AtomicU64::new(0);
pub static HOST_CALLS: AtomicU64 = AtomicU64::new(0);
/// Instructions emulated one at a time (`emulate.rs`).
pub static EMULATED: AtomicU64 = AtomicU64::new(0);

/// The JIT's fixed code (prelude, dispatcher, helpers) lies in the first
/// bytes of its region; translated blocks follow.
const HELPERS: u64 = 64 * 1024;

pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("ANDRUNA_XLATE_PROFILE").is_ok_and(|v| v == "1"))
}

struct Thread(HANDLE);
// SAFETY: a duplicated thread handle, used only for suspend, context and
// resume from the sampler.
unsafe impl Send for Thread {}

#[derive(Default)]
struct Samples {
    helpers: u64,
    blocks: u64,
    exe: u64,
    other: u64,
    /// Hot instruction pointers in translated blocks (offset in the JIT).
    hot: HashMap<u64, u64>,
    /// Hot instruction pointers in this executable (offset from its base;
    /// `llvm-symbolizer --obj=<exe> --adjust-vma=<image base>` names them).
    hot_exe: HashMap<u64, u64>,
}

static THREADS: Mutex<Vec<Thread>> = Mutex::new(Vec::new());
static SAMPLES: Mutex<Option<Samples>> = Mutex::new(None);
static START: Once = Once::new();

/// Registers the calling thread (it runs guest code).
pub fn thread_started() {
    if !enabled() {
        return;
    }
    let mut h = HANDLE::default();
    // SAFETY: duplicates the pseudo handle of the calling thread into a
    // real handle of this process.
    let ok = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            GetCurrentThread(),
            GetCurrentProcess(),
            &mut h,
            0,
            false,
            DUPLICATE_SAME_ACCESS,
        )
    };
    if ok.is_ok() {
        THREADS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Thread(h));
    }
    START.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("andruna-xlate-profile".into())
            .spawn(sampler);
    });
}

fn exe_range() -> (u64, u64) {
    let mut mi = MODULEINFO::default();
    // SAFETY: queries this executable's module information.
    unsafe {
        let m = GetModuleHandleW(None).unwrap_or_default();
        let _ = GetModuleInformation(
            GetCurrentProcess(),
            m,
            &mut mi,
            core::mem::size_of::<MODULEINFO>() as u32,
        );
    }
    let b = mi.lpBaseOfDll as u64;
    (b, b + u64::from(mi.SizeOfImage))
}

#[repr(C, align(16))]
struct AlignedContext(CONTEXT);

fn sampler() {
    let (exe_start, exe_end) = exe_range();
    loop {
        std::thread::sleep(std::time::Duration::from_millis(1));
        let threads: Vec<HANDLE> = THREADS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|t| t.0)
            .collect();
        for t in threads {
            let mut ctx = AlignedContext(CONTEXT {
                // CONTEXT_CONTROL (AMD64).
                ContextFlags: CONTEXT_FLAGS(0x0010_0001),
                ..Default::default()
            });
            // SAFETY: a valid thread handle; the thread is resumed right
            // after its context is read.
            let rip = unsafe {
                if SuspendThread(t) == u32::MAX {
                    continue;
                }
                let r = GetThreadContext(t, &mut ctx.0).map(|_| ctx.0.Rip);
                ResumeThread(t);
                r
            };
            let Ok(rip) = rip else { continue };
            let mut s = SAMPLES.lock().unwrap_or_else(|e| e.into_inner());
            let s = s.get_or_insert_with(Samples::default);
            match crate::registry::jit_code_start(rip) {
                Some(start) if rip - start < HELPERS => s.helpers += 1,
                Some(start) => {
                    s.blocks += 1;
                    *s.hot.entry(rip - start).or_default() += 1;
                }
                None if (exe_start..exe_end).contains(&rip) => {
                    s.exe += 1;
                    *s.hot_exe.entry(rip - exe_start).or_default() += 1;
                }
                None => s.other += 1,
            }
        }
    }
}

/// Prints the report (at exit).
pub fn report() {
    if !enabled() {
        return;
    }
    let s = SAMPLES.lock().unwrap_or_else(|e| e.into_inner());
    let Some(s) = s.as_ref() else { return };
    let total = (s.helpers + s.blocks + s.exe + s.other).max(1);
    let pct = |n: u64| n as f64 * 100.0 / total as f64;
    eprintln!(
        "[andruna-xlate] profile: {total} samples: translated blocks {:.1}%, JIT helpers (dispatcher) {:.1}%, this executable {:.1}%, elsewhere {:.1}%; {} JIT runs, {} host calls, {} emulated instructions",
        pct(s.blocks),
        pct(s.helpers),
        pct(s.exe),
        pct(s.other),
        RUNS.load(Ordering::Relaxed),
        HOST_CALLS.load(Ordering::Relaxed),
        EMULATED.load(Ordering::Relaxed)
    );
    let mut hot: Vec<_> = s.hot.iter().collect();
    hot.sort_by(|a, b| b.1.cmp(a.1));
    for (off, n) in hot.iter().take(12) {
        eprintln!("[andruna-xlate]   jit+{off:#x}: {:.1}%", pct(**n));
    }
    let mut hot_exe: Vec<_> = s.hot_exe.iter().collect();
    hot_exe.sort_by(|a, b| b.1.cmp(a.1));
    for (off, n) in hot_exe.iter().take(25) {
        eprintln!("[andruna-xlate]   exe+{off:#x}: {:.1}%", pct(**n));
    }
    // ANDRUNA_XLATE_PROFILE_DUMP=1: the first JIT's translated blocks, on
    // stdout, with their addresses (match them with the hot offsets above
    // and the JIT start printed here).
    if std::env::var("ANDRUNA_XLATE_PROFILE_DUMP").is_ok_and(|v| v == "1")
        && let Some((jit, start)) = crate::registry::first_jit()
    {
        println!("---- JIT code starts at {start:#x}");
        // SAFETY: a live JIT, dumped at exit while no guest code runs on it.
        unsafe { crate::ffi::xl_jit_dump_all(jit) };
    }
}
