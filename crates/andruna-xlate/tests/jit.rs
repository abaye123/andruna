//! The JIT on hand-encoded arm64 code: arithmetic, floating point, calls
//! into host functions, calls from x64 into guest code (the execute-fault
//! entry), nesting in both directions, exclusive accesses from several
//! threads, and loads from the process's memory.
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

    assert_eq!(
        HWCAP,
        tested,
        "reported AT_HWCAP bits without an instruction test: {:#x}",
        HWCAP & !tested
    );
    assert_eq!(HWCAP2, 0, "AT_HWCAP2 bits need instruction tests too");
    // Not implemented by the JIT, so never reported.
    for bit in [HWCAP_ATOMICS, HWCAP_ASIMDRDM, HWCAP_CPUID] {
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
