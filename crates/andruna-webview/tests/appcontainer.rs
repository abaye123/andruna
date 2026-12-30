//! WebView2 inside a package's AppContainer (ADR 0116), with the probe
//! program (`andruna-webview-probe`) started as sysd starts app
//! processes:
//!
//! - a page loads and runs script in the container; the WebView2 profile
//!   is created in the package's data directory;
//! - the view's window, a top-level window of the contained process, is
//!   made a child of a window of this (higher integrity) process by
//!   `andruna_compositor::sys::win::adopt_child`, as sysd's compositor
//!   does with a task window, and the page shows inside it (screenshot);
//! - a page's camera and microphone requests get what the app grants (the
//!   browser's fake devices; ADR 0117), and what it captures ends when the
//!   app is left (ADR 0248);
//! - without the `internetClient` capability (no `INTERNET` permission)
//!   a page cannot reach a host on the internet.

use std::io::Read;
use std::os::windows::io::AsHandle;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use andruna_compositor::sys::{capture, win::Hwnd};
use andruna_sysd::Layout;
use andruna_sysd::appcontainer::{self, Capability, ContainedProcess, Launch, Salt, Sandbox};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

struct Pkg {
    root: PathBuf,
    name: String,
    salt: Salt,
    sb: Sandbox,
    exe: PathBuf,
}

impl Pkg {
    fn install(test: &str) -> Pkg {
        let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("andruna-webview-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("install")).unwrap();
        // The install directory, readable through the runtime capability
        // as sysd grants it.
        let exe = root.join("install").join("andruna-webview-probe.exe");
        std::fs::copy(env!("CARGO_BIN_EXE_andruna-webview-probe"), &exe).unwrap();
        // The WebView2 loader beside it, as the installer ships it (the GNU
        // builds open it there; build.rs puts it beside the probe).
        let loader = std::path::Path::new(env!("CARGO_BIN_EXE_andruna-webview-probe"))
            .with_file_name("WebView2Loader.dll");
        if loader.is_file() {
            std::fs::copy(&loader, root.join("install").join("WebView2Loader.dll")).unwrap();
        }
        appcontainer::grant_runtime(&root.join("install")).unwrap();
        let name = format!("org.andruna.test.webview.{test}.p{}", std::process::id());
        let salt = Salt::generate().unwrap();
        let sb = appcontainer::install(&Layout::new(root.clone()), &name, &salt).unwrap();
        Pkg {
            root,
            name,
            salt,
            sb,
            exe,
        }
    }

    fn data(&self) -> PathBuf {
        appcontainer::data_dir(&Layout::new(self.root.clone()), &self.name)
    }
}

impl Drop for Pkg {
    fn drop(&mut self) {
        let _ = appcontainer::uninstall(&Layout::new(self.root.clone()), &self.name, &self.salt);
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Starts the probe in the package's container; its output lines arrive
/// on the receiver.
fn start(
    pkg: &Pkg,
    caps: &[Capability],
    mode: &str,
    url: &str,
    linger_ms: u32,
) -> (ContainedProcess, mpsc::Receiver<String>) {
    start_with(pkg, caps, mode, url, linger_ms, &[])
}

/// [`start`] with more environment variables.
fn start_with(
    pkg: &Pkg,
    caps: &[Capability],
    mode: &str,
    url: &str,
    linger_ms: u32,
    more: &[(&str, &str)],
) -> (ContainedProcess, mpsc::Receiver<String>) {
    let temp = pkg.data().join("tmp");
    std::fs::create_dir_all(&temp).unwrap();
    let mut env = appcontainer::container_environment(&temp);
    env.extend(more.iter().map(|(k, v)| format!("{k}={v}")));
    let args = vec![
        pkg.data().join("webview2").display().to_string(),
        mode.to_string(),
        url.to_string(),
        linger_ms.to_string(),
    ];
    let (mut out_r, out_w) = std::io::pipe().unwrap();
    let p = appcontainer::launch(&Launch {
        sandbox: &pkg.sb,
        capabilities: caps,
        exe: &pkg.exe,
        args: &args,
        stdio: [None, Some(out_w.as_handle()), Some(out_w.as_handle())],
        inherit: &[],
        job: None,
        environment: Some(&env),
        handle_env: None,
        current_dir: Some(&pkg.data()),
        suspended: false,
        less_privileged: None,
    })
    .unwrap();
    drop(out_w);
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut pending = String::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = out_r.read(&mut buf).unwrap_or(0);
            if n == 0 {
                break;
            }
            pending.push_str(&String::from_utf8_lossy(&buf[..n]));
            while let Some(i) = pending.find('\n') {
                let line = pending[..i].trim_end().to_string();
                pending.drain(..=i);
                eprintln!("probe: {line}");
                let _ = tx.send(line);
            }
        }
    });
    (p, rx)
}

