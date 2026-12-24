//! Vulkan in an app process (ADR 0265): sysd starts a native guest program
//! (`vk_test window`) in its package's AppContainer, where the Windows
//! loader and the graphics driver load, and the program draws into the task
//! window through `libvulkan.so`, `VK_KHR_android_surface` and
//! `VK_KHR_swapchain`.
//!
//! Inputs: andruna-app (see `common`), ANGLE and the guest GLES build with
//! `vulkan/libvulkan.so` (as `window.rs`), and `vk_test`
//! (`ANDRUNA_VULKAN_TESTS`, default `out/vulkan/<arch>/tests`). Missing
//! inputs, or a PC without a usable Vulkan driver, skip the test unless
//! `ANDRUNA_REQUIRE_VULKAN=1`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_compositor::compositor::WindowId;
use andruna_compositor::geom::Size;
use andruna_compositor::sys::gfx::Image;
use andruna_compositor::sys::win;
use andruna_sysd::appcontainer::{self, Salt};
use andruna_sysd::apps::store::{InstalledPackage, Launchable, Presentation, RecordStore};
use andruna_sysd::{Activity, Layout, Supervisor};

mod common;

fn arch() -> &'static str {
    if cfg!(target_arch = "x86_64") {
        "x64"
    } else {
        "arm64"
    }
}

fn dir_var(var: &str, default: &str) -> PathBuf {
    std::env::var_os(var)
        .map(PathBuf::from)
        .unwrap_or_else(|| common::repo().join(default.replace("<arch>", arch())))
}

fn skip(why: &str) {
    assert!(
        std::env::var_os("ANDRUNA_REQUIRE_VULKAN").is_none(),
        "{why} and ANDRUNA_REQUIRE_VULKAN is set"
    );
    eprintln!("skipped: {why}");
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        if e.file_type().unwrap().is_file() {
            std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
        }
    }
}

struct Installed {
    layout: Layout,
    sup: Arc<Supervisor>,
    package: String,
    salt: Salt,
}

impl Drop for Installed {
    fn drop(&mut self) {
        self.sup.shutdown();
        let _ = appcontainer::uninstall(&self.layout, &self.package, &self.salt);
        let _ = std::fs::remove_dir_all(&self.layout.root);
    }
}

/// Pixels down the left side and the middle, for a failure's message.
fn sketch(img: &Image) -> String {
    let mut out = format!("{}x{}", img.width, img.height);
    for x in [10, 50, 90] {
        out += &format!("\nx {x}%:");
        for y in (1..100).step_by(3) {
            let i = ((y * img.height / 100 * img.width + x * img.width / 100) * 4) as usize;
            out += &format!(
                " {:02x}{:02x}{:02x}",
                img.bgra[i + 2],
                img.bgra[i + 1],
                img.bgra[i]
            );
        }
    }
    out
}

/// Red above, blue below, a green square in the middle, over the whole
/// window (the points are clear of a caption drawn over the content).
fn is_picture(img: &Image) -> bool {
    let rgb = |x: u32, y: u32| {
        let i = ((y * img.height / 100 * img.width + x * img.width / 100) * 4) as usize;
        (img.bgra[i + 2], img.bgra[i + 1], img.bgra[i])
    };
    [10, 90].iter().all(|&x| {
        rgb(x, 32) == (255, 0, 0) && rgb(x, 70) == (0, 0, 255) && rgb(x, 85) == (0, 0, 255)
    }) && rgb(50, 50) == (0, 255, 0)
}

