//! A fault in host code that no handler takes: the loader's last-chance
//! filter reports where it happened and ends the process by the fault's
//! signal, instead of leaving it to Windows Error Reporting (which held a
//! crashing app for seconds and ended it with the raw exception code, with
//! nothing said about where).
//!
//! The child half runs in a copy of this test process (`HOST_FAULT_CHILD`):
//! it installs the loader's exception handlers, as every host process of
//! guest code does, and reads through a bad pointer from Rust code.

use std::process::Command;

const CHILD: &str = "ANDRUNA_TEST_HOST_FAULT_CHILD";

#[test]
fn host_fault_child() {
    if std::env::var_os(CHILD).is_none() {
        return;
    }
    andruna_linker::debug::install_handler();
    let p = std::hint::black_box(0x10usize) as *const u64;
    // SAFETY: none; the read faults on purpose (the page at 0x10 is never
    // mapped), which is what this child is for.
    let v = unsafe { p.read_volatile() };
    println!("not reached: {v}");
}

#[test]
fn a_host_fault_is_reported_and_ends_the_process_by_its_signal() {
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["host_fault_child", "--exact", "--nocapture"])
        .env(CHILD, "1")
        .env_remove("ANDRUNA_NO_CRASH_REPORT")
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!stdout.contains("not reached"), "{stdout}");
    assert_eq!(
        out.status.code().map(|c| c as u32),
        Some(andruna_lx::signal::signal_exit_code(
            andruna_lx::linux::signal::SIGSEGV
        )),
        "{err}"
    );
    assert!(
        err.contains("[andruna-linker] host fault 0xc0000005"),
        "{err}"
    );
    assert!(err.contains("read from address 0x10"), "{err}");
    assert!(err.contains("memory at the address: 0x0+"), "{err}");
    assert!(err.contains("  fault code: "), "{err}");
    // The frame names the test executable and an offset in it.
    assert!(err.contains("#0 0x"), "{err}");
    assert!(err.contains("process terminated by signal 11"), "{err}");
}

#[cfg(target_arch = "x86_64")]
const STRAY_CHILD: &str = "ANDRUNA_TEST_STRAY_FAULT_CHILD";

/// Code in memory of its own, as ART's JIT makes it (or garbage a call
/// through a freed function pointer lands on): `mov rax, [0x18]; ret`.
#[cfg(target_arch = "x86_64")]
#[test]
fn stray_fault_child() {
    use windows::Win32::System::Memory::{
        MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc,
    };
    let Some(how) = std::env::var_os(STRAY_CHILD) else {
        return;
    };
    andruna_linker::debug::install_handler();
    const CODE: [u8; 9] = [0x48, 0x8b, 0x04, 0x25, 0x18, 0, 0, 0, 0xc3];
    // jmp over a syscall byte pair; ud2: an illegal instruction in
    // generated code (reports #106 and #108).
    const UD2_CODE: [u8; 6] = [0xeb, 0x02, 0x0f, 0x05, 0x0f, 0x0b];
    let code: &[u8] = if how == "ud2" { &UD2_CODE } else { &CODE };
    // SAFETY: a fresh private page, written before it runs; the read
    // (or the ud2) faults on purpose, which is what this child is for.
    let v = unsafe {
        let p = VirtualAlloc(None, 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE);
        assert!(!p.is_null());
        std::ptr::copy_nonoverlapping(code.as_ptr(), p.cast::<u8>(), code.len());
        let f: extern "C" fn() -> u64 = std::mem::transmute(p);
        std::hint::black_box(f)()
    };
    println!("not reached: {v}");
}

#[cfg(target_arch = "x86_64")]
const HANDLER_CHILD: &str = "ANDRUNA_TEST_FAULT_IN_A_HANDLER_CHILD";

/// A SIGSEGV handler that calls address 0: `xor eax, eax; call rax`. The
/// fault it is called for is `mov rax, [0x18]` in the function at 0x100,
/// which the one at 0x80 calls. Both have a frame pointer.
#[cfg(target_arch = "x86_64")]
#[test]
fn fault_in_a_handler_child() {
    use andruna_lx::linux::signal::{KernelSigaction, SA_SIGINFO, SIGSEGV};
    use windows::Win32::System::Memory::{
        MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc,
    };
    if std::env::var_os(HANDLER_CHILD).is_none() {
        return;
    }
    andruna_linker::debug::install_handler();
    let mut code = [0xccu8; 0x200];
    code[..4].copy_from_slice(&[0x31, 0xc0, 0xff, 0xd0]);
    code[0x80..0x89].copy_from_slice(&[0x55, 0x48, 0x89, 0xe5, 0xe8, 0x77, 0, 0, 0]);
    code[0x100..0x104].copy_from_slice(&[0x55, 0x48, 0x89, 0xe5]);
    code[0x104..0x10c].copy_from_slice(&[0x48, 0x8b, 0x04, 0x25, 0x18, 0, 0, 0]);
    // SAFETY: a fresh private page, written before it runs; it faults on
    // purpose, which is what this child is for.
    unsafe {
        let p = VirtualAlloc(None, 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE);
        assert!(!p.is_null());
        std::ptr::copy_nonoverlapping(code.as_ptr(), p.cast::<u8>(), code.len());
        println!("code at {:#x}", p as usize);
        let act = KernelSigaction {
            handler: p as u64,
            flags: SA_SIGINFO,
            ..Default::default()
        };
        andruna_lx::signal::sigaction(SIGSEGV, Some(act), 8).unwrap();
        let f: extern "C" fn() = std::mem::transmute(p.cast::<u8>().add(0x80));
        std::hint::black_box(f)();
    }
    println!("not reached");
}

