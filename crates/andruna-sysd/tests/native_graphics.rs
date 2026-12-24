//! Phase 5: the NDK's graphics paths for native games (ADR 0121).
//!
//! `tests/native-graphics` builds one NativeActivity in two packages:
//! `native-graphics-cpu.apk` draws with `ANativeWindow_lock` in RGB_565 and
//! `native-graphics-egl.apk` with EGL and GLES 2. In both, the window's
//! buffers are a quarter of the window in each direction
//! (`ANativeWindow_setBuffersGeometry`, stretched by the compositor), every
//! frame is drawn from an `AChoreographer` frame callback, and the right
//! half of the picture is green only when an `android.graphics.Bitmap`
//! filled through libjnigraphics' `AndroidBitmap_lockPixels` reads back
//! its color. The test checks the left half (blue) and the right half
//! (green) of each window's screenshot, away from the middle, so a buffer
//! shown unstretched (in the top left quarter) fails.
//!
//! `native-graphics-sc.apk` draws as the cpu one and shows a layer of its
//! own in the middle of the window (`ASurfaceControl_createFromWindow`,
//! `ASurfaceTransaction_setBuffer` with an `AHardwareBuffer`), holding a
//! 128x128 PNG asset decoded by `AImageDecoder`: the test checks the four
//! quadrants' colors there and the transaction's completion callback.
//!
//! `native-graphics-vk.apk` draws the same picture with Vulkan, loaded as an
//! engine does, where the system reports it (ADR 0265), and through the CPU
//! where it does not; both are the picture only when the features and the
//! library agree. With `ANDRUNA_REQUIRE_VULKAN=1` it must be Vulkan. It is
//! started again after the user turned Vulkan off, and on again, while the
//! system server runs.
//!
//! Needs what crates/andruna-sysd/tests/native_app.rs needs; skipped
//! without it unless `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_compositor::sys::gfx::Image;
use andruna_sysd::apps::store::{DatabaseStore, RecordStore};
use andruna_sysd::binder::{Binder, ServiceManagerConfig};
use andruna_sysd::input::{InputConfig, InputServices, InputSetup};
use andruna_sysd::supervisor::FrameworkRuntime;
use andruna_sysd::{Activity, Layout, Supervisor};

mod common;

const BLUE: (u8, u8, u8) = (0, 0, 255);
const GREEN: (u8, u8, u8) = (0, 255, 0);

fn framework_missing(what: &str) {
    if std::env::var_os("ANDRUNA_REQUIRE_FRAMEWORK").is_some() {
        panic!("{what}");
    }
    eprintln!("skipped: {what}");
}

