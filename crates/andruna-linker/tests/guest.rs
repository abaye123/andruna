//! Integration tests: real ELF objects built by the aosp ELF toolchain
//! (`python aosp/tools/build_guest.py --arch <arch>`, which compiles
//! `tests/guest/*` against bionic into `out/guest/<arch>/linker-tests`),
//! run in a child process by `andruna-elf`.
//!
//! When the guest build is missing the tests report that and pass, unless
//! `ANDRUNA_REQUIRE_GUEST=1` (CI) makes that a failure.

use std::path::{Path, PathBuf};
use std::process::Command;

fn arch() -> &'static str {
    if cfg!(target_arch = "x86_64") {
        "x64"
    } else {
        "arm64"
    }
}

fn guest_dir(arch: &str) -> PathBuf {
    if let Ok(d) = std::env::var("ANDRUNA_GUEST_DIR") {
        return PathBuf::from(d);
    }
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../out/guest")
        .join(arch)
}

fn lib_dirs(g: &Path) -> String {
    let mut v: Vec<PathBuf> = [
        "sysroot/usr/lib",
        "linker-tests",
        "libcxx-install/lib",
        "lib",
    ]
    .iter()
    .map(|d| g.join(d))
    .filter(|d| d.is_dir())
    .collect();
    if let Ok(extra) = std::env::var("ANDRUNA_LIB_PATH") {
        v.extend(
            extra
                .split(';')
                .filter(|s| !s.is_empty())
                .map(PathBuf::from),
        );
    }
    v.iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(";")
}

/// The test object, or None (skipped) when the guest build is missing.
fn object(arch: &str, name: &str) -> Option<PathBuf> {
    let p = guest_dir(arch).join("linker-tests").join(name);
    if p.is_file() {
        return Some(p);
    }
    if std::env::var_os("ANDRUNA_REQUIRE_GUEST").is_some() {
        panic!("{} is missing; run aosp/tools/build_guest.py", p.display());
    }
    eprintln!("skipped: {} not built", p.display());
    None
}

fn run(exe: &Path) -> (i32, String, String) {
    run_with(exe, &[])
}

