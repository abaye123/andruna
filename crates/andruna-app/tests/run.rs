//! Integration tests: `andruna-app` runs Java programs on ART with the real
//! guest bionic, through andruna-linker, in a child process.
//!
//! Inputs: the ART root (`ANDRUNA_ART_ROOT`, default
//! `out/guest/<arch>/art-root`, made by `python aosp/tools/build_guest.py
//! --arch <arch> art`) and the test dex files (`ANDRUNA_TEST_DEX`, default
//! `out/s1/java`: `hello.dex`, `faults.dex`, `jnistress.dex`, built by
//! `spikes/s1/java/build_boot.py`). When either is missing the tests report
//! that and pass, unless `ANDRUNA_REQUIRE_GUEST=1` makes that a failure.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

fn arch() -> &'static str {
    if cfg!(target_arch = "x86_64") {
        "x64"
    } else {
        "arm64"
    }
}

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn art_root() -> PathBuf {
    std::env::var_os("ANDRUNA_ART_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo().join("out/guest").join(arch()).join("art-root"))
}

fn dex_dir() -> PathBuf {
    std::env::var_os("ANDRUNA_TEST_DEX")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo().join("out/s1/java"))
}

/// The inputs, or None (skipped) when they are missing.
fn inputs(dex: &str) -> Option<(PathBuf, PathBuf)> {
    let root = art_root();
    let d = dex_dir().join(dex);
    if root.join("lib64/libart.so").is_file() && d.is_file() {
        return Some((root, d));
    }
    if std::env::var_os("ANDRUNA_REQUIRE_GUEST").is_some() {
        panic!(
            "{} or {} is missing; run aosp/tools/build_guest.py art",
            root.display(),
            d.display()
        );
    }
    eprintln!("skipped: {} or {} not built", root.display(), d.display());
    None
}

