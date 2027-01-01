//! Child processes (ADR 0225): a guest program and a Java program start
//! `/system/bin/getprop` and read its output, the Java program also
//! through the shell (`/system/bin/sh`, ADR 0226), and toybox's commands
//! (ADR 0276); a program replaces itself by another; and the honest failures
//! (`fork`, a missing program, a file the app wrote) are what Linux
//! reports.
//!
//! Inputs: the ART root with the framework stage's `system-bin/getprop`
//! and `system-bin/sh` and its toybox
//! (`ANDRUNA_ART_ROOT`, default `out/guest/<arch>/art-root`; `cargo xtask
//! fetch-guest --stage framework`), the sysroot (`out/guest/<arch>/sysroot`)
//! and llvm-mingw (`ANDRUNA_LLVM_MINGW`, default `C:\tools\llvm-mingw`) for
//! the native program; for the Java program also the boot class path
//! classes (`ANDRUNA_S1_OUT`, default `out/s1`), d8 (`ANDRUNA_D8`) and a
//! JDK. Skipped when missing unless `ANDRUNA_REQUIRE_GUEST=1`.

use std::path::{Path, PathBuf};
use std::process::Command;

fn arch() -> &'static str {
    if cfg!(target_arch = "x86_64") {
        "x64"
    } else {
        "arm64"
    }
}

fn triple() -> &'static str {
    if cfg!(target_arch = "x86_64") {
        "x86_64-linux-android29"
    } else {
        "aarch64-linux-android29"
    }
}

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn var_or(name: &str, default: PathBuf) -> PathBuf {
    std::env::var_os(name).map(PathBuf::from).unwrap_or(default)
}

fn skip(what: &Path) -> Option<()> {
    assert!(
        std::env::var_os("ANDRUNA_REQUIRE_GUEST").is_none(),
        "{} is missing",
        what.display()
    );
    eprintln!("skipped: {} is missing", what.display());
    None
}

fn need(paths: &[PathBuf]) -> Option<()> {
    for p in paths {
        if !p.exists() {
            skip(p)?;
        }
    }
    Some(())
}

fn run(cmd: &mut Command) {
    let o = cmd.output().expect("spawn");
    assert!(
        o.status.success(),
        "{cmd:?}\n{}\n{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
}

fn art_root() -> PathBuf {
    var_or(
        "ANDRUNA_ART_ROOT",
        repo().join("out/guest").join(arch()).join("art-root"),
    )
}

fn fresh(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Runs andruna-app; returns the exit code and standard output.
fn app(root: &Path, data: &Path, args: &[&str]) -> (Option<i32>, String) {
    let o = Command::new(env!("CARGO_BIN_EXE_andruna-app"))
        .arg("--art-root")
        .arg(root)
        .arg("--data")
        .arg(data)
        .args(args)
        .output()
        .expect("spawn andruna-app");
    let stdout = String::from_utf8_lossy(&o.stdout).replace("\r\n", "\n");
    eprintln!(
        "andruna-app {args:?}: {:?}\n--- stdout\n{stdout}--- stderr\n{}",
        o.status.code(),
        String::from_utf8_lossy(&o.stderr)
    );
    (o.status.code(), stdout)
}

fn line<'a>(out: &'a str, prefix: &str) -> &'a str {
    out.lines()
        .find(|l| l.starts_with(prefix))
        .unwrap_or_else(|| panic!("no line {prefix:?} in\n{out}"))
}

/// The bracketed value of a line such as `spawn [37] exit-0`.
fn value(l: &str) -> &str {
    let s = l.find('[').map_or(0, |i| i + 1);
    let e = l.find(']').unwrap_or(l.len());
    &l[s..e]
}

