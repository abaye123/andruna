//! Phase 3: an Activity's UI drawn into its Windows task window (ADR 0085,
//! ADR 0086, docs/plan/phase3/window-surfaces.md).
//!
//! `tests/window-activity/window.apk` (`MainActivity`: a teal background
//! and a centered TextView with a Hebrew and an English line) is installed
//! through sysd's store and started through the supervisor (StartPackage's
//! path). sysd opens the task window and hands the app process its main
//! surface; the system server's window service gets the `window` line,
//! answers `addToDisplay` (with the task window's InputChannel) and
//! `relayout` (frame, no insets, a SurfaceControl naming the surface);
//! the app's Andruna view natives give ViewRootImpl's Surface that surface
//! and HWUI draws into it. The test waits for onResume, the window
//! service's `drawn` report and the compositor's first frame, then takes a
//! screenshot (`PrintWindow` with full content) and checks it: the
//! background at the window's edges, white text in the middle, and, when
//! `tests/window-activity/reference/window_<device>.png` exists, the whole
//! image against it (a pixel differs when a channel differs by more than
//! 16; at most 2% may differ). Without a reference the screenshot is
//! written into the test's root as the candidate.
//!
//! Needs everything `tests/headless.rs` needs, the hwui stage's outputs
//! with libandruna_view.so (libandroid.so is the framework stage's), the guest GLES libraries and
//! ANGLE (`ANDRUNA_ANGLE_DIR`, default `out/angle/x64/bin`). Missing pieces
//! skip the test unless `ANDRUNA_REQUIRE_FRAMEWORK=1`. `ANDRUNA_GLES_DEVICE=warp`
//! selects WARP (CI).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_compositor::compositor::WindowId;
use andruna_compositor::config::WindowLayout;
use andruna_compositor::geom::Size;
use andruna_compositor::sys::gfx::Image;
use andruna_compositor::sys::win;
use andruna_sysd::apps::store::{DatabaseStore, RecordStore};
use andruna_sysd::binder::{Binder, ServiceManagerConfig};
use andruna_sysd::input::{InputConfig, InputServices, InputSetup};
use andruna_sysd::supervisor::FrameworkRuntime;
use andruna_sysd::{Activity, Layout, Supervisor};

mod common;

const PACKAGE: &str = "org.andruna.window";
const PACKAGE_CC: &str = "org.andruna.window.cc";
const PACKAGE_DIALOG: &str = "org.andruna.window.dialog";
/// MainActivity.BACKGROUND.
const BACKGROUND: (u8, u8, u8) = (0x00, 0x89, 0x7B);
/// MainActivity.TOP_BAR: the app's top bar, 24 dp at the top of its
/// content, padded by the status bars' insets only (`statusBarsPadding`).
const TOP_BAR: (u8, u8, u8) = (0xFF, 0xC1, 0x07);
/// MainActivity's top bar height in dp.
const TOP_BAR_DP: u32 = 24;
/// MainActivity.BACKGROUND_CONFIGURED: set by onConfigurationChanged.
const BACKGROUND_CONFIGURED: (u8, u8, u8) = (0x00, 0x69, 0x5C);
const PACKAGE_SOFTWARE: &str = "org.andruna.window.software";
const PACKAGE_HANDOVER: &str = "org.andruna.window.handover";
/// The last of HandoverActivity.COLORS.
const HANDOVER_LAST: (u8, u8, u8) = (0x2E, 0x7D, 0x32);
const PACKAGE_SURFACES: &str = "org.andruna.window.surfaces";
const PACKAGE_GL: &str = "org.andruna.window.gl";
const PACKAGE_SOFTWARE_GL: &str = "org.andruna.window.softwaregl";
const PACKAGE_TEXTURE: &str = "org.andruna.window.texture";
/// SurfacesActivity's colors: the GLSurfaceView's clear color, the
/// lockCanvas SurfaceView's, and the software layer (white at half alpha
/// over the background).
const GL_COLOR: (u8, u8, u8) = (0xE9, 0x1E, 0x63);
const CPU_COLOR: (u8, u8, u8) = (0x3F, 0x51, 0xB5);
const LAYER_BLEND: (u8, u8, u8) = (0x80, 0xC4, 0xBD);
const TEXTURE_COLOR: (u8, u8, u8) = (0xFF, 0x98, 0x00);
const TEXTURE_GL_COLOR: (u8, u8, u8) = (0x4C, 0xAF, 0x50);

/// Whether the task windows are the apps' own (`window_owner = "app"`,
/// `ANDRUNA_WINDOW_OWNER=app`, ADR 0172): sysd's compositor has no such
/// window, so the test resizes the Windows window itself and reads the
/// layout the app reported.
fn app_owned(supervisor: &Supervisor) -> bool {
    supervisor.windows().window_owner() == andruna_sysd::wm::WindowOwner::App
}

/// The window's current layout.
fn layout_of(supervisor: &Supervisor, window: WindowId) -> WindowLayout {
    if app_owned(supervisor) {
        return supervisor
            .windows()
            .surface_of(window)
            .expect("the window has a layout")
            .1;
    }
    supervisor
        .windows()
        .compositor()
        .expect("compositor")
        .layout(window)
        .expect("layout")
        .expect("the window has a layout")
}

/// Gives the window a client size, as a user's resize would.
fn set_client_size(supervisor: &Supervisor, window: WindowId, size: Size) -> std::io::Result<()> {
    if app_owned(supervisor) {
        let h = supervisor.windows().native_window(window).ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotConnected,
                "the app has not reported its window",
            )
        })?;
        let _physical = win::PhysicalPixels::enter();
        win::set_client_size(win::Hwnd(h), size);
        return Ok(());
    }
    supervisor
        .windows()
        .compositor()
        .expect("compositor")
        .set_client_size(window, size)
}

fn framework_missing(what: &str) -> bool {
    if std::env::var_os("ANDRUNA_REQUIRE_FRAMEWORK").is_some() {
        panic!("{what}");
    }
    eprintln!("skipped: {what}");
    true
}

fn system_root() -> PathBuf {
    std::env::var_os("ANDRUNA_SYSTEM_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| common::repo().join(r"out\guest\x64\system-root"))
}

struct KillOnDrop(std::process::Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn copy_files(from: &Path, to: &Path, ext: &str) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        if e.path().extension().is_some_and(|x| x == ext) {
            std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
        }
    }
}

