//! arm64 code in an x64 process (andruna-xlate, ADR 0118): the test library
//! `tests/xlate/libxlt.c` is built for arm64 and for x86_64, the x64 host
//! program `tests/xlate/xlt_host.c` loads each in `andruna-elf`, and both
//! runs must print the same lines. Covered: integers, qsort and bsearch
//! callbacks, printf with stack arguments, vsnprintf with a `va_list`,
//! libm and the library's own floating point, NEON, threads with atomics
//! and TLS, stack bounds from `pthread_getattr_np`, setjmp/longjmp, errno,
//! `struct stat` and open flags, code written at run time (`mmap`,
//! `mprotect`, `munmap`, `mremap`, cache maintenance), LSE atomics and ID
//! registers read with `mrs` without asking `AT_HWCAP`, raw `svc` system
//! calls with converted structures, a SIGSEGV
//! caught by the library's handler, the end of the stack caught on the
//! alternate signal stack, SIGSEGVs of a host function the
//! library called, each left with `siglongjmp`, a signal sent to the thread
//! while it runs on a stack of 1 KiB, handled on the alternate one with the
//! registers of the call, a fault below such a handler, host function pointers both ways with
//! stack arguments, JNI_OnLoad, RegisterNatives and native methods called
//! from x64.
//!
//! Needs the x64 guest build (sysroot and ART root) and the arm64 sysroot
//! (`cargo xtask fetch-guest --arch arm64 --stage sysroot`); skipped
//! without them unless `ANDRUNA_REQUIRE_GUEST=1`.

#![cfg(target_arch = "x86_64")]

use std::path::{Path, PathBuf};
use std::process::Command;

fn guest_root() -> PathBuf {
    if let Ok(d) = std::env::var("ANDRUNA_GUEST_ROOT") {
        return PathBuf::from(d);
    }
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../out/guest")
}

fn llvm_mingw() -> PathBuf {
    PathBuf::from(
        std::env::var("ANDRUNA_LLVM_MINGW").unwrap_or_else(|_| r"C:\tools\llvm-mingw".into()),
    )
}

fn require() -> bool {
    std::env::var_os("ANDRUNA_REQUIRE_GUEST").is_some()
}

struct Built {
    host: PathBuf,
    arm64: PathBuf,
    x64: PathBuf,
    lib_path: String,
}

