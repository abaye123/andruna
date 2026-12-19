//! The JIT on hand-encoded arm64 code: arithmetic, floating point, calls
//! into host functions, calls from x64 into guest code (the execute-fault
//! entry), nesting in both directions, exclusive accesses from several
//! threads, loads from the process's memory, code written at run time
//! (`mmap`, `mprotect`, `munmap`, cache maintenance), the emulated LSE
//! atomics and ID registers, and raw system calls.
//!
//! Runs on the gnullvm target (`cargo test -p andruna-xlate --target
//! x86_64-pc-windows-gnullvm`); elsewhere the crate is empty.

#![cfg(all(target_arch = "x86_64", target_env = "gnu"))]

use windows::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};

/// Guest code at a fresh read-write (not executable) page, registered as
/// guest code.
///
/// Installs the translator's exception handler first, as the loader does
/// in a real process: guest memory accesses are probes whose faults the
/// handler turns into failed accesses (a plain host call probes x0 for a
/// JNI function table, so `guest_calls_host` reads address 6). A test
/// that ran before any other test had installed it ended on an access
/// violation, depending on the order libtest ran the tests in.
fn guest(words: &[u32]) -> u64 {
    andruna_xlate::install_handler();
    // SAFETY: a fresh private mapping that the test keeps for its life.
    let p = unsafe { VirtualAlloc(None, 4096, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
    assert_ne!(p, 0);
    for (i, w) in words.iter().enumerate() {
        // SAFETY: inside the page above.
        unsafe { ((p + 4 * i as u64) as *mut u32).write(*w) };
    }
    andruna_xlate::register_code(p, p + 4096, "test");
    p
}

const RET: u32 = 0xd65f03c0;

fn call(f: u64, args: &[u64]) -> u64 {
    let mut x = [0u64; 8];
    x[..args.len()].copy_from_slice(args);
    andruna_xlate::call(f, &x, &[[0; 2]; 8]).x0
}

#[test]
fn integer_and_float() {
    let add = guest(&[0x8b010000, RET]);
    assert_eq!(call(add, &[3, 4]), 7);
    let fadd = guest(&[0x1e612800, RET]);
    let mut v = [[0u64; 2]; 8];
    v[0][0] = 1.5f64.to_bits();
    v[1][0] = 2.25f64.to_bits();
    let r = andruna_xlate::call(fadd, &[0; 8], &v);
    assert_eq!(f64::from_bits(r.v0[0]), 3.75);
}

extern "sysv64" fn host_mul(a: u64, b: u64, f: u64) -> u64 {
    a * b + f
}

/// x0 * x1 through a host function whose address is in x2.
fn guest_calls_x2() -> u64 {
    guest(&[0xa9bf7bfd, 0x910003fd, 0xd63f0040, 0xa8c17bfd, RET])
}

#[test]
fn guest_calls_host() {
    let g = guest_calls_x2();
    assert_eq!(
        call(g, &[6, 7, host_mul as usize as u64]),
        42 + host_mul as usize as u64
    );
}

#[test]
fn host_calls_guest_through_the_execute_fault() {
    andruna_xlate::install_handler();
    let add = guest(&[0x8b010000, RET]);
    // SAFETY: guest code with the System V convention, entered through the
    // translator's exception hook.
    let f: extern "sysv64" fn(u64, u64) -> u64 = unsafe { core::mem::transmute(add as usize) };
    assert_eq!(f(40, 2), 42);
    assert_eq!(f(u64::MAX, 1), 0);
}

static mut INNER: u64 = 0;

/// Host function that calls guest code (`INNER`) as a function pointer.
extern "sysv64" fn host_calls_back(a: u64, b: u64, _f: u64) -> u64 {
    // SAFETY: a guest function, entered through the exception hook.
    let g: extern "sysv64" fn(u64, u64) -> u64 = unsafe { core::mem::transmute(INNER as usize) };
    g(a, b) + 1000
}

#[test]
fn nested_calls_both_ways() {
    andruna_xlate::install_handler();
    let add = guest(&[0x8b010000, RET]);
    // SAFETY: written before any reader runs.
    unsafe { INNER = add };
    let outer = guest_calls_x2();
    assert_eq!(call(outer, &[5, 6, host_calls_back as usize as u64]), 1011);
    // Called from x64 too: x64 -> guest -> host -> guest.
    // SAFETY: as above.
    let f: extern "sysv64" fn(u64, u64, u64) -> u64 =
        unsafe { core::mem::transmute(outer as usize) };
    assert_eq!(f(1, 2, host_calls_back as usize as u64), 1003);
}

#[test]
fn exclusive_increments_from_threads() {
    // x0 = counter address, x1 = iterations: ldaxr/stlxr loop.
    let inc = guest(&[
        0xc85ffc02, 0x91000442, 0xc803fc02, 0x35ffffa3, 0xf1000421, 0x54ffff61, RET,
    ]);
    let counter = Box::leak(Box::new(0u64)) as *mut u64 as u64;
    let threads: Vec<_> = (0..4)
        .map(|_| std::thread::spawn(move || call(inc, &[counter, 100_000])))
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    // SAFETY: the threads have finished.
    assert_eq!(unsafe { *(counter as *const u64) }, 400_000);
}

#[test]
fn loads_from_process_memory() {
    let ld = guest(&[0xf9400000, RET]);
    let v = Box::new(0x1122_3344_5566_7788u64);
    assert_eq!(call(ld, &[&*v as *const u64 as u64]), 0x1122_3344_5566_7788);
}

#[test]
fn entry_stub_calls_guest_code_without_the_fault() {
    let add = guest(&[0x8b010000, RET]);
    let stub = andruna_xlate::entry_stub(add);
    assert_ne!(stub, add);
    assert_eq!(andruna_xlate::entry_stub(add), stub, "one stub per target");
    // SAFETY: an entry stub with the System V convention.
    let f: extern "sysv64" fn(u64, u64) -> u64 = unsafe { core::mem::transmute(stub as usize) };
    assert_eq!(f(40, 2), 42);
}

static mut CALLBACK_SEEN: u64 = 0;

/// Receives a guest function as its first argument and calls it.
extern "sysv64" fn host_calls_its_argument(cb: u64, a: u64) -> u64 {
    // SAFETY: written before any reader runs (one test uses it).
    unsafe { CALLBACK_SEEN = cb };
    // SAFETY: a guest function (or its entry stub), System V convention.
    let f: extern "sysv64" fn(u64, u64) -> u64 = unsafe { core::mem::transmute(cb as usize) };
    f(a, 5)
}

#[test]
fn guest_functions_passed_to_the_host_become_entry_stubs() {
    andruna_xlate::install_handler();
    let add = guest(&[0x8b010000, RET]);
    andruna_xlate::register_functions(&[add]);
    let g = guest_calls_x2();
    let r = call(g, &[add, 37, host_calls_its_argument as usize as u64]);
    assert_eq!(r, 42);
    // SAFETY: written by the host function above, on this thread.
    let seen = unsafe { CALLBACK_SEEN };
    assert_eq!(
        seen,
        andruna_xlate::entry_stub(add),
        "the host got the stub"
    );
}

// ---- AT_HWCAP: every reported feature runs ----------------------------

/// Runs one instruction (then `ret`) with x0/x1 and v0..v2 set, returning
/// x0 and v0.
fn run1(insn: u32, x: [u64; 2], v: [[u64; 2]; 3]) -> (u64, [u64; 2]) {
    let f = guest(&[insn, RET]);
    let mut xs = [0u64; 8];
    xs[..2].copy_from_slice(&x);
    let mut vs = [[0u64; 2]; 8];
    vs[..3].copy_from_slice(&v);
    let r = andruna_xlate::call(f, &xs, &vs);
    (r.x0, r.v0)
}

/// Carry-less 64 x 64 -> 128 multiplication (PMULL's 1Q form).
fn clmul(a: u64, b: u64) -> u128 {
    (0..64)
        .filter(|i| b >> i & 1 == 1)
        .fold(0u128, |acc, i| acc ^ (u128::from(a) << i))
}

/// The CRC32 instructions' update: bit-reflected, no inversion, over the
/// eight bytes of `data`, least significant first.
fn crc_update(mut crc: u32, data: u64, poly: u32) -> u32 {
    for byte in data.to_le_bytes() {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ poly
            } else {
                crc >> 1
            };
        }
    }
    crc
}

