//! ADR 0248 for pages after their browser ended: what a page of the next one
//! captures with ends too when the app is left, whatever is still there of
//! the first, and is ended again for as long as the app is away, as a device
//! may take long to open. Fake devices: the browser is started with them in
//! a process made for it.

use std::io::Read;
use std::os::windows::io::AsHandle;
use std::path::Path;
use std::time::{Duration, Instant};

use andruna_sysd::Layout;
use andruna_sysd::appcontainer::{self, Capability, Launch, Salt};
use andruna_webview::host::{InUse, set_in_use};
use andruna_webview::proto::{Bounds, Command, Settings};
use andruna_webview::{Config, Host, Parent, configure};
use serde_json::Value;

const ROOT: &str = "ANDRUNA_TEST_WEBVIEW_ROOT";

/// Views of the first browser; any of them may be asked before the last's.
const OLD: u32 = 5;

const PAGE: &str = r#"<title>left</title><script>(async () => {
  const say = m => console.log('CAPTURE ' + m);
  const p = await navigator.permissions.query({name: 'camera'});
  p.onchange = () => { if (p.state === 'denied') say('denied'); };
  try {
    const s = await navigator.mediaDevices.getUserMedia({video: true});
    const t = s.getTracks()[0];
    t.onended = () => say('ended');
    say(/^fake/i.test(t.label) ? 'runs' : 'REAL');
  } catch (e) { say(e.name); }
})();</script>"#;

fn create(id: u32) {
    let host = Host::get();
    host.send(
        Command::Create {
            id,
            bounds: Bounds {
                x: 50,
                y: 50,
                width: 320,
                height: 240,
                visible: true,
                clip: None,
                main: true,
                holes: Vec::new(),
                window: 0,
                surface: 0,
            },
            settings: Settings {
                javascript: true,
                scale: 1.0,
                ..Default::default()
            },
            language: None,
        },
        Vec::new(),
    );
    let c = wait("the view", |e| e["ev"] == "created" && e["id"] == id);
    assert_eq!(c["ok"], true, "{c}");
}

/// Grants what pages ask for, until an event matches.
fn wait(what: &str, f: impl Fn(&Value) -> bool) -> Value {
    let host = Host::get();
    let end = Instant::now() + Duration::from_secs(60);
    while Instant::now() < end {
        let Some(e) = host.next_event(Duration::from_millis(200)) else {
            continue;
        };
        eprintln!("event {e}");
        if e["ev"] == "permission" {
            host.send(
                Command::Permission {
                    token: e["token"].as_u64().unwrap(),
                    video: true,
                    audio: true,
                },
                Vec::new(),
            );
        }
        if f(&e) {
            return e;
        }
    }
    panic!("not in 60 s: {what}");
}

fn said(what: &str) {
    let what = format!("CAPTURE {what}");
    wait(&what, |e| e["ev"] == "console" && e["message"] == *what);
}

fn capture(id: u32) {
    Host::get().send(
        Command::LoadData {
            id,
            base_url: Some("https://left.invalid/".into()),
            mime: "text/html".into(),
            history_url: None,
        },
        PAGE.as_bytes().to_vec(),
    );
    said("runs");
}

fn used(camera: bool) {
    set_in_use(InUse {
        camera,
        microphone: false,
    });
}

/// Not a test: the process with the fake devices.
#[test]
#[ignore = "started by the other test"]
fn with_fake_devices() {
    let root = std::env::var_os(ROOT).expect("started by the other test");
    assert!(configure(Config {
        user_data: Path::new(&root).join("app_webview"),
        suffixes: true,
        parent: Parent::None,
        proxy: Default::default(),
    }));
    used(true);
    for id in 1..=OLD {
        create(id);
    }
    capture(1);
    Host::get().send(
        Command::Load {
            id: 1,
            url: "edge://inducebrowsercrashforrealz".into(),
            headers: Vec::new(),
        },
        Vec::new(),
    );
    wait("the browser's end", |e| {
        e["ev"] == "processFailed" && e["what"] == "browserExited"
    });
    // The views of the first stay, as an app may leave them.
    create(OLD + 1);
    capture(OLD + 1);
    used(false);
    said("ended");
    // Again and again while the app is away,
    for _ in 0..3 {
        said("denied");
    }
    // and not when it is back.
    used(true);
    capture(OLD + 1);
    let host = Host::get();
    let end = Instant::now() + Duration::from_secs(7);
    while Instant::now() < end {
        if let Some(e) = host.next_event(Duration::from_millis(200)) {
            assert_ne!(e["ev"], "console", "{e}");
        }
    }
}

#[test]
fn captures_end_in_the_browser_after_a_crashed_one() {
    let root =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("webview-left-{}", std::process::id()));
    // An earlier run may have had this process id.
    let _ = std::fs::remove_dir_all(&root);
    let install = root.join("install");
    std::fs::create_dir_all(&install).unwrap();
    let this = std::env::current_exe().unwrap();
    let exe = install.join("left.exe");
    std::fs::copy(&this, &exe).unwrap();
    // The GNU builds open the loader beside the program (build.rs puts it
    // beside the probe).
    let loader =
        Path::new(env!("CARGO_BIN_EXE_andruna-webview-probe")).with_file_name("WebView2Loader.dll");
    if loader.is_file() {
        std::fs::copy(&loader, install.join("WebView2Loader.dll")).unwrap();
    }
    appcontainer::grant_runtime(&install).unwrap();
    let layout = Layout::new(root.clone());
    let name = format!("org.andruna.test.webview.left.p{}", std::process::id());
    let salt = Salt::generate().unwrap();
    let sandbox = appcontainer::install(&layout, &name, &salt).unwrap();
    let data = appcontainer::data_dir(&layout, &name);
    let temp = data.join("tmp");
    std::fs::create_dir_all(&temp).unwrap();

    // In a container, as an app's process: WebView2 does not take the
    // arguments of the environment from an elevated process, which the
    // tests are on the CI runners.
    let mut env = appcontainer::container_environment(&temp);
    env.push(format!("{ROOT}={}", data.display()));
    env.push("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--use-fake-device-for-media-stream".into());
    let args = ["--exact", "with_fake_devices", "--ignored", "--nocapture"].map(String::from);
    let (mut out_r, out_w) = std::io::pipe().unwrap();
    let process = appcontainer::launch(&Launch {
        sandbox: &sandbox,
        capabilities: &[Capability::Runtime],
        exe: &exe,
        args: &args,
        stdio: [None, Some(out_w.as_handle()), Some(out_w.as_handle())],
        inherit: &[],
        job: None,
        environment: Some(&env),
        handle_env: None,
        current_dir: Some(&data),
        suspended: false,
        less_privileged: None,
    })
    .unwrap();
    drop(out_w);
    let reader = std::thread::spawn(move || {
        let mut log = Vec::new();
        let _ = out_r.read_to_end(&mut log);
        String::from_utf8_lossy(&log).into_owned()
    });
    let code = process.wait(Duration::from_secs(300)).unwrap();
    if code.is_none() {
        process.kill();
    }
    let log = reader.join().unwrap();
    let _ = appcontainer::uninstall(&layout, &name, &salt);
    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(code, Some(0), "none: still running after 300 s\n{log}");
    assert!(log.contains("1 passed"), "the test did not run: {log}");
    println!("{log}");
}