struct KillOnDrop(std::process::Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn rgb(img: &Image, x: u32, y: u32) -> (u8, u8, u8) {
    let i = ((y * img.width + x) * 4) as usize;
    (img.bgra[i + 2], img.bgra[i + 1], img.bgra[i])
}

fn near(a: (u8, u8, u8), b: (u8, u8, u8), tol: u8) -> bool {
    a.0.abs_diff(b.0) <= tol && a.1.abs_diff(b.1) <= tol && a.2.abs_diff(b.2) <= tol
}

/// Blue at three quarters down the left half, green at three quarters
/// down the right half (outside the buffer's quarter if it were not
/// stretched).
fn drawn(img: &Image) -> Result<(), String> {
    let (w, h) = (img.width, img.height);
    for (x, y, want, what) in [
        (w / 4, h * 3 / 4, BLUE, "left half"),
        (w * 3 / 4, h * 3 / 4, GREEN, "right half (the bitmap check)"),
    ] {
        let c = rgb(img, x, y);
        if !near(c, want, 16) {
            return Err(format!("{what} at ({x}, {y}): {c:?}, want {want:?}"));
        }
    }
    Ok(())
}

/// The sc layer: 128x128 in the middle of the window, quadrants magenta,
/// yellow, cyan and white (tests/native-graphics/build.py), above the
/// window's blue and green.
fn layer_shown(img: &Image) -> Result<(), String> {
    let (cx, cy) = (img.width / 2, img.height / 2);
    for (x, y, want, what) in [
        (cx - 32, cy - 32, (255, 0, 255), "top left (magenta)"),
        (cx + 32, cy - 32, (255, 255, 0), "top right (yellow)"),
        (cx - 32, cy + 32, (0, 255, 255), "bottom left (cyan)"),
        (cx + 32, cy + 32, (255, 255, 255), "bottom right (white)"),
    ] {
        let c = rgb(img, x, y);
        if !near(c, want, 16) {
            return Err(format!("layer {what} at ({x}, {y}): {c:?}"));
        }
    }
    // Outside the layer: the window's own content.
    let c = rgb(img, cx - 80, cy);
    if !near(c, BLUE, 16) {
        return Err(format!(
            "left of the layer at ({}, {cy}): {c:?}, want blue",
            cx - 80
        ));
    }
    Ok(())
}

fn write_png(path: &Path, img: &Image) {
    let f = std::fs::File::create(path).unwrap();
    let mut e = png::Encoder::new(std::io::BufWriter::new(f), img.width, img.height);
    e.set_color(png::ColorType::Rgb);
    e.set_depth(png::BitDepth::Eight);
    let mut w = e.write_header().unwrap();
    let rgb: Vec<u8> = img
        .bgra
        .chunks_exact(4)
        .flat_map(|p| [p[2], p[1], p[0]])
        .collect();
    w.write_image_data(&rgb).unwrap();
}

#[test]
fn native_window_choreographer_and_bitmaps() {
    run(false);
}

/// A GL thread drawing continuously beside HWUI drawing every frame
/// (`tests/window-activity/window_glbench.apk`): the frame times of both,
/// printed for docs/plan/quality-debt.md (the global ANGLE lock). Run on
/// demand: `cargo test -p andruna-sysd --test native_graphics -- --ignored`;
/// with `ANDRUNA_GLBENCH_SOLO=1` the view is drawn once (the GL thread
/// alone).
#[test]
#[ignore]
fn gl_thread_and_hwui_frame_times() {
    run(true);
}

fn run(bench: bool) {
    let Some((art, _)) = common::guest() else {
        return;
    };
    let system = std::env::var_os("ANDRUNA_SYSTEM_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| common::repo().join(r"out\guest\x64\system-root"));
    if let Err(e) = andruna_sysd::framework_files(&art) {
        framework_missing(&format!("the framework is not staged: {e}"));
        return;
    }
    let Some(app) = common::app_exe_quiet() else {
        common::missing("andruna-app.exe");
        return;
    };
    let Some(sm_cfg) = ServiceManagerConfig::in_system_root(
        std::env::var_os("ANDRUNA_ELF")
            .map(PathBuf::from)
            .unwrap_or_else(|| app.with_file_name("andruna-elf.exe")),
        &system,
    )
    .filter(|c| c.elf_runner.is_file()) else {
        framework_missing("servicemanager or andruna-elf is not built");
        return;
    };
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "andruna-sysd-native-graphics-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let _ = andruna_sysd::log::init(&root, "sysd");
    eprintln!("log: {}", root.join("sysd.log").display());
    let layout = Layout::new(root.clone());
    let Some(mut config) = common::host_config(&root, &art, true) else {
        return;
    };
    common::stage_graphics(&system, &config.exe);
    // The benchmark reports on standard output (System.out, at info).
    config.environment.push("ANDRUNA_LOG_PRIORITY=I".into());
    let binder = Binder::start(&format!(
        r"\\.\pipe\Andruna.binder.native-graphics.{}",
        std::process::id()
    ))
    .unwrap();
    let sm = KillOnDrop(
        binder
            .start_servicemanager(&sm_cfg, &root.join("servicemanager-root"))
            .expect("servicemanager starts"),
    );
    let _inputd = InputConfig::beside(&sm_cfg).map(|cfg| {
        InputServices::start(
            &binder,
            &cfg,
            &root.join("inputd-root"),
            &InputSetup::current(),
        )
        .expect("andruna_inputd starts")
    });
    let store = Arc::new(andruna_sysd::open_store(&layout, false).unwrap());
    let supervisor = Arc::new(
        Supervisor::with(
            config,
            layout.clone(),
            Box::new(DatabaseStore::new(
                store.clone(),
                RecordStore::new(layout.clone()),
            )),
            Arc::new(Activity::new(Duration::from_secs(3600))),
        )
        .unwrap(),
    );
    supervisor.enable_framework(FrameworkRuntime::new(
        binder.server().clone(),
        system
            .join("lib64")
            .is_dir()
            .then(|| std::path::absolute(&system).unwrap()),
        vec!["servicemanager.ready=true".into()],
    ));

    if bench {
        let name = if std::env::var_os("ANDRUNA_GLBENCH_SOLO").is_some() {
            "window_glbench_solo.apk"
        } else {
            "window_glbench.apk"
        };
        let apk = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(r"..\..\tests\window-activity")
            .join(name);
        let report = store.install(&[apk]).expect("install");
        let package = report.record.package.clone();
        supervisor.start(&package).expect("start");
        let end = Instant::now() + Duration::from_secs(120);
        let line = loop {
            let log = std::fs::read_to_string(root.join("sysd.log")).unwrap_or_default();
            if let Some(l) = log
                .lines()
                .find(|l| l.contains("glbench: gl draw") && l.contains("System.out"))
            {
                break l.to_string();
            }
            assert!(
                !log.contains(&format!("event=app_crashed package={package}")),
                "{package} crashed"
            );
            assert!(Instant::now() < end, "no glbench report");
            std::thread::sleep(Duration::from_millis(200));
        };
        let i = line.find("glbench:").unwrap();
        println!("{}", line[i..].trim_end_matches('"'));
        supervisor.shutdown();
        drop(_inputd);
        drop(sm);
        return;
    }
    let settings = root.join("system").join("graphics-settings.txt");
    let mut read = 0;
    for (mode, vulkan) in [
        ("cpu", ""),
        ("egl", ""),
        ("sc", ""),
        ("vk", ""),
        ("vk", "no"),
        ("vk", "yes"),
    ] {
        if !vulkan.is_empty() {
            std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
            std::fs::write(&settings, format!("vulkan={vulkan}\n")).unwrap();
            supervisor
                .stop("org.andruna.nativegraphics.vk")
                .expect("stop");
        }
        let package = format!("org.andruna.nativegraphics.{mode}");
        let apk = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(r"..\..\tests\native-graphics")
            .join(format!("native-graphics-{mode}.apk"));
        let report = store.install(&[apk]).expect("install");
        assert_eq!(report.record.package, package);
        let t = Instant::now();
        supervisor.start(&package).expect("start");
        let window = supervisor
            .windows()
            .window_of(&package)
            .expect("a task window for the package");
        let end = Instant::now() + Duration::from_secs(120);
        let shot = loop {
            let log = std::fs::read_to_string(root.join("sysd.log")).unwrap_or_default();
            assert!(
                !log.contains(&format!("event=app_crashed package={package}")),
                "{package} crashed (log {})",
                root.join("sysd.log").display()
            );
            if let Ok(img) = supervisor.windows().screenshot(window) {
                let shown = drawn(&img).and_then(|()| {
                    if mode != "sc" {
                        return Ok(());
                    }
                    layer_shown(&img)?;
                    if !log.contains("surface transaction complete: 1 controls") {
                        return Err("no completion callback of the transaction".into());
                    }
                    Ok(())
                });
                match shown {
                    Ok(()) => break img,
                    Err(e) if Instant::now() > end => {
                        let failed = root.join(format!("{mode}_failed.png"));
                        write_png(&failed, &img);
                        panic!("{package}: {e} ({})", failed.display());
                    }
                    Err(_) => {}
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        write_png(&root.join(format!("{mode}.png")), &shot);
        if mode == "sc" {
            let log = std::fs::read_to_string(root.join("sysd.log")).unwrap_or_default();
            assert!(
                log.contains("image decoder: 128x128 image/png"),
                "AImageDecoder's header (log {})",
                root.join("sysd.log").display()
            );
        }
        if mode == "vk" {
            let log = std::fs::read_to_string(root.join("sysd.log")).unwrap_or_default();
            // This start's part of the log.
            let new = log.get(read..).unwrap_or_default();
            read = log.len();
            for l in new.lines().filter(|l| l.contains("vulkan: ")) {
                eprintln!("{l}");
            }
            let with = new.contains("first frame from AChoreographer: vulkan");
            assert!(
                if vulkan == "no" {
                    !with && new.contains("vulkan: level 0, version 1.0.3 0")
                } else {
                    with || std::env::var_os("ANDRUNA_REQUIRE_VULKAN").is_none()
                },
                "vulkan={vulkan:?}: drawn with Vulkan: {with} (log {})",
                root.join("sysd.log").display()
            );
        }
        println!(
            "native graphics {mode} {vulkan}: start to the stretched frame with the bitmap check on screen {:.1} ms",
            t.elapsed().as_secs_f64() * 1000.0
        );
    }

    supervisor.shutdown();
    drop(_inputd);
    drop(sm);
}