/// SHA256SU0 Vd.4S, Vn.4S as the Arm ARM defines it.
fn sha256su0(d: [u32; 4], n: [u32; 4]) -> [u32; 4] {
    // T = Vn<31:0> : Vd<127:32>, as 32-bit elements from the bottom.
    let t = [d[1], d[2], d[3], n[0]];
    let mut r = [0u32; 4];
    for e in 0..4 {
        let x = t[e];
        r[e] = (x.rotate_right(7) ^ x.rotate_right(18) ^ (x >> 3)).wrapping_add(d[e]);
    }
    r
}

fn lanes32(v: [u64; 2]) -> [u32; 4] {
    [
        v[0] as u32,
        (v[0] >> 32) as u32,
        v[1] as u32,
        (v[1] >> 32) as u32,
    ]
}

fn from_lanes32(l: [u32; 4]) -> [u64; 2] {
    [
        u64::from(l[0]) | u64::from(l[1]) << 32,
        u64::from(l[2]) | u64::from(l[3]) << 32,
    ]
}

/// For each `AT_HWCAP` bit the translator reports, an instruction of that
/// feature runs through the JIT with the result the architecture defines
/// (encodings checked with clang's assembler). A bit reported without a
/// case here fails the test, so the guest is never told of a feature the
/// JIT cannot run (Waze's outline atomics took the LSE path while ATOMICS
/// was reported and ended on SIGILL at LDADD).
#[test]
fn every_reported_hwcap_feature_runs() {
    use andruna_xlate::*;
    let mut tested = 0u64;

    // FP: fadd d0, d0, d1.
    let (_, v) = run1(
        0x1e612800,
        [0; 2],
        [[1.5f64.to_bits(), 0], [2.25f64.to_bits(), 0], [0; 2]],
    );
    assert_eq!(f64::from_bits(v[0]), 3.75);
    tested |= HWCAP_FP;

    // ASIMD: add v0.2d, v0.2d, v1.2d.
    let (_, v) = run1(0x4ee18400, [0; 2], [[1, u64::MAX], [2, 3], [0; 2]]);
    assert_eq!(v, [3, 2]);
    tested |= HWCAP_ASIMD;

    // AES: aese v0.16b, v1.16b = SubBytes(ShiftRows(v0 ^ v1)); a uniform
    // state is unchanged by ShiftRows, and S(0x00 ^ 0x01) = 0x7c.
    let (_, v) = run1(
        0x4e284820,
        [0; 2],
        [[0; 2], [0x0101_0101_0101_0101; 2], [0; 2]],
    );
    assert_eq!(v, [0x7c7c_7c7c_7c7c_7c7c; 2]);
    tested |= HWCAP_AES;

    // PMULL: pmull v0.1q, v0.1d, v1.1d (the 64-bit form the bit names).
    let (a, b) = (0x8000_0000_0000_0003u64, 0x0000_0001_0000_0005u64);
    let (_, v) = run1(0x0ee1e000, [0; 2], [[a, 0], [b, 0], [0; 2]]);
    let want = clmul(a, b);
    assert_eq!(v, [want as u64, (want >> 64) as u64]);
    tested |= HWCAP_PMULL;

    // SHA1: sha1h s0, s1 = ROL(s1, 30).
    let (_, v) = run1(0x5e280820, [0; 2], [[0; 2], [0x1234_5679, 0], [0; 2]]);
    assert_eq!(v, [u64::from(0x1234_5679u32.rotate_left(30)), 0]);
    tested |= HWCAP_SHA1;

    // SHA2: sha256su0 v0.4s, v1.4s.
    let d = [0x0123_4567, 0x89ab_cdef, 0xdead_beef, 0x0bad_f00d];
    let n = [0xcafe_babe, 0x1357_9bdf, 0x2468_ace0, 0xfeed_face];
    let (_, v) = run1(
        0x5e282820,
        [0; 2],
        [from_lanes32(d), from_lanes32(n), [0; 2]],
    );
    assert_eq!(lanes32(v), sha256su0(d, n));
    tested |= HWCAP_SHA2;

    // CRC32: crc32x w0, w0, x1 and crc32cx w0, w0, x1.
    let (crc, data) = (0xffff_ffffu32, 0x0123_4567_89ab_cdefu64);
    let (x, _) = run1(0x9ac14c00, [u64::from(crc), data], [[0; 2]; 3]);
    assert_eq!(x, u64::from(crc_update(crc, data, 0xedb8_8320)));
    let (x, _) = run1(0x9ac15c00, [u64::from(crc), data], [[0; 2]; 3]);
    assert_eq!(x, u64::from(crc_update(crc, data, 0x82f6_3b78)));
    tested |= HWCAP_CRC32;

    // CPUID: mrs x0, ID_AA64ISAR0_EL1 is emulated and tells the same
    // features (AES with PMULL, SHA1, SHA256, CRC32).
    let (x, _) = run1(0xd538_0600, [0; 2], [[0; 2]; 3]);
    assert_eq!(x, 0x1_1120);
    tested |= HWCAP_CPUID;

    assert_eq!(
        HWCAP,
        tested,
        "reported AT_HWCAP bits without an instruction test: {:#x}",
        HWCAP & !tested
    );
    assert_eq!(HWCAP2, 0, "AT_HWCAP2 bits need instruction tests too");
    // Not implemented by the JIT (or only emulated one instruction at a
    // time, ATOMICS), so never reported.
    for bit in [HWCAP_ATOMICS, HWCAP_ASIMDRDM] {
        assert_eq!(HWCAP & bit, 0, "{bit:#x}");
    }
}