/// Fails the test with what the runtime reported when a browser process
/// of the view failed (kind, reason, exit code and module), rather than
/// waiting for an event that will not come.
fn fail_on_process_failure(line: &str) {
    assert!(
        !line.contains("\"ev\":\"processFailed\""),
        "a WebView2 process of the contained view failed: {line}"
    );
}

/// Pumps this thread's messages (the parent window's) until `f` returns
/// a value or 60 s passed.
fn pump_until<T>(mut f: impl FnMut() -> Option<T>) -> Option<T> {
    let end = Instant::now() + Duration::from_secs(60);
    let mut msg = MSG::default();
    while Instant::now() < end {
        // SAFETY: the standard message pump of this thread.
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if let Some(v) = f() {
            return Some(v);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    None
}

extern "system" fn wndproc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: forwarding the message as received.
    unsafe { DefWindowProcW(h, m, wp, lp) }
}

/// A window like a task window: DirectComposition style (no redirection
/// bitmap), per-monitor DPI aware.
fn parent_window() -> HWND {
    // SAFETY: class registration and window creation with static strings.
    unsafe {
        windows::Win32::UI::HiDpi::SetThreadDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
        let inst = GetModuleHandleW(None).unwrap();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: inst.into(),
            lpszClassName: w!("AndrunaWebViewTestParent"),
            ..Default::default()
        };
        RegisterClassW(&wc);
        CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP,
            w!("AndrunaWebViewTestParent"),
            w!("WebView test parent"),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            100,
            100,
            640,
            480,
            None,
            None,
            Some(inst.into()),
            None,
        )
        .unwrap()
    }
}

const RED_PAGE: &str =
    "data:text/html,<title>contained</title><body style='margin:0;background:%23c33'>";

#[test]
fn a_contained_view_is_adopted_into_another_process_window() {
    let pkg = Pkg::install("adopt");
    let parent = parent_window();
    let (p, rx) = start(&pkg, &[Capability::Runtime], "adopt", RED_PAGE, 10_000);
    let mut lines = Vec::new();
    let child: isize = pump_until(|| {
        let l = rx.try_recv().ok()?;
        fail_on_process_failure(&l);
        lines.push(l.clone());
        l.strip_prefix("hwnd ").map(|h| h.parse().unwrap())
    })
    .expect("the probe offers its window");
    andruna_compositor::sys::win::adopt_child(Hwnd(parent.0 as isize), child, p.pid).unwrap();
    let title = pump_until(|| {
        let l = rx.try_recv().ok()?;
        fail_on_process_failure(&l);
        lines.push(l.clone());
        l.strip_prefix("title ").map(str::to_string)
    });
    assert_eq!(title.as_deref(), Some("\"contained\""), "{lines:?}");

    // The page shows inside the parent, at the view's frame (20, 60 in
    // the client area, 400 x 300).
    let mut wr = RECT::default();
    let mut cr = RECT::default();
    // SAFETY: queries of windows this test and the probe own.
    unsafe {
        let _ = GetWindowRect(parent, &mut wr);
        let _ = GetWindowRect(HWND(child as *mut _), &mut cr);
        assert_eq!(GetParent(HWND(child as *mut _)).unwrap(), parent);
    }
    // The title comes with the document; its first frame may follow, late on
    // a busy PC. The probe keeps the page for 10 s.
    const RED: (u8, u8, u8) = (0xcc, 0x33, 0x33);
    let (ox, oy) = (cr.left - wr.left, cr.top - wr.top);
    let end = Instant::now() + Duration::from_secs(8);
    let mut seen = Vec::new();
    let shown = pump_until(|| {
        let img = capture::window(
            Hwnd(parent.0 as isize),
            wr.right - wr.left,
            wr.bottom - wr.top,
        )
        .unwrap();
        seen = [(5, 5), (200, 150), (390, 290)]
            .map(|(dx, dy)| {
                let (x, y) = (ox + dx, oy + dy);
                let i = ((y as u32 * img.width + x as u32) * 4) as usize;
                (img.bgra[i + 2], img.bgra[i + 1], img.bgra[i])
            })
            .to_vec();
        let red = seen.iter().all(|c| *c == RED);
        (red || Instant::now() > end).then_some(red)
    });
    assert_eq!(shown, Some(true), "the page is not shown: {seen:?}");
    assert_eq!(p.wait(Duration::from_secs(30)).unwrap(), Some(0));

    // The profile is the package's own.
    assert!(pkg.data().join("webview2").join("EBWebView").is_dir());
    // SAFETY: this test's window.
    unsafe {
        let _ = DestroyWindow(parent);
    }
}

