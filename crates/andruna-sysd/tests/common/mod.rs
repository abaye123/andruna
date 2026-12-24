//! Shared by the tests that start real app processes: where andruna-app,
//! the ART root and the test dex files are, and installing a test package.
//!
//! The ART root is `ANDRUNA_ART_ROOT` (default `out/guest/x64/art-root`),
//! the test dex files `ANDRUNA_TEST_DEX` (default `out/s1/java`),
//! andruna-app `ANDRUNA_APP_EXE` (default `target/<profile>/andruna-app.exe`).
//! When one is missing the tests report that and pass, unless
//! `ANDRUNA_REQUIRE_GUEST=1`.

#![allow(dead_code)]

pub mod app_world;
pub mod bluetooth;
pub mod camera_image;
pub mod keyboard;
pub mod printer;
pub mod synthetic_camera;
pub mod wifi;

use std::path::{Path, PathBuf};

use andruna_sysd::Layout;
use andruna_sysd::appcontainer::{self, Salt};
use andruna_sysd::apps::HostConfig;
use andruna_sysd::apps::store::{InstalledPackage, Launchable, RecordStore};

pub fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Whether a test may replace the text the user copied: on GitHub, or when
/// asked for with `ANDRUNA_TEST_CLIPBOARD=1`. Putting it back afterwards is
/// not enough: a test that fails loses it, and so do images and long texts.
pub fn may_use_the_clipboard() -> bool {
    let may = std::env::var_os("GITHUB_ACTIONS").is_some()
        || std::env::var_os("ANDRUNA_TEST_CLIPBOARD").is_some_and(|v| v == "1");
    if !may {
        eprintln!("skipped: replaces the user's clipboard (ANDRUNA_TEST_CLIPBOARD=1 runs it)");
    }
    may
}

pub fn missing(what: &str) -> bool {
    if std::env::var_os("ANDRUNA_REQUIRE_GUEST").is_some() {
        panic!("{what} is missing");
    }
    eprintln!("skipped: {what} is missing");
    true
}

pub fn app_exe() -> Option<PathBuf> {
    let p = app_exe_path();
    if p.is_file() {
        Some(p)
    } else {
        missing("andruna-app.exe");
        None
    }
}

/// andruna-app if it is built, without reporting a skip.
pub fn app_exe_quiet() -> Option<PathBuf> {
    let p = app_exe_path();
    p.is_file().then_some(p)
}

/// `ANDRUNA_APP_EXE`, else `target/<profile>/andruna-app.exe`, else the
/// same under a target triple (`target/<triple>/<profile>`, as a build with
/// `--target` leaves it). The first that exists wins; when none does, the
/// plain path is returned so the skip message names it.
fn app_exe_path() -> PathBuf {
    if let Some(p) = std::env::var_os("ANDRUNA_APP_EXE") {
        return PathBuf::from(p);
    }
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo().join("target"));
    let plain = target.join(profile).join("andruna-app.exe");
    if plain.is_file() {
        return plain;
    }
    std::fs::read_dir(&target)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path().join(profile).join("andruna-app.exe"))
        .find(|p| p.is_file())
        .unwrap_or(plain)
}

/// ART root and the test dex directory, or None (skipped).
pub fn guest() -> Option<(PathBuf, PathBuf)> {
    let root = std::env::var_os("ANDRUNA_ART_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo().join(r"out\guest\x64\art-root"));
    let dex = std::env::var_os("ANDRUNA_TEST_DEX")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo().join(r"out\s1\java"));
    if !root.join(r"lib64\libart.so").is_file() || !dex.join("hello.dex").is_file() {
        missing("the ART root or the test dex files");
        return None;
    }
    Some((std::path::absolute(root).unwrap(), dex))
}

/// Copies andruna-app into `<root>\install` (the install directory, which
/// sysd grants to the runtime capability) and returns the host config.
/// WebView2's loader goes with it, where the installer puts it: the GNU
/// builds open it beside the executable (andruna-webview's build script
/// leaves it beside the built one), the MSVC builds link it statically.
///
/// It also gives this process's supervisors a PC without a Wi-Fi adapter and
/// a Bluetooth radio: the system server asks for their state when it starts,
/// and a test must not depend on the PC's, or touch them. A test of one
/// brings its own ([`andruna_sysd::Supervisor::set_wifi`],
/// [`andruna_sysd::Supervisor::set_bluetooth`]).
pub fn host_config(root: &Path, art_root: &Path, map_boot_image: bool) -> Option<HostConfig> {
    andruna_sysd::wifi_join::set_default(wifi::PlayedRadio::default().parts());
    andruna_sysd::bluetooth::set_default(std::sync::Arc::new(bluetooth::NoRadio));
    let src = app_exe()?;
    let install = root.join("install");
    std::fs::create_dir_all(&install).unwrap();
    let exe = install.join("andruna-app.exe");
    // A second supervisor over the same root: the first one's processes may
    // still be ending and hold the file.
    if !exe.is_file() {
        std::fs::copy(&src, &exe).unwrap();
        let loader = src.with_file_name("WebView2Loader.dll");
        if loader.is_file() {
            std::fs::copy(&loader, install.join("WebView2Loader.dll")).unwrap();
        }
    }
    Some(HostConfig {
        exe,
        art_root: art_root.to_path_buf(),
        map_boot_image,
        runtime_options: vec![],
        environment: std::env::var("ANDRUNA_APP_ENV")
            .ok()
            .map(|v| v.split(';').map(str::to_string).collect())
            .unwrap_or_default(),
    })
}

