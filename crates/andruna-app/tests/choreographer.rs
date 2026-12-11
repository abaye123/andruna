//! Choreographer in an app process, paced by the compositor (ADR 0087).
//!
//! The test is the compositor host: it opens a task window, starts
//! `andruna-app --framework --compositor <handles>` with
//! `tests/framework/src/ChoreographerFrames.java`, and presents frames into
//! the window while the app runs (as an app's renderer would; a display
//! with a dynamic refresh rate stays at its full rate while content
//! changes). The framework's Choreographer opens its display event
//! connection through the window channel; its frame times must follow the
//! monitor's refresh period.
//!
//! Needs the framework in the ART root (with this branch's
//! DisplayEventReceiver natives) and `choreographerframes.dex`; skipped
//! without them unless `ANDRUNA_REQUIRE_FRAMEWORK=1`, and skipped where
//! the compositor clock does not tick (no display).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use andruna_compositor::channel::{DEFAULT_CAPACITY, InputChannel, InputPublisher};
use andruna_compositor::compositor::{Compositor, WindowSpec};
use andruna_compositor::geom::{Rect, Size};
use andruna_compositor::surface::{BufferFormat, NativeSurface, create_device};
use andruna_compositor::sys::win;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn inputs() -> Option<(PathBuf, PathBuf)> {
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x64"
    };
    let root = std::env::var_os("ANDRUNA_ART_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo().join("out/guest").join(arch).join("art-root"));
    let dex = std::env::var_os("ANDRUNA_FRAMEWORK_TEST_DEX")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo().join("out/framework-tests/frameworkbasics.dex"))
        .with_file_name("choreographerframes.dex");
    let staged = root.join("bin/andruna_app_process").is_file()
        && root.join("framework/framework.jar").is_file();
    if staged && dex.is_file() {
        return Some((root, dex));
    }
    if std::env::var_os("ANDRUNA_REQUIRE_FRAMEWORK").is_some() {
        panic!(
            "{} (framework) or {} is missing",
            root.display(),
            dex.display()
        );
    }
    eprintln!("skipped: the framework or {} is not built", dex.display());
    None
}

fn value(out: &str, key: &str) -> Option<i64> {
    out.lines()
        .filter_map(|l| l.strip_prefix("CHOREO "))
        .find_map(|l| {
            let w: Vec<&str> = l.split(' ').collect();
            w.iter()
                .position(|x| *x == key)
                .and_then(|i| w.get(i + 1))
                .and_then(|v| v.parse().ok())
        })
}