/// Asks in turn, telling the probe how to answer; reloads itself while a
/// request waits.
const CAPTURE_PAGE: &str = r#"html:<title>capture</title><script>
const sleep = ms => new Promise(r => setTimeout(r, ms));
async function answer(what) { console.log('ANSWER ' + what); await sleep(300); }
async function ask(name, constraints) {
  let result;
  try {
    const s = await navigator.mediaDevices.getUserMedia(constraints);
    result = s.getTracks().map(t => t.kind + (/^fake/i.test(t.label) ? '' : ' REAL')).sort();
    s.getTracks().forEach(t => t.stop());
  } catch (e) { result = e.name; }
  console.log('CAPTURE ' + name + ' ' + result);
}
const both = {audio: true, video: true};
(async () => {
  if (!sessionStorage.reloaded) {
    await answer('all');
    await ask('both', both);
    await answer('none');
    await ask('camera', {video: true});
    await answer('audio');
    await ask('microphone', {audio: true});
    await ask('part', both);
    await Promise.all([ask('sound', {audio: true}), ask('picture', {video: true})]);
    await answer('late');
    ask('gone', {video: true});
    await sleep(700);
    console.log('CAPTURE leaving');
    sessionStorage.reloaded = 1;
    location.reload();
  } else {
    await answer('none');
    await ask('next', {video: true});
    console.log('CAPTURE notification ' + await Notification.requestPermission());
    console.log('CAPTURE done');
  }
})();
</script>"#;