fn wait_for_picture(
    sup: &Supervisor,
    w: WindowId,
    size: Option<(u32, u32)>,
) -> Result<Image, Image> {
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        let img = sup.windows().screenshot(w).expect("screenshot");
        if size.is_none_or(|s| s == (img.width, img.height)) && is_picture(&img) {
            return Ok(img);
        }
        if Instant::now() > end {
            return Err(img);
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}

#[test]
fn a_contained_app_draws_with_vulkan_into_its_task_window() {
    let angle = dir_var("ANDRUNA_ANGLE_DIR", "out/angle/<arch>/bin");
    let gles = dir_var("ANDRUNA_GLES_GUEST", "out/gles/<arch>/guest");
    let program = dir_var("ANDRUNA_VULKAN_TESTS", "out/vulkan/<arch>/tests").join("vk_test");
    if !gles.join("vulkan/libvulkan.so").is_file() || !program.is_file() {
        skip("the guest Vulkan build is missing");
        return;
    }
    let root = appcontainer::ledger::test_data_dir("vulkan-window");
    let _ = std::fs::remove_dir_all(&root);
    let Some(mut config) = common::host_config(&root, &root.join("no-art"), false) else {
        return;
    };
    let install = config.exe.parent().unwrap().to_path_buf();
    if angle.is_dir() {
        copy_dir(&angle, &install.join("angle"));
    }
    copy_dir(&gles, &install.join("gles"));
    copy_dir(&gles.join("vulkan"), &install.join("gles/vulkan"));
    let features = andruna_sysd::vulkan::features(&config.exe);
    if features.is_empty() {
        let _ = std::fs::remove_dir_all(&root);
        skip("no usable Vulkan driver");
        return;
    }
    eprintln!("{features:?}");
    assert!(features.contains(&"android.hardware.vulkan.version=4194307".to_string()));
    config.environment.push("ANDRUNA_VULKAN_TRACE=1".into());
    let logs = std::env::temp_dir().join(format!("andruna-vk-logs-{}", std::process::id()));
    let _ = andruna_sysd::log::init(&logs, "sysd");
    let layout = Layout::new(root);
    let sup = Arc::new(
        Supervisor::with(
            config,
            layout.clone(),
            Box::new(RecordStore::new(layout.clone())),
            Arc::new(Activity::new(Duration::from_secs(3600))),
        )
        .unwrap(),
    );
    let package = format!("org.andruna.test.vulkan.p{}", std::process::id());
    let salt = Salt::generate().unwrap();
    appcontainer::install(&layout, &package, &salt).unwrap();
    let app = appcontainer::app_dir(&layout, &package);
    std::fs::copy(&program, app.join("vk_test")).unwrap();
    RecordStore::write(
        &layout,
        &InstalledPackage {
            name: package.clone(),
            salt: salt.clone(),
            launch: Launchable::Exec {
                program: app.join("vk_test"),
                args: vec!["window".into()],
            },
            mode: "jit".into(),
            permissions: vec![],
            uid: None,
        },
    )
    .unwrap();
    RecordStore::write_presentation(
        &layout,
        &package,
        &Presentation {
            label: Some("Andruna Vulkan".into()),
            icon: None,
            window: true,
        },
    )
    .unwrap();
    let env = Installed {
        layout,
        sup,
        package,
        salt,
    };
    let log = || std::fs::read_to_string(logs.join("sysd.log")).unwrap_or_default();

    let t = Instant::now();
    let (pid, _) = env.sup.start(&env.package).expect("start");
    let wm = env.sup.windows();
    let w = wm.window_of(&env.package).expect("a task window");
    assert!(
        wm.first_frame(w, Duration::from_secs(60)).is_some(),
        "no frame from the app; log:\n{}",
        log()
    );
    eprintln!("start to first frame: {:?}", t.elapsed());
    assert!(
        appcontainer::pid_sid(pid).unwrap().is_some(),
        "the app process is not in an AppContainer"
    );
    if let Err(i) = wait_for_picture(&env.sup, w, None) {
        panic!("not the picture: {}\n{}", sketch(&i), log());
    }

    // The app makes a new swapchain of the new size.
    let hwnd = wm.native_window(w).expect("window handle");
    if wm.window_owner() == andruna_sysd::wm::WindowOwner::App {
        let _physical = win::PhysicalPixels::enter();
        win::set_client_size(win::Hwnd(hwnd), Size::new(420, 560));
    } else {
        let c = wm.compositor().unwrap();
        c.set_client_size(w, Size::new(420, 560)).unwrap();
    }
    if let Err(i) = wait_for_picture(&env.sup, w, Some((420, 560))) {
        panic!(
            "not the picture after the resize: {}\n{}",
            sketch(&i),
            log()
        );
    }

    win::post(win::Hwnd(hwnd), 0x0010 /* WM_CLOSE */);
    let r = env
        .sup
        .wait_exit(&env.package, pid, Duration::from_secs(30))
        .expect("the app ends after its window closed");
    assert!(r.crash.is_none(), "{r:?}\n{}", log());
    for l in log().lines().filter(|l| l.contains("andruna-vulkan")) {
        eprintln!("{l}");
    }
}