/// A handler that faults hid the fault it was called for: a signal
/// multiplexer (ART's libsigchain) whose handler before it was null ended
/// an app with a report of a call to address 0 and nothing else.
#[cfg(target_arch = "x86_64")]
#[test]
fn a_fault_in_a_handler_is_reported_with_the_first_fault() {
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["fault_in_a_handler_child", "--exact", "--nocapture"])
        .env(HANDLER_CHILD, "1")
        .env_remove("ANDRUNA_NO_CRASH_REPORT")
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!stdout.contains("not reached"), "{stdout}");
    let code = stdout
        .split("code at 0x")
        .nth(1)
        .and_then(|t| u64::from_str_radix(t.split_whitespace().next()?, 16).ok())
        .expect(&stdout);
    // What ended the process first, as before.
    let end = err.find("execute at address 0x0").expect(&err);
    let first = err
        .find("after a fault the app's handler took ")
        .expect(&err);
    assert!(end < first, "{err}");
    let first = &err[first..];
    assert!(
        first.contains(&format!("signal 11 code 1 at {:#x} ", code + 0x104)),
        "{err}"
    );
    assert!(first.contains("read from address 0x18"), "{err}");
    // And its stack, not the handler's.
    assert!(first.contains(&format!("#0 {:#x} ", code + 0x104)), "{err}");
    assert!(first.contains(&format!("#1 {:#x} ", code + 0x89)), "{err}");
    assert!(first.contains("fault code: 48 8b 04 25 18"), "{err}");
}

#[cfg(target_arch = "x86_64")]
const THROUGH_CHILD: &str = "ANDRUNA_TEST_FAULT_THROUGH_GUEST_CHILD";

/// Host code called from code without a Windows unwind table, as guest code
/// may be: `sub rsp, 0x28; call rcx; add rsp, 0x28; ret`.
#[cfg(target_arch = "x86_64")]
#[test]
fn fault_through_guest_child() {
    use windows::Win32::System::Memory::{
        MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc,
    };
    extern "C" fn faults() {
        let p = std::hint::black_box(0x20usize) as *const u64;
        // SAFETY: none; the read faults on purpose.
        println!("not reached: {}", unsafe { p.read_volatile() });
    }
    if std::env::var_os(THROUGH_CHILD).is_none() {
        return;
    }
    andruna_linker::debug::install_handler();
    const CODE: [u8; 11] = [
        0x48, 0x83, 0xec, 0x28, 0xff, 0xd1, 0x48, 0x83, 0xc4, 0x28, 0xc3,
    ];
    // SAFETY: a fresh private page, written before it runs, that calls the
    // function it is given with an aligned stack and its shadow space.
    unsafe {
        let p = VirtualAlloc(None, 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE);
        assert!(!p.is_null());
        std::ptr::copy_nonoverlapping(CODE.as_ptr(), p.cast::<u8>(), CODE.len());
        let f: extern "C" fn(extern "C" fn()) = std::mem::transmute(p);
        std::hint::black_box(f)(faults);
    }
    println!("not reached");
}

/// Issues 143 and 149: a fault in host code with guest frames above it never
/// reached the last-chance filter, as Windows cannot unwind through them,
/// and the process ended seconds later with 0xC0000005 and no report.
#[cfg(target_arch = "x86_64")]
#[test]
fn a_host_fault_below_code_without_unwind_tables_is_reported() {
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["fault_through_guest_child", "--exact", "--nocapture"])
        .env(THROUGH_CHILD, "1")
        .env_remove("ANDRUNA_NO_CRASH_REPORT")
        .env_remove("ANDRUNA_TRACE")
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!String::from_utf8_lossy(&out.stdout).contains("not reached"));
    assert_eq!(
        out.status.code().map(|c| c as u32),
        Some(andruna_lx::signal::signal_exit_code(
            andruna_lx::linux::signal::SIGSEGV
        )),
        "{err}"
    );
    assert_eq!(err.matches("host fault 0xc0000005").count(), 1, "{err}");
    assert!(err.contains("read from address 0x20"), "{err}");
    assert!(err.contains(" host host_fault-"), "{err}");
    assert!(err.contains("process terminated by signal 11"), "{err}");
}