/// A page's camera and microphone requests (ADR 0117), in the container
/// as an app's page makes them: it captures only what is granted, nothing
/// is remembered, and a request ends with its page. Fake devices of the
/// browser: no camera or microphone is opened, and none is needed. (Asked
/// for through the environment of the contained process: in a test's own
/// process on the CI runners WebView2 does not take it.)
#[test]
fn a_contained_page_captures_only_what_is_granted() {
    let pkg = Pkg::install("capture");
    let (p, rx) = start_with(
        &pkg,
        &[Capability::Runtime],
        "top",
        CAPTURE_PAGE,
        60_000,
        &[(
            "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS",
            "--use-fake-device-for-media-stream",
        )],
    );
    let (mut results, mut asked, mut canceled) = (Vec::new(), Vec::new(), Vec::new());
    let done = pump_until(|| {
        let l = rx.try_recv().ok()?;
        fail_on_process_failure(&l);
        let e: serde_json::Value = serde_json::from_str(&l).ok()?;
        match e["ev"].as_str() {
            Some("permission") => asked.push(e),
            Some("permissionCanceled") => canceled.push(e["request"].clone()),
            Some("console") => {
                let r = e["message"].as_str()?.strip_prefix("CAPTURE ")?;
                if r == "done" {
                    return Some(());
                }
                results.push(r.to_string());
            }
            _ => {}
        }
        None
    });
    p.kill();
    assert!(done.is_some(), "results {results:?}, asked {asked:?}");
    // Two calls at once end in either order.
    results[4..6].sort();
    assert_eq!(
        results,
        [
            "both audio,video",
            "camera NotAllowedError",
            "microphone audio",
            // One of the two devices: a call for both gets nothing,
            "part NotAllowedError",
            // separate calls get their own answers.
            "picture NotAllowedError",
            "sound audio",
            // No result while the app decides.
            "leaving",
            // The late grant gave the next page nothing.
            "next NotAllowedError",
            // Denied without a request.
            "notification denied",
        ]
    );
    let devices = |e: &serde_json::Value| (e["video"] == true, e["audio"] == true);
    // One request for both devices.
    let first: Vec<_> = asked[..4].iter().map(devices).collect();
    assert_eq!(
        first,
        [(true, true), (true, false), (false, true), (true, true)]
    );
    assert!(
        asked
            .iter()
            .all(|e| e["origin"] == "https://probe.invalid/")
    );
    // The request of the page that left, and no other, was canceled.
    assert_eq!(canceled, [asked[asked.len() - 2]["token"].clone()]);
}

/// Captures while its app is in use and is not (`USES`), and so does a
/// frame of another origin, which is this page again.
const LEFT_PAGE: &str = r#"html:<title>left</title><body><script>
const sleep = ms => new Promise(r => setTimeout(r, ms));
const main = self === top;
const say = m => main ? console.log('CAPTURE ' + m) : parent.postMessage(m, '*');
const uses = async what => { console.log('USES ' + what); await sleep(1500); };
let tracks = [];
async function ask(name, constraints) {
  const t0 = performance.now();
  let result;
  try {
    const s = await navigator.mediaDevices.getUserMedia(constraints);
    result = s.getTracks().map(t => t.kind + (/^fake/i.test(t.label) ? '' : ' REAL')).sort();
    for (const t of s.getTracks()) {
      t.onended = () => say(name + ' ended ' + t.kind);
      tracks.push(t);
    }
  } catch (e) { result = e.name; }
  const ms = performance.now() - t0;
  say(name + ' ' + result + (ms > 1500 ? ' late' : ''));
}
const live = name => say(name + ' live ' +
    tracks.filter(t => t.readyState === 'live' && !t.muted).map(t => t.kind).sort());
const both = {audio: true, video: true};
if (!main) {
  onmessage = async e => {
    if (e.data === 'ask') await ask('frame', both); else live('frame');
    say('.');
  };
  say('.');
} else (async () => {
  let next;
  const frame = async what => {
    const answered = new Promise(r => next = r);
    if (what) frames[0].postMessage(what, '*');
    await answered;
  };
  onmessage = e => { if (e.data === '.') next(); else say(e.data); };
  const f = document.createElement('iframe');
  f.allow = 'camera; microphone';
  f.src = 'https://frame.invalid/';
  const loaded = frame();
  document.body.append(f);
  await loaded;
  await uses('all');
  await ask('picture', {video: true});
  await ask('sound', {audio: true});
  await frame('ask');
  await sleep(500);
  say('STEP in use'); live('page'); await frame('live');
  await uses('microphone');
  say('STEP microphone'); live('page'); await frame('live');
  await uses('none');
  say('STEP left'); live('page'); await frame('live');
  await ask('away', {video: true});
  await ask('silent', {audio: true});
  say('STEP back');
  tracks = [];
  console.log('USES_SOON all');
  await ask('again', both);
  // Longer than the host's second look at what it ended.
  await sleep(4000);
  live('again');
  await frame('ask');
  say('done');
})();
</script>"#;