#[test]
fn native_program_spawns_getprop_and_fails_honestly() {
    let root = art_root();
    let sysroot = repo().join("out/guest").join(arch()).join("sysroot");
    let llvm = var_or("ANDRUNA_LLVM_MINGW", PathBuf::from(r"C:\tools\llvm-mingw"));
    let lib = sysroot.join("usr/lib");
    let Some(()) = need(&[
        root.join("system-bin/getprop"),
        root.join("system-bin/toybox"),
        lib.join("libc.so"),
        lib.join("crtbegin_dynamic.o"),
        llvm.join("bin/clang.exe"),
    ]) else {
        return;
    };
    let out = fresh("child-native");
    let exe = out.join("spawn");
    let builtins = repo()
        .join("out/guest")
        .join(arch())
        .join("builtins/libclang_rt.builtins.a");
    let mut cc = Command::new(llvm.join("bin/clang.exe"));
    cc.arg(format!("--target={}", triple()))
        .args(["-fuse-ld=lld", "-O2", "-g", "-fPIE", "-pie", "-nostdlib"])
        .arg(format!("--sysroot={}", sysroot.display()))
        .arg("-Wl,--dynamic-linker=/system/bin/linker64")
        .arg(lib.join("crtbegin_dynamic.o"))
        .arg(repo().join("crates/andruna-app/tests/native/spawn.c"))
        .arg(format!("-L{}", lib.display()))
        .arg("-lc");
    if builtins.is_file() {
        cc.arg(&builtins);
    }
    cc.arg(lib.join("crtend_android.o")).arg("-o").arg(&exe);
    run(&mut cc);
    let data = fresh("child-native-data");
    let (code, stdout) = app(&root, &data, &["--exec", &exe.display().to_string()]);
    assert_eq!(code, Some(0));
    assert_eq!(line(&stdout, "fork "), "fork ENOSYS");
    let spawn = line(&stdout, "spawn ");
    assert!(spawn.ends_with(" exit-0"), "{spawn}");
    // A program that becomes another one, twice (ADR 0225, amendment).
    assert_eq!(
        line(&stdout, "in-place "),
        "in-place [here] exit-1",
        "PATH is not in the environment any more"
    );
    assert_eq!(
        line(&stdout, "closed-output "),
        "closed-output [up] running"
    );
    assert_eq!(
        line(&stdout, "closed-output-killed "),
        "closed-output-killed signal-15"
    );
    assert_eq!(line(&stdout, "killed "), "killed [up|] signal-15");
    // The child reads the parent's properties.
    let parent = value(line(&stdout, "parent "));
    assert!(!parent.is_empty());
    assert_eq!(value(spawn), parent);
    assert_eq!(line(&stdout, "missing "), "missing exit-127");
    // EACCES from execve in the child: it exits 13.
    assert_eq!(line(&stdout, "app-file "), "app-file exit-13");
    assert_eq!(line(&stdout, "none "), "none ECHILD");
}

/// The comparisons in `tests/shell/subshells.sh`.
const CASES: usize = 80;

/// Pipelines, subshells, command substitution and background jobs, and the
/// state they get (ADR 0226, amendment): `tests/shell/subshells.sh`.
#[test]
fn the_shell_runs_pipelines_subshells_and_jobs() {
    let root = art_root();
    let Some(()) = need(&[root.join("system-bin/sh"), root.join("system-bin/toybox")]) else {
        return;
    };
    let data = fresh("child-shell-data");
    let dir = data.join("data/local/tmp/shell");
    std::fs::create_dir_all(&dir).unwrap();
    // A checkout can have CRLF line ends, which are not the shell's.
    let script =
        std::fs::read_to_string(repo().join("crates/andruna-app/tests/shell/subshells.sh"))
            .unwrap()
            .replace("\r\n", "\n");
    std::fs::write(dir.join("subshells.sh"), &script).unwrap();
    let sh = root.join("system-bin/sh").display().to_string();
    let (code, stdout) = app(
        &root,
        &data,
        &[
            "--exec",
            &sh,
            "-c",
            "cd /data/local/tmp/shell && sh ./subshells.sh one; echo \"end $?\"",
        ],
    );
    assert_eq!(code, Some(0));
    assert!(!stdout.contains("FAIL"), "{stdout}");
    assert_eq!(line(&stdout, "end "), "end 0");
    let right: usize = line(&stdout, "ok=")[3..].trim().parse().unwrap();
    assert_eq!(right, CASES, "{stdout}");
}