/// Issue 94: a SIGSEGV at an instruction in no loaded object ended the
/// app with no word of where. It is reported with the address it read and
/// the caller.
#[cfg(target_arch = "x86_64")]
#[test]
fn a_fault_outside_every_object_is_reported_with_its_caller() {
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["stray_fault_child", "--exact", "--nocapture"])
        .env(STRAY_CHILD, "1")
        .env_remove("ANDRUNA_NO_CRASH_REPORT")
        .env_remove("ANDRUNA_TRACE")
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!String::from_utf8_lossy(&out.stdout).contains("not reached"));
    assert_eq!(
        out.status.code().map(|c| c as u32),
        Some(andruna_lx::signal::signal_exit_code(
            andruna_lx::linux::signal::SIGSEGV
        )),
        "{err}"
    );
    assert!(err.contains("outside every loaded object"), "{err}");
    assert!(err.contains("read from address 0x18"), "{err}");
    // The caller: this test executable.
    assert!(err.contains(" host host_fault-"), "{err}");
    assert!(err.contains("process terminated by signal 11"), "{err}");
}

/// Reports #106 and #108: an illegal instruction in generated code is
/// reported with the instruction, its bytes, the memory it lies in, the
/// syscall byte pairs there and the registers, and ends the process by
/// SIGILL.
#[cfg(target_arch = "x86_64")]
#[test]
fn an_illegal_instruction_outside_every_object_shows_its_bytes() {
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["stray_fault_child", "--exact", "--nocapture"])
        .env(STRAY_CHILD, "ud2")
        .env_remove("ANDRUNA_NO_CRASH_REPORT")
        .env_remove("ANDRUNA_TRACE")
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!String::from_utf8_lossy(&out.stdout).contains("not reached"));
    assert_eq!(
        out.status.code().map(|c| c as u32),
        Some(andruna_lx::signal::signal_exit_code(
            andruna_lx::linux::signal::SIGILL
        )),
        "{err}"
    );
    assert!(err.contains("fault 0xc000001d"), "{err}");
    assert!(err.contains("outside every loaded object"), "{err}");
    assert!(err.contains("instruction Ud2, bytes 0f 0b"), "{err}");
    assert!(err.contains("(pc at +0x4)"), "{err}");
    assert!(err.contains("1 byte pairs 0f 05"), "{err}");
    assert!(err.contains("rax "), "{err}");
    assert!(err.contains("process terminated by signal 4"), "{err}");
}

const ABORT_CHILD: &str = "ANDRUNA_TEST_HOST_ABORT_CHILD";

unsafe extern "C" {
    /// The C runtime's, as C++ code of the host calls it.
    fn abort() -> !;
}

#[test]
fn host_abort_child() {
    let Some(how) = std::env::var_os(ABORT_CHILD) else {
        return;
    };
    andruna_linker::debug::install_handler();
    if how == "memory" {
        andruna_linker::debug::no_memory(1 << 40);
    }
    // SAFETY: ends the process, which is what this child is for.
    unsafe { abort() }
}

fn abort_child(how: &str) -> (Option<u32>, String) {
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["host_abort_child", "--exact", "--nocapture"])
        .env(ABORT_CHILD, how)
        .env_remove("ANDRUNA_NO_CRASH_REPORT")
        .output()
        .unwrap();
    (
        out.status.code().map(|c| c as u32),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// Without the handler this is a fast fail (0xC0000409) that says nothing.
#[test]
fn an_abort_in_host_code_is_reported_with_its_stack() {
    let (code, err) = abort_child("abort");
    assert_eq!(
        code,
        Some(andruna_lx::signal::signal_exit_code(
            andruna_lx::linux::signal::SIGABRT
        )),
        "{err}"
    );
    assert!(
        err.contains("[andruna-linker] host abort (signal 6)"),
        "{err}"
    );
    // Frames of this executable below the runtime's.
    assert!(err.contains(" host host_fault-"), "{err}");
    assert!(err.contains(" pdb-id="), "{err}");
    assert!(err.contains("memory: private "), "{err}");
}

#[test]
fn a_failed_allocation_is_reported_with_its_size_and_the_memory_state() {
    let (_, err) = abort_child("memory");
    let at = err
        .find("[andruna-linker] out of memory: 1099511627776 bytes asked for on thread ")
        .unwrap_or_else(|| panic!("{err}"));
    let rest = &err[at..];
    assert!(rest.contains("memory: private "), "{err}");
    assert!(rest.contains("can commit "), "{err}");
    assert!(rest.contains("#0 0x"), "{err}");
}