/// A fresh directory for one test (data root, class path copies).
fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("andruna-app-it-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

struct Out {
    code: i32,
    stdout: String,
    stderr: String,
}

fn app(root: &Path, data: &Path, args: &[&str]) -> Out {
    app_env(root, data, args, &[])
}

fn app_env(root: &Path, data: &Path, args: &[&str], env: &[(&str, &str)]) -> Out {
    let o = Command::new(env!("CARGO_BIN_EXE_andruna-app"))
        .arg("--art-root")
        .arg(root)
        .arg("--data")
        .arg(data)
        .args(args)
        .envs(env.iter().copied())
        .output()
        .expect("spawn andruna-app");
    let out = Out {
        code: o.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
    };
    eprintln!(
        "andruna-app {args:?}: exit {}\n--- stdout\n{}--- stderr\n{}",
        out.code, out.stdout, out.stderr
    );
    out
}

fn hello(mode: &str, extra: &[&str]) {
    let Some((root, dex)) = inputs("hello.dex") else {
        return;
    };
    let data = scratch(&format!("hello-{mode}"));
    let mut args = vec!["--mode", mode, "--no-boot-image"];
    args.extend_from_slice(extra);
    let d = dex.display().to_string();
    args.extend(["--classpath", &d, "Hello"]);
    let o = app(&root, &data, &args);
    assert_eq!(o.code, 0);
    assert!(o.stdout.contains("Hello, Andruna"));
}

#[test]
fn hello_in_the_interpreter() {
    hello("int", &[]);
}

#[test]
fn hello_with_the_jit() {
    hello("jit", &[]);
}

#[test]
fn hello_with_every_method_jit_compiled() {
    hello("jit", &["-Xjitthreshold:0"]);
}

#[test]
fn missing_main_class_fails_honestly() {
    let Some((root, dex)) = inputs("hello.dex") else {
        return;
    };
    let data = scratch("missing");
    let d = dex.display().to_string();
    let o = app(
        &root,
        &data,
        &[
            "--mode",
            "int",
            "--no-boot-image",
            "--classpath",
            &d,
            "NoSuchClass",
        ],
    );
    assert_ne!(o.code, 0);
    assert!(
        o.stderr.contains("NoSuchClass") || o.stdout.contains("NoSuchClass"),
        "the error names the class"
    );
}

#[test]
fn implicit_null_checks_and_stack_overflow_reach_art() {
    let Some((root, dex)) = inputs("faults.dex") else {
        return;
    };
    let data = scratch("faults");
    let d = dex.display().to_string();
    // Compiled at first call, so the null checks and the stack probe are
    // implicit (faults delivered as SIGSEGV to ART's handler).
    let o = app(
        &root,
        &data,
        &[
            "--mode",
            "jit",
            "--no-boot-image",
            "-Xjitthreshold:0",
            "--classpath",
            &d,
            "Faults",
        ],
    );
    assert_eq!(o.code, 0);
    assert!(
        o.stdout
            .contains("null checks: 2000 NullPointerException caught")
    );
    assert!(o.stdout.contains("StackOverflowError caught"));
}

/// The boot image is shared by the AOT tests and written once.
static BOOT: Mutex<()> = Mutex::new(());

#[test]
fn aot_boot_image_and_app_code() {
    let Some((root, dex)) = inputs("hello.dex") else {
        return;
    };
    let _g = BOOT.lock().unwrap_or_else(|e| e.into_inner());
    let data = scratch("aot");
    let isa = if cfg!(target_arch = "x86_64") {
        "x86_64"
    } else {
        "arm64"
    };
    if !root.join("javalib").join(isa).join("boot.art").is_file() {
        let o = app(&root, &data, &["--compile-boot"]);
        assert_eq!(o.code, 0, "dex2oat for the boot image");
    }
    // The app's dex in its own directory; dex2oat writes oat/<isa>/ there.
    let app_dir = data.join("app");
    std::fs::create_dir_all(&app_dir).unwrap();
    let local = app_dir.join("hello.dex");
    std::fs::copy(&dex, &local).unwrap();
    let l = local.display().to_string();
    let o = app(&root, &data, &["--compile", &l]);
    assert_eq!(o.code, 0, "dex2oat for the app");
    let odex = app_dir.join("oat").join(isa).join("hello.odex");
    assert!(odex.is_file(), "{} written", odex.display());
    let o = app(
        &root,
        &data,
        &["--mode", "aot", "-verbose:oat", "--classpath", &l, "Hello"],
    );
    assert_eq!(o.code, 0);
    assert!(o.stdout.contains("Hello, Andruna"));
}

/// Compiled JNI stubs take their slow paths (`art_jni_method_start` and
/// `art_jni_method_end`, which pass the `Thread*` to the runtime) when a
/// suspend or checkpoint request is pending. `JniStress` calls native
/// methods of the boot class path on several threads while the main thread
/// runs the GC and walks their stacks.
fn jni_stress(name: &str, extra: &[&str]) {
    let Some((root, dex)) = inputs("jnistress.dex") else {
        return;
    };
    let data = scratch(name);
    let d = dex.display().to_string();
    let mut args = extra.to_vec();
    args.extend(["--classpath", &d, "JniStress", "4", "2000"]);
    let o = app(&root, &data, &args);
    assert_eq!(o.code, 0);
    assert!(o.stdout.contains("jni stress: 4 threads"));
    assert!(!o.stderr.contains("SIG_DFL"), "no unclaimed fault");
}

/// The JNI stubs of the boot class path as AOT code in the boot image.
#[test]
fn jni_stub_slow_paths_with_the_boot_image() {
    if inputs("jnistress.dex").is_none() {
        return;
    }
    let isa = if cfg!(target_arch = "x86_64") {
        "x86_64"
    } else {
        "arm64"
    };
    {
        let _g = BOOT.lock().unwrap_or_else(|e| e.into_inner());
        if !art_root()
            .join("javalib")
            .join(isa)
            .join("boot.art")
            .is_file()
        {
            let o = app(&art_root(), &scratch("jni-boot"), &["--compile-boot"]);
            assert_eq!(o.code, 0, "dex2oat for the boot image");
        }
    }
    jni_stress("jni-aot", &["--mode", "jit"]);
}

/// Without the boot image the JIT compiles the stubs of the native methods
/// once they are hot (the default threshold, as in the libcore runs).
#[test]
fn jni_stub_slow_paths_with_jit_compiled_stubs() {
    jni_stress("jni-jit", &["--mode", "jit", "--no-boot-image"]);
}

/// `System.currentTimeMillis()` (gettimeofday) and `Instant.now()`
/// (`CLOCK_REALTIME`) read the Windows system time, not the epoch.
#[test]
fn wall_clock_is_the_system_time() {
    let Some((root, dex)) = inputs("clock.dex") else {
        return;
    };
    let data = scratch("clock");
    let d = dex.display().to_string();
    let now = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
    };
    let before = now();
    let o = app(
        &root,
        &data,
        &[
            "--mode",
            "int",
            "--no-boot-image",
            "--classpath",
            &d,
            "Clock",
        ],
    );
    let after = now();
    assert_eq!(o.code, 0);
    let value = |key: &str| -> i64 {
        o.stdout
            .lines()
            .find_map(|l| l.strip_prefix(key))
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or_else(|| panic!("no '{key}' line"))
    };
    let ms = value("currentTimeMillis:");
    assert!(
        ms >= before.as_millis() as i64 && ms <= after.as_millis() as i64,
        "currentTimeMillis {ms} outside [{}, {}]",
        before.as_millis(),
        after.as_millis()
    );
    let s = value("Instant.now:");
    assert!(s >= before.as_secs() as i64 && s <= after.as_secs() as i64);
    assert!(o.stdout.contains("nanoTime advances: true"));
}