fn run_with(exe: &Path, env: &[(&str, &str)]) -> (i32, String, String) {
    let g = guest_dir(arch());
    let out = Command::new(env!("CARGO_BIN_EXE_andruna-elf"))
        .arg("run")
        .arg(exe)
        .env("ANDRUNA_LIB_PATH", lib_dirs(&g))
        .envs(env.iter().copied())
        .output()
        .expect("spawn andruna-elf");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn linker_test_on_bionic() {
    let Some(exe) = object(arch(), "linker_test") else {
        return;
    };
    let (code, out, err) = run(&exe);
    assert!(
        code == 0 && out.contains("linker_test passed"),
        "exit {code}\nstdout:\n{out}\nstderr:\n{err}"
    );
    assert!(out.contains("hello from bionic"));
    assert!(
        out.contains("plugin destructor"),
        "dlclose ran the destructor"
    );
}

/// The end of a thread unmaps nothing at address 0: on arm64 bionic would
/// free a shadow call stack it never allocated there, and with it every
/// mapping in the first 16 MB. Seen in the calls themselves, since lx
/// refuses the whole range (`EINVAL`) when Windows has memory in it, and
/// the mappings `linker_test` checks survive then.
#[test]
fn the_end_of_a_thread_unmaps_nothing_at_address_zero() {
    let Some(exe) = object(arch(), "linker_test") else {
        return;
    };
    let munmap = if cfg!(target_arch = "x86_64") {
        "11"
    } else {
        "215"
    };
    let (code, out, err) = run_with(
        &exe,
        &[("ANDRUNA_STRACE", "1"), ("ANDRUNA_STRACE_ONLY", munmap)],
    );
    let calls: Vec<&str> = err
        .lines()
        .filter(|l| l.contains(&format!("syscall {munmap}(")))
        .collect();
    assert!(!calls.is_empty(), "no munmap was traced\n{err}");
    let at_zero: Vec<&&str> = calls
        .iter()
        .filter(|l| l.contains(&format!("syscall {munmap}(0x0,")))
        .collect();
    assert!(at_zero.is_empty(), "{at_zero:#?}");
    assert_eq!(code, 0, "stdout:\n{out}\nstderr:\n{err}");
}

#[test]
fn cxx_exceptions_on_bionic() {
    let Some(exe) = object(arch(), "cxx_test") else {
        return;
    };
    let (code, out, err) = run(&exe);
    assert!(
        code == 0 && out.contains("cxx_test passed"),
        "exit {code}\nstdout:\n{out}\nstderr:\n{err}"
    );
}

/// bionic's clock functions through the loader's vDSO and, with
/// `ANDRUNA_NO_VDSO`, through the system call path give the system call's
/// values and errors.
#[test]
fn clocks_with_and_without_the_vdso() {
    let Some(exe) = object(arch(), "clock_test") else {
        return;
    };
    for (env, vdso) in [
        (&[][..], "vdso: yes"),
        (&[("ANDRUNA_NO_VDSO", "1")][..], "vdso: no"),
    ] {
        let (code, out, err) = run_with(&exe, env);
        eprintln!("{out}");
        assert!(
            code == 0 && out.contains("clock_test passed") && out.contains(vdso),
            "exit {code}
stdout:
{out}
stderr:
{err}"
        );
    }
}

/// A program that executes `syscall` itself (ADR 0213): the loader traps
/// each instruction and the calls get lx's Linux results.
#[test]
fn raw_syscall_instructions_reach_lx() {
    let Some(exe) = object(arch(), "raw_syscall_test") else {
        return;
    };
    let (code, out, err) = run(&exe);
    assert!(
        code == 0 && out.contains("raw_syscall_test passed"),
        "exit {code}\nstdout:\n{out}\nstderr:\n{err}"
    );
    if cfg!(target_arch = "x86_64") {
        assert!(out.contains("raw write reached lx"), "{out}");
        assert!(
            err.contains("raw system call instructions trapped"),
            "{err}"
        );
    }
}

/// A packed library's headers may name an `.eh_frame_hdr` between its
/// segments, where there is nothing until it unpacks itself (report #108's
/// app). Android's linker does not read that table, so the object loads.
#[test]
fn an_unwind_table_in_no_segment_is_left_alone() {
    const PT_LOAD: u32 = 1;
    const PT_GNU_EH_FRAME: u32 = 0x6474_e550;
    const PT_GNU_STACK: u32 = 0x6474_e551;
    let Some(exe) = object(arch(), "clock_test") else {
        return;
    };
    let mut elf = std::fs::read(&exe).unwrap();
    let u64_at = |b: &[u8], o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
    let phoff = u64_at(&elf, 32) as usize;
    let phnum = usize::from(u16::from_le_bytes([elf[56], elf[57]]));
    let mut changed = 0;
    for ph in elf[phoff..phoff + 56 * phnum].chunks_exact_mut(56) {
        let ty = u32::from_le_bytes(ph[..4].try_into().unwrap());
        let mut put = |at: usize, v: u64| ph[at..at + 8].copy_from_slice(&v.to_le_bytes());
        if ty == PT_GNU_EH_FRAME {
            put(16, 0x20_0000);
            changed += 1;
        } else if ty == PT_GNU_STACK {
            // One more segment, far above the others: a gap between them.
            put(0, u64::from(PT_LOAD) | 4 << 32);
            put(8, 0);
            for at in [16, 24] {
                put(at, 0x30_0000);
            }
            for at in [32, 40] {
                put(at, 64);
            }
            put(48, 4096);
            changed += 1;
        }
    }
    assert_eq!(changed, 2);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("unwind-table-in-a-gap");
    std::fs::create_dir_all(&dir).unwrap();
    let packed = dir.join("clock_test");
    std::fs::write(&packed, elf).unwrap();
    let (code, out, err) = run(&packed);
    assert_eq!(code, 0, "stdout:\n{out}\nstderr:\n{err}");
}

/// The calls that move a file's data or give it space, through bionic.
#[test]
fn file_data_on_bionic() {
    let Some(exe) = object(arch(), "file_data_test") else {
        return;
    };
    let (code, out, err) = run(&exe);
    assert!(
        code == 0 && out.contains("file_data_test passed"),
        "exit {code}\nstdout:\n{out}\nstderr:\n{err}"
    );
}

/// Runs a case of `stack_overflow_test` (ADR 0232).
fn overflow(case: &str) -> Option<(i32, String, String)> {
    let exe = object(arch(), "stack_overflow_test")?;
    let out = Command::new(env!("CARGO_BIN_EXE_andruna-elf"))
        .arg("run")
        .arg(&exe)
        .arg(case)
        .env("ANDRUNA_LIB_PATH", lib_dirs(&guest_dir(arch())))
        .output()
        .expect("spawn andruna-elf");
    Some((
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    ))
}

/// Native code that exhausts the stack of the main thread, of a pthread
/// and of a thread on a stack the program allocated: the SIGSEGV handler
/// runs on the alternate stack and recovers, every time, also in a thread
/// that runs code on other stacks in between; and a guard page touched from
/// elsewhere stays a guard.
#[test]
fn native_stack_overflow_reaches_the_handler() {
    for case in ["main", "thread", "own", "switch", "guard"] {
        let Some((code, out, err)) = overflow(case) else {
            return;
        };
        assert!(
            code == 0 && out.contains(&format!("stack_overflow_test {case} passed")),
            "{case}: exit {code:#x}\nstdout:\n{out}\nstderr:\n{err}"
        );
    }
}

/// Without a handler that can run, the process ends by SIGSEGV with a
/// crash report that names the cause.
#[test]
fn unhandled_native_stack_overflow_is_reported() {
    for case in ["unhandled-main", "unhandled-thread", "no-altstack"] {
        let Some((code, out, err)) = overflow(case) else {
            return;
        };
        let text = format!("{case}: exit {code:#x}\nstdout:\n{out}\nstderr:\n{err}");
        assert_eq!(
            code,
            andruna_lx::signal::signal_exit_code(11) as i32,
            "{text}"
        );
        assert!(err.contains("guest fault 0xc0000005"), "{text}");
        assert!(err.contains("stack overflow"), "{text}");
        assert!(err.contains("(recurse+"), "{text}");
        assert!(err.contains("terminated by signal 11"), "{text}");
    }
}

#[test]
fn exit_status_and_missing_library() {
    let Some(exe) = object(arch(), "linker_test") else {
        return;
    };
    // Without the library directories the executable cannot link.
    let out = Command::new(env!("CARGO_BIN_EXE_andruna-elf"))
        .arg("run")
        .arg(&exe)
        .env("ANDRUNA_LIB_PATH", "")
        .output()
        .unwrap();
    assert_ne!(out.status.code(), Some(0));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("not found"), "{err}");
}