/// The C++ code's allocations go through the crate's `operator new`, which
/// tells the size of a failed one before it fails.
#[test]
fn a_failed_cxx_allocation_tells_its_size() {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SIZE: AtomicU64 = AtomicU64::new(0);
    unsafe extern "C" {
        /// `operator new(std::size_t, const std::nothrow_t&)`
        #[link_name = "_ZnwyRKSt9nothrow_t"]
        fn new_nothrow(size: u64, tag: *const u8) -> *mut u8;
    }
    andruna_xlate::set_no_memory_hook(|n| SIZE.store(n, Ordering::SeqCst));
    let huge = 1u64 << 62;
    // SAFETY: the tag is an empty object; the size cannot be allocated.
    let p = unsafe { new_nothrow(huge, &0) };
    assert!(p.is_null());
    assert_eq!(SIZE.load(Ordering::SeqCst), huge);
}

// ---- code written at run time (ADR 0216) -------------------------------

use std::sync::OnceLock;
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};

const PROT_READ: u64 = 1;
const PROT_WRITE: u64 = 2;
const PROT_EXEC: u64 = 4;
const MAP_PRIVATE_ANON: u64 = 0x22;
const MAP_FIXED: u64 = 0x10;

/// Set when the host was ever asked for executable memory, other than for
/// the x64 code of `x64_code_stays_executable_for_the_host`.
static HOST_GOT_EXEC: AtomicU64 = AtomicU64::new(0);