/// The graphics libraries, the view natives, the guest GLES libraries and
/// ANGLE where the installed runtime has them (ADR 0076, ADR 0085). False
/// when a piece is missing.
fn stage_graphics(system: &Path, app_exe: &Path) -> Result<(), String> {
    let hwui = common::repo().join(r"out\guest\x64\hwui\out");
    let lib = system.join("lib64");
    for f in [
        "libhwui.so",
        "libgui.so",
        "libui.so",
        "libnativewindow.so",
        "libnativedisplay.so",
        "libandruna_overlay.so",
        "libandruna_view.so",
    ] {
        if !hwui.join(f).is_file() {
            return Err(format!(
                "{} is missing (the hwui stage)",
                hwui.join(f).display()
            ));
        }
        std::fs::copy(hwui.join(f), lib.join(f)).map_err(|e| e.to_string())?;
    }
    let gles = std::env::var_os("ANDRUNA_GLES_GUEST")
        .map(PathBuf::from)
        .unwrap_or_else(|| common::repo().join(r"out\gles\x64\guest"));
    if !gles.join("libandruna_window.so").is_file() {
        return Err(format!("no guest GLES libraries in {}", gles.display()));
    }
    copy_files(&gles, &app_exe.with_file_name("gles"), "so");
    let angle = std::env::var_os("ANDRUNA_ANGLE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| common::repo().join(r"out\angle\x64\bin"));
    if !angle.join("libGLESv2.dll").is_file() {
        return Err(format!("no ANGLE in {}", angle.display()));
    }
    copy_files(&angle, &app_exe.with_file_name("angle"), "dll");
    Ok(())
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn rgb(img: &Image, x: u32, y: u32) -> (u8, u8, u8) {
    let i = ((y * img.width + x) * 4) as usize;
    (img.bgra[i + 2], img.bgra[i + 1], img.bgra[i])
}

fn near(a: (u8, u8, u8), b: (u8, u8, u8), tol: u8) -> bool {
    a.0.abs_diff(b.0) <= tol && a.1.abs_diff(b.1) <= tol && a.2.abs_diff(b.2) <= tol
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

fn read_png(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    let d = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path).ok()?));
    let mut r = d.read_info().ok()?;
    let mut buf = vec![0; r.output_buffer_size()];
    let info = r.next_frame(&mut buf).ok()?;
    if info.color_type != png::ColorType::Rgb {
        return None;
    }
    buf.truncate(info.buffer_size());
    Some((info.width, info.height, buf))
}

/// The sizes the application of `package` was told (ADR 0279), after the
/// first `seen` reports of them: those of its window, not of the monitor.
/// Returns how many reports there are.
fn application_sizes(root: &Path, package: &str, seen: usize) -> usize {
    let value = |line: &str, key: &str| {
        line.split(&format!(" {key}="))
            .nth(1)
            .and_then(|v| v.split(' ').next())
            .unwrap_or_else(|| panic!("{key} in {line}"))
            .to_string()
    };
    let end = Instant::now() + Duration::from_secs(20);
    let of = format!(" package={package} ");
    let lines = loop {
        let log = std::fs::read_to_string(root.join("sysd.log")).unwrap_or_default();
        let lines: Vec<String> = log
            .lines()
            .filter(|l| l.contains(&of) && l.contains("window: sizes "))
            .map(str::to_string)
            .collect();
        if lines.len() > seen {
            break lines;
        }
        assert!(Instant::now() < end, "{package} reported no sizes");
        std::thread::sleep(Duration::from_millis(100));
    };
    for l in &lines[seen..] {
        assert_eq!(value(l, "application"), value(l, "activity"), "{l}");
        assert_eq!(value(l, "real"), value(l, "window"), "{l}");
    }
    lines.len()
}