/// ADR 0248 for a page: what it captures with ends when sysd says that the
/// app may not use it any more, also in a frame of another origin, and with
/// nothing else; a request is refused then, and one made just before the
/// app is in use again is granted. Fake devices, as above.
#[test]
fn a_contained_pages_captures_end_when_its_app_is_left() {
    let pkg = Pkg::install("left");
    let (p, rx) = start_with(
        &pkg,
        &[Capability::Runtime],
        "top",
        LEFT_PAGE,
        60_000,
        &[(
            "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS",
            "--use-fake-device-for-media-stream",
        )],
    );
    let mut steps: Vec<Vec<String>> = vec![Vec::new()];
    let done = pump_until(|| {
        let l = rx.try_recv().ok()?;
        fail_on_process_failure(&l);
        let e: serde_json::Value = serde_json::from_str(&l).ok()?;
        let said = e["message"].as_str()?.strip_prefix("CAPTURE ")?;
        if said == "done" {
            return Some(());
        }
        match said.strip_prefix("STEP ") {
            Some(s) => steps.push(vec![s.to_string()]),
            None => steps.last_mut()?.push(said.to_string()),
        }
        None
    });
    p.kill();
    assert!(done.is_some(), "{steps:?}");
    // Tracks end in any order.
    for s in &mut steps {
        s.sort();
    }
    assert_eq!(
        steps,
        [
            vec!["frame audio,video", "picture video", "sound audio"],
            vec![
                // The sound of the same call ends with its picture,
                "frame ended audio",
                "frame ended video",
                "frame live audio,video",
                "in use",
                "page live audio,video",
                "picture ended video",
            ],
            vec![
                // and that of another goes on.
                "frame live ",
                "microphone",
                "page live audio",
                "sound ended audio",
            ],
            vec![
                "away NotAllowedError late",
                "frame live ",
                "left",
                "page live ",
                "silent NotAllowedError late",
            ],
            vec![
                "again audio,video",
                "again live audio,video",
                "back",
                "frame audio,video"
            ],
        ]
    );
}

#[test]
fn a_window_of_another_process_is_not_adopted() {
    let parent = parent_window();
    // A window of this process offered as if another process owned it.
    let r = andruna_compositor::sys::win::adopt_child(
        Hwnd(parent.0 as isize),
        parent.0 as isize,
        std::process::id() + 1,
    );
    assert!(r.is_err());
    // SAFETY: this test's window.
    unsafe {
        let _ = DestroyWindow(parent);
    }
}

#[test]
fn without_internet_a_contained_page_cannot_reach_the_network() {
    let pkg = Pkg::install("offline");
    let (p, rx) = start(
        &pkg,
        &[Capability::Runtime],
        "top",
        "https://example.com/",
        0,
    );
    let error = pump_until(|| {
        let l = rx.try_recv().ok()?;
        fail_on_process_failure(&l);
        l.contains("\"ev\":\"error\"").then_some(l)
    })
    .expect("an error event");
    // The name does not resolve without the internetClient capability.
    assert!(error.contains("\"code\":-2"), "{error}");
    let _ = p.wait(Duration::from_secs(30));
    p.kill();
}