/// The x64 code page of `x64_code_stays_executable_for_the_host`.
static X64_CODE: AtomicU64 = AtomicU64::new(0);

/// The Windows protection for `prot` at `addr` (0: not known yet).
fn win_prot(prot: u64, addr: u64) -> windows::Win32::System::Memory::PAGE_PROTECTION_FLAGS {
    use windows::Win32::System::Memory::*;
    if prot & PROT_EXEC != 0 {
        if addr == 0 || addr != X64_CODE.load(Ordering::SeqCst) {
            HOST_GOT_EXEC.store(1, Ordering::SeqCst);
        }
        return PAGE_EXECUTE_READWRITE;
    }
    match prot & 3 {
        0 => PAGE_NOACCESS,
        1 => PAGE_READONLY,
        _ => PAGE_READWRITE,
    }
}

/// The host's `mmap` in these tests: anonymous memory from Windows (a
/// stand-in for andruna-lx, which the loader binds in a real process).
extern "sysv64" fn host_mmap(
    addr: u64,
    len: u64,
    prot: u64,
    flags: u64,
    _fd: u64,
    _off: u64,
) -> u64 {
    use windows::Win32::System::Memory::*;
    // MAP_FIXED: pages of a range an earlier mapping reserved (host_munmap
    // only decommits, so the range stays the test's).
    let (hint, kind) = if flags & MAP_FIXED != 0 {
        (Some(addr as *const core::ffi::c_void), MEM_COMMIT)
    } else {
        (None, MEM_RESERVE | MEM_COMMIT)
    };
    // SAFETY: a fresh private mapping, or pages of the test's reservation.
    let p = unsafe {
        VirtualAlloc(
            hint,
            len as usize,
            kind,
            win_prot(prot, hint.map_or(0, |h| h as u64)),
        )
    };
    if p.is_null() { u64::MAX } else { p as u64 }
}

extern "sysv64" fn host_mprotect(addr: u64, len: u64, prot: u64) -> i32 {
    use windows::Win32::System::Memory::*;
    let mut old = PAGE_PROTECTION_FLAGS(0);
    // SAFETY: pages of a mapping made by host_mmap.
    match unsafe {
        VirtualProtect(
            addr as *const _,
            len as usize,
            win_prot(prot, addr),
            &mut old,
        )
    } {
        Ok(()) => 0,
        Err(_) => -1,
    }
}

