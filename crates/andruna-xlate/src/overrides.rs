//! Host functions whose arm64 and x86_64 interfaces differ, called from
//! guest code. Calls to these host functions (by address: direct imports
//! and function pointers alike) run an override that converts.
//!
//! The generic mapping (cpu.rs) is right for every function whose
//! arguments are integers, pointers and floating-point values (up to six
//! integer and eight vector arguments, more on the stack as long as they
//! are 8-byte words) and whose pointed-to data has the same layout on both
//! architectures, which holds for almost all of bionic. The differences are:
//!
//! - `setjmp` family: saves guest registers, not host ones.
//! - `getauxval`: `AT_HWCAP`/`AT_HWCAP2` describe the guest CPU.
//! - `struct stat`: different layouts.
//! - `O_DIRECTORY`, `O_NOFOLLOW`, `O_DIRECT`, `O_LARGEFILE`: different values.
//! - `struct epoll_event`: packed (12 bytes) on x86_64, 16 bytes on arm64.
//! - `sigaction`, `signal`: guest handlers (signal.rs).
//! - `syscall`: different system call numbers (syscall.rs).
//! - `mmap`, `mprotect`, `munmap`, `mremap`, `madvise`: code the guest
//!   makes executable becomes guest code, never host-executable memory
//!   (memory.rs).
//! - `pthread_getattr_np` of the calling thread: guest code runs on the
//!   guest stack, not on the host thread's stack.
//! - `va_list` functions (`vsnprintf` family): different `va_list`
//!   (vararg.rs).

use std::collections::HashMap;
use std::sync::RwLock;

use crate::cpu::{Cpu, GuestRet};
use crate::ffi::XlCallRegs;
use crate::intrinsics::{Handler, ret};
use crate::registry;

/// Overrides by host symbol name.
const BY_NAME: &[(&str, Handler)] = &[
    ("setjmp", setjmp),
    ("_setjmp", setjmp_nomask),
    ("sigsetjmp", sigsetjmp),
    ("longjmp", longjmp),
    ("_longjmp", longjmp),
    ("siglongjmp", longjmp),
    ("getauxval", getauxval),
    ("pthread_getattr_np", pthread_getattr_np),
    ("stat", stat_at1),
    ("stat64", stat_at1),
    ("lstat", stat_at1),
    ("lstat64", stat_at1),
    ("fstat", stat_at1),
    ("fstat64", stat_at1),
    ("fstatat", stat_at2),
    ("fstatat64", stat_at2),
    ("open", open_flags1),
    ("open64", open_flags1),
    ("__open_2", open_flags1),
    ("openat", open_flags2),
    ("openat64", open_flags2),
    ("__openat_2", open_flags2),
    ("fcntl", fcntl),
    ("fcntl64", fcntl),
    ("mmap", mmap),
    ("mmap64", mmap),
    ("mprotect", mprotect),
    ("pkey_mprotect", mprotect),
    ("munmap", munmap),
    ("mremap", mremap),
    ("madvise", madvise),
    ("epoll_ctl", epoll_ctl),
    ("epoll_wait", epoll_wait),
    ("epoll_pwait", epoll_wait),
    ("epoll_pwait64", epoll_wait),
    ("sigaction", crate::signal::sigaction_override),
    ("sigaction64", crate::signal::sigaction_override),
    ("signal", crate::signal::signal_override),
    ("bsd_signal", crate::signal::signal_override),
    ("syscall", crate::syscall::syscall_override),
    ("dlsym", dlsym),
    ("dlvsym", dlvsym),
    ("vsnprintf", crate::vararg::vsnprintf),
    ("vsprintf", crate::vararg::vsprintf),
    ("vfprintf", crate::vararg::vfprintf),
    ("vprintf", crate::vararg::vprintf),
    ("vdprintf", crate::vararg::vdprintf),
    ("vasprintf", crate::vararg::vasprintf),
    ("__vsnprintf_chk", crate::vararg::vsnprintf_chk),
    ("__vsprintf_chk", crate::vararg::vsprintf_chk),
    ("__android_log_vprint", crate::vararg::android_log_vprint),
    ("printf", crate::vararg::printf),
    ("fprintf", crate::vararg::fprintf),
    ("sprintf", crate::vararg::sprintf),
    ("snprintf", crate::vararg::snprintf),
    ("dprintf", crate::vararg::dprintf),
    ("asprintf", crate::vararg::asprintf),
    ("syslog", crate::vararg::syslog),
    ("__snprintf_chk", crate::vararg::snprintf_chk),
    ("__sprintf_chk", crate::vararg::sprintf_chk),
    ("__android_log_print", crate::vararg::android_log_print),
];

