//! Runs the guest test program (`tests/guest/vk_test.c`, Android ELF built
//! by `tools/build_guest.py`) through andruna-linker with this crate's host
//! functions, on the PC's own Vulkan driver.
//!
//! Skips without the guest build or without a usable driver, unless
//! `ANDRUNA_REQUIRE_VULKAN=1`. `ANDRUNA_GUEST_ROOT` names the folder of the
//! guest stages (default `out/guest`) for the runs as a library.

use std::path::PathBuf;
use std::process::Command;

fn arch() -> &'static str {
    if cfg!(target_arch = "x86_64") {
        "x64"
    } else {
        "arm64"
    }
}

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn skip(why: &str) {
    assert!(
        std::env::var_os("ANDRUNA_REQUIRE_VULKAN").is_none(),
        "{why} and ANDRUNA_REQUIRE_VULKAN is set"
    );
    eprintln!("skipped: {why}");
}

/// Whether the PC gives apps Vulkan, as an app process asks.
fn usable() -> bool {
    let best = andruna_vulkan::instance::best_device();
    if best.is_none() {
        skip("no usable Vulkan driver");
    }
    best.is_some()
}

/// Runs a program of the guest build with `args`: exit code and log.
fn run(program: &str, args: &[String]) -> Option<(Option<i32>, String)> {
    let out = repo().join("out/vulkan").join(arch());
    let exe = out.join("tests").join(program);
    if !exe.is_file() {
        skip(&format!("{} is missing", exe.display()));
        return None;
    }
    let guest = std::env::var_os("ANDRUNA_GUEST_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo().join("out/guest"))
        .join(arch());
    let tmp = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let o = Command::new(env!("CARGO_BIN_EXE_andruna-vulkan-run"))
        .arg("-L")
        .arg(out.join("guest"))
        .arg("-L")
        .arg(repo().join("out/gles").join(arch()).join("guest"))
        .arg("-L")
        .arg(guest.join("sysroot/usr/lib"))
        .arg("-L")
        .arg(guest.join("art-root/lib64"))
        .arg("--root")
        .arg(tmp.join("vulkan-root"))
        .arg(&exe)
        .args(args)
        .env("ANDRUNA_XLATE_CACHE_DIR", tmp.join("vulkan-xlate"))
        .env("ANDRUNA_VULKAN_TRACE", "1")
        .output()
        .expect("andruna-vulkan-run starts");
    let log = String::from_utf8_lossy(&o.stderr).into_owned();
    eprintln!("{log}");
    Some((o.status.code(), log))
}

/// Callbacks, instance and device rules, a pipeline drawn and read back on
/// 0, 1 and many swapchains, resize, replaced swapchains, two windows in
/// one present, devices destroyed and made again.
#[test]
fn guest_program_draws_with_vulkan() {
    if !usable() {
        return;
    }
    let Some((code, log)) = run("vk_test", &[]) else {
        return;
    };
    assert_eq!(code, Some(0), "vk_test failed (tests/guest/vk_test.c)");
    assert!(log.contains("320x200 format 37 mode 2"), "{log}");
    assert!(log.contains("64x48 format 43 mode 1"), "{log}");
}

/// The same as a library of either architecture: arm64 code runs
/// translated on x64, with its callbacks called by the driver.
#[test]
fn guest_libraries_of_both_architectures_draw_with_vulkan() {
    if !usable() {
        return;
    }
    let archs: &[&str] = if arch() == "x64" {
        &["x64", "arm64"]
    } else {
        &["arm64"]
    };
    for a in archs {
        let lib = repo().join("out/vulkan").join(a).join("tests/libvktest.so");
        if !lib.is_file() {
            skip(&format!("{} is missing", lib.display()));
            continue;
        }
        let Some((code, _)) = run("vk_host", &[lib.display().to_string()]) else {
            return;
        };
        assert_eq!(code, Some(0), "{a}: vk_test failed (tests/guest/vk_test.c)");
    }
}