extern "sysv64" fn host_munmap(addr: u64, len: u64) -> i32 {
    use windows::Win32::System::Memory::*;
    // SAFETY: pages of a mapping made by host_mmap.
    match unsafe { VirtualFree(addr as *mut _, len as usize, MEM_DECOMMIT) } {
        Ok(()) => 0,
        Err(_) => -1,
    }
}

thread_local! {
    /// Each thread its own, as in libc: the tests run in parallel.
    static ERRNO: AtomicI32 = const { AtomicI32::new(0) };
    /// The last x86_64 number the host's `syscall()` got on this thread.
    static LAST_NR: AtomicU64 = const { AtomicU64::new(u64::MAX) };
}

extern "sysv64" fn host_errno() -> u64 {
    ERRNO.with(|e| e.as_ptr() as u64)
}

/// The host's `syscall()` in these tests: x86_64 numbers.
extern "sysv64" fn host_syscall(nr: u64, a: u64, b: u64, c: u64, d: u64, e: u64, f: u64) -> i64 {
    LAST_NR.with(|v| v.store(nr, Ordering::SeqCst));
    let fail = |errno: i32| {
        ERRNO.with(|v| v.store(errno, Ordering::SeqCst));
        -1
    };
    match nr {
        9 => match host_mmap(a, b, c, d, e, f) {
            u64::MAX => fail(12),
            p => p as i64,
        },
        10 => i64::from(host_mprotect(a, b, c)),
        11 => i64::from(host_munmap(a, b)),
        // newfstatat: an x86_64 struct stat with st_mode and st_size.
        262 => {
            let buf = c as *mut u8;
            // SAFETY: the translator passes its 144-byte host buffer.
            unsafe {
                (buf.add(24) as *mut u32).write_unaligned(0o100644);
                (buf.add(48) as *mut u64).write_unaligned(12345);
            }
            0
        }
        // getdents64 of a closed descriptor.
        217 => fail(9),
        _ => fail(38),
    }
}

/// Binds the test's host functions as the translator's host symbols.
fn host_memory() {
    andruna_xlate::install_handler();
    andruna_xlate::set_host_symbols(&[
        ("mmap", host_mmap as usize as u64),
        ("mprotect", host_mprotect as usize as u64),
        ("munmap", host_munmap as usize as u64),
        ("syscall", host_syscall as usize as u64),
        ("__errno", host_errno as usize as u64),
    ]);
}

/// Calls host function `f` from guest code with x0-x5 = `args`.
fn host_call_from_guest(f: u64, args: &[u64]) -> u64 {
    static G: OnceLock<u64> = OnceLock::new();
    // mov x8, x7; stp x29, x30, [sp, #-16]!; mov x29, sp; blr x8;
    // ldp x29, x30, [sp], #16; ret
    let g = *G.get_or_init(|| {
        guest(&[
            0xaa0703e8, 0xa9bf7bfd, 0x910003fd, 0xd63f0100, 0xa8c17bfd, RET,
        ])
    });
    let mut x = [0u64; 8];
    x[..args.len()].copy_from_slice(args);
    x[7] = f;
    andruna_xlate::call(g, &x, &[[0; 2]; 8]).x0
}

/// Writes `movz x0, #n; ret` at `p`.
fn write_returns(p: u64, n: u32) {
    // SAFETY: a writable page of the test's mapping.
    unsafe {
        (p as *mut u32).write_volatile(0xd280_0000 | (n << 5));
        ((p + 4) as *mut u32).write_volatile(RET);
    }
}