/// Overrides of functions outside the global scope, by library: the loader
/// passes their addresses when it loads the library
/// ([`crate::library_symbol_names`]).
const BY_LIBRARY: &[(&str, &str, Handler)] = &[(
    "libmediandk.so",
    "AMediaCodec_setAsyncNotifyCallback",
    media_codec_callback,
)];

/// The symbols of library `soname` the translator overrides.
pub fn library_names(soname: &str) -> Vec<&'static str> {
    BY_LIBRARY
        .iter()
        .filter(|e| e.0 == soname)
        .map(|e| e.1)
        .collect()
}

/// The arguments (bit n: argument n) that are callbacks, of the functions
/// of the libraries in [`ADDRESSES`] that take one and are not overridden: a
/// guest function given there becomes an entry stub. A function missing here
/// still works, through the execute fault, which costs more per call.
const CALLBACKS: &[(&str, u8)] = &[
    ("__cxa_atexit", 0b00001),
    ("__cxa_thread_atexit_impl", 0b00001),
    ("__pthread_cleanup_push", 0b00010),
    ("__register_atfork", 0b00111),
    ("__system_property_foreach", 0b00001),
    ("__system_property_read_callback", 0b00010),
    ("at_quick_exit", 0b00001),
    ("atexit", 0b00001),
    ("bsearch", 0b10000),
    ("call_once", 0b00010),
    ("clone", 0b00001),
    ("dl_iterate_phdr", 0b00001),
    // The loader answers it itself, outside libdl.so.
    ("dladdr", 0b00000),
    ("fts_open", 0b00100),
    ("ftw", 0b00010),
    ("ftw64", 0b00010),
    ("funopen", 0b11110),
    ("funopen64", 0b11110),
    ("glob", 0b00100),
    ("lfind", 0b10000),
    ("lsearch", 0b10000),
    ("nftw", 0b00010),
    ("nftw64", 0b00010),
    ("pthread_atfork", 0b00111),
    ("pthread_create", 0b00100),
    ("pthread_key_create", 0b00010),
    ("pthread_once", 0b00010),
    ("qsort", 0b01000),
    ("qsort_r", 0b01000),
    ("scandir", 0b01100),
    ("scandir64", 0b01100),
    ("scandirat", 0b11000),
    ("scandirat64", 0b11000),
    ("sigset", 0b00010),
    ("tdelete", 0b00100),
    ("tdestroy", 0b00010),
    ("tfind", 0b00100),
    ("thrd_create", 0b00010),
    ("tsearch", 0b00100),
    ("tss_create", 0b00010),
    ("twalk", 0b00010),
];

/// The libraries whose other functions take an address for what is there:
/// `memcpy`, `write` or `crc32` of a library's own code (one that decrypts
/// or checks itself, report #132), a JNI `jlong`. An entry stub in place of
/// such an address is other bytes.
const ADDRESSES: &[&str] = &[
    "libc.so",
    "libz.so",
    "libdl.so",
    "libm.so",
    "libart.so",
    "libartbase.so",
    "libartpalette.so",
    "libdexfile.so",
    "libprofile.so",
];

/// Where the libraries of [`ADDRESSES`] are, (start, end).
static ADDRESS_RANGES: RwLock<Vec<(u64, u64)>> = RwLock::new(Vec::new());

/// The addresses of [`CALLBACKS`] with their arguments.
static CALLBACK_ARGUMENTS: RwLock<Vec<(u64, u8)>> = RwLock::new(Vec::new());

/// The loader linked the host library `soname` at `[start, end)`.
pub fn host_library(soname: &str, start: u64, end: u64) {
    if ADDRESSES.contains(&soname) {
        let mut r = ADDRESS_RANGES.write().unwrap_or_else(|e| e.into_inner());
        if !r.contains(&(start, end)) {
            r.push((start, end));
        }
    }
}