/// A page loads with the probe started as sysd starts an app whose window
/// it owns (`window_owner = "app"`, ADR 0172): in a job of its package
/// with the UI limits of `andruna_sysd::hardening::job::limits`, nested
/// in a kill-on-close job like the supervisor's. WebView2's browser,
/// renderer and GPU processes inherit the job (task T10).
#[test]
fn a_page_loads_in_the_package_job_with_its_ui_limits() {
    use andruna_sysd::hardening::job;
    let pkg = Pkg::install("job");
    let outer = job::OuterJob::new().unwrap();
    let temp = pkg.data().join("tmp");
    std::fs::create_dir_all(&temp).unwrap();
    let env = appcontainer::container_environment(&temp);
    let args = vec![
        pkg.data().join("webview2").display().to_string(),
        "top".to_string(),
        RED_PAGE.to_string(),
        "0".to_string(),
    ];
    let (mut out_r, out_w) = std::io::pipe().unwrap();
    let (p, package_job) = job::launch(&Launch {
        sandbox: &pkg.sb,
        capabilities: &[Capability::Runtime],
        exe: &pkg.exe,
        args: &args,
        stdio: [None, Some(out_w.as_handle()), Some(out_w.as_handle())],
        inherit: &[],
        job: Some(outer.handle()),
        environment: Some(&env),
        handle_env: None,
        current_dir: Some(&pkg.data()),
        suspended: false,
        less_privileged: None,
    })
    .unwrap();
    drop(out_w);
    assert_eq!(package_job.ui_limits().unwrap(), job::limits());
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut pending = String::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = out_r.read(&mut buf).unwrap_or(0);
            if n == 0 {
                break;
            }
            pending.push_str(&String::from_utf8_lossy(&buf[..n]));
            while let Some(i) = pending.find('\n') {
                let line = pending[..i].trim_end().to_string();
                pending.drain(..=i);
                eprintln!("probe: {line}");
                let _ = tx.send(line);
            }
        }
    });
    let title = pump_until(|| {
        let l = rx.try_recv().ok()?;
        fail_on_process_failure(&l);
        l.strip_prefix("title ").map(str::to_string)
    });
    assert_eq!(
        title.as_deref(),
        Some("\"contained\""),
        "the page did not load under the package job's UI limits"
    );
    assert_eq!(p.wait(Duration::from_secs(30)).unwrap(), Some(0));
}

/// The job a measured page load runs in, inside an outer kill-on-close
/// job like the supervisor's.
#[derive(Clone, Copy, Debug)]
enum JobSetup {
    /// No job of the package: the process is in the outer job only (as
    /// every app process is with `window_owner = "sysd"`).
    OuterOnly,
    /// A package job nested in the outer job, with these UI limits and,
    /// with `breakaway`, `JOB_OBJECT_LIMIT_BREAKAWAY_OK` (diagnostics: a
    /// process WebView2 creates with `CREATE_BREAKAWAY_FROM_JOB` leaves
    /// the package job then).
    Package { ui_limits: u32, breakaway: bool },
}