/// JIT style: code written into anonymous memory, made executable with
/// `mprotect`, run, made writable, rewritten, made executable and run
/// again (the new code runs, not the old translation), called from x64
/// through the execute fault, unmapped, mapped again at the same address
/// with other code, and rewritten in place with `ic ivau`.
#[test]
fn code_written_at_run_time_runs_and_is_retranslated() {
    host_memory();
    let mmap = host_mmap as usize as u64;
    let mprotect = host_mprotect as usize as u64;
    let munmap = host_munmap as usize as u64;
    let len = 8192;
    let rw = PROT_READ | PROT_WRITE;
    let rx = PROT_READ | PROT_EXEC;

    let p = host_call_from_guest(mmap, &[0, len, rw, MAP_PRIVATE_ANON, u64::MAX, 0]);
    assert_ne!(p, u64::MAX);
    assert!(!andruna_xlate::is_guest_code(p));
    write_returns(p, 1);
    assert_eq!(host_call_from_guest(mprotect, &[p, len, rx]), 0);
    assert!(andruna_xlate::is_guest_code(p) && andruna_xlate::is_guest_code(p + len - 1));
    assert_eq!(call(p, &[]), 1);

    // W^X: writable (no longer code), rewritten, executable again.
    assert_eq!(host_call_from_guest(mprotect, &[p, len, rw]), 0);
    assert!(!andruna_xlate::is_guest_code(p));
    write_returns(p, 2);
    assert_eq!(host_call_from_guest(mprotect, &[p, len, rx]), 0);
    assert_eq!(call(p, &[]), 2, "the rewritten code runs");

    // From x64: the page is not executable for the host, so the call
    // faults into the translator.
    // SAFETY: guest code with the System V convention.
    let f: extern "sysv64" fn() -> u64 = unsafe { core::mem::transmute(p as usize) };
    assert_eq!(f(), 2);

    // Unmapped, then other code mapped at the same address.
    assert_eq!(host_call_from_guest(munmap, &[p, len]), 0);
    assert!(!andruna_xlate::is_guest_code(p));
    let rwx = rw | PROT_EXEC;
    let q = host_call_from_guest(
        mmap,
        &[p, len, rwx, MAP_PRIVATE_ANON | MAP_FIXED, u64::MAX, 0],
    );
    assert_eq!(q, p);
    assert!(andruna_xlate::is_guest_code(q));
    write_returns(q, 3);
    // ic ivau, x0; dsb ish; isb; ret: the guest's cache maintenance.
    let flush = guest(&[0xd50b7520, 0xd5033b9f, 0xd5033fdf, RET]);
    call(flush, &[q]);
    assert_eq!(call(q, &[]), 3);

    // Rewritten in place (read-write-execute) with cache maintenance.
    write_returns(q, 4);
    call(flush, &[q]);
    assert_eq!(call(q, &[]), 4, "ic ivau dropped the old translation");

    assert_eq!(
        HOST_GOT_EXEC.load(Ordering::SeqCst),
        0,
        "the host never got PROT_EXEC"
    );
    assert_eq!(host_call_from_guest(munmap, &[q, len]), 0);
    assert!(!andruna_xlate::is_guest_code(q));
}

