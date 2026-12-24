//! The system input services (andruna_inputd, ADR 0054) as sysd starts
//! them (`andruna_sysd::input::InputServices`, the production path) and
//! as an app sees them through Binder: sysd's broker and servicemanager,
//! andruna_inputd as the `system` uid with the compositor's device
//! descriptions and the key character map overlay generated from the
//! Windows Hebrew layout, and the guest program `input_service_test` as an
//! app (aosp/guest/input/tests).
//!
//! Checked: the devices-changed listener InputManagerGlobal registers
//! first; device ids; every device's Java `InputDevice` parcel read to its
//! end (its key character map through libinput, Hebrew letters unshifted
//! and Latin capitals with Shift); motion ranges; a missing device;
//! setPointerIcon answered (not shown); the keys of the devices; no reply
//! and no exception for an unimplemented method; the input method client's
//! setActive and onStartInputResult (ERROR_NO_IME); IME text sysd sends
//! (Hebrew composition, commit, finish) arriving on the editor's
//! `IRemoteInputConnection` as one-way calls with the Java proxy's
//! parcels; text committed in a task window of sysd's window manager (a
//! surrogate pair posted to the window) reaching the editor; a keyboard
//! layout change (Hebrew to US) reaching the listener with a new
//! generation and a reloaded key character map.
//!
//! With `ANDRUNA_MEASURE=<n>`: n commits one at a time, from sysd's send
//! to the app's line for the call (printed as `ime_latency_us`).
//!
//! Needs the guest system root (`python aosp/tools/build_guest.py input`)
//! and andruna-elf (`cargo build -p andruna-linker`, or `ANDRUNA_ELF`).
//! Skips without them unless `ANDRUNA_REQUIRE_GUEST=1`.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use andruna_compositor::drive::Gesture;
use andruna_compositor::input::{ImeEvent, kcm};
use andruna_compositor::sys::{inject, win};
use andruna_compositor::wire;
use andruna_sysd::binder::{Binder, ServiceManagerConfig};
use andruna_sysd::ime::channel::KIND_EDITOR;
use andruna_sysd::input::{InputConfig, InputServices, InputSetup};
use andruna_sysd::wm::{TaskSpec, WindowManager};

const APP_UID: u32 = 10_078;

struct KillOnDrop(std::process::Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn arch() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x64"
    }
}

fn andruna_elf() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("ANDRUNA_ELF") {
        return Some(p.into());
    }
    let exe = std::env::current_exe().ok()?;
    let profile = exe.parent()?.parent()?;
    [
        profile.join("andruna-elf.exe"),
        profile.parent()?.join("release").join("andruna-elf.exe"),
        profile.parent()?.join("debug").join("andruna-elf.exe"),
    ]
    .into_iter()
    .find(|p| p.exists())
}

/// Lines of a child's stdout.
fn lines(child: &mut std::process::Child) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel();
    let out = child.stdout.take().unwrap();
    std::thread::spawn(move || {
        for l in BufReader::new(out).lines().map_while(Result::ok) {
            if tx.send(l).is_err() {
                break;
            }
        }
    });
    rx
}

fn until(rx: &mpsc::Receiver<String>, prefix: &str, seen: &mut Vec<String>) -> String {
    loop {
        let l = rx
            .recv_timeout(Duration::from_secs(30))
            .unwrap_or_else(|_| panic!("no {prefix} line; got:\n{}", seen.join("\n")));
        seen.push(l.clone());
        if l.starts_with(prefix) {
            return l;
        }
    }
}

/// The (id, generation) pairs of a DEVICES_CHANGED line.
fn pairs(line: &str) -> Vec<(i32, i32)> {
    let v: Vec<i32> = line
        .split_whitespace()
        .skip(2)
        .map(|x| x.parse().unwrap())
        .collect();
    v.chunks(2).map(|c| (c[0], c[1])).collect()
}

fn median_p90(mut v: Vec<f64>) -> (f64, f64) {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    (v[v.len() / 2], v[(v.len() * 9 / 10).min(v.len() - 1)])
}