/// The framework test program (`tests/framework/build.py`) and an ART root
/// with the framework staged (`build_guest.py framework`), or None
/// (skipped) when either is missing, unless `ANDRUNA_REQUIRE_FRAMEWORK=1`.
fn framework_inputs() -> Option<(PathBuf, PathBuf)> {
    let root = art_root();
    let dex = std::env::var_os("ANDRUNA_FRAMEWORK_TEST_DEX")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo().join("out/framework-tests/frameworkbasics.dex"));
    let staged = root.join("bin/andruna_app_process").is_file()
        && root.join("framework/framework.jar").is_file();
    if staged && dex.is_file() {
        return Some((root, dex));
    }
    if std::env::var_os("ANDRUNA_REQUIRE_FRAMEWORK").is_some() {
        panic!(
            "{} (framework) or {} is missing; run aosp/framework/build.py, \
             build_guest.py framework and tests/framework/build.py",
            root.display(),
            dex.display()
        );
    }
    eprintln!("skipped: the framework or {} is not built", dex.display());
    None
}

fn framework_basics(mode: &str, extra: &[&str]) -> Option<Out> {
    let (root, dex) = framework_inputs()?;
    let data = scratch(&format!("framework-{mode}"));
    let d = dex.display().to_string();
    let mut args = vec!["--framework", "--mode", mode];
    args.extend_from_slice(extra);
    args.extend(["--classpath", &d, "FrameworkBasics"]);
    // /dev/binder: the framework's Looper uses Binder (calling identity), so
    // the process needs a Binder broker, as sysd provides.
    let pipe = format!(
        r"\\.\pipe\andruna-app-framework-test-{mode}-{}",
        std::process::id()
    );
    let _broker = andruna_binder::host::Server::start(&pipe, Box::new(|_pid| Some(10_000)))
        .expect("binder broker");
    let o = app_env(&root, &data, &args, &[("ANDRUNA_BINDER_PIPE", &pipe)]);
    for check in [
        "SystemClock.uptimeMillis",
        "SystemProperties.get ro.build.version.sdk",
        "ActivityManager memory class",
        "Log.println",
        "Handler.sendMessage",
        "Handler.postDelayed",
        "Resources.getString(android.R.string.ok)",
        "RuntimeInit uncaught exception handler",
        "RuntimeInit http.agent",
        "MimeTypeMap png",
        "Process.setArgV0",
        "Process.setArgV0 /proc/self/cmdline",
        "ClassLoaderFactory namespace",
        "ApplicationSharedMemory",
        "Audio attributes of a legacy stream",
        "AudioTrack.getMinBufferSize",
        "ToneGenerator",
    ] {
        assert!(
            o.stdout.contains(&format!("PASS {check}")),
            "{check} passes"
        );
    }
    assert!(o.stdout.contains("ALL PASSED"));
    assert_eq!(o.code, 0);
    // android.util.Log reaches the logd stand-in (W and above on stderr).
    assert!(o.stderr.contains("framework log line from FrameworkBasics"));
    Some(o)
}