/// Installs a package as the package manager will: profile and
/// directories, code, record. `dex: None` makes a framework package.
pub fn install(
    layout: &Layout,
    name: &str,
    dex: Option<&Path>,
    class: &str,
    args: &[&str],
) -> Salt {
    let salt = Salt::generate().unwrap();
    appcontainer::install(layout, name, &salt).unwrap();
    let launch = match dex {
        Some(dex) => {
            let code = appcontainer::app_dir(layout, name).join(dex.file_name().unwrap());
            std::fs::copy(dex, &code).unwrap();
            Launchable::Main {
                code: vec![code],
                class: class.into(),
                args: args.iter().map(|a| a.to_string()).collect(),
            }
        }
        None => Launchable::Framework,
    };
    RecordStore::write(
        layout,
        &InstalledPackage {
            name: name.into(),
            salt: salt.clone(),
            launch,
            mode: "jit".into(),
            permissions: vec![],
            uid: None,
        },
    )
    .unwrap();
    salt
}

/// The graphics libraries where the installed runtime has them (ADR 0076):
/// libhwui.so and the libraries it links in the system root's `lib64`, from
/// the hwui stage's output (`out/guest/x64/hwui/out`, `cargo xtask
/// fetch-guest --stage hwui`) when the system root does not have them, and
/// andruna-gles' guest libraries in `gles` beside andruna-app
/// (`ANDRUNA_GLES_GUEST`, default `out/gles/x64/guest`). Without them the
/// framework processes run without the android.graphics natives.
/// Copies `from` to `to` unless `to` already has the same bytes: the
/// system root is shared by the tests of a binary, and an app process of
/// an earlier test may still have the library mapped while it exits
/// (Windows refuses to write a mapped file).
fn copy_if_changed(from: &Path, to: &Path) {
    if std::fs::read(to).ok() == Some(std::fs::read(from).unwrap()) {
        return;
    }
    std::fs::copy(from, to).unwrap();
}

pub fn stage_graphics(system: &Path, app_exe: &Path) {
    let hwui = repo().join(r"out\guest\x64\hwui\out");
    let lib = system.join("lib64");
    if hwui.join("libhwui.so").is_file() && lib.is_dir() {
        for f in [
            "libhwui.so",
            "libandruna_overlay.so",
            "libgui.so",
            "libui.so",
            "libnativewindow.so",
            "libnativedisplay.so",
        ] {
            copy_if_changed(&hwui.join(f), &lib.join(f));
        }
        // Andruna's view natives (ADR 0085), in hwui
        // outputs that have them.
        for f in ["libandruna_view.so"] {
            if hwui.join(f).is_file() {
                copy_if_changed(&hwui.join(f), &lib.join(f));
            }
        }
    }
    let gles = std::env::var_os("ANDRUNA_GLES_GUEST")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo().join(r"out\gles\x64\guest"));
    if gles.join("libEGL.so").is_file() {
        let dst = app_exe.with_file_name("gles");
        std::fs::create_dir_all(&dst).unwrap();
        for e in std::fs::read_dir(&gles).unwrap().flatten() {
            if e.path().extension().is_some_and(|x| x == "so") {
                copy_if_changed(&e.path(), &dst.join(e.file_name()));
            }
        }
        // libvulkan.so has its own directory (ADR 0265).
        let vulkan = gles.join("vulkan").join("libvulkan.so");
        if vulkan.is_file() {
            std::fs::create_dir_all(dst.join("vulkan")).unwrap();
            copy_if_changed(&vulkan, &dst.join("vulkan").join("libvulkan.so"));
        }
    }
    // ANGLE in `angle` beside andruna-app, as installed (ADR 0076): with
    // the guest GLES libraries staged, HWUI needs an EGL display.
    let angle = std::env::var_os("ANDRUNA_ANGLE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo().join(r"out\angle\x64\bin"));
    if angle.join("libGLESv2.dll").is_file() {
        let dst = app_exe.with_file_name("angle");
        std::fs::create_dir_all(&dst).unwrap();
        for e in std::fs::read_dir(&angle).unwrap().flatten() {
            if e.path().extension().is_some_and(|x| x == "dll") {
                copy_if_changed(&e.path(), &dst.join(e.file_name()));
            }
        }
    }
}

/// A private, empty data root for a test under the temporary directory.
/// It first forbids [`andruna_sysd::Layout::for_current_user`] in this
/// process, so nothing the test runs can reach the user's real data.
pub fn private_root(tag: &str) -> PathBuf {
    andruna_sysd::Layout::forbid_current_user();
    let root = std::env::temp_dir().join(format!("andruna-test-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    root
}