/// Turns `package`'s task window to the other orientation at three
/// quarters of its client area (the phone portrait window, ADR 0109,
/// becomes a landscape one: a size change alone within the same size
/// buckets is not a relaunch on Android, an orientation change is);
/// checks the configuration change the activity got (a relaunch or
/// onConfigurationChanged, `relaunch`) and waits for a frame drawn at the
/// new size.
fn resize_and_check(
    supervisor: &Supervisor,
    window: andruna_compositor::compositor::WindowId,
    package: &str,
    root: &Path,
    relaunch: bool,
) {
    let server = supervisor.system_server().expect("system server");
    let seen = server
        .wait_configured(package, 0, Duration::ZERO)
        .map(|v| v.len())
        .unwrap_or(0);
    let img = supervisor.windows().screenshot(window).expect("screenshot");
    // The screenshot is the client area: the title bar, the app's window
    // (ADR 0163), then the bottom bar (ADR 0145).
    let before = layout_of(supervisor, window);
    let bar_below = img.height - before.content.bottom as u32;
    let (ask_w, ask_h) = (img.height * 3 / 4, img.width * 3 / 4);
    let t_resize = Instant::now();
    set_client_size(supervisor, window, Size::new(ask_w as i32, ask_h as i32)).expect("resize");
    let configured = server
        .wait_configured(package, seen, Duration::from_secs(60))
        .expect("the resize reached the activity as a configuration change");
    let (relaunched, changes) = *configured.last().unwrap();
    let t_configured = Instant::now();
    assert_eq!(
        relaunched, relaunch,
        "{package}: relaunch, changes {changes:#x}"
    );
    // The size the window took: the one asked for, or larger where that is
    // below the window's minimum (220 dp and the caption: 252 px high at
    // 100 % on a CI runner's display). The app's window is the client
    // area below the title bar (ADR 0163).
    // An app that owns its window reports its new layout on its own: the
    // configuration can reach the activity before sysd has the report.
    let end = Instant::now() + Duration::from_secs(10);
    let layout = loop {
        let l = layout_of(supervisor, window);
        if l != before || Instant::now() >= end {
            break l;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let bounds = layout.config.window.bounds.size();
    assert_eq!(
        bounds.height,
        layout.content.height(),
        "{package}: the app's window is its area in the client"
    );
    assert_eq!(layout.content.top + bounds.height, layout.content.bottom);
    // The client height in physical pixels: the app's area and the bottom
    // bar below it (as high as before the resize).
    let (nw, nh) = (
        bounds.width as u32,
        layout.content.bottom as u32 + bar_below,
    );
    assert!(
        nw >= ask_w && nh >= ask_h && (nw, nh) != (img.width, img.height),
        "{package}: asked for {ask_w}x{ask_h} from {}x{}, the window took {nw}x{nh}",
        img.width,
        img.height
    );
    let end = Instant::now() + Duration::from_secs(60);
    let resized = loop {
        let shot = supervisor.windows().screenshot(window).expect("screenshot");
        // onConfigurationChanged changes the background: the picture shows
        // the activity got the configuration.
        let background = if relaunch {
            BACKGROUND
        } else {
            BACKGROUND_CONFIGURED
        };
        if (shot.width, shot.height) == (nw, nh) && drawn_at_size(&shot, background) {
            break shot;
        }
        if Instant::now() >= end {
            let last = root.join(format!("{package}_resize_failed.png"));
            write_png(&last, &shot);
            panic!(
                "{package}: no frame at {nw}x{nh} (last {}x{}: {})",
                shot.width,
                shot.height,
                last.display()
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    write_png(&root.join(format!("{package}_resized.png")), &resized);
    println!(
        "window activity {package} resize to {nw}x{nh}: configuration ({}, changes {changes:#x}) in {:.1} ms, frame at the new size in {:.1} ms",
        if relaunched {
            "relaunch"
        } else {
            "onConfigurationChanged"
        },
        ms(t_configured.duration_since(t_resize)),
        ms(t_resize.elapsed())
    );
}

/// The dialog theme's `backgroundDimAmount` (an AlertDialog's window has
/// `FLAG_DIM_BEHIND`).
const DIALOG_DIM: f32 = 0.6;

/// A dialog over the activity: the dialog theme's light panel in the
/// middle, the activity's background dimmed by the dialog's dim layer at
/// the window's left and right edges.
fn shows_dialog(img: &Image) -> bool {
    let (w, h) = (img.width, img.height);
    let dim = |c: u8| (c as f32 * (1.0 - DIALOG_DIM)).round() as u8;
    let dimmed = (dim(BACKGROUND.0), dim(BACKGROUND.1), dim(BACKGROUND.2));
    let edges = [(w / 40, h / 2), (w - w / 40, h / 2)]
        .into_iter()
        .all(|(x, y)| near(rgb(img, x, y), dimmed, 12));
    let mut light = 0u32;
    let mut total = 0u32;
    for y in (h * 9 / 20)..(h * 11 / 20) {
        for x in (w * 2 / 5)..(w * 3 / 5) {
            total += 1;
            let (r, g, b) = rgb(img, x, y);
            if r > 200 && g > 200 && b > 200 {
                light += 1;
            }
        }
    }
    edges && light * 2 > total
}

/// The center of the view whose text is `text` in a view dump (the system
/// server's `DumpViews`: `#window <left> <top> <main|child> <title>`, then
/// ViewDebug's DUMP lines), in the activity window's pixels.
fn view_center(dump: &str, text: &str) -> Option<(f32, f32)> {
    let prop = |line: &str, key: &str| -> Option<String> {
        let at = line.find(&format!(" {key}="))? + key.len() + 2;
        let (len, rest) = line[at..].split_once(',')?;
        Some(rest.chars().take(len.parse().ok()?).collect())
    };
    let num = |line: &str, key: &str| prop(line, key).and_then(|v| v.parse::<f32>().ok());
    let mut main = None;
    let (mut wl, mut wt) = (0.0, 0.0);
    let mut stack: Vec<(f32, f32)> = vec![];
    let mut found = None;
    for line in dump.lines() {
        if let Some(h) = line.strip_prefix("#window ") {
            let w: Vec<&str> = h.split(' ').collect();
            wl = w.first()?.parse().ok()?;
            wt = w.get(1)?.parse().ok()?;
            if w.get(2) == Some(&"main") && main.is_none() {
                main = Some((wl, wt));
            }
            stack.clear();
            continue;
        }
        let depth = line.len() - line.trim_start_matches(' ').len();
        stack.truncate(depth);
        let (pl, pt) = stack.last().copied().unwrap_or((wl, wt));
        let left = pl + num(line, "layout:mLeft").unwrap_or(0.0);
        let top = pt + num(line, "layout:mTop").unwrap_or(0.0);
        let child = (
            left - num(line, "scrolling:mScrollX").unwrap_or(0.0),
            top - num(line, "scrolling:mScrollY").unwrap_or(0.0),
        );
        if prop(line, "text:mText").as_deref() == Some(text) {
            let w = num(line, "layout:getWidth()")?;
            let h = num(line, "layout:getHeight()")?;
            found = Some((left + w / 2.0, top + h / 2.0));
        }
        stack.push(child);
    }
    let (ml, mt) = main?;
    found.map(|(x, y)| (x - ml, y - mt))
}

fn drawn_at_size(img: &Image, background: (u8, u8, u8)) -> bool {
    let (w, h) = (img.width, img.height);
    // Above the bottom bar (ADR 0145) also in a short landscape window.
    let edges = [(w / 20, h / 2), (w - w / 20, h / 2), (w / 2, h * 4 / 5)]
        .into_iter()
        .all(|(x, y)| near(rgb(img, x, y), background, 12));
    let mut white = 0;
    for y in (h * 2 / 5)..(h * 3 / 5) {
        for x in (w / 5)..(w * 4 / 5) {
            if near(rgb(img, x, y), (255, 255, 255), 40) {
                white += 1;
            }
        }
    }
    edges && white > 200
}

/// Checks the screenshot: background at the edges (below the caption),
/// white text in the middle band, and the reference when there is one.
fn check_picture(img: &Image, root: &Path) {
    let (w, h) = (img.width, img.height);
    for (x, y) in [(w / 20, h / 2), (w - w / 20, h / 2), (w / 2, h - h / 20)] {
        let c = rgb(img, x, y);
        assert!(
            near(c, BACKGROUND, 12),
            "background at ({x}, {y}) is {c:?}, want {BACKGROUND:?}"
        );
    }
    // The text: white pixels in the middle band, on the background.
    let mut white = 0;
    for y in (h * 2 / 5)..(h * 3 / 5) {
        for x in (w / 5)..(w * 4 / 5) {
            if near(rgb(img, x, y), (255, 255, 255), 40) {
                white += 1;
            }
        }
    }
    assert!(
        white > 200,
        "no text in the middle of the window ({white} white pixels)"
    );
    let candidate = root.join("window.png");
    write_png(&candidate, img);
    let device = if std::env::var("ANDRUNA_GLES_DEVICE").as_deref() == Ok("warp") {
        "warp"
    } else {
        "gpu"
    };
    let reference = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
        r"..\..\tests\window-activity\reference\window_{device}.png"
    ));
    match read_png(&reference) {
        None => eprintln!(
            "no reference {}: the screenshot is {}",
            reference.display(),
            candidate.display()
        ),
        // The window's size follows the monitor and its scale: another
        // size is not compared (the checks above still ran).
        Some((rw, rh, _)) if (rw, rh) != (w, h) => eprintln!(
            "reference {} is {rw}x{rh}, the screenshot {w}x{h}: not compared",
            reference.display()
        ),
        Some((_, _, data)) => {
            // Below the caption bar (its colors follow the Windows theme),
            // which takes less than the top tenth of the window.
            let top = (h / 10) as usize;
            let mut differ = 0usize;
            for (i, p) in img.bgra.chunks_exact(4).enumerate().skip(top * w as usize) {
                let r = &data[i * 3..i * 3 + 3];
                if !near((p[2], p[1], p[0]), (r[0], r[1], r[2]), 16) {
                    differ += 1;
                }
            }
            let share = differ as f64 / ((h as usize - top) * w as usize) as f64;
            eprintln!("reference: {differ} pixels ({:.2}%) differ", share * 100.0);
            assert!(
                share <= 0.02,
                "the screenshot ({}) differs",
                candidate.display()
            );
        }
    }
}

#[test]
fn an_activity_draws_into_its_task_window() {
    let Some((art, _)) = common::guest() else {
        return;
    };
    let system = system_root();
    if let Err(e) = andruna_sysd::framework_files(&art) {
        framework_missing(&format!("the framework is not staged: {e}"));
        return;
    }
    let Some(app) = common::app_exe_quiet() else {
        common::missing("andruna-app.exe");
        return;
    };
    let sm_cfg = match std::env::var_os("ANDRUNA_SERVICEMANAGER") {
        Some(_) => ServiceManagerConfig::locate(app.parent().unwrap()),
        None => ServiceManagerConfig::in_system_root(
            std::env::var_os("ANDRUNA_ELF")
                .map(PathBuf::from)
                .unwrap_or_else(|| app.with_file_name("andruna-elf.exe")),
            &system,
        ),
    };
    let Some(sm_cfg) = sm_cfg.filter(|c| c.elf_runner.is_file()) else {
        framework_missing("servicemanager or andruna-elf is not built");
        return;
    };
    let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("andruna-sysd-window-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let _ = andruna_sysd::log::init(&root, "sysd");
    eprintln!("log: {}", root.join("sysd.log").display());
    let layout = Layout::new(root.clone());
    let Some(mut config) = common::host_config(&root, &art, true) else {
        return;
    };
    if let Err(e) = stage_graphics(&system, &config.exe) {
        framework_missing(&e);
        return;
    }
    if let Ok(d) = std::env::var("ANDRUNA_GLES_DEVICE") {
        config.environment.push(format!("ANDRUNA_GLES_DEVICE={d}"));
    }
    // Diagnostics: the apps' log priority (V, D, I, W, ...).
    if let Ok(p) = std::env::var("ANDRUNA_LOG_PRIORITY") {
        config.environment.push(format!("ANDRUNA_LOG_PRIORITY={p}"));
    }

    let binder = Binder::start(&format!(
        r"\\.\pipe\Andruna.binder.window.{}",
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

    let apk = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\window-activity\window.apk");
    let report = store.install(&[apk]).expect("install");
    assert_eq!(report.record.package, PACKAGE);

    let t_start = Instant::now();
    let (pid, _) = supervisor.start(PACKAGE).expect("start");
    let window = supervisor
        .windows()
        .window_of(PACKAGE)
        .expect("a task window for the package");
    let resumed = supervisor
        .wait_resumed(PACKAGE, Duration::from_secs(180))
        .expect("the activity resumed");
    assert_eq!(resumed.pid, pid);
    let server = supervisor.system_server().expect("system server");
    let drawn = server
        .wait_drawn(PACKAGE, Duration::from_secs(60))
        .expect("the window service saw the window drawn");
    let first = supervisor
        .windows()
        .first_frame(window, Duration::from_secs(60))
        .expect("the compositor showed the app's first frame");
    println!(
        "window activity: start to onResume {:.1} ms, to drawn {:.1} ms, to first frame {:.1} ms",
        ms(resumed.at.duration_since(t_start)),
        ms(drawn.duration_since(t_start)),
        ms(first.duration_since(t_start))
    );

    // The app repaints a small view one frame after its first draw (a
    // partial redraw); the reference comparison shows the rest kept.
    std::thread::sleep(Duration::from_millis(500));
    // The picture settles after the first frame (the splash fades).
    let end = Instant::now() + Duration::from_secs(10);
    let img = loop {
        let img = supervisor.windows().screenshot(window).expect("screenshot");
        let c = rgb(&img, img.width / 20, img.height / 2);
        if near(c, BACKGROUND, 12) || Instant::now() > end {
            break img;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    check_picture(&img, &root);

    // The app's window starts below the title bar (ADR 0163) and has no
    // insets: the top bar of an edge-to-edge app padded with the status
    // bars' insets only (statusBarsPadding) is whole right below the title
    // bar, none of it under it.
    let layout = layout_of(&supervisor, window);
    let caption = andruna_compositor::config::dip_to_px(
        andruna_compositor::config::CAPTION_HEIGHT_DIP,
        layout.config.density_dpi * 96 / 160,
    ) as u32;
    let top = layout.content.top as u32;
    assert_eq!(top, caption, "the app's window starts below the title bar");
    assert_eq!(
        layout.config.window.bounds.height(),
        layout.content.height(),
        "the app's window is its area below the title bar"
    );
    assert_eq!(
        layout.config.screen_height_dp,
        andruna_compositor::config::px_to_dp(layout.content.height(), layout.config.density_dpi)
    );
    let bar = TOP_BAR_DP * layout.config.density_dpi / 160;
    let x = img.width / 2;
    for y in [top + 1, top + bar / 2, top + bar - 2] {
        assert!(
            near(rgb(&img, x, y), TOP_BAR, 12),
            "the top bar at y {y} (window top {top}, bar {bar} px): {:?}",
            rgb(&img, x, y)
        );
    }
    assert!(
        near(rgb(&img, x, top + bar + 2), BACKGROUND, 12),
        "below the top bar: {:?}",
        rgb(&img, x, top + bar + 2)
    );
    assert!(
        !near(rgb(&img, x, top - 2), TOP_BAR, 40),
        "the top bar reaches into the title bar"
    );
    // The insets the app got: all zero.
    let end = Instant::now() + Duration::from_secs(10);
    let log = loop {
        let log = std::fs::read_to_string(root.join("sysd.log")).unwrap_or_default();
        if log.contains("window: insets status=") || Instant::now() >= end {
            break log;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let insets: Vec<&str> = log
        .lines()
        .filter(|l| l.contains("window: insets status="))
        .collect();
    assert!(!insets.is_empty(), "the app reported no insets");
    let zero = "Insets{left=0, top=0, right=0, bottom=0}";
    for kind in ["status=", "navigation=", "caption=", "system="] {
        assert!(
            insets.iter().all(|l| l.contains(&format!("{kind}{zero}"))),
            "{kind} insets are not zero: {insets:?}"
        );
    }

    // A resize (ADR 0085, 0088): the test app declares no configChanges,
    // so its activity is relaunched and draws again at the new size.
    let launched = application_sizes(&root, PACKAGE, 0);
    resize_and_check(&supervisor, window, PACKAGE, &root, true);
    application_sizes(&root, PACKAGE, launched);

    // The same activity in a package whose manifest declares the size
    // configChanges: onConfigurationChanged, no relaunch; only the window
    // service's IWindow.resized makes its window lay out and draw at the
    // new size.
    let apk =
        Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\window-activity\window_cc.apk");
    let report = store.install(&[apk]).expect("install window_cc.apk");
    assert_eq!(report.record.package, PACKAGE_CC);
    supervisor.start(PACKAGE_CC).expect("start window_cc");
    let window_cc = supervisor
        .windows()
        .window_of(PACKAGE_CC)
        .expect("a task window for window_cc");
    // Resizes all through the launch: configuration changes that arrive
    // while the activity is launched reach it only after its launch
    // transaction, as on Android (a change before it made the app throw
    // "Activity client record must not be null").
    let resizing = std::sync::atomic::AtomicBool::new(true);
    std::thread::scope(|s| {
        // An app that owns its window has one (and a layout) only once its
        // process created it: the resizes start then.
        if app_owned(&supervisor) {
            let end = Instant::now() + Duration::from_secs(60);
            while supervisor.windows().surface_of(window_cc).is_none() {
                assert!(Instant::now() < end, "window_cc's window has a layout");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        let base = layout_of(&supervisor, window_cc)
            .config
            .window
            .bounds
            .size();
        let stop = &resizing;
        let supervisor = &supervisor;
        let resizer = s.spawn(move || {
            let mut i = 0u32;
            while stop.load(std::sync::atomic::Ordering::Relaxed) || i % 2 == 1 {
                let (w, h) = if i.is_multiple_of(2) {
                    (base.width * 7 / 8, base.height * 7 / 8)
                } else {
                    (base.width, base.height)
                };
                set_client_size(supervisor, window_cc, Size::new(w, h)).expect("resize at launch");
                i += 1;
                std::thread::sleep(Duration::from_millis(15));
            }
            i
        });
        let resumed = supervisor.wait_resumed(PACKAGE_CC, Duration::from_secs(120));
        // A few more around the first configuration the activity gets.
        std::thread::sleep(Duration::from_millis(300));
        resizing.store(false, std::sync::atomic::Ordering::Relaxed);
        let n = resizer.join().expect("resizer");
        resumed.expect("window_cc resumed while its window was resized");
        println!("window activity: {n} resizes during window_cc's launch");
    });
    supervisor
        .windows()
        .first_frame(window_cc, Duration::from_secs(60))
        .expect("window_cc's first frame");
    let launched = application_sizes(&root, PACKAGE_CC, 0);
    resize_and_check(&supervisor, window_cc, PACKAGE_CC, &root, false);
    application_sizes(&root, PACKAGE_CC, launched);

    // A second window of a task (ADR 0108): the activity shows an
    // AlertDialog after its first draw; the dialog gets a surface of its
    // own in the same task window, above the activity's, at the frame the
    // window service computed (centered, the dialog theme's width).
    let apk = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(r"..\..\tests\window-activity\window_dialog.apk");
    let report = store.install(&[apk]).expect("install window_dialog.apk");
    assert_eq!(report.record.package, PACKAGE_DIALOG);
    let t_dialog = Instant::now();
    supervisor
        .start(PACKAGE_DIALOG)
        .expect("start window_dialog");
    let window_dialog = supervisor
        .windows()
        .window_of(PACKAGE_DIALOG)
        .expect("a task window for window_dialog");
    supervisor
        .wait_resumed(PACKAGE_DIALOG, Duration::from_secs(120))
        .expect("window_dialog resumed");
    supervisor
        .windows()
        .first_frame(window_dialog, Duration::from_secs(60))
        .expect("window_dialog's first frame");
    let end = Instant::now() + Duration::from_secs(60);
    let shot = loop {
        let shot = supervisor
            .windows()
            .screenshot(window_dialog)
            .expect("screenshot");
        if shows_dialog(&shot) {
            break shot;
        }
        if Instant::now() >= end {
            let last = root.join("dialog_failed.png");
            write_png(&last, &shot);
            panic!("no dialog over the activity ({})", last.display());
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    write_png(&root.join("dialog.png"), &shot);
    println!(
        "window activity dialog: start to the dialog on screen {:.1} ms",
        ms(t_dialog.elapsed())
    );

    // The dialog's own InputChannel (ADR 0108): keys go to the topmost
    // focusable window, the dialog. Escape falls back to BACK (Android's
    // key character map), which cancels it; its window and surface go and
    // the activity is seen again. The background driver (ADR 0164) gives
    // the task window Android's focus and the key, without Windows'
    // foreground or keyboard focus on a shared desktop.
    use andruna_compositor::android::keycode;
    use andruna_compositor::drive::{Gesture, Point};
    supervisor
        .windows()
        .drive(window_dialog, &Gesture::Focus(true))
        .unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let t_escape = Instant::now();
    supervisor
        .windows()
        .drive(
            window_dialog,
            &Gesture::Key {
                code: keycode::ESCAPE,
                modifiers: vec![],
            },
        )
        .unwrap();
    let end = Instant::now() + Duration::from_secs(30);
    let shot = loop {
        let shot = supervisor
            .windows()
            .screenshot(window_dialog)
            .expect("screenshot");
        if !shows_dialog(&shot) && drawn_at_size(&shot, BACKGROUND) {
            break shot;
        }
        if Instant::now() >= end {
            let last = root.join("dialog_dismiss_failed.png");
            write_png(&last, &shot);
            panic!("the dialog stayed after Escape ({})", last.display());
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    write_png(&root.join("dialog_dismissed.png"), &shot);
    println!(
        "window activity dialog: Escape to the dialog gone {:.1} ms",
        ms(t_escape.elapsed())
    );

    // A tap on the dialog's OK button, where the dialog shows it (the view
    // dump's place): the dialog takes the touch there and closes. A dialog
    // given the caption bar's inset moved its content down by that inset
    // and took touches above where it drew them, so this tap missed.
    let first_dialog = window_dialog;
    supervisor.stop(PACKAGE_DIALOG).expect("stop window_dialog");
    let end = Instant::now() + Duration::from_secs(30);
    while supervisor.host_pid(PACKAGE_DIALOG).is_some() {
        assert!(Instant::now() < end, "window_dialog did not stop");
        std::thread::sleep(Duration::from_millis(50));
    }
    supervisor
        .start(PACKAGE_DIALOG)
        .expect("start window_dialog again");
    // A new task window (the stopped one closes on its own time).
    let end = Instant::now() + Duration::from_secs(30);
    let window_dialog = loop {
        match supervisor.windows().window_of(PACKAGE_DIALOG) {
            Some(w) if w != first_dialog => break w,
            _ => {
                assert!(Instant::now() < end, "no new task window for window_dialog");
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    };
    supervisor
        .wait_resumed(PACKAGE_DIALOG, Duration::from_secs(120))
        .expect("window_dialog resumed again");
    let end = Instant::now() + Duration::from_secs(60);
    let ok = loop {
        let shown = supervisor
            .windows()
            .screenshot(window_dialog)
            .is_ok_and(|s| shows_dialog(&s));
        let dump = supervisor
            .system_server()
            .map(|s| s.dump_views(PACKAGE_DIALOG, Duration::from_secs(10)));
        let text = match &dump {
            Some(Ok(d)) => String::from_utf8_lossy(d).into_owned(),
            _ => String::new(),
        };
        if let (true, Some(at)) = (shown, view_center(&text, "OK")) {
            break at;
        }
        if Instant::now() >= end {
            std::fs::write(root.join("dialog_views.txt"), &text).unwrap();
            if let Ok(shot) = supervisor.windows().screenshot(window_dialog) {
                write_png(&root.join("dialog_again_failed.png"), &shot);
            }
            panic!(
                "no dialog with OK the second time (shown {shown}, dump {:?}, {} bytes)",
                dump.as_ref().map(|d| d.as_ref().map(|_| ())),
                text.len()
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let t_tap = Instant::now();
    supervisor
        .windows()
        .drive(
            window_dialog,
            &Gesture::Tap {
                at: Point::app(ok.0, ok.1),
                hold: Duration::from_millis(60),
            },
        )
        .unwrap();
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        let shot = supervisor
            .windows()
            .screenshot(window_dialog)
            .expect("screenshot");
        if !shows_dialog(&shot) && drawn_at_size(&shot, BACKGROUND) {
            break;
        }
        if Instant::now() >= end {
            let last = root.join("dialog_tap_failed.png");
            write_png(&last, &shot);
            panic!(
                "the dialog stayed after a tap on OK at {ok:?} ({})",
                last.display()
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    println!(
        "window activity dialog: tap on OK at {ok:?} to the dialog gone {:.1} ms",
        ms(t_tap.elapsed())
    );

    // A window drawn on the CPU (ADR 0120): hardware acceleration off, so
    // ViewRootImpl draws through Surface.lockCanvas into the window's CPU
    // buffer, which andruna-gles presents.
    let t_software = Instant::now();
    let (window_software, shot) = start_and_wait(
        &supervisor,
        &store,
        "window_software.apk",
        PACKAGE_SOFTWARE,
        &root,
        |shot| drawn_at_size(shot, BACKGROUND),
    );
    write_png(&root.join("software.png"), &shot);
    println!(
        "window activity software: start to the CPU-drawn window on screen {:.1} ms",
        ms(t_software.elapsed())
    );
    let _ = window_software;

    // Activities in turn in one task window, the first drawn on the CPU:
    // the last one's renderer gets the surface the first one drew into.
    let (_, shot) = start_and_wait(
        &supervisor,
        &store,
        "window_handover.apk",
        PACKAGE_HANDOVER,
        &root,
        |shot| {
            near(
                rgb(shot, shot.width / 2, shot.height / 2),
                HANDOVER_LAST,
                12,
            )
        },
    );
    write_png(&root.join("handover.png"), &shot);

    // Surfaces beside the window's (ADR 0120): a GLSurfaceView and a
    // SurfaceView drawn with lockCanvas get child surfaces below the
    // window's, seen through the holes HWUI punches; a view with a
    // software layer at half alpha is blended by HWUI.
    let t_surfaces = Instant::now();
    let (_, shot) = start_and_wait(
        &supervisor,
        &store,
        "window_surfaces.apk",
        PACKAGE_SURFACES,
        &root,
        |shot| surfaces_shown(shot, top, false, false).is_ok(),
    );
    write_png(&root.join("surfaces.png"), &shot);
    println!(
        "window activity surfaces: start to the lockCanvas SurfaceView and the software layer on screen {:.1} ms",
        ms(t_surfaces.elapsed())
    );

    // A GLSurfaceView (ADR 0120): the framework's OpenGL natives on
    // andruna-gles, rendering into its child surface below the window.
    let t_gl = Instant::now();
    let (_, shot) = start_and_wait(
        &supervisor,
        &store,
        "window_gl.apk",
        PACKAGE_GL,
        &root,
        |shot| surfaces_shown(shot, top, true, false).is_ok(),
    );
    write_png(&root.join("gl.png"), &shot);
    println!(
        "window activity gl: start to the GLSurfaceView's frame on screen {:.1} ms",
        ms(t_gl.elapsed())
    );

    // The same in a window drawn on the CPU (hardware acceleration off, as
    // game engines' activities often are): the software canvas punches
    // the holes the z-below surfaces show through (ADR 0120).
    let t_software_gl = Instant::now();
    let (_, shot) = start_and_wait(
        &supervisor,
        &store,
        "window_software_gl.apk",
        PACKAGE_SOFTWARE_GL,
        &root,
        |shot| surfaces_shown(shot, top, true, false).is_ok(),
    );
    write_png(&root.join("software_gl.png"), &shot);
    println!(
        "window activity software gl: start to the surfaces of a CPU-drawn window on screen {:.1} ms",
        ms(t_software_gl.elapsed())
    );

    // A TextureView (ADR 0120): its SurfaceTexture's buffer queue in the
    // app, drawn with lockCanvas through a Surface on the queue, and shown
    // by HWUI's texture layer in the window's own frame.
    let t_texture = Instant::now();
    let (_, shot) = start_and_wait(
        &supervisor,
        &store,
        "window_texture.apk",
        PACKAGE_TEXTURE,
        &root,
        |shot| surfaces_shown(shot, top, false, true).is_ok(),
    );
    write_png(&root.join("texture.png"), &shot);
    println!(
        "window activity texture: start to both TextureViews' frames (lockCanvas and EGL14) on screen {:.1} ms",
        ms(t_texture.elapsed())
    );

    caption_follows_the_status_bar_color(&supervisor, &store, &root, top);
    a_requested_orientation_is_letterboxed(&supervisor, &store, &root);

    supervisor.shutdown();
    drop(_inputd);
    drop(sm);
}

/// Installs and starts a test APK and waits until its window's screenshot
/// passes `shown` (writing the last one and failing after a minute).
fn start_and_wait(
    supervisor: &Arc<Supervisor>,
    store: &andruna_pkg::store::Store,
    apk: &str,
    package: &str,
    root: &Path,
    shown: impl Fn(&Image) -> bool,
) -> (andruna_compositor::compositor::WindowId, Image) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(r"..\..\tests\window-activity")
        .join(apk);
    let report = store.install(&[path]).expect("install");
    assert_eq!(report.record.package, package);
    supervisor.start(package).expect("start");
    let window = supervisor
        .windows()
        .window_of(package)
        .expect("a task window for the package");
    supervisor
        .wait_resumed(package, Duration::from_secs(120))
        .expect("resumed");
    supervisor
        .windows()
        .first_frame(window, Duration::from_secs(60))
        .expect("the first frame");
    let end = Instant::now() + Duration::from_secs(60);
    loop {
        let shot = supervisor.windows().screenshot(window).expect("screenshot");
        if shown(&shot) {
            return (window, shot);
        }
        if Instant::now() >= end {
            let last = root.join(format!("{package}_failed.png"));
            write_png(&last, &shot);
            panic!("{package}: not shown as expected ({})", last.display());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// SurfacesActivity's picture: below the app's window's top `caption`
/// (the title bar's height), a strip with the
/// software layer (a quarter of the content), then the columns: with `gl`
/// the GLSurfaceView's color, the lockCanvas SurfaceView's, and with
/// `texture` those of a TextureView drawn with lockCanvas and one drawn
/// through EGL14. Each color is looked for in the middle of
/// its column.
fn surfaces_shown(img: &Image, caption: u32, gl: bool, texture: bool) -> Result<(), String> {
    let (w, h) = (img.width, img.height);
    let content = h.saturating_sub(caption);
    let strip_y = caption + content / 8;
    let columns_y = caption + content * 5 / 8;
    let mut want = vec![(w / 2, strip_y, LAYER_BLEND, "software layer")];
    let mut columns = vec![];
    if gl {
        columns.push((GL_COLOR, "GLSurfaceView"));
    }
    columns.push((CPU_COLOR, "lockCanvas SurfaceView"));
    if texture {
        columns.push((TEXTURE_COLOR, "lockCanvas TextureView"));
        columns.push((TEXTURE_GL_COLOR, "EGL14 TextureView"));
    }
    let n = columns.len() as u32;
    for (i, (c, what)) in columns.into_iter().enumerate() {
        let x = w * (2 * i as u32 + 1) / (2 * n);
        want.push((x, columns_y, c, what));
    }
    for (x, y, c, what) in want {
        let got = rgb(img, x, y);
        if !near(got, c, 12) {
            return Err(format!("{what} at ({x}, {y}): {got:?}, want {c:?}"));
        }
    }
    Ok(())
}

/// MainActivity.STATUS_DARK and STATUS_LIGHT (window_caption.apk).
const STATUS_DARK: (u8, u8, u8) = (0x4A, 0x14, 0x8C);
const STATUS_LIGHT: (u8, u8, u8) = (0xFF, 0xE0, 0x82);
const PACKAGE_CAPTION: &str = "org.andruna.window.caption";
const PACKAGE_ORIENTATION: &str = "org.andruna.window.orientation";

/// An activity that asks for landscape in a portrait window is letterboxed
/// there (ADR 0110, ADR 0187): it is relaunched once with the letterbox's
/// landscape configuration, and the window keeps its size. Without a
/// request it has the whole window again, also when it comes back from an
/// activity whose manifest asks for landscape, which is created with its
/// letterbox's configuration from the start.
fn a_requested_orientation_is_letterboxed(
    supervisor: &Arc<Supervisor>,
    store: &andruna_pkg::store::Store,
    root: &Path,
) {
    use andruna_compositor::android::keycode;
    use andruna_compositor::drive::Gesture;
    let teal = |s: &Image| near(rgb(s, s.width / 2, s.height / 2), BACKGROUND, 12);
    let (window, _) = start_and_wait(
        supervisor,
        store,
        "window_orientation.apk",
        PACKAGE_ORIENTATION,
        root,
        teal,
    );
    let hwnd = win::Hwnd(supervisor.windows().native_window(window).unwrap());
    let client = || {
        let _physical = win::PhysicalPixels::enter();
        win::client_size(hwnd)
    };
    let size = client();
    // What the activities said, from report `from` on, once it has
    // `last` and nothing new came for a while.
    let said = |from: usize, last: &str| -> Vec<String> {
        let end = Instant::now() + Duration::from_secs(30);
        let mut before = Vec::new();
        loop {
            let log = std::fs::read_to_string(root.join("sysd.log")).unwrap_or_default();
            let now: Vec<String> = log
                .lines()
                .filter_map(|l| Some(l.split_once(": orientation: ")?.1.trim_end_matches('"')))
                .skip(from)
                .map(str::to_string)
                .collect();
            if now == before && now.iter().any(|l| l.ends_with(last)) {
                return now;
            }
            assert!(Instant::now() < end, "no {last:?}: {now:?}");
            before = now;
            std::thread::sleep(Duration::from_millis(700));
        }
    };
    let press = |code: i32| {
        let wm = supervisor.windows();
        wm.drive(window, &Gesture::Focus(true)).expect("focus");
        std::thread::sleep(Duration::from_millis(300));
        let key = Gesture::Key {
            code,
            modifiers: vec![],
        };
        wm.drive(window, &key).expect("key");
    };
    let dp =
        |l: &WindowLayout| format!("{}x{}", l.config.screen_width_dp, l.config.screen_height_dp);
    let whole = layout_of(supervisor, window);
    assert!(!whole.letterboxed);
    let portrait = format!("portrait {}", dp(&whole));
    let mut seen = said(0, &format!("OrientationActivity resume {portrait}")).len();

    // Landscape: the letterbox, its configuration, its picture.
    let t = Instant::now();
    press(keycode::L);
    let end = Instant::now() + Duration::from_secs(20);
    let boxed = loop {
        let l = layout_of(supervisor, window);
        if l.letterboxed {
            break l;
        }
        assert!(Instant::now() < end, "not letterboxed: {l:?}");
        std::thread::sleep(Duration::from_millis(10));
    };
    println!(
        "window activity orientation: the key to the letterbox {:.1} ms (with 300 ms of waiting)",
        ms(t.elapsed())
    );
    assert!(boxed.content.width() > boxed.content.height(), "{boxed:?}");
    let landscape = format!("landscape {}", dp(&boxed));
    let got = said(seen, &format!("OrientationActivity resume {landscape}"));
    assert_eq!(
        got,
        [
            format!("OrientationActivity create {landscape}"),
            format!("OrientationActivity resume {landscape}"),
        ],
        "one relaunch"
    );
    seen += got.len();
    assert_eq!(client(), size, "the window keeps its size");
    let outside = (boxed.content.top as u32 + whole.content.top as u32) / 2;
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        let s = supervisor.windows().screenshot(window).expect("screenshot");
        let x = s.width / 2;
        if teal(&s)
            && near(rgb(&s, x, boxed.content.top as u32 + 4), BACKGROUND, 12)
            && !near(rgb(&s, x, outside), BACKGROUND, 40)
        {
            write_png(&root.join("orientation_landscape.png"), &s);
            break;
        }
        if Instant::now() >= end {
            let last = root.join("orientation_failed.png");
            write_png(&last, &s);
            panic!("the letterbox is not shown ({})", last.display());
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    // No request: the whole window again.
    press(keycode::U);
    let got = said(seen, &format!("OrientationActivity resume {portrait}"));
    assert_eq!(got.len(), 2, "one relaunch: {got:?}");
    seen += got.len();
    assert_eq!(layout_of(supervisor, window), whole);

    // Another activity, of a landscape manifest: created in its letterbox.
    press(keycode::W);
    let got = said(seen, &format!("WideActivity resume {landscape}"));
    assert_eq!(
        got,
        [
            format!("WideActivity create {landscape}"),
            format!("WideActivity resume {landscape}"),
        ],
        "the window answered before the launch"
    );
    seen += got.len();
    assert!(layout_of(supervisor, window).letterboxed);
    // It finishes: the first one comes back to the whole window as it left.
    press(keycode::F);
    let got = said(seen, &format!("OrientationActivity resume {portrait}"));
    // (The finishing one may hear of the window's change as well.)
    let back = got.iter().filter(|l| l.starts_with("Orientation")).count();
    assert_eq!(back, 1, "no relaunch: {got:?}");
    assert_eq!(layout_of(supervisor, window), whole);
    assert_eq!(client(), size);
    seen += got.len();

    // KeepActivity is locked to portrait and throws when it is created a
    // second time (ADR 0293, report 234): it keeps its size in any window.
    let same = |from: usize, last: &str, what: &str| {
        let l = layout_of(supervisor, window);
        assert_eq!(l.config, whole.config, "{what}");
        assert_eq!(said(from, last), [last], "{what}: nothing new");
        l
    };
    press(keycode::K);
    let kept = format!("KeepActivity resume {portrait}");
    seen += said(seen, &kept).len();
    let from = seen - 1;
    win::maximize(hwnd);
    std::thread::sleep(Duration::from_secs(2));
    let max = same(from, &kept, "maximized");
    assert!(max.letterboxed && max.scale != 1.0, "{max:?}");
    let s = supervisor.windows().screenshot(window).expect("screenshot");
    write_png(&root.join("orientation_kept.png"), &s);
    assert!(teal(&s), "the scaled picture");
    let y = (max.content.top + max.content.bottom) as u32 / 2;
    assert!(near(
        rgb(&s, max.content.left as u32 + 4, y),
        BACKGROUND,
        12
    ));
    assert!(near(
        rgb(&s, max.content.right as u32 - 5, y),
        BACKGROUND,
        12
    ));
    assert!(!near(
        rgb(&s, max.content.left as u32 / 2, y),
        BACKGROUND,
        40
    ));

    // Another activity opens at the window's size; it comes back as it was.
    press(keycode::W);
    std::thread::sleep(Duration::from_secs(2));
    let wide = format!("landscape {}", dp(&layout_of(supervisor, window)));
    seen += said(seen, &format!("WideActivity resume {wide}")).len();
    press(keycode::F);
    let got = said(seen, &kept);
    let back: Vec<_> = got.iter().filter(|l| l.starts_with("Keep")).collect();
    assert_eq!(back, [&kept], "no relaunch");
    seen += got.len();
    assert_eq!(layout_of(supervisor, window), max);

    // "Fit to window": the window's size, once. The screen is created again
    // only if that size is in another of the app's size buckets (on a small
    // display it is not).
    press(keycode::R);
    assert!(
        andruna_compositor::sys::uia::invoke(hwnd, "AndrunaFitWindow"),
        "no fit button"
    );
    std::thread::sleep(Duration::from_secs(2));
    let fitted = layout_of(supervisor, window);
    assert_ne!(fitted.config, whole.config);
    let at = format!("portrait {}", dp(&fitted));
    let got = said(seen, &at);
    let again = [
        format!("KeepActivity create {at}"),
        format!("KeepActivity resume {at}"),
    ];
    assert!(
        got == again || got == [format!("KeepActivity changed {at}")],
        "fitted once: {got:?}"
    );
    seen += got.len();
    win::restore(hwnd);
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(layout_of(supervisor, window).config, fitted.config);
    press(keycode::F);
    said(seen, &format!("OrientationActivity resume {portrait}"));
    assert_eq!(layout_of(supervisor, window), whole);
}

/// The caption's background (the middle of its top rows) and whether its
/// title text has a pixel close to `fg` (black or white).
fn caption_of(img: &Image, caption: u32) -> ((u8, u8, u8), bool) {
    let bg = rgb(img, img.width / 2, 2);
    let text = (0..caption).any(|y| {
        (img.width / 8..img.width / 2).any(|x| {
            let p = rgb(img, x, y);
            near(p, (0, 0, 0), 48) || near(p, (0xFF, 0xFF, 0xFF), 48)
        })
    });
    (bg, text)
}

/// The title bar takes the app's color (ADR 0166): window_caption.apk sets
/// its status bar color with `Window.setStatusBarColor` after its first
/// draw and on each tap; the window service reports it and the caption
/// shows it, its title in white on the dark color and in black on the
/// light one. The manager's setting (`titlebar=windows` in
/// `system\window-settings.txt`) turns it off for the open window and on
/// again.
fn caption_follows_the_status_bar_color(
    supervisor: &Arc<Supervisor>,
    store: &andruna_pkg::store::Store,
    root: &Path,
    caption: u32,
) {
    use andruna_compositor::drive::{Gesture, Point};
    let t = Instant::now();
    let (window, shot) = start_and_wait(
        supervisor,
        store,
        "window_caption.apk",
        PACKAGE_CAPTION,
        root,
        // The status bar color, and white text on it: the title may be
        // drawn a frame after the color.
        |shot| {
            near(rgb(shot, shot.width / 2, 2), STATUS_DARK, 8)
                && (0..caption).any(|y| {
                    (0..shot.width / 2).any(|x| near(rgb(shot, x, y), (0xFF, 0xFF, 0xFF), 48))
                })
        },
    );
    write_png(&root.join("caption_dark.png"), &shot);
    println!(
        "window activity caption: start to the status bar color in the title bar {:.1} ms",
        ms(t.elapsed())
    );

    let wait = |what: &str, ok: &dyn Fn(&Image) -> bool| -> Image {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let shot = supervisor.windows().screenshot(window).expect("screenshot");
            if ok(&shot) {
                return shot;
            }
            if Instant::now() >= end {
                let last = root.join(format!("caption_{what}_failed.png"));
                write_png(&last, &shot);
                panic!("caption {what}: not shown ({})", last.display());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    };

    // A tap: the light color, black text.
    let size = shot.width as f32;
    let t = Instant::now();
    supervisor
        .windows()
        .drive(
            window,
            &Gesture::Tap {
                at: Point::app(size / 2.0, 200.0),
                hold: Duration::from_millis(60),
            },
        )
        .unwrap();
    let shot = wait("light", &|s| near(rgb(s, s.width / 2, 2), STATUS_LIGHT, 8));
    println!(
        "window activity caption: setStatusBarColor to the title bar {:.1} ms",
        ms(t.elapsed())
    );
    write_png(&root.join("caption_light.png"), &shot);
    let black =
        (0..caption).any(|y| (0..shot.width / 2).any(|x| near(rgb(&shot, x, y), (0, 0, 0), 48)));
    assert!(black, "no black title on the light caption");
    let (_, text) = caption_of(&shot, caption);
    assert!(text);

    // The manager turns it off: the open window gets the Windows style.
    // The supervisor's window settings are in the data root's system\.
    let settings = root.join("system").join("window-settings.txt");
    std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
    std::fs::write(&settings, "titlebar=windows\n").unwrap();
    let shot = wait("off", &|s| {
        let bg = rgb(s, s.width / 2, 2);
        !near(bg, STATUS_LIGHT, 24) && !near(bg, STATUS_DARK, 24)
    });
    write_png(&root.join("caption_off.png"), &shot);
    // And on again.
    std::fs::write(&settings, "titlebar=app\n").unwrap();
    wait("on", &|s| near(rgb(s, s.width / 2, 2), STATUS_LIGHT, 8));
    let _ = std::fs::remove_file(&settings);
}