/// The parcels of Andruna's fused location answers (ADR 0209) against
/// microG's own classes, from its pinned APK (`cargo xtask fetch-microg`).
#[test]
fn framework_fused_location_parcels() {
    let Some((root, basics)) = framework_inputs() else {
        return;
    };
    let dex = basics.with_file_name("fusedlocationparcels.dex");
    let microg = std::env::var_os("ANDRUNA_MICROG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo().join("out/microg"))
        .join("com.google.android.gms-252432038.apk");
    if !dex.is_file() || !microg.is_file() {
        assert!(
            std::env::var_os("ANDRUNA_REQUIRE_FRAMEWORK").is_none(),
            "{} or {} is missing",
            dex.display(),
            microg.display()
        );
        eprintln!("skipped: {} or microG is missing", dex.display());
        return;
    }
    let data = scratch("fused-location-parcels");
    let cp = format!("{};{}", dex.display(), microg.display());
    let pipe = format!(
        r"\\.\pipe\andruna-app-fused-location-{}",
        std::process::id()
    );
    let _broker = andruna_binder::host::Server::start(&pipe, Box::new(|_pid| Some(10_000)))
        .expect("binder broker");
    let o = app_env(
        &root,
        &data,
        &["--framework", "--classpath", &cp, "FusedLocationParcels"],
        &[("ANDRUNA_BINDER_PIPE", &pipe)],
    );
    assert!(o.stdout.contains("ALL PASSED"), "{}", o.stdout);
    assert_eq!(o.code, 0);
}

#[test]
fn framework_basics_in_the_interpreter() {
    let o = framework_basics("int", &["--no-boot-image"]);
    if let Some(o) = o {
        assert!(
            o.stdout
                .contains("CODE android.os.Handler.dispatchMessage: none")
        );
    }
}

#[test]
fn framework_basics_with_the_jit_and_the_boot_image() {
    framework_basics("jit", &[]);
}

#[test]
fn framework_basics_ahead_of_time_with_the_framework_boot_image() {
    let Some((root, _)) = framework_inputs() else {
        return;
    };
    let ext = root
        .join("framework")
        .join(andruna_app::ISA)
        .join("boot-framework.art");
    if !ext.is_file() {
        if std::env::var_os("ANDRUNA_REQUIRE_FRAMEWORK").is_some() {
            panic!(
                "{} is missing; run andruna-app --framework --compile-boot",
                ext.display()
            );
        }
        eprintln!("skipped: {} is not compiled", ext.display());
        return;
    }
    // Without JIT, the framework's methods run the extension's AOT code.
    let o = framework_basics("aot", &[]).expect("framework inputs");
    let code = o
        .stdout
        .lines()
        .find_map(|l| l.strip_prefix("CODE android.os.Handler.dispatchMessage: "))
        .expect("CODE line");
    assert!(
        code.ends_with("boot-framework.oat"),
        "Handler.dispatchMessage runs from {code}"
    );
}

/// The framework's input path in an app process (ADR 0053): the test is the
/// input dispatcher (the compositor's `InputChannelPublisher` on one end of a
/// sequenced-packet pipe), and `FrameworkInput` (tests/framework) wraps the
/// other end, passed as a handle (`--adopt-handles`, ADR 0089), in an
/// `InputChannel` and consumes it with the framework's `InputEventReceiver`
/// (android_view_InputEventReceiver on libinput). Focus, keys, touch and
/// mouse events arrive as KeyEvent and MotionEvent objects and every event
/// is finished. With libhwui's natives the events also reach a Button
/// (CLICK) and an EditText takes Hebrew text through its InputConnection
/// (TEXT); `ANDRUNA_REQUIRE_VIEWS=1` makes their absence a failure.
#[test]
fn framework_input_events_reach_the_receiver() {
    use andruna_compositor::android::{key, keycode, motion, source};
    use andruna_compositor::clock;
    use andruna_compositor::input::{
        InputEvent, KeyEvent, MotionEvent, MotionSample, PointerCoords, PointerProperties, device,
    };
    use andruna_compositor::input_channel::{InputChannelPublisher, Reply};
    use std::io::{BufRead, BufReader};
    use std::os::windows::io::AsRawHandle;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    let Some((root, basics)) = framework_inputs() else {
        return;
    };
    let dex = basics.with_file_name("frameworkinput.dex");
    if !dex.is_file() {
        assert!(
            std::env::var_os("ANDRUNA_REQUIRE_FRAMEWORK").is_none(),
            "{} is missing; run tests/framework/build.py",
            dex.display()
        );
        eprintln!("skipped: {} is not built", dex.display());
        return;
    }
    let data = scratch("framework-input");
    let pipe = format!(
        r"\\.\pipe\andruna-app-framework-input-{}",
        std::process::id()
    );
    let _broker = andruna_binder::host::Server::start(&pipe, Box::new(|_pid| Some(10_000)))
        .expect("binder broker");
    let (disp, app) = andruna_seqpacket::SeqPacket::pair().unwrap();
    let inherit = app.inheritable_handle().unwrap();
    drop(app);
    let (wake_tx, wake_rx) = mpsc::channel::<()>();
    let wake = Mutex::new(wake_tx);
    let mut p = InputChannelPublisher::new(
        disp,
        Some(Box::new(move || {
            let _ = wake.lock().unwrap().send(());
        })),
    )
    .unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_andruna-app"))
        .arg("--art-root")
        .arg(&root)
        .arg("--data")
        .arg(&data)
        .args(["--framework", "--adopt-handles", "--classpath"])
        .arg(&dex)
        .arg("FrameworkInput")
        .arg((inherit.as_raw_handle() as usize).to_string())
        .env("ANDRUNA_BINDER_PIPE", &pipe)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .spawn()
        .expect("spawn andruna-app");
    drop(inherit);
    struct Kill(std::process::Child);
    impl Drop for Kill {
        fn drop(&mut self) {
            let _ = self.0.kill();
        }
    }
    let stdout = child.stdout.take().unwrap();
    let mut child = Kill(child);
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for l in BufReader::new(stdout).lines().map_while(Result::ok) {
            eprintln!("app: {l}");
            if tx.send(l).is_err() {
                break;
            }
        }
    });
    // The next line starting with `prefix`; other lines are skipped.
    let expect = |prefix: &str| -> String {
        let end = Instant::now() + Duration::from_secs(60);
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let l = rx
                .recv_timeout(left)
                .unwrap_or_else(|_| panic!("no {prefix} line from FrameworkInput"));
            if l.starts_with(prefix) {
                return l;
            }
        }
    };
    let views = expect("VIEWS");
    let have_views = !views.starts_with("VIEWS unavailable");
    if !have_views {
        assert!(
            std::env::var_os("ANDRUNA_REQUIRE_VIEWS").is_none(),
            "the widgets could not be made: {views}"
        );
    }
    let ready = expect("READY");
    assert_eq!(ready, "READY framework-input-test");
    if have_views {
        let text = expect("TEXT");
        assert_eq!(
            text, "TEXT \u{5e9}\u{5dc}\u{5d5}\u{5dd} inputType=0x1",
            "Hebrew committed into the EditText"
        );
    }

    let mut finished = 0usize;
    let mut latencies: Vec<i64> = Vec::new();
    let mut wait_finished = |p: &mut InputChannelPublisher, want: usize| {
        let end = Instant::now() + Duration::from_secs(20);
        while finished < want {
            let _ = wake_rx.recv_timeout(Duration::from_millis(50));
            for r in p.take_replies() {
                if let Reply::Finished { latency_ns, .. } = r {
                    finished += 1;
                    latencies.push(latency_ns);
                }
            }
            assert!(Instant::now() < end, "{finished} of {want} events finished");
        }
    };
    let now = clock::uptime_ns;
    let k = |action: i32, code: i32, scan: i32, t: i64| {
        InputEvent::Key(KeyEvent {
            device_id: device::KEYBOARD,
            source: source::KEYBOARD,
            action,
            flags: 0,
            key_code: code,
            scan_code: scan,
            meta_state: 0,
            repeat_count: 0,
            down_time_ns: t,
            event_time_ns: t,
        })
    };
    let m = |dev: i32, src: u32, tool: i32, action: i32, t: i64, x: f32, y: f32| {
        InputEvent::Motion(MotionEvent {
            device_id: dev,
            source: src,
            action,
            action_button: 0,
            flags: 0,
            meta_state: 0,
            button_state: 0,
            classification: 0,
            down_time_ns: t,
            raw_offset: (100.0, 50.0),
            pointers: vec![PointerProperties {
                id: 0,
                tool_type: tool,
            }],
            samples: vec![MotionSample {
                event_time_ns: t,
                coords: vec![PointerCoords::xy(x, y).with(motion::AXIS_PRESSURE, 1.0)],
            }],
        })
    };

    p.publish(&InputEvent::Focus { has_focus: true }, now())
        .unwrap();
    assert_eq!(expect("FOCUS"), "FOCUS 1");
    wait_finished(&mut p, 1);

    let t = now();
    p.publish(&k(key::ACTION_DOWN, keycode::A, 30, t), t)
        .unwrap();
    assert_eq!(expect("KEY"), "KEY 0 KEYCODE_A 30 0 0 1 0x101");
    p.publish(&k(key::ACTION_UP, keycode::A, 30, t + 1_000_000), now())
        .unwrap();
    assert_eq!(expect("KEY"), "KEY 1 KEYCODE_A 30 0 0 1 0x101");
    wait_finished(&mut p, 3);

    // A tap in the middle of the button (the first 400x200 of the layout).
    let t = now();
    let tap = |a, t| {
        m(
            device::TOUCHSCREEN,
            source::TOUCHSCREEN,
            motion::TOOL_TYPE_FINGER,
            a,
            t,
            200.0,
            100.0,
        )
    };
    p.publish(&tap(motion::ACTION_DOWN, t), t).unwrap();
    assert_eq!(
        expect("MOTION"),
        "MOTION 0 1 200.0 100.0 300.0 150.0 0 0x1002 0 1"
    );
    p.publish(&tap(motion::ACTION_UP, t), now()).unwrap();
    assert_eq!(
        expect("MOTION"),
        "MOTION 1 1 200.0 100.0 300.0 150.0 0 0x1002 0 1"
    );
    if have_views {
        assert_eq!(expect("CLICK"), "CLICK button");
    }
    wait_finished(&mut p, 5);

    // The mouse hovering over the text field.
    let t = now();
    p.publish(
        &m(
            device::MOUSE,
            source::MOUSE,
            motion::TOOL_TYPE_MOUSE,
            motion::ACTION_HOVER_MOVE,
            t,
            150.0,
            300.0,
        ),
        t,
    )
    .unwrap();
    assert_eq!(
        expect("MOTION"),
        "MOTION 7 1 150.0 300.0 250.0 350.0 0 0x2002 0 3"
    );
    wait_finished(&mut p, 6);

    // Escape ends the program.
    let t = now();
    p.publish(&k(key::ACTION_DOWN, keycode::ESCAPE, 1, t), t)
        .unwrap();
    p.publish(&k(key::ACTION_UP, keycode::ESCAPE, 1, t + 1_000_000), now())
        .unwrap();
    expect("DONE");
    let status = child.0.wait().unwrap();
    assert_eq!(status.code(), Some(0));
    latencies.sort_unstable();
    println!(
        "framework input: {} events finished, publish to finished median {:.1} us, max {:.1} us",
        latencies.len(),
        latencies[latencies.len() / 2] as f64 / 1000.0,
        latencies[latencies.len() - 1] as f64 / 1000.0
    );
}