/// What a page load gave: `Ok` with the page's title, or `Err` with the
/// failure (the runtime's `processFailed` line, or the probe's exit
/// code).
fn load_in_job(test: &str, setup: JobSetup) -> Result<String, String> {
    use andruna_sysd::hardening::job::{self, PackageJob};
    let pkg = Pkg::install(test);
    let outer = job::OuterJob::new().map_err(|e| format!("outer job: {e}"))?;
    let temp = pkg.data().join("tmp");
    std::fs::create_dir_all(&temp).map_err(|e| format!("temp: {e}"))?;
    let env = appcontainer::container_environment(&temp);
    let args = vec![
        pkg.data().join("webview2").display().to_string(),
        "top".to_string(),
        RED_PAGE.to_string(),
        "0".to_string(),
    ];
    let (mut out_r, out_w) = std::io::pipe().map_err(|e| format!("pipe: {e}"))?;
    let launch = Launch {
        sandbox: &pkg.sb,
        capabilities: &[Capability::Runtime],
        exe: &pkg.exe,
        args: &args,
        stdio: [None, Some(out_w.as_handle()), Some(out_w.as_handle())],
        inherit: &[],
        job: Some(outer.handle()),
        environment: Some(&env),
        handle_env: None,
        current_dir: Some(&pkg.data()),
        suspended: false,
        less_privileged: None,
    };
    let (p, _package_job) = match setup {
        JobSetup::OuterOnly => (
            appcontainer::launch(&launch).map_err(|e| format!("launch: {e}"))?,
            None,
        ),
        JobSetup::Package {
            ui_limits,
            breakaway,
        } => {
            let j = if breakaway {
                PackageJob::with_breakaway(ui_limits)
            } else {
                PackageJob::with_limits(ui_limits)
            }
            .map_err(|e| format!("package job: {e}"))?;
            let (p, j) = job::launch_in(&launch, j).map_err(|e| format!("launch: {e}"))?;
            (p, Some(j))
        }
    };
    drop(out_w);
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut pending = String::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = out_r.read(&mut buf).unwrap_or(0);
            if n == 0 {
                break;
            }
            pending.push_str(&String::from_utf8_lossy(&buf[..n]));
            while let Some(i) = pending.find('\n') {
                let line = pending[..i].trim_end().to_string();
                pending.drain(..=i);
                let _ = tx.send(line);
            }
        }
    });
    let end = Instant::now() + Duration::from_secs(60);
    let result = loop {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(l) => {
                if l.contains("\"ev\":\"processFailed\"") {
                    break Err(l);
                }
                if let Some(t) = l.strip_prefix("title ") {
                    break Ok(t.to_string());
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let code = p.wait(Duration::from_secs(5)).ok().flatten();
                break Err(format!("the probe ended without a title, exit {code:?}"));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if Instant::now() > end {
            break Err("no title within 60 s".to_string());
        }
    };
    p.kill();
    // The jobs' processes end with the outer job (WebView2's too).
    drop(outer);
    result
}

/// Which jobs and UI limits WebView2's processes run under. A page is
/// loaded once per row, all rows run, one line per row
/// (`ui_limit <row> ok` or `ui_limit <row> FAIL <why>`); the lines also
/// go to `ui-limit-rows.txt` in the test's temporary directory. The rows:
/// the outer job only; a package job with no UI limits, with and
/// without `JOB_OBJECT_LIMIT_BREAKAWAY_OK`; each candidate limit alone;
/// all candidates with `JOB_OBJECT_LIMIT_BREAKAWAY_OK`. It fails when a
/// row within the package job's own limits (`job::limits()`) does not
/// load. Its result of 2026-12-05 (CI run 47563877502) is the table beside
/// `andruna_sysd::hardening::job::UI_LIMITS`; it takes about two minutes.
#[test]
#[ignore = "measurement, about two minutes: cargo test -p andruna-webview --test appcontainer -- --ignored which_ui_limits_a_page_loads_under --nocapture"]
fn which_ui_limits_a_page_loads_under() {
    use andruna_sysd::hardening::job;
    let all: u32 = job::CANDIDATE_LIMITS
        .iter()
        .map(|(_, f)| f)
        .fold(0, |a, f| a | f);
    let mut rows: Vec<(String, JobSetup)> = vec![
        ("OUTER_JOB_ONLY".into(), JobSetup::OuterOnly),
        (
            "NO_UI_LIMITS".into(),
            JobSetup::Package {
                ui_limits: 0,
                breakaway: false,
            },
        ),
        (
            "NO_UI_LIMITS+BREAKAWAY_OK".into(),
            JobSetup::Package {
                ui_limits: 0,
                breakaway: true,
            },
        ),
    ];
    for (name, flag) in job::CANDIDATE_LIMITS {
        rows.push((
            (*name).to_string(),
            JobSetup::Package {
                ui_limits: *flag,
                breakaway: false,
            },
        ));
    }
    rows.push((
        "ALL_FIVE+BREAKAWAY_OK".into(),
        JobSetup::Package {
            ui_limits: all,
            breakaway: true,
        },
    ));
    let mut table = Vec::new();
    let mut broken = Vec::new();
    for (i, (name, setup)) in rows.iter().enumerate() {
        let r = load_in_job(&format!("row{i}"), *setup);
        let line = match &r {
            Ok(_) => format!("ui_limit {name} ok"),
            Err(why) => format!("ui_limit {name} FAIL {why}"),
        };
        println!("{line}");
        eprintln!("{line}");
        if let JobSetup::Package {
            ui_limits,
            breakaway: false,
        } = setup
            && r.is_err()
            && ui_limits & !job::limits() == 0
        {
            broken.push(name.clone());
        }
        table.push(line);
    }
    let text = table.join("\n");
    let _ = std::fs::write(
        Path::new(env!("CARGO_TARGET_TMPDIR")).join("ui-limit-rows.txt"),
        &text,
    );
    assert!(
        broken.is_empty(),
        "a page does not load within the package job's limits: {broken:?}\n{text}"
    );
}