/// The arguments (bit n: argument n) in which host function `f` gets an
/// entry stub for a guest function's address; in the others it gets the
/// address itself. The same for each call of `f`: a library finds a
/// callback it was given before by its address.
pub fn stub_arguments(f: u64) -> u8 {
    let known = CALLBACK_ARGUMENTS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|e| e.0 == f)
        .map(|e| e.1);
    known.unwrap_or_else(|| {
        let ranges = ADDRESS_RANGES.read().unwrap_or_else(|e| e.into_inner());
        if ranges.iter().any(|r| (r.0..r.1).contains(&f)) {
            0
        } else {
            0xff
        }
    })
}

/// Host functions the translator calls itself.
const CALLED: &[&str] = &[
    "dladdr",
    "__loader_dlsym",
    "__loader_dlvsym",
    "sigprocmask",
    "__tls_get_addr",
    "__errno",
    "raise",
    "pthread_self",
    "vsyslog",
];

/// Every host symbol the loader should resolve for the translator.
pub fn needed_names() -> Vec<&'static str> {
    BY_NAME
        .iter()
        .map(|e| e.0)
        .chain(CALLED.iter().copied())
        .chain(CALLBACKS.iter().map(|e| e.0))
        .collect()
}

type Table = HashMap<u64, (Handler, &'static str)>;

static TABLE: RwLock<Option<Table>> = RwLock::new(None);

/// Rebuilds the table from the host symbols the loader resolved.
pub fn rebuild() {
    registry::HOST_GENERATION.fetch_add(1, std::sync::atomic::Ordering::Release);
    let callbacks = CALLBACKS
        .iter()
        .filter_map(|e| registry::host_symbol(e.0).map(|a| (a, e.1)))
        .collect();
    *CALLBACK_ARGUMENTS
        .write()
        .unwrap_or_else(|e| e.into_inner()) = callbacks;
    let mut t = HashMap::new();
    for (name, h) in BY_NAME
        .iter()
        .copied()
        .chain(BY_LIBRARY.iter().map(|e| (e.1, e.2)))
    {
        if let Some(a) = registry::host_symbol(name) {
            t.insert(a, (h, name));
        }
    }
    *TABLE.write().unwrap_or_else(|e| e.into_inner()) = Some(t);
}

pub fn lookup(f: u64) -> Option<(Handler, &'static str)> {
    TABLE
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()?
        .get(&f)
        .copied()
}

/// The real host function `name`.
pub fn host(name: &str) -> u64 {
    registry::host_symbol(name)
        .unwrap_or_else(|| panic!("andruna-xlate: host symbol {name} missing"))
}

/// Calls host `name` with the guest call registers `c` (generic mapping).
fn forward(cpu: &mut Cpu, name: &str, c: &XlCallRegs) -> GuestRet {
    cpu.call_host_with(host(name), c)
}

fn forward_ret(cpu: &mut Cpu, name: &str, c: &XlCallRegs) {
    let r = forward(cpu, name, c);
    cpu.set_return(&r, c.lr);
}

// ---- dlsym: the guest caller ----------------------------------------------
//
// bionic's `dlsym` passes its own return address as the caller, which for
// a guest call is the translator's host-call trampoline. The loader needs
// the guest caller (namespaces, RTLD_NEXT, and raw guest addresses instead
// of entry stubs for guest callers).

fn dlsym(cpu: &mut Cpu, c: &XlCallRegs) {
    let r = crate::cpu::call_host_ints(host("__loader_dlsym"), &[c.x[0], c.x[1], c.lr]);
    ret(cpu, c, r);
}

fn dlvsym(cpu: &mut Cpu, c: &XlCallRegs) {
    let r = crate::cpu::call_host_ints(host("__loader_dlvsym"), &[c.x[0], c.x[1], c.x[2], c.lr]);
    ret(cpu, c, r);
}

// ---- AMediaCodec_setAsyncNotifyCallback ------------------------------------

/// `AMediaCodec_setAsyncNotifyCallback(codec, callbacks, userdata)` takes a
/// structure of four function pointers by value. Over 16 bytes, AAPCS64
/// passes its address (x1, and `userdata` in x2); the System V ABI passes
/// its bytes on the stack (and `userdata` in the second register).
fn media_codec_callback(cpu: &mut Cpu, c: &XlCallRegs) {
    let mut fns = [0u64; 4];
    // SAFETY: the guest passes its copy of the structure, four pointers.
    unsafe { core::ptr::copy_nonoverlapping(c.x[1] as *const u64, fns.as_mut_ptr(), fns.len()) };
    let [input, output, format, error] = fns.map(crate::stubs::entry_stub);
    let r = crate::cpu::call_host_ints(
        host("AMediaCodec_setAsyncNotifyCallback"),
        &[c.x[0], c.x[2], 0, 0, 0, 0, input, output, format, error],
    );
    ret(cpu, c, r);
}

// ---- setjmp / longjmp ------------------------------------------------------
//
// The guest's jmp_buf (32 words) holds: [0] a tag, [1] the mask flag,
// [2] the signal mask, [3..15] x19-x30, [15] sp, [16..24] d8-d15.

const JB_TAG: u64 = 0x5441_4c58_4a4d_5042;

fn save_jmp(cpu: &mut Cpu, c: &XlCallRegs, env: u64, savemask: bool) {
    let s = cpu.state();
    let mut w = [0u64; 24];
    w[0] = JB_TAG;
    w[1] = u64::from(savemask);
    if savemask && let Some(f) = registry::host_symbol("sigprocmask") {
        let mut m = 0u64;
        crate::cpu::call_host_ints(f, &[0, 0, &mut m as *mut u64 as u64]);
        w[2] = m;
    }
    w[3..15].copy_from_slice(&s.x[19..31]);
    w[14] = c.lr;
    w[15] = c.sp;
    for i in 0..8 {
        w[16 + i] = s.v[2 * (8 + i)];
    }
    // SAFETY: the guest passes a jmp_buf (32 words).
    unsafe { core::ptr::copy_nonoverlapping(w.as_ptr(), env as *mut u64, w.len()) };
    ret(cpu, c, 0);
}

fn setjmp(cpu: &mut Cpu, c: &XlCallRegs) {
    save_jmp(cpu, c, c.x[0], true);
}

fn setjmp_nomask(cpu: &mut Cpu, c: &XlCallRegs) {
    save_jmp(cpu, c, c.x[0], false);
}

fn sigsetjmp(cpu: &mut Cpu, c: &XlCallRegs) {
    save_jmp(cpu, c, c.x[0], c.x[1] != 0);
}

fn longjmp(cpu: &mut Cpu, c: &XlCallRegs) {
    let mut w = [0u64; 24];
    // SAFETY: the guest passes a jmp_buf written by setjmp.
    unsafe { core::ptr::copy_nonoverlapping(c.x[0] as *const u64, w.as_mut_ptr(), w.len()) };
    if w[0] != JB_TAG {
        eprintln!("[andruna-xlate] longjmp with a jmp_buf not from setjmp");
        std::process::abort();
    }
    crate::signal::left_nested_handler(cpu, w[15]);
    if w[1] != 0
        && let Some(f) = registry::host_symbol("sigprocmask")
    {
        crate::cpu::call_host_ints(f, &[2, &w[2] as *const u64 as u64, 0]);
    }
    let mut s = cpu.state();
    s.x[19..31].copy_from_slice(&w[3..15]);
    s.sp = w[15];
    for i in 0..8 {
        s.v[2 * (8 + i)] = w[16 + i];
        s.v[2 * (8 + i) + 1] = 0;
    }
    s.x[0] = if c.x[1] as u32 == 0 {
        1
    } else {
        u64::from(c.x[1] as u32)
    };
    s.pc = w[14];
    cpu.set_state(&s);
}

// ---- getauxval -------------------------------------------------------------

use crate::{HWCAP, HWCAP2};

fn getauxval(cpu: &mut Cpu, c: &XlCallRegs) {
    match c.x[0] {
        16 => ret(cpu, c, HWCAP),
        26 => ret(cpu, c, HWCAP2),
        _ => forward_ret(cpu, "getauxval", c),
    }
}

// ---- pthread_getattr_np ----------------------------------------------------

/// Offsets in bionic's `pthread_attr_t` (the same on arm64 and x86_64).
const ATTR_STACK_BASE: u64 = 8;
const ATTR_STACK_SIZE: u64 = 16;
const ATTR_GUARD_SIZE: u64 = 24;

/// For the calling thread, the stack of the guest code: runtimes that
/// compare their stack pointer with the thread's stack bounds (stack
/// overflow checks) see the guest stack they run on. Other threads keep
/// the host answer.
fn pthread_getattr_np(cpu: &mut Cpu, c: &XlCallRegs) {
    let r = forward(cpu, "pthread_getattr_np", c);
    let attr = c.x[1];
    let me = crate::cpu::call_host_ints(host("pthread_self"), &[]);
    if r.x0 as u32 == 0 && c.x[0] == me && attr != 0 {
        let (lo, size) = cpu.guest_stack();
        // SAFETY: `attr` is the caller's pthread_attr_t, just filled by
        // the host function; the fields are 8-byte aligned words.
        unsafe {
            ((attr + ATTR_STACK_BASE) as *mut u64).write(lo);
            ((attr + ATTR_STACK_SIZE) as *mut u64).write(size);
            ((attr + ATTR_GUARD_SIZE) as *mut u64).write(crate::cpu::GUARD);
        }
    }
    cpu.set_return(&r, c.lr);
}

// ---- struct stat -----------------------------------------------------------

pub(crate) fn convert_stat(x: &[u8; 144], a: &mut [u8; 128]) {
    let g64 = |o: usize| u64::from_ne_bytes(x[o..o + 8].try_into().expect("8"));
    let g32 = |o: usize| u32::from_ne_bytes(x[o..o + 4].try_into().expect("4"));
    *a = [0; 128];
    let mut p64 = |o: usize, v: u64| a[o..o + 8].copy_from_slice(&v.to_ne_bytes());
    p64(0, g64(0)); // st_dev
    p64(8, g64(8)); // st_ino
    p64(32, g64(40)); // st_rdev
    p64(48, g64(48)); // st_size
    p64(64, g64(64)); // st_blocks
    for t in 0..3 {
        p64(72 + 16 * t, g64(72 + 16 * t));
        p64(80 + 16 * t, g64(80 + 16 * t));
    }
    let mut p32 = |o: usize, v: u32| a[o..o + 4].copy_from_slice(&v.to_ne_bytes());
    p32(16, g32(24)); // st_mode
    p32(20, g64(16) as u32); // st_nlink
    p32(24, g32(28)); // st_uid
    p32(28, g32(32)); // st_gid
    p32(56, g64(56) as u32); // st_blksize
}

fn stat_common(cpu: &mut Cpu, c: &XlCallRegs, arg: usize, name: &str) {
    let mut host = [0u8; 144];
    let mut cc = *c;
    let guest_buf = c.x[arg];
    cc.x[arg] = host.as_mut_ptr() as u64;
    let name = registry_name(c, name);
    let r = forward(cpu, &name, &cc);
    if r.x0 as i32 == 0 && guest_buf != 0 {
        let mut a = [0u8; 128];
        convert_stat(&host, &mut a);
        // SAFETY: the guest passes a struct stat (128 bytes on arm64).
        unsafe { core::ptr::copy_nonoverlapping(a.as_ptr(), guest_buf as *mut u8, 128) };
    }
    cpu.set_return(&r, c.lr);
}

/// The host name of the function being called (the override may be
/// shared by several names).
fn registry_name(c: &XlCallRegs, fallback: &str) -> String {
    let _ = c;
    CURRENT.with(|n| n.get()).unwrap_or(fallback).to_string()
}

thread_local! {
    static CURRENT: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
}

/// Runs the override for host address `f`, recording its name.
pub fn run_handler(cpu: &mut Cpu, h: Handler, name: &'static str, c: &XlCallRegs) {
    let prev = CURRENT.with(|n| n.replace(Some(name)));
    h(cpu, c);
    CURRENT.with(|n| n.set(prev));
}

fn stat_at1(cpu: &mut Cpu, c: &XlCallRegs) {
    stat_common(cpu, c, 1, "fstat");
}

fn stat_at2(cpu: &mut Cpu, c: &XlCallRegs) {
    stat_common(cpu, c, 2, "fstatat");
}

// ---- open flags ------------------------------------------------------------

const ARM_DIRECTORY: u64 = 0o40000;
const ARM_NOFOLLOW: u64 = 0o100000;
const ARM_DIRECT: u64 = 0o200000;
const ARM_LARGEFILE: u64 = 0o400000;
const X64_DIRECT: u64 = 0o40000;
const X64_LARGEFILE: u64 = 0o100000;
const X64_DIRECTORY: u64 = 0o200000;
const X64_NOFOLLOW: u64 = 0o400000;
const SWAPPED: u64 = 0o740000;

pub fn flags_to_host(f: u64) -> u64 {
    let mut r = f & !SWAPPED;
    for (a, x) in [
        (ARM_DIRECTORY, X64_DIRECTORY),
        (ARM_NOFOLLOW, X64_NOFOLLOW),
        (ARM_DIRECT, X64_DIRECT),
        (ARM_LARGEFILE, X64_LARGEFILE),
    ] {
        if f & a != 0 {
            r |= x;
        }
    }
    r
}

pub fn flags_to_guest(f: u64) -> u64 {
    let mut r = f & !SWAPPED;
    for (a, x) in [
        (ARM_DIRECTORY, X64_DIRECTORY),
        (ARM_NOFOLLOW, X64_NOFOLLOW),
        (ARM_DIRECT, X64_DIRECT),
        (ARM_LARGEFILE, X64_LARGEFILE),
    ] {
        if f & x != 0 {
            r |= a;
        }
    }
    r
}

fn open_common(cpu: &mut Cpu, c: &XlCallRegs, arg: usize, fallback: &str) {
    let mut cc = *c;
    cc.x[arg] = flags_to_host(c.x[arg] & 0xffff_ffff);
    let name = registry_name(c, fallback);
    let r = forward(cpu, &name, &cc);
    cpu.set_return(&r, c.lr);
}

fn open_flags1(cpu: &mut Cpu, c: &XlCallRegs) {
    open_common(cpu, c, 1, "open");
}

fn open_flags2(cpu: &mut Cpu, c: &XlCallRegs) {
    open_common(cpu, c, 2, "openat");
}

fn fcntl(cpu: &mut Cpu, c: &XlCallRegs) {
    const F_GETFL: u64 = 3;
    const F_SETFL: u64 = 4;
    let mut cc = *c;
    if c.x[1] == F_SETFL {
        cc.x[2] = flags_to_host(c.x[2]);
    }
    let mut r = forward(cpu, "fcntl", &cc);
    if c.x[1] == F_GETFL && (r.x0 as i32) >= 0 {
        r.x0 = flags_to_guest(r.x0 & 0xffff_ffff);
    }
    cpu.set_return(&r, c.lr);
}

// ---- memory: code made executable at run time (memory.rs) ------------------

/// `MAP_FAILED`.
const MAP_FAILED: u64 = u64::MAX;

fn mmap(cpu: &mut Cpu, c: &XlCallRegs) {
    let mut cc = *c;
    cc.x[2] = crate::memory::host_prot(c.x[2]);
    let name = registry_name(c, "mmap");
    let r = forward(cpu, &name, &cc);
    if r.x0 != MAP_FAILED {
        crate::memory::mapped(r.x0, c.x[1], c.x[2], c.x[3]);
    }
    cpu.set_return(&r, c.lr);
}

/// `mprotect(addr, len, prot)` and `pkey_mprotect(addr, len, prot, pkey)`:
/// one host call per run of pages that hold x64 code or not
/// (`memory::protect_pieces`), until one fails.
fn mprotect(cpu: &mut Cpu, c: &XlCallRegs) {
    let name = registry_name(c, "mprotect");
    let pieces = crate::memory::protect_pieces(c.x[0], c.x[1]);
    let mut done = 0;
    let mut last = None;
    for p in &pieces {
        let mut cc = *c;
        cc.x[0] = p.addr;
        cc.x[1] = p.len;
        cc.x[2] = p.host_prot(c.x[2]);
        let r = forward(cpu, &name, &cc);
        let failed = r.x0 as i32 != 0;
        last = Some(r);
        if failed {
            break;
        }
        done += 1;
    }
    crate::memory::protected_pieces(&pieces[..done], c.x[2]);
    let Some(r) = last else {
        // protect_pieces always gives at least one piece.
        return forward_ret(cpu, &name, c);
    };
    cpu.set_return(&r, c.lr);
}

fn munmap(cpu: &mut Cpu, c: &XlCallRegs) {
    let r = forward(cpu, "munmap", c);
    if r.x0 as i32 == 0 {
        crate::memory::unmapped(c.x[0], c.x[1]);
    }
    cpu.set_return(&r, c.lr);
}

fn mremap(cpu: &mut Cpu, c: &XlCallRegs) {
    let code = crate::memory::was_code(c.x[0], c.x[1]);
    let r = forward(cpu, "mremap", c);
    if r.x0 != MAP_FAILED {
        crate::memory::remapped(c.x[0], c.x[1], r.x0, c.x[2], code);
    }
    cpu.set_return(&r, c.lr);
}

fn madvise(cpu: &mut Cpu, c: &XlCallRegs) {
    let r = forward(cpu, "madvise", c);
    if r.x0 as i32 == 0 {
        crate::memory::advised(c.x[0], c.x[1], c.x[2]);
    }
    cpu.set_return(&r, c.lr);
}

// ---- epoll -----------------------------------------------------------------

fn epoll_ctl(cpu: &mut Cpu, c: &XlCallRegs) {
    let mut cc = *c;
    let mut packed = [0u8; 12];
    if c.x[3] != 0 {
        // SAFETY: the guest passes a struct epoll_event (16 bytes).
        let g = unsafe { (c.x[3] as *const [u8; 16]).read_unaligned() };
        packed[..4].copy_from_slice(&g[..4]);
        packed[4..].copy_from_slice(&g[8..16]);
        cc.x[3] = packed.as_ptr() as u64;
    }
    forward_ret(cpu, "epoll_ctl", &cc);
}

fn epoll_wait(cpu: &mut Cpu, c: &XlCallRegs) {
    let max = (c.x[2] as i32).clamp(0, 1 << 16) as usize;
    let mut host = vec![0u8; max * 12 + 12];
    let mut cc = *c;
    let guest = c.x[1];
    cc.x[1] = host.as_mut_ptr() as u64;
    let name = registry_name(c, "epoll_wait");
    let r = forward(cpu, &name, &cc);
    let n = r.x0 as i32;
    for i in 0..n.max(0) as usize {
        let mut g = [0u8; 16];
        g[..4].copy_from_slice(&host[i * 12..i * 12 + 4]);
        g[8..16].copy_from_slice(&host[i * 12 + 4..i * 12 + 12]);
        // SAFETY: the guest passes room for `max` events; i < n <= max.
        unsafe { ((guest + i as u64 * 16) as *mut [u8; 16]).write_unaligned(g) };
    }
    cpu.set_return(&r, c.lr);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn libc_reads_what_is_at_an_address() {
        // Addresses no other test uses.
        host_library("libc.so", 0x7100_0000, 0x7110_0000);
        host_library("libandroid.so", 0x7200_0000, 0x7210_0000);
        assert_eq!(stub_arguments(0x7100_0000), 0);
        assert_eq!(stub_arguments(0x710f_ffff), 0);
        assert_eq!(stub_arguments(0x7110_0000), 0xff);
        assert_eq!(stub_arguments(0x7200_0040), 0xff, "all may be callbacks");
    }

    #[test]
    fn open_flags_round_trip() {
        let arm = 0o2 | ARM_DIRECTORY | ARM_NOFOLLOW | 0o2000000;
        let x = flags_to_host(arm);
        assert_eq!(x, 0o2 | X64_DIRECTORY | X64_NOFOLLOW | 0o2000000);
        assert_eq!(flags_to_guest(x), arm);
        assert_eq!(
            flags_to_host(ARM_LARGEFILE | ARM_DIRECT),
            X64_LARGEFILE | X64_DIRECT
        );
    }

    #[test]
    fn stat_layout() {
        let mut x = [0u8; 144];
        x[24..28].copy_from_slice(&0o100644u32.to_ne_bytes());
        x[16..24].copy_from_slice(&3u64.to_ne_bytes());
        x[48..56].copy_from_slice(&4096u64.to_ne_bytes());
        x[88..96].copy_from_slice(&77u64.to_ne_bytes());
        let mut a = [0u8; 128];
        convert_stat(&x, &mut a);
        assert_eq!(u32::from_ne_bytes(a[16..20].try_into().unwrap()), 0o100644);
        assert_eq!(u32::from_ne_bytes(a[20..24].try_into().unwrap()), 3);
        assert_eq!(u64::from_ne_bytes(a[48..56].try_into().unwrap()), 4096);
        assert_eq!(u64::from_ne_bytes(a[88..96].try_into().unwrap()), 77);
    }
}
