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
    let (code, log, _) = run_with(program, args, &[])?;
    Some((code, log))
}

/// The same with environment variables, and its standard output.
fn run_with(
    program: &str,
    args: &[String],
    env: &[(&str, &str)],
) -> Option<(Option<i32>, String, Vec<u8>)> {
    let out = repo().join("out/vulkan").join(arch());
    let exe = out.join("tests").join(program);
    if !exe.is_file() {
        skip(&format!("{} is missing", exe.display()));
        return None;
    }
    let gles = repo().join("out/gles").join(arch()).join("guest");
    let guest = std::env::var_os("ANDRUNA_GUEST_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo().join("out/guest"))
        .join(arch());
    let tmp = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let o = Command::new(env!("CARGO_BIN_EXE_andruna-vulkan-run"))
        .arg("-L")
        .arg(gles.join("vulkan"))
        .arg("-L")
        .arg(gles)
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
        .envs(env.iter().copied())
        .output()
        .expect("andruna-vulkan-run starts");
    let log = String::from_utf8_lossy(&o.stderr).into_owned();
    eprintln!("{log}");
    Some((o.status.code(), log, o.stdout))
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

/// Texels of random blocks of the ten ETC2 and EAC formats: what this crate
/// decodes on a driver without them is what a driver with them gives. The
/// 8-bit formats are exact; the driver's own 11-bit channels may be rounded
/// otherwise on their way to 16 bits.
#[test]
fn decoded_etc2_is_what_hardware_gives() {
    let Some(best) = andruna_vulkan::instance::best_device() else {
        skip("no usable Vulkan driver");
        return;
    };
    let lib = repo()
        .join("out/vulkan")
        .join(arch())
        .join("tests/libvktest.so");
    let args = [lib.display().to_string(), "etc2".to_string()];
    let decode = [("ANDRUNA_VULKAN_ETC2", "decode")];
    let Some((code, log, decoded)) = run_with("vk_host", &args, &decode) else {
        return;
    };
    assert_eq!(code, Some(0), "vk_test etc2, decoded: {log}");
    assert_eq!(log.matches("copies of ETC2 blocks").count(), 20, "{log}");
    const TEXELS: usize = (44 * 28 + 22 * 14) * 3;
    assert_eq!(decoded.len(), 10 * TEXELS * 4);
    if !best.etc2 {
        skip("the driver has no ETC2 to compare with");
        return;
    }
    let (code, log, hardware) = run_with("vk_host", &args, &[]).unwrap();
    assert_eq!(code, Some(0), "vk_test etc2, hardware: {log}");
    assert!(!log.contains("copies of ETC2 blocks"), "{log}");
    assert_eq!(hardware.len(), decoded.len());
    for (k, (d, h)) in decoded
        .chunks(TEXELS * 4)
        .zip(hardware.chunks(TEXELS * 4))
        .enumerate()
    {
        let mut worst = 0;
        let mut differ = 0;
        if k < 6 {
            for (a, b) in d.iter().zip(h) {
                worst = worst.max(a.abs_diff(*b) as u32);
                differ += (a != b) as u32;
            }
        } else {
            for (a, b) in d.chunks(2).zip(h.chunks(2)) {
                let v = |x: &[u8]| {
                    let u = u16::from_le_bytes([x[0], x[1]]);
                    if k & 1 == 1 {
                        u as i16 as i32
                    } else {
                        u as i32
                    }
                };
                worst = worst.max(v(a).abs_diff(v(b)));
                differ += (a != b) as u32;
            }
        }
        let distinct: std::collections::HashSet<_> = h.chunks(4).collect();
        eprintln!(
            "format {}: {differ} differ, by {worst} at most; {} distinct texels",
            147 + k,
            distinct.len()
        );
        assert!(distinct.len() > 300, "format {}: too few texels", 147 + k);
        assert!(worst <= if k < 6 { 0 } else { 1 }, "format {}", 147 + k);
    }
}

/// A device lost after it took a present: Direct3D waits for a frame that
/// never comes. An acquire without a timeout, and one that polls, end with
/// `VK_ERROR_DEVICE_LOST`, and a new device draws into the same window.
#[test]
fn a_lost_device_ends_the_acquire_and_frees_the_window() {
    if !usable() {
        return;
    }
    for args in [&["lost"][..], &["lost", "poll"]] {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        let start = std::time::Instant::now();
        let Some((code, log, _)) = run_with("vk_test", &args, &[("ANDRUNA_VULKAN_LOSE", "6")])
        else {
            return;
        };
        assert_eq!(code, Some(0), "vk_test {args:?}: {log}");
        assert_eq!(log.matches("the device is lost").count(), 1, "{log}");
        eprintln!("{args:?}: {:?}", start.elapsed());
        assert!(start.elapsed().as_secs() < 8, "{:?}", start.elapsed());
    }
}