/// Report #110: an arm64 library makes a page of x64 code (libart's text)
/// writable and executable with `mprotect`, through libc and through
/// `svc #0`. The page stays x64 code: x64 calls into it run it on the
/// processor instead of faulting into the translator (which ran the x64
/// bytes as arm64 and raised SIGILL), and no guest code is registered.
#[test]
fn x64_code_stays_executable_for_the_host() {
    use windows::Win32::System::Memory::{
        PAGE_EXECUTE_READ, PAGE_PROTECTION_FLAGS, VirtualProtect,
    };
    host_memory();
    // SAFETY: a fresh private page the test keeps.
    let p = unsafe { VirtualAlloc(None, 4096, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
    assert_ne!(p, 0);
    X64_CODE.store(p, Ordering::SeqCst);
    // push rbp; mov rbp, rsp; mov eax, 42; pop rbp; ret: an x64 function
    // whose first bytes are the 0xe5894855 of the report.
    let x64 = [0x55u8, 0x48, 0x89, 0xe5, 0xb8, 42, 0, 0, 0, 0x5d, 0xc3];
    // SAFETY: the test's page, writable.
    unsafe { core::ptr::copy_nonoverlapping(x64.as_ptr(), p as *mut u8, x64.len()) };
    let mut old = PAGE_PROTECTION_FLAGS(0);
    // SAFETY: the test's page, now code for the host, as the loader maps
    // an x86_64 library's text.
    unsafe { VirtualProtect(p as *const _, 4096, PAGE_EXECUTE_READ, &mut old) }.unwrap();
    // SAFETY: x64 code with the System V convention.
    let f: extern "sysv64" fn() -> u64 = unsafe { core::mem::transmute(p as usize) };
    assert_eq!(f(), 42);

    let rwx = PROT_READ | PROT_WRITE | PROT_EXEC;
    let mprotect = host_mprotect as usize as u64;
    assert_eq!(host_call_from_guest(mprotect, &[p, 4096, rwx]), 0);
    assert!(!andruna_xlate::is_guest_code(p));
    assert_eq!(f(), 42, "x64 code still runs on the processor");

    // A W^X flip through svc #0 (mprotect is 226): execute taken away,
    // then given back; still x64 code.
    // mov x8, x7; svc #0; ret
    let svc = guest(&[0xaa0703e8, 0xd4000001, RET]);
    let sys = |nr: u64, a: &[u64]| -> i64 {
        let mut x = [0u64; 8];
        x[..a.len()].copy_from_slice(a);
        x[7] = nr;
        andruna_xlate::call(svc, &x, &[[0; 2]; 8]).x0 as i64
    };
    assert_eq!(sys(226, &[p, 4096, PROT_READ | PROT_WRITE]), 0);
    assert!(!andruna_xlate::is_guest_code(p));
    assert_eq!(sys(226, &[p, 4096, PROT_READ | PROT_EXEC]), 0);
    assert!(!andruna_xlate::is_guest_code(p));
    assert_eq!(f(), 42);
}

/// `svc #0` with arm64 numbers: mapped to x86_64 ones, `struct stat`
/// converted, memory calls tracked, an unknown call ENOSYS without
/// reaching the host; `syscall()` sets errno.
#[test]
fn raw_system_calls() {
    host_memory();
    // mov x8, x7; svc #0; ret
    let svc = guest(&[0xaa0703e8, 0xd4000001, RET]);
    let sys = |nr: u64, a: &[u64]| -> i64 {
        let mut x = [0u64; 8];
        x[..a.len()].copy_from_slice(a);
        x[7] = nr;
        andruna_xlate::call(svc, &x, &[[0; 2]; 8]).x0 as i64
    };

    // newfstatat (79 -> 262): the arm64 struct stat (st_mode at 16).
    let mut st = [0u8; 128];
    let path = b".\0";
    let at_fdcwd = (-100i64) as u64;
    let r = sys(
        79,
        &[at_fdcwd, path.as_ptr() as u64, st.as_mut_ptr() as u64, 0],
    );
    assert_eq!(r, 0);
    assert_eq!(LAST_NR.with(|v| v.load(Ordering::SeqCst)), 262);
    assert_eq!(u32::from_ne_bytes(st[16..20].try_into().unwrap()), 0o100644);
    assert_eq!(u64::from_ne_bytes(st[48..56].try_into().unwrap()), 12345);

    // getdents64 (61 -> 217): the host's error as -errno.
    assert_eq!(sys(61, &[1000, 0, 0]), -9);
    assert_eq!(LAST_NR.with(|v| v.load(Ordering::SeqCst)), 217);

    // clone (220) and rt_sigreturn (139): ENOSYS, the host not called.
    LAST_NR.with(|v| v.store(u64::MAX, Ordering::SeqCst));
    assert_eq!(sys(220, &[]), -38);
    assert_eq!(sys(139, &[]), -38);
    assert_eq!(LAST_NR.with(|v| v.load(Ordering::SeqCst)), u64::MAX);

    // mmap (222) and mprotect (226) with PROT_EXEC: guest code, host
    // memory without execute.
    let rw = PROT_READ | PROT_WRITE;
    let p = sys(222, &[0, 4096, rw, MAP_PRIVATE_ANON, u64::MAX, 0]) as u64;
    write_returns(p, 7);
    assert_eq!(sys(226, &[p, 4096, PROT_READ | PROT_EXEC]), 0);
    assert!(andruna_xlate::is_guest_code(p));
    assert_eq!(call(p, &[]), 7);
    assert_eq!(sys(215, &[p, 4096]), 0);
    assert!(!andruna_xlate::is_guest_code(p));
    assert_eq!(HOST_GOT_EXEC.load(Ordering::SeqCst), 0);

    // syscall(nr, ...) from guest code: -1 and errno.
    let r = host_call_from_guest(host_syscall as usize as u64, &[61, 1000, 0, 0]);
    assert_eq!(r, u64::MAX);
    assert_eq!(ERRNO.with(|v| v.load(Ordering::SeqCst)), 9);
}

/// LSE atomics, which dynarmic does not implement, emulated for code that
/// uses them without asking `AT_HWCAP`: results, and atomicity against
/// other threads.
#[test]
fn lse_atomics_run_and_are_atomic() {
    andruna_xlate::install_handler();
    let cell = Box::leak(Box::new(40u64)) as *mut u64 as u64;
    // SAFETY: the test's own cell, written by the guest code it runs.
    let value = || unsafe { (cell as *const u64).read_volatile() };
    // ldaddal x1, x2, [x0]; mov x0, x2; ret
    let ldadd = guest(&[0xf8e10002, 0xaa0203e0, RET]);
    assert_eq!(call(ldadd, &[cell, 2]), 40);
    assert_eq!(value(), 42);

    // casal x1, x2, [x0]; mov x0, x1; ret
    let cas = guest(&[0xc8e1fc02, 0xaa0103e0, RET]);
    assert_eq!(call(cas, &[cell, 42, 7]), 42);
    assert_eq!(
        call(cas, &[cell, 42, 9]),
        7,
        "no match: the value is returned"
    );
    assert_eq!(value(), 7);

    // swpal x1, x2, [x0]; mov x0, x2; ret
    let swp = guest(&[0xf8e18002, 0xaa0203e0, RET]);
    assert_eq!(call(swp, &[cell, 11]), 7);
    assert_eq!(value(), 11);

    // casp x2, x3, x4, x5, [x0]; mov x0, x2; ret (a 16-byte aligned pair)
    #[repr(align(16))]
    struct Pair([u64; 2]);
    let pair = Box::leak(Box::new(Pair([1, 2])));
    let pp = pair.0.as_mut_ptr() as u64;
    let casp = guest(&[0x48227c04, 0xaa0203e0, RET]);
    let mut x = [0u64; 8];
    x[0] = pp;
    x[2..6].copy_from_slice(&[1, 2, 30, 40]);
    assert_eq!(andruna_xlate::call(casp, &x, &[[0; 2]; 8]).x0, 1);
    // SAFETY: the test's own pair, written by the guest code.
    assert_eq!(unsafe { (pp as *const [u64; 2]).read_volatile() }, [30, 40]);

    // 4 threads, 20000 times each: stadd (ldaddal x1, xzr, [x0]) counted
    // down in x2. loop: ldaddal x1, xzr, [x0]; subs x2, x2, #1; b.ne loop
    let add_loop = guest(&[0xf8e1001f, 0xf1000442, 0x54ffffc1, RET]);
    let counter = Box::leak(Box::new(0u64)) as *mut u64 as u64;
    let threads: Vec<_> = (0..4)
        .map(|_| std::thread::spawn(move || call(add_loop, &[counter, 1, 20_000])))
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    // SAFETY: the threads have finished.
    assert_eq!(unsafe { (counter as *const u64).read_volatile() }, 80_000);
}

/// `mrs` of the ID registers and of CNTVCT_EL0.
#[test]
fn mrs_reads_id_registers_and_the_virtual_counter() {
    andruna_xlate::install_handler();
    let read = |insn: u32| call(guest(&[insn, RET]), &[]);
    assert_eq!(read(0xd5380600), 0x1_1120, "ID_AA64ISAR0_EL1");
    assert_eq!(read(0xd5380400), 0x11, "ID_AA64PFR0_EL1");
    assert_eq!(read(0xd5380000), 0x000f_0000, "MIDR_EL1");
    assert_eq!(read(0xd53800a0), 1 << 31, "MPIDR_EL1");
    let a = read(0xd53be040);
    let b = read(0xd53be040);
    assert!(a > 0 && b >= a, "CNTVCT_EL0 {a} {b}");
}

/// The cost of an emulated LSE instruction against the LDXR/STXR loop the
/// JIT translates (`--ignored --nocapture`).
#[test]
#[ignore]
fn benchmark_emulated_atomics() {
    andruna_xlate::install_handler();
    let n = 2_000_000u64;
    let counter = Box::leak(Box::new(0u64)) as *mut u64 as u64;
    // loop: ldaddal x1, xzr, [x0]; subs x2, x2, #1; b.ne loop; ret
    let lse = guest(&[0xf8e1001f, 0xf1000442, 0x54ffffc1, RET]);
    // loop: ldaxr x3, [x0]; add x3, x3, x1; stlxr w4, x3, [x0];
    //       cbnz w4, loop; subs x2, x2, #1; b.ne loop; ret
    let llsc = guest(&[
        0xc85ffc03, 0x8b010063, 0xc804fc03, 0x35ffffa4, 0xf1000442, 0x54ffff61, RET,
    ]);
    for (name, f) in [("ldaxr/stlxr", llsc), ("ldaddal (emulated)", lse)] {
        call(f, &[counter, 1, 1000]);
        let t = std::time::Instant::now();
        call(f, &[counter, 1, n]);
        let ns = t.elapsed().as_nanos() as f64 / n as f64;
        println!("{name}: {ns:.1} ns per atomic add");
    }
}