#[test]
fn runtime_exec_and_process_builder_run_getprop() {
    let root = art_root();
    let s1 = var_or("ANDRUNA_S1_OUT", repo().join("out/s1"));
    let boot = s1.join("java/classes/boot");
    let core = s1.join("java/classes/core-oj-classes.jar");
    let d8 = var_or(
        "ANDRUNA_D8",
        s1.join("tools/extracted/android-37.0/lib/d8.jar"),
    );
    let Some(()) = need(&[
        root.join("lib64/libart.so"),
        root.join("system-bin/getprop"),
        root.join("system-bin/sh"),
        root.join("system-bin/toybox"),
        boot.clone(),
        core.clone(),
        d8.clone(),
    ]) else {
        return;
    };
    let src = repo().join("crates/andruna-app/tests/java");
    let out = fresh("child-java");
    std::fs::create_dir_all(out.join("classes")).unwrap();
    run(Command::new("javac")
        .args([
            "-encoding",
            "UTF-8",
            "-source",
            "21",
            "-target",
            "21",
            "--system=none",
        ])
        .arg("--module-path")
        .arg(&boot)
        .args(["-XDstringConcat=inline", "-nowarn", "-d"])
        .arg(out.join("classes"))
        .arg(src.join("ExecMain.java")));
    let classes: Vec<PathBuf> = std::fs::read_dir(out.join("classes"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect();
    run(Command::new("java")
        .arg("-cp")
        .arg(&d8)
        .args([
            "com.android.tools.r8.D8",
            "--release",
            "--min-api",
            "36",
            "--output",
        ])
        .arg(&out)
        .arg("--lib")
        .arg(&core)
        .args(&classes));
    let data = fresh("child-java-data");
    let dex = out.join("classes.dex").display().to_string();
    let (code, stdout) = app(
        &root,
        &data,
        &[
            "--mode",
            "jit",
            "--no-boot-image",
            "--classpath",
            &dex,
            "ExecMain",
        ],
    );
    assert_eq!(code, Some(0));
    let exec = line(&stdout, "exec [");
    assert!(exec.ends_with("] 0"), "{exec}");
    let sdk: u32 = value(exec).parse().expect("an SDK level");
    assert!(sdk > 0);
    assert_eq!(line(&stdout, "builder "), "builder 1 message");
    // `sh -c "echo hi; getprop ro.build.version.sdk"`: the built-in's
    // line, then the program's, which the shell started with vfork.
    assert_eq!(line(&stdout, "shell ["), format!("shell [hi|{sdk}] 0"));
    // The last program's status (getprop's usage error), and exit's.
    assert_eq!(line(&stdout, "shell-status "), "shell-status 1 7");
    assert_eq!(line(&stdout, "missing "), "missing ENOENT");
    // toybox (ADR 0276).
    for want in [
        "files [a|b|c|2 c|2:two|two|one] 0",
        "rename [e] 0",
        "xargs [got x y] 0",
        "find [one] 0",
        "env [value] 0",
        "nice [in] 9",
        "env-missing [env: exec no-such-program: No such file or directory] 127",
        "tar [] 0",
        "untar [a|b] 0",
        "md5sum [900150983cd24fb0d6963f7d28e17f72  -] 0",
        "kept [there|uid=] 3",
        "root-shell [Started|uid=|F*D^W@#FGF 0 0|nested words|F*D^W@#FGF 1 0|F*D^W@#FGF 2 4] 3",
        "installed true []",
    ] {
        let name = want.split(' ').next().unwrap();
        assert_eq!(line(&stdout, &format!("{name} ")), want);
    }
    assert!(stdout.lines().any(|l| l == "exec done"));
}