/// A window manager with sysd's own task windows (`window_owner = "sysd"`,
/// the fallback of ADR 0172): this test drives sysd's compositor, which has
/// no window to open when the apps own theirs. `None` (reported) when
/// `ANDRUNA_WINDOW_OWNER` asks for the apps' windows.
fn sysd_windows(name: &str) -> Option<std::sync::Arc<WindowManager>> {
    use andruna_sysd::wm::{WindowOwner, WindowSettings};
    if WindowOwner::from_env().is_some_and(|o| o != WindowOwner::Sysd) {
        eprintln!("skipped: ANDRUNA_WINDOW_OWNER chooses the apps' windows");
        return None;
    }
    let dir = std::env::temp_dir().join(format!("andruna-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("window-settings.txt"), "window_owner=sysd\n").unwrap();
    let wm = WindowManager::new();
    wm.set_window_settings(Some(WindowSettings::new(dir)));
    Some(wm)
}

#[test]
fn input_and_input_method_services() {
    let system = repo().join("out/guest").join(arch()).join("system-root");
    let app = system.join("bin/input_service_test");
    let required = std::env::var("ANDRUNA_REQUIRE_GUEST").as_deref() == Ok("1");
    let sm = andruna_elf().and_then(|elf| ServiceManagerConfig::in_system_root(elf, &system));
    let cfg = sm.as_ref().and_then(InputConfig::beside);
    let (Some(sm), Some(cfg)) = (sm, cfg.filter(|_| app.is_file())) else {
        assert!(!required, "guest system root or andruna-elf missing");
        eprintln!(
            "skipped: no andruna_inputd in {} or no andruna-elf",
            system.display()
        );
        return;
    };
    let (Some(hebrew), Some(us)) = (
        kcm::for_windows_layout("0000040D"),
        kcm::for_windows_layout("00000409"),
    ) else {
        assert!(!required, "no Hebrew or US keyboard layout");
        eprintln!("skipped: Windows has no Hebrew or US layout");
        return;
    };
    let measure: usize = std::env::var("ANDRUNA_MEASURE")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);

    // Inside the build tree, never outside the repository.
    let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("input-services-{}", std::process::id()));
    let name = format!(r"\\.\pipe\Andruna.binder.inputtest.{}", std::process::id());
    let binder = Binder::start(&name).unwrap();
    let _sm = KillOnDrop(
        binder
            .start_servicemanager(&sm, &root.join("servicemanager"))
            .expect("servicemanager"),
    );
    let t = Instant::now();
    let services = Arc::new(
        InputServices::start(
            &binder,
            &cfg,
            &root.join("inputd-root"),
            &InputSetup {
                display: (1920, 1080),
                overlay: hebrew.clone(),
            },
        )
        .expect("andruna_inputd"),
    );
    println!("inputd start: {:.1} ms", t.elapsed().as_secs_f64() * 1000.0);

    // The editor expects: composing, commit, finish, the measured commits,
    // the window's commit.
    let expected = 3 + measure + 1;
    let ar = root.join("app");
    std::fs::create_dir_all(&ar).unwrap();
    let mut acmd = binder.native_command(
        &sm.elf_runner,
        &app,
        &[expected.to_string(), "layout".to_string()],
        &sm.lib_dirs,
        &ar,
    );
    acmd.stdout(Stdio::piped());
    let child = acmd.spawn().unwrap();
    binder.allow(child.id(), APP_UID);
    let mut app_proc = KillOnDrop(child);
    let arx = lines(&mut app_proc.0);
    let mut out = Vec::new();
    until(&arx, "IME_READY", &mut out);
    let text = out.join("\n");
    println!("{text}");

    assert!(text.contains("LISTENER registered"), "{text}");
    assert!(text.contains("IDS -1 1 2 3 4"), "{text}");
    assert!(
        text.contains("DEVICE id=1 kcmDevice=1 name=Andruna keyboard descriptor=andruna:1 virtual=0 sources=257 keyboard=2 display=-1 enabled=1 ranges=0 kcm=yes"),
        "{text}"
    );
    // The Hebrew layout through the device's key character map.
    assert!(
        text.contains("KCM device=1 generation=1 A=1513 shiftA=65 T=1488"),
        "{text}"
    );
    assert!(
        text.contains("DEVICE id=3 kcmDevice=3 name=Andruna touchscreen"),
        "{text}"
    );
    assert!(
        text.contains("RANGE device=3 axis=0 source=4098 min=0.00 max=1919.00"),
        "{text}"
    );
    assert!(
        text.contains("RANGE device=2 axis=9 source=8194 min=-1.00 max=1.00"),
        "{text}"
    );
    assert!(text.contains("MISSING_DEVICE null=1"), "{text}");
    // The caller gets the value its proxy reads from an empty reply.
    assert!(text.contains("UNANSWERED unknown=1 empty=1"), "{text}");
    // Back, Enter and a game controller's A: of any device, of the
    // keyboard, of the mouse and of a device that is not there.
    for line in [
        "HAS_KEYS device=-1 any=1 n=3 1 1 0",
        "HAS_KEYS device=1 any=1 n=3 1 1 0",
        "HAS_KEYS device=2 any=0 n=3 0 0 0",
        "HAS_KEYS device=99 any=0 n=3 0 0 0",
        // EX_ILLEGAL_ARGUMENT.
        "HAS_KEYS_SHORT exception=-3",
        // Key codes are positions; a touchscreen has none.
        "KEY_LOCATION device=1 Q=45",
        "KEY_LOCATION device=3 Q=0",
    ] {
        assert!(text.contains(line), "{line} missing in\n{text}");
    }
    assert!(text.contains("POINTER_ICON applied=0"), "{text}");
    assert!(!text.contains("parcel longer"), "{text}");
    // The input method client, as InputMethodManager's stub reads it.
    assert!(
        text.contains("CLIENT setActive flags=oneway active=1 fullscreen=0"),
        "{text}"
    );
    assert!(
        text.contains("CLIENT onStartInputResult flags=oneway nonNull=1 result=6 method=null a11y=-1 channel=0 id=null sequence=-1 suppress=0 startInputSeq=1 rest=0"),
        "{text}"
    );
    // What a window's softInputMode says of the on-screen keyboard (ADR
    // 0271), as Android decides it.
    assert!(
        text.contains("CLIENT setImeVisibility flags=oneway visible=1 token=0 rest=0"),
        "{text}"
    );
    for line in [
        "SOFT_INPUT visible-forward=show",
        "SOFT_INPUT visible-back=nothing",
        "SOFT_INPUT visible-no-editor=nothing",
        "SOFT_INPUT visible-no-editor-old-app=show",
        "SOFT_INPUT always-visible-back=show",
        "SOFT_INPUT always-visible-same-window=nothing",
        "SOFT_INPUT hidden-forward=nothing",
        "SOFT_INPUT always-hidden=nothing",
        "SOFT_INPUT unspecified-forward=show",
        "SOFT_INPUT unspecified-back=nothing",
        "SOFT_INPUT unspecified-no-editor=hide",
        "SOFT_INPUT unspecified-popup=nothing",
        "SOFT_INPUT same-window-no-editor=hide",
        "SOFT_INPUT unchanged-no-editor-requested=hide",
    ] {
        assert!(text.contains(line), "{line} missing in\n{text}");
    }
    // No IME request tracker: null, which the framework allows.
    assert!(text.contains("IME_TRACKER null"), "{text}");

    // IME text from sysd to the focused editor.
    services
        .send_ime(ImeEvent::Composing {
            text: "\u{05E9}\u{05B8}".into(),
            cursor: 2,
            target: None,
        })
        .unwrap();
    services
        .send_ime(ImeEvent::Commit {
            text: "\u{05E9}\u{05DC}\u{05D5}\u{05DD}".into(),
        })
        .unwrap();
    services.send_ime(ImeEvent::FinishComposing).unwrap();
    let mut calls = Vec::new();
    until(&arx, "IC finishComposingText", &mut calls);
    let calls = calls.join("\n");
    println!("{calls}");
    assert!(
        calls.contains("IC setComposingText session=0 flags=oneway cursor=1 text=\u{05E9}\u{05B8}"),
        "{calls}"
    );
    assert!(
        calls.contains(
            "IC commitText session=0 flags=oneway cursor=1 text=\u{05E9}\u{05DC}\u{05D5}\u{05DD}"
        ),
        "{calls}"
    );
    assert!(
        calls.contains("IC finishComposingText session=0 flags=oneway"),
        "{calls}"
    );

    if measure > 0 {
        let mut us = Vec::new();
        let mut seen = Vec::new();
        for i in 0..measure {
            let t = Instant::now();
            services
                .send_ime(ImeEvent::Commit {
                    text: format!("\u{05D0}{i}"),
                })
                .unwrap();
            until(&arx, "IC commitText", &mut seen);
            us.push(t.elapsed().as_secs_f64() * 1e6);
        }
        // The first few warm the path up.
        let warm = us.split_off(us.len().min(5));
        let (m, p) = median_p90(if warm.is_empty() { us } else { warm });
        println!("ime_latency_us median={m:.0} p90={p:.0} n={measure}");
    }

    // A task window of sysd's window manager: text the Windows input
    // method commits there (here a surrogate pair, as the emoji panel
    // sends it) reaches the editor through the input services.
    // The services get the layout the compositor thread will report, so
    // opening the window changes nothing and the layout change below is
    // the test's own.
    services.set_layout(&InputSetup::current().overlay);
    let Some(wm) = sysd_windows("input-services") else {
        return;
    };
    wm.set_input_services(Some(services.clone()));
    match wm.open_task(&TaskSpec {
        package: "com.example.input".into(),
        title: "\u{05E7}\u{05DC}\u{05D8}".into(),
        client_size: Some(andruna_compositor::geom::Size::new(320, 240)),
        ..Default::default()
    }) {
        Ok(task) => {
            // The window session's InputChannel (the framework's
            // addToDisplay): IME text then goes to the input services.
            let _app_end = wm.input_channel(task.window, 1).expect("input channel");
            wm.focus_input_channel(task.window, Some(1))
                .expect("the focus");
            // The app hears of the focus and starts its editor. The one of
            // this test's app runs since before, so its report comes from
            // here.
            wm.drive(task.window, &Gesture::Focus(true)).unwrap();
            let mut report = Vec::new();
            report.extend_from_slice(&12u32.to_le_bytes());
            report.extend_from_slice(&KIND_EDITOR.to_le_bytes());
            report.extend_from_slice(&wire::VERSION.to_le_bytes());
            report.extend_from_slice(&APP_UID.to_le_bytes());
            services.ime_channel().dispatch(&report);
            let hwnd = win::Hwnd(wm.native_window(task.window).expect("window"));
            const WM_CHAR: u32 = 0x102;
            let t = Instant::now();
            inject::post(hwnd, WM_CHAR, 0xD83D, 1).unwrap();
            inject::post(hwnd, WM_CHAR, 0xDE00, 1).unwrap();
            let mut seen = Vec::new();
            let l = until(&arx, "IC commitText", &mut seen);
            println!(
                "window commit: {l} ({:.2} ms from the posted message)",
                t.elapsed().as_secs_f64() * 1000.0
            );
            assert!(l.ends_with("text=\u{1F600}"), "{l}");
            wm.close(task.window);
            assert!(wm.wait_closed(task.window, Duration::from_secs(10)));
        }
        Err(e) => {
            // No desktop: the compositor cannot open a window; the
            // editor's last expected call comes from here instead.
            assert!(!required, "no task window: {e}");
            eprintln!("no task window ({e}): committing directly");
            services
                .send_ime(ImeEvent::Commit {
                    text: "\u{1F600}".into(),
                })
                .unwrap();
        }
    }

    // A keyboard layout change: the listener hears of it, the keyboard
    // has a new generation and the US map. (From Hebrew, so there is a
    // change whatever the current layout is.)
    let mut rest = Vec::new();
    until(&arx, "LAYOUT_WAIT", &mut rest);
    let from = rest.len();
    services.set_layout(&hebrew);
    let t = Instant::now();
    assert!(services.set_layout(&us));
    assert!(!services.set_layout(&us), "the same layout reloaded");
    until(&arx, "DONE", &mut rest);
    println!(
        "layout change to DONE: {:.2} ms",
        t.elapsed().as_secs_f64() * 1000.0
    );
    let after = &rest[from..];
    println!("{}", after.join("\n"));
    // The last change: its pairs, then the keyboard read again with the
    // generation the change announced and the US map.
    let c = after
        .iter()
        .rposition(|l| l.starts_with("DEVICES_CHANGED"))
        .expect("no DEVICES_CHANGED");
    assert!(
        after[c].starts_with("DEVICES_CHANGED flags=oneway"),
        "{}",
        after[c]
    );
    let p = pairs(&after[c]);
    assert_eq!(p.len(), 5, "{}", after[c]);
    let generation = p.iter().find(|(id, _)| *id == 1).expect("keyboard").1;
    assert!(generation >= 2, "{}", after[c]);
    assert!(p.contains(&(3, 1)), "{}", after[c]);
    let kcm_line = after[c..]
        .iter()
        .find(|l| l.starts_with("KCM device=1"))
        .expect("no KCM line");
    assert!(
        kcm_line.starts_with(&format!(
            "KCM device=1 generation={generation} A=97 shiftA=65 T=116"
        )),
        "{kcm_line}"
    );
    let st = app_proc.0.wait().unwrap();
    assert!(st.success(), "{st:?}");
    wm.shutdown();
    drop(services);
    let _ = std::fs::remove_dir_all(&root);
}