fn clang(args: &[String]) {
    let out = Command::new(llvm_mingw().join("bin").join("clang.exe"))
        .args(args)
        .output()
        .expect("run clang");
    assert!(
        out.status.success(),
        "clang {}\n{}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The test programs, built once: the tests run at the same time and share
/// the files.
fn build() -> Option<&'static Built> {
    static BUILT: std::sync::OnceLock<Option<Built>> = std::sync::OnceLock::new();
    BUILT.get_or_init(build_once).as_ref()
}

fn build_once() -> Option<Built> {
    if !andruna_xlate::available() {
        eprintln!("skipped: arm64 translation is not in this build");
        return None;
    }
    let g = guest_root();
    let x64 = g.join("x64");
    let arm = g.join("arm64");
    for p in [
        x64.join("sysroot/usr/lib/libc.so"),
        x64.join("art-root/lib64/liblog.so"),
        arm.join("sysroot/usr/lib/libc.so"),
    ] {
        if !p.is_file() {
            assert!(
                !require(),
                "{} is missing (cargo xtask fetch-guest)",
                p.display()
            );
            eprintln!("skipped: {} is missing", p.display());
            return None;
        }
    }
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/xlate");
    let out = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("xlate");
    std::fs::create_dir_all(out.join("arm64")).unwrap();
    std::fs::create_dir_all(out.join("x64")).unwrap();
    let s = |p: &Path| p.display().to_string();
    let rt_x64 = std::fs::read_dir(llvm_mingw().join("lib/clang"))
        .unwrap()
        .flatten()
        .map(|e| e.path().join("lib/linux/libclang_rt.builtins-x86_64.a"))
        .find(|p| p.is_file())
        .expect("x86_64 builtins");
    let lib = |arch: &str, sysroot: &Path, builtins: &Path, dest: &Path| {
        let (triple, extra): (&str, &[&str]) = if arch == "arm64" {
            (
                "aarch64-linux-android29",
                &["-mno-outline-atomics", "-Wl,-z,max-page-size=16384"],
            )
        } else {
            ("x86_64-linux-android29", &[])
        };
        let l = sysroot.join("usr/lib");
        let mut a: Vec<String> = vec![
            format!("--target={triple}"),
            format!("--sysroot={}", s(sysroot)),
            "-O2".into(),
            "-g".into(),
            "-fPIC".into(),
            "-shared".into(),
            "-ffp-contract=off".into(),
            "-fuse-ld=lld".into(),
            "-nostdlib".into(),
            "-Wl,--build-id=sha1".into(),
            "-Wl,-z,now".into(),
            "-Wl,-soname,libxlt.so".into(),
            format!("-I{}", s(&src)),
        ];
        a.extend(extra.iter().map(|x| x.to_string()));
        a.extend([
            s(&l.join("crtbegin_so.o")),
            s(&src.join("libxlt.c")),
            format!("-L{}", s(&l)),
            "-lc".into(),
            "-lm".into(),
            "-ldl".into(),
            s(builtins),
            s(&l.join("crtend_so.o")),
            "-o".into(),
            s(dest),
        ]);
        clang(&a);
    };
    let arm_so = out.join("arm64/libxlt.so");
    let x64_so = out.join("x64/libxlt.so");
    lib(
        "arm64",
        &arm.join("sysroot"),
        &arm.join("builtins/libclang_rt.builtins.a"),
        &arm_so,
    );
    lib("x64", &x64.join("sysroot"), &rt_x64, &x64_so);
    let l = x64.join("sysroot/usr/lib");
    let host = out.join("xlt_host");
    clang(&[
        "--target=x86_64-linux-android29".into(),
        format!("--sysroot={}", s(&x64.join("sysroot"))),
        "-O2".into(),
        "-g".into(),
        "-fPIE".into(),
        "-pie".into(),
        "-fuse-ld=lld".into(),
        "-nostdlib".into(),
        "-Wl,--dynamic-linker=/system/bin/linker64".into(),
        format!("-I{}", s(&src)),
        s(&l.join("crtbegin_dynamic.o")),
        s(&src.join("xlt_host.c")),
        format!("-L{}", s(&l)),
        format!("-L{}", s(&x64.join("art-root/lib64"))),
        "-lc".into(),
        "-lm".into(),
        "-ldl".into(),
        "-llog".into(),
        s(&rt_x64),
        s(&l.join("crtend_android.o")),
        "-o".into(),
        s(&host),
    ]);
    let lib_path = [
        x64.join("sysroot/usr/lib"),
        x64.join("libcxx-install/lib"),
        x64.join("art-root/lib64"),
    ]
    .iter()
    .map(|p| s(p))
    .collect::<Vec<_>>()
    .join(";");
    Some(Built {
        host,
        arm64: arm_so,
        x64: x64_so,
        lib_path,
    })
}

fn run(b: &Built, lib: &Path, args: &[&str], env: &[(&str, &str)]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_andruna-elf"))
        .arg("run")
        .arg(&b.host)
        .arg(lib)
        .args(args)
        .env("ANDRUNA_LIB_PATH", &b.lib_path)
        .env("ANDRUNA_LOG_PRIORITY", "I")
        .env(
            "ANDRUNA_XLATE_CACHE_DIR",
            PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("xlate-cache"),
        )
        .envs(env.iter().copied())
        .output()
        .expect("spawn andruna-elf");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n"),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn arm64_library_matches_x86_64_build() {
    let Some(b) = build() else { return };
    let (cx, ox, ex) = run(b, &b.x64, &[], &[]);
    assert_eq!(cx, 0, "x86_64 run failed:\n{ox}\n{ex}");
    let (ca, oa, ea) = run(b, &b.arm64, &[], &[]);
    println!("--- arm64 (translated) ---\n{oa}");
    assert_eq!(ca, 0, "arm64 run failed:\n{oa}\n{ea}");
    assert!(oa.contains("signal: caught 11 at 0x10"), "{oa}");
    assert!(oa.contains("signal: usr1 handled 10"), "{oa}");
    assert!(
        oa.contains(
            "signal: 2 of 2 on the alternate stack, 2 of 2 contexts, stack kept, flags kept"
        ),
        "{oa}"
    );
    assert!(
        oa.contains("signal: 20 faults below a handler, 20 kept, 20 flagged, 20 refused"),
        "{oa}"
    );
    assert!(oa.contains("signal: ill 4 code 1"), "{oa}");
    assert!(oa.contains("signal: host faults 2000 of 2000"), "{oa}");
    assert!(
        oa.contains("stack overflow: 10 of 10 on the alternate stack, 10 sorted"),
        "{oa}"
    );
    assert!(oa.contains("add(4,5) -> 28"), "{oa}");
    assert!(oa.contains("stack bounds main=1 thread=1"), "{oa}");
    assert!(
        oa.contains("code bytes: memcpy 1 memcmp 1 write 1 thread 1"),
        "{oa}"
    );
    assert!(oa.contains("runtime code: 1 2 3 4 5 5"), "{oa}");
    assert!(oa.contains("lse: 4 threads counted 80000"), "{oa}");
    assert!(oa.trim_end().ends_with("done"), "{oa}");
    let (lx, la): (Vec<&str>, Vec<&str>) = (ox.lines().collect(), oa.lines().collect());
    for (i, (x, a)) in lx.iter().zip(la.iter()).enumerate() {
        assert_eq!(x, a, "line {i} differs\nx86_64:\n{ox}\narm64:\n{oa}");
    }
    assert_eq!(lx.len(), la.len(), "x86_64:\n{ox}\narm64:\n{oa}");
    assert!(
        ea.contains("log 7 ok 0.25"),
        "liblog through the host: {ea}"
    );
}

/// arm64 code that exhausts its stack without a handler: the process ends by
/// SIGSEGV, with a report that names the cause (ADR 0232).
#[test]
fn unhandled_arm64_stack_overflow_is_reported() {
    let Some(b) = build() else { return };
    let (c, o, e) = run(b, &b.arm64, &["overflow"], &[]);
    let want = andruna_lx::signal::signal_exit_code(11) as i32;
    assert_eq!(c, want, "{o}\n{e}");
    assert!(e.contains("stack overflow: the thread's"), "{e}");
    assert!(e.contains("terminated by signal 11"), "{e}");
}

/// arm64 code that reads a bad address without a handler: the process ends
/// at once by SIGSEGV, with the guest's registers in the report (issue 149:
/// it ended with 0xC0000005, seconds later).
#[test]
fn unhandled_arm64_fault_ends_by_its_signal() {
    let Some(b) = build() else { return };
    let (c, o, e) = run(b, &b.arm64, &["fault"], &[]);
    let want = andruna_lx::signal::signal_exit_code(11) as i32;
    assert_eq!(c, want, "{o}\n{e}");
    assert!(!o.contains("not reached"), "{o}");
    assert!(e.contains("SIGSEGV: guest read at 0x10"), "{e}");
    assert!(e.contains("terminated by signal 11"), "{e}");
}

/// A fault in a host function arm64 code called (issue 132, a `memmove`):
/// the report names the call with its arguments and the caller's place in
/// its library, the memory around the address and the registers.
#[test]
fn a_fault_in_a_called_host_function_names_the_arm64_caller() {
    let Some(b) = build() else { return };
    let (c, o, e) = run(b, &b.arm64, &["host-fault"], &[]);
    let want = andruna_lx::signal::signal_exit_code(11) as i32;
    assert_eq!(c, want, "{o}\n{e}");
    assert!(!o.contains("not reached"), "{o}");
    assert!(e.contains("guest fault 0xc0000005"), "{e}");
    assert!(
        e.contains("arm64: called from translated arm64 code: 0x"),
        "{e}"
    );
    assert!(e.contains("(0x18, "), "{e}");
    let lr = e
        .lines()
        .find(|l| l.contains("arm64: #0 lr 0x"))
        .unwrap_or_else(|| panic!("no caller: {e}"));
    assert!(lr.contains("libxlt.so+0x"), "{lr}");
    assert!(e.contains("memory at the address: 0x0+"), "{e}");
    assert!(e.contains("  fault code: "), "{e}");
    assert!(e.contains("  fault rax "), "{e}");
}

#[test]
fn arm64_library_runs_with_precise_faults() {
    let Some(b) = build() else { return };
    let (c, o, e) = run(b, &b.arm64, &[], &[("ANDRUNA_XLATE_PRECISE", "1")]);
    assert_eq!(c, 0, "{o}\n{e}");
    assert!(o.contains("signal: caught 11 at 0x10"), "{o}");
    assert!(o.contains("signal: host faults 2000 of 2000"), "{o}");
}

/// The compute benchmark, translated against native: prints the ratio
/// (`cargo test -p andruna-linker --release --test xlate -- --ignored
/// --nocapture`).
#[test]
#[ignore]
fn benchmark_translated_against_native() {
    let Some(b) = build() else { return };
    let rounds = std::env::var("XLT_ROUNDS").unwrap_or_else(|_| "2000".into());
    let secs = |lib: &Path, parts: &str, env: &[(&str, &str)]| -> (f64, String) {
        let (c, o, e) = run(b, lib, &["bench", &rounds, parts], env);
        assert_eq!(
            c, 0,
            "{o}
{e}"
        );
        let line = o
            .lines()
            .find(|l| l.starts_with("bench"))
            .expect("bench line")
            .to_string();
        let t: f64 = line.rsplit('=').next().unwrap().parse().unwrap();
        (t, line)
    };
    let (n, ln) = secs(&b.x64, "7", &[]);
    let (t, lt) = secs(&b.arm64, "7", &[]);
    let (p, lp) = secs(&b.arm64, "7", &[("ANDRUNA_XLATE_PRECISE", "1")]);
    let (q, lq) = secs(&b.arm64, "7", &[("ANDRUNA_XLATE_INEXACT_NANS", "1")]);
    println!("native x86_64:            {ln}");
    println!("translated arm64:         {lt} ({:.2}x native time)", t / n);
    println!("translated, precise:      {lp} ({:.2}x native time)", p / n);
    println!("translated, inexact NaNs: {lq} ({:.2}x native time)", q / n);
    for (part, name) in [
        ("1", "hash"),
        ("2", "insertion sort"),
        ("4", "Mandelbrot"),
        ("8", "libc calls"),
    ] {
        let (n, _) = secs(&b.x64, part, &[]);
        let (t, _) = secs(&b.arm64, part, &[]);
        println!(
            "  {name}: native {n:.4} s, translated {t:.4} s ({:.2}x)",
            t / n
        );
    }
    assert_eq!(ln.split(' ').nth(1), lt.split(' ').nth(1), "same result");
}

/// The second run of a library translates the blocks of the first one
/// ahead, in the background (warm.rs): a first call made after the
/// library has been loaded for a while does not wait for the JIT.
#[test]
fn second_run_translates_ahead() {
    let Some(b) = build() else { return };
    let cache = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("xlate-warm-cache");
    let _ = std::fs::remove_dir_all(&cache);
    let cache_s = cache.display().to_string();
    let first_call = |env: &[(&str, &str)]| -> f64 {
        let mut e = vec![("ANDRUNA_XLATE_CACHE_DIR", cache_s.as_str())];
        e.extend_from_slice(env);
        let (c, o, err) = run(b, &b.arm64, &["firstcall", "500"], &e);
        assert_eq!(c, 0, "{o}\n{err}");
        let line = o
            .lines()
            .find(|l| l.starts_with("firstcall"))
            .expect("firstcall line");
        line.rsplit('=').next().unwrap().parse().unwrap()
    };
    let cold = first_call(&[]);
    let blocks = std::fs::read_dir(&cache)
        .unwrap()
        .flatten()
        .map(|d| d.path().join("blocks"))
        .find(|p| p.is_file())
        .expect("a blocks record");
    let n = std::fs::read_to_string(&blocks).unwrap().lines().count() - 1;
    let warm = first_call(&[]);
    let off = first_call(&[("ANDRUNA_XLATE_WARM", "0")]);
    println!(
        "first call: first run {:.3} ms, second run {:.3} ms, second run without translation ahead {:.3} ms ({n} blocks recorded)",
        cold * 1e3,
        warm * 1e3,
        off * 1e3
    );
    assert!(n > 10, "blocks recorded: {n}");
    assert!(warm < cold / 2.0, "cold {cold} warm {warm}");
}