#[test]
fn choreographer_frames_follow_the_monitor() {
    let Some((root, dex)) = inputs() else {
        return;
    };
    win::init_thread();
    // The compositor clock's period, the monitor's refresh.
    let vs = andruna_compositor::vsync::VsyncSource::start().expect("vsync source");
    let Some((_, ticks)) = andruna_compositor::vsync::measure(&vs.subscribe(), 30) else {
        eprintln!("skipped: the compositor clock does not tick (no display)");
        return;
    };
    let period_ns = ticks[0].period_ns;

    let (c, _events) = Compositor::start().expect("compositor");
    let w = c
        .create_window(WindowSpec {
            title: "Andruna Choreographer test".into(),
            client_size: Some(Size::new(640, 480)),
            no_activate: true,
            ..Default::default()
        })
        .expect("window");
    let layout = c.layout(w).unwrap().expect("layout");
    let (comp_end, app_end) = InputChannel::pair(DEFAULT_CAPACITY).expect("channel");
    let inherited = app_end.export_inheritable().expect("inheritable handles");
    let data =
        std::env::temp_dir().join(format!("andruna-app-choreographer-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data);
    std::fs::create_dir_all(&data).unwrap();
    let pipe = format!(
        r"\\.\pipe\andruna-app-choreographer-test-{}",
        std::process::id()
    );
    let _broker = andruna_binder::host::Server::start(&pipe, Box::new(|_pid| Some(10_000)))
        .expect("binder broker");
    let hz = 1e9 / period_ns as f64;
    let frames = 240;
    let max = layout.config.window.max_bounds;
    let t0 = Instant::now();
    // The clock the frames are compared with ticks while the app runs: how
    // many periods it skips depends on what the machine does meanwhile.
    let clock_ticks = vs.subscribe();
    let mut child = Command::new(env!("CARGO_BIN_EXE_andruna-app"))
        .arg("--art-root")
        .arg(&root)
        .arg("--data")
        .arg(&data)
        .arg("--framework")
        .arg("--compositor")
        .arg(inherited.values.to_arg())
        .arg("--classpath")
        .arg(&dex)
        .arg("ChoreographerFrames")
        .arg(max.width().to_string())
        .arg(max.height().to_string())
        .arg(layout.config.density_dpi.to_string())
        .arg(format!("{hz:.2}"))
        .arg(frames.to_string())
        .env("ANDRUNA_BINDER_PIPE", &pipe)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn andruna-app");
    drop(inherited);
    drop(app_end);
    c.attach_input(w, InputPublisher::new(comp_end)).unwrap();
    // Display event connections go into the app's process.
    c.set_app_process(
        w,
        std::os::windows::io::AsRawHandle::as_raw_handle(&child) as usize,
    )
    .unwrap();
    let drain = |r: Box<dyn std::io::Read + Send>| {
        std::thread::spawn(move || {
            let mut s = String::new();
            let _ = std::io::Read::read_to_string(&mut std::io::BufReader::new(r), &mut s);
            s
        })
    };
    let out_t = drain(Box::new(child.stdout.take().unwrap()));
    let err_t = drain(Box::new(child.stderr.take().unwrap()));

    // Content that changes every refresh while the app runs.
    let (_sid, handle) = c.create_surface(w, 0, Rect::new(0, 0, 640, 480)).unwrap();
    let device = create_device().expect("device");
    let surface = NativeSurface::open(&device, &handle, BufferFormat::Rgba8888).unwrap();
    let end = Instant::now() + Duration::from_secs(120);
    let mut k = 0u32;
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if Instant::now() > end {
            let _ = child.kill();
            break child.wait().unwrap();
        }
        k += 1;
        surface
            .clear([(k % 2) as f32, 0.3, 0.6, 1.0])
            .expect("clear");
        surface.present(0).expect("present");
        std::thread::sleep(Duration::from_millis(4));
    };
    let total = t0.elapsed();
    let clock: Vec<i64> = clock_ticks.try_iter().map(|e| e.timestamp_ns).collect();
    drop(vs);
    assert!(clock.len() > 1, "the compositor clock stopped");
    let clock_mean = (clock[clock.len() - 1] - clock[0]) as f64 / (clock.len() - 1) as f64;
    let out = out_t.join().unwrap();
    let err = err_t.join().unwrap();
    eprintln!("--- stdout\n{out}--- stderr\n{err}");
    let _ = std::fs::remove_dir_all(&data);
    assert!(
        out.contains("CHOREO done"),
        "the program did not finish ({status:?})"
    );
    let interval = value(&out, "frame_interval_ns").expect("frame interval");
    let median = value(&out, "median_ns").expect("median");
    let mean = value(&out, "mean_ns").expect("mean");
    eprintln!(
        "choreographer: compositor clock {:.3} ms (measured {:.3} ms), Choreographer frame interval {:.3} ms, \
         frame time intervals median {:.3} ms mean {:.3} ms over {frames} frames; process run {:.1} s",
        period_ns as f64 / 1e6,
        clock_mean / 1e6,
        interval as f64 / 1e6,
        median as f64 / 1e6,
        mean as f64 / 1e6,
        total.as_secs_f64()
    );
    let p = period_ns as f64;
    // Choreographer took its interval from the vsync events: the display's.
    assert!((interval as f64 - p).abs() < p * 0.05, "{interval} vs {p}");
    let min = value(&out, "min_ns").expect("min");
    // Never faster than the display.
    assert!(min as f64 > p * 0.9, "{min} vs {p}");
    // Frames follow the compositor clock: one display period apart (the
    // median) while the clock ticks every period. Where the clock itself
    // skips ticks (WARP without a physical display on CI runners, a
    // throttled or heavily loaded desktop: its measured mean interval is
    // above its period), frames are whole periods apart, at most the
    // clock's measured mean.
    if clock_mean < p * 1.1 {
        assert!((median as f64 - p).abs() < p * 0.1, "{median} vs {p}");
    } else {
        let n = (median as f64 / p).round();
        assert!(
            (median as f64 - n * p).abs() < p * 0.1 && median as f64 <= clock_mean * 1.1 + p,
            "{median} vs {p} (clock mean {clock_mean})"
        );
    }
    assert!(out.contains("ids_increasing true"), "vsync ids increase");
    assert!(status.success(), "{status:?}");
}