/// The other architecture's objects map and relocate without running
/// (on x64 this checks the arm64 build).
#[test]
fn link_only_other_architecture() {
    let other = if arch() == "x64" { "arm64" } else { "x64" };
    let Some(exe) = object(other, "linker_test") else {
        return;
    };
    let g = guest_dir(other);
    let out = Command::new(env!("CARGO_BIN_EXE_andruna-elf"))
        .args(["link", "--arch", other])
        .arg(&exe)
        .env("ANDRUNA_LIB_PATH", lib_dirs(&g))
        .output()
        .unwrap();
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && s.contains("linked"),
        "{s}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A crash report frame in a guest object names the local (`static`)
/// function it lies in, from the object's `.symtab`: the object is loaded
/// by the production loader with the default configuration, and the frame
/// is formatted by the function the crash report uses.
#[test]
fn crash_report_frames_name_local_symbols() {
    let Some(exe) = object(arch(), "linker_test") else {
        return;
    };
    let g = guest_dir(arch());
    let config = andruna_linker::Config {
        search: lib_dirs(&g)
            .split(';')
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .collect(),
        ..Default::default()
    };
    let mut l = andruna_linker::Linker::new(config);
    let path = exe.display().to_string();
    l.load(&path, None, andruna_linker::linker::rtld::NOW)
        .expect("load linker_test");
    let o = l
        .objects()
        .find(|o| o.path == path || o.name == "linker_test")
        .expect("linker_test is loaded");
    // The symbols moved to the crash handler when the object was linked.
    assert!(o.local_symbols.is_empty());
    let syms = andruna_linker::debug::read_symtab(&exe);
    let (start, size, _) = (0..syms.len())
        .filter_map(|i| syms.get(i))
        .find(|s| s.2 == "thread_main")
        .expect("thread_main in .symtab");
    assert!(size > 4);
    let addr = o.image.bias + start + 3;
    let d = andruna_linker::debug::describe(addr).expect("a frame in linker_test");
    assert!(
        d.ends_with(&format!("+{:#x} (thread_main+0x3)", start + 3)),
        "{d}"
    );
    assert!(d.starts_with(&o.name), "{d}");
}

/// A zip archive with the given entries, stored, each one's data page
/// aligned (as an APK with `extractNativeLibs="false"`).
fn stored_zip(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut z = Vec::new();
    let mut central = Vec::new();
    for (name, data) in entries {
        let off = z.len();
        let pad = (4096 - (off + 30 + name.len()) % 4096) % 4096;
        let mut crc = 0xffff_ffffu32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xedb8_8320
                } else {
                    crc >> 1
                };
            }
        }
        let crc = !crc;
        let len = data.len() as u32;
        z.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        z.extend_from_slice(&[10, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        z.extend_from_slice(&crc.to_le_bytes());
        z.extend_from_slice(&len.to_le_bytes());
        z.extend_from_slice(&len.to_le_bytes());
        z.extend_from_slice(&(name.len() as u16).to_le_bytes());
        z.extend_from_slice(&(pad as u16).to_le_bytes());
        z.extend_from_slice(name.as_bytes());
        z.extend(std::iter::repeat_n(0u8, pad));
        z.extend_from_slice(data);
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&[10, 0, 10, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&len.to_le_bytes());
        central.extend_from_slice(&len.to_le_bytes());
        central.extend_from_slice(&(name.len() as u16).to_le_bytes());
        central.extend_from_slice(&[0; 12]);
        central.extend_from_slice(&(off as u32).to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let cd = z.len();
    z.extend_from_slice(&central);
    z.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    z.extend_from_slice(&[0, 0, 0, 0]);
    z.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    z.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    z.extend_from_slice(&(central.len() as u32).to_le_bytes());
    z.extend_from_slice(&(cd as u32).to_le_bytes());
    z.extend_from_slice(&[0, 0]);
    z
}

/// Linker namespaces (ADR 0112): the same library name in two namespaces,
/// dependencies from the namespace's own directory, isolation from the
/// default namespace's libraries except those shared through a link, the
/// namespace's global group, the local group of a library loaded across a
/// namespace boundary, `dlopen` in the caller's namespace and a library
/// path inside an archive.
#[test]
fn namespaces_on_bionic() {
    let Some(exe) = object(arch(), "namespace_test") else {
        return;
    };
    let built = exe.parent().unwrap().to_path_buf();
    let tmp = Path::new(env!("CARGO_TARGET_TMPDIR")).join("namespaces");
    let _ = std::fs::remove_dir_all(&tmp);
    let (a, b) = (tmp.join("a"), tmp.join("b"));
    for d in [&a, &b] {
        std::fs::create_dir_all(d).unwrap();
        std::fs::copy(built.join("libnsdep.so"), d.join("libnsdep.so")).unwrap();
    }
    std::fs::copy(built.join("libnsone.so"), a.join("libnsdup.so")).unwrap();
    std::fs::copy(built.join("libnsuser.so"), a.join("libnsuser.so")).unwrap();
    std::fs::copy(built.join("libnstwo.so"), b.join("libnsdup.so")).unwrap();
    let zip = tmp.join("app.apk");
    std::fs::write(
        &zip,
        stored_zip(&[
            (
                "lib/libnsdup.so",
                std::fs::read(built.join("libnsone.so")).unwrap(),
            ),
            (
                "lib/libnsdep.so",
                std::fs::read(built.join("libnsdep.so")).unwrap(),
            ),
        ]),
    )
    .unwrap();
    let g = guest_dir(arch());
    let out = Command::new(env!("CARGO_BIN_EXE_andruna-elf"))
        .arg("run")
        .arg(&exe)
        .arg(&a)
        .arg(&b)
        .arg(&zip)
        .arg(built.join("libltdep.so"))
        .env("ANDRUNA_LIB_PATH", lib_dirs(&g))
        .output()
        .expect("spawn andruna-elf");
    let (code, so, se) = (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(
        code == 0 && so.contains("namespace_test passed"),
        "exit {code}\nstdout:\n{so}\nstderr:\n{se}"
    );
}

/// The options of `android_dlopen_ext` (ADR 0198): a library by descriptor
/// and offset from an archive and from memory, at an address its caller
/// reserved, and its RELRO pages shared through a file.
#[test]
fn dlopen_ext_options_on_bionic() {
    let Some(exe) = object(arch(), "dlext_test") else {
        return;
    };
    let built = exe.parent().unwrap().to_path_buf();
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("dlext");
    let _ = std::fs::remove_dir_all(&root);
    let lib = root.join("lib");
    std::fs::create_dir_all(&lib).unwrap();
    for n in ["libdlext.so", "libnsdep.so"] {
        std::fs::copy(built.join(n), lib.join(n)).unwrap();
    }
    let data = std::fs::read(built.join("libdlext.so")).unwrap();
    let zip = stored_zip(&[("pad.txt", vec![b'x'; 5000]), ("lib/libdlext.so", data)]);
    let offset = (4096..zip.len())
        .step_by(4096)
        .find(|&i| zip[i..].starts_with(b"\x7fELF"))
        .unwrap();
    std::fs::write(root.join("app.apk"), zip).unwrap();
    let g = guest_dir(arch());
    let out = Command::new(env!("CARGO_BIN_EXE_andruna-elf"))
        .args(["run", "--root"])
        .arg(&root)
        .arg(&exe)
        .args(["/lib/libdlext.so", "/app.apk"])
        .arg(offset.to_string())
        .arg("/tmp/relro")
        .env("ANDRUNA_LIB_PATH", lib_dirs(&g))
        .output()
        .expect("spawn andruna-elf");
    let (so, se) = (
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(
        out.status.code() == Some(0) && so.contains("dlext_test passed"),
        "exit {:?}\nstdout:\n{so}\nstderr:\n{se}",
        out.status.code()
    );
}