/// A framework test program of `tests/framework/build.py` (next to
/// `frameworkbasics.dex`) and the ART root, or None (skipped).
fn framework_program(dex: &str) -> Option<(PathBuf, PathBuf)> {
    let (root, basics) = framework_inputs()?;
    let d = basics.with_file_name(dex);
    if d.is_file() {
        return Some((root, d));
    }
    if std::env::var_os("ANDRUNA_REQUIRE_FRAMEWORK").is_some() {
        panic!("{} is missing; run tests/framework/build.py", d.display());
    }
    eprintln!("skipped: {} is not built", d.display());
    None
}

/// The system server's configuration change decisions (ADR 0088) on the
/// framework's Configuration, ActivityInfo and SizeConfigurationBuckets.
#[test]
fn framework_configuration_changes_decide_relaunch_or_on_configuration_changed() {
    let Some((root, dex)) = framework_program("configchangescheck.dex") else {
        return;
    };
    let data = scratch("config-changes");
    let d = dex.display().to_string();
    let pipe = format!(
        r"\\.\pipe\andruna-app-config-changes-test-{}",
        std::process::id()
    );
    let _broker = andruna_binder::host::Server::start(&pipe, Box::new(|_pid| Some(10_000)))
        .expect("binder broker");
    let o = app_env(
        &root,
        &data,
        &["--framework", "--classpath", &d, "ConfigChangesCheck"],
        &[("ANDRUNA_BINDER_PIPE", &pipe)],
    );
    for check in [
        "task configuration over the display's",
        "same configuration: nothing",
        "window moved: new configuration, no relaunch",
        "resized to portrait without configChanges: relaunch",
        "resized to portrait with configChanges: onConfigurationChanged",
        "size change within the app's buckets: no relaunch",
        "size change across the app's buckets: relaunch",
        "monitor with another density: relaunch for density",
        "monitor with another density, configChanges density: onConfigurationChanged",
        "non-resizable activity in its fixed size: no relaunch",
    ] {
        assert!(o.stdout.contains(&format!("PASS {check}")), "{check}");
    }
    assert!(o.stdout.contains("ALL PASSED"));
    assert_eq!(o.code, 0);
}
