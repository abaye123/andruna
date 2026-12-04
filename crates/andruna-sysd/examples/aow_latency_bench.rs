//! Spike S9 part B (docs/plan/spike-app-owned-window.md): input latency
//! and memory of today's path (sysd owns the window) against a window
//! owned by the app process in its AppContainer.
//!
//! This program plays sysd: it runs the compositor in process, installs a
//! test package's AppContainer and starts `aow_latency_probe` (an example
//! of andruna-compositor, built beside this one) in it, as sysd starts app
//! processes.
//!
//! - Today: a task window of the compositor with a surface and an
//!   `InputChannel`, both handed to the contained probe. Keys are posted
//!   to the task window (`PostMessageW`, never real input); motion goes in
//!   through the background driver (`Compositor::drive`, ADR 0164).
//! - Candidate: the probe creates its own top-level window; keys and
//!   pointer messages are posted to it.
//!
//! Every sample is one input at a time: the next is sent after the probe
//! reported the previous one and a pause. Times are on the uptime clock,
//! which every process reads alike.
//!
//! Memory: the probe's private working set and private commit between
//! setup steps, and this process's growth for each further task window.
//!
//! Run: `cargo run -p andruna-sysd --example aow_latency_bench --release
//! -- [samples] [hold-seconds]` after building the probe
//! (`cargo build -p andruna-compositor --example aow_latency_probe
//! --release`). With hold-seconds, the process waits with its windows
//! open before it ends (for `cargo xtask mem-regions --pid`).

use std::io::{BufRead, BufReader, Write};
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use andruna_compositor::clock::uptime_ns;
use andruna_compositor::compositor::{Compositor, Event, WindowSpec};
use andruna_compositor::drive::{Contact, Point, Step};
use andruna_compositor::geom::{Rect, Size};
use andruna_compositor::input_channel::Reply;
use andruna_compositor::sys::win;
use andruna_sysd::Layout;
use andruna_sysd::appcontainer::{self, ContainedProcess, Launch, Salt};
use windows::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, HWND};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX2,
};
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::WindowsAndMessaging::{
    PostMessageW, WM_KEYDOWN, WM_KEYUP, WM_POINTERUPDATE,
};

const W: u32 = 800;
const H: u32 = 600;
const WARMUP: usize = 10;

/// Private working set and private commit, in KiB.
fn memory(process: HANDLE) -> (u64, u64) {
    let mut c = PROCESS_MEMORY_COUNTERS_EX2 {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
        ..Default::default()
    };
    // SAFETY: `c` is a valid out structure of the size passed.
    let _ = unsafe {
        GetProcessMemoryInfo(
            process,
            &mut c as *mut _ as *mut PROCESS_MEMORY_COUNTERS,
            c.cb,
        )
    };
    (
        c.PrivateWorkingSetSize as u64 / 1024,
        c.PrivateUsage as u64 / 1024,
    )
}

fn own_memory() -> (u64, u64) {
    // SAFETY: the pseudo handle of this process.
    memory(unsafe { GetCurrentProcess() })
}

fn raw(h: BorrowedHandle<'_>) -> HANDLE {
    HANDLE(h.as_raw_handle())
}

/// An inheritable duplicate of a handle of this process.
fn inheritable(h: usize) -> OwnedHandle {
    let mut out = HANDLE::default();
    // SAFETY: valid handles for the call; `out` receives a new handle.
    unsafe {
        let me = GetCurrentProcess();
        DuplicateHandle(
            me,
            HANDLE(h as *mut _),
            me,
            &mut out,
            0,
            true,
            DUPLICATE_SAME_ACCESS,
        )
        .expect("duplicate");
        OwnedHandle::from_raw_handle(out.0)
    }
}

struct Pkg {
    root: PathBuf,
    name: String,
    salt: Salt,
    sb: appcontainer::Sandbox,
    exe: PathBuf,
}

impl Pkg {
    fn install(probe: &Path) -> Pkg {
        let root = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .join(format!("aow-bench-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("install")).unwrap();
        let exe = root.join("install").join("aow_latency_probe.exe");
        std::fs::copy(probe, &exe).unwrap();
        appcontainer::grant_runtime(&root.join("install")).unwrap();
        let name = format!("org.andruna.test.aow.p{}", std::process::id());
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

struct Probe {
    p: ContainedProcess,
    lines: mpsc::Receiver<String>,
    stdin: std::io::PipeWriter,
}

impl Probe {
    fn start(pkg: &Pkg, args: Vec<String>, inherit: &[BorrowedHandle<'_>]) -> Probe {
        let temp = pkg.data().join("tmp");
        std::fs::create_dir_all(&temp).unwrap();
        let env = appcontainer::container_environment(&temp);
        let (out_r, out_w) = std::io::pipe().unwrap();
        let (in_r, in_w) = std::io::pipe().unwrap();
        let p = appcontainer::launch(&Launch {
            sandbox: &pkg.sb,
            capabilities: &[],
            exe: &pkg.exe,
            args: &args,
            stdio: [
                Some(in_r.as_handle()),
                Some(out_w.as_handle()),
                Some(out_w.as_handle()),
            ],
            inherit,
            job: None,
            environment: Some(&env),
            handle_env: (!inherit.is_empty()).then_some("AOW_HANDLES"),
            current_dir: Some(&pkg.data()),
            suspended: false,
            less_privileged: None,
        })
        .expect("launch in the AppContainer");
        drop(out_w);
        drop(in_r);
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for l in BufReader::new(out_r).lines().map_while(Result::ok) {
                if !l.starts_with("S ") {
                    eprintln!("probe: {l}");
                }
                if tx.send(l).is_err() {
                    break;
                }
            }
        });
        Probe {
            p,
            lines: rx,
            stdin: in_w,
        }
    }

    fn line(&self) -> String {
        self.lines
            .recv_timeout(Duration::from_secs(20))
            .expect("probe output")
    }

    /// Answers the probe's setup stages with its memory after each, until
    /// `READY`; returns the lines between (such as `HWND`).
    fn setup(&mut self, label: &str) -> Vec<String> {
        let mut other = Vec::new();
        let mut prev: Option<(u64, u64)> = None;
        loop {
            let l = self.line();
            if let Some(stage) = l.strip_prefix("STAGE ") {
                // Let the previous step's pages settle.
                std::thread::sleep(Duration::from_millis(300));
                let m = memory(raw(self.p.process()));
                let d = prev.map(|p| (m.0 as i64 - p.0 as i64, m.1 as i64 - p.1 as i64));
                println!(
                    "MEM {label} before {stage}: private WS {} KiB, commit {} KiB{}",
                    m.0,
                    m.1,
                    d.map_or(String::new(), |d| format!(
                        " (previous step: WS {:+} KiB, commit {:+} KiB)",
                        d.0, d.1
                    ))
                );
                prev = Some(m);
                writeln!(self.stdin).unwrap();
            } else if l == "READY" {
                std::thread::sleep(Duration::from_millis(500));
                let m = memory(raw(self.p.process()));
                let d = prev.map(|p| (m.0 as i64 - p.0 as i64, m.1 as i64 - p.1 as i64));
                println!(
                    "MEM {label} ready: private WS {} KiB, commit {} KiB (previous step: WS {:+} KiB, commit {:+} KiB)",
                    m.0,
                    m.1,
                    d.unwrap_or_default().0,
                    d.unwrap_or_default().1
                );
                return other;
            } else {
                other.push(l);
            }
        }
    }

    /// The next sample line of `kind`: (received, presented, tick).
    fn sample(&self, kind: &str) -> (i64, i64, i64) {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            let l = self
                .lines
                .recv_timeout(end.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|_| panic!("no {kind} sample from the probe"));
            let v: Vec<&str> = l.split_whitespace().collect();
            if v.len() == 5 && v[0] == "S" && v[1] == kind {
                return (
                    v[2].parse().unwrap(),
                    v[3].parse().unwrap(),
                    v[4].parse().unwrap(),
                );
            }
        }
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        self.p.kill();
    }
}

#[derive(Default)]
struct Series {
    to_app: Vec<f64>,
    app_to_present: Vec<f64>,
    to_present: Vec<f64>,
    to_tick: Vec<f64>,
}

impl Series {
    fn push(&mut self, sent: i64, (recv, pres, tick): (i64, i64, i64)) {
        let us = |a: i64, b: i64| (b - a) as f64 / 1000.0;
        self.to_app.push(us(sent, recv));
        self.app_to_present.push(us(recv, pres));
        self.to_present.push(us(sent, pres));
        if tick > 0 {
            self.to_tick.push(us(sent, tick));
        }
    }

    fn report(&self, label: &str) {
        for (name, v) in [
            ("input sent -> app has it", &self.to_app),
            ("app has it -> Present returned", &self.app_to_present),
            ("input sent -> Present returned", &self.to_present),
            ("input sent -> next compositor tick", &self.to_tick),
        ] {
            let (med, p95, n) = stats(v);
            println!("LAT {label} | {name} | median {med:.1} us | p95 {p95:.1} us | n {n}");
        }
    }
}

fn stats(v: &[f64]) -> (f64, f64, usize) {
    let mut v = v.to_vec();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    if v.is_empty() {
        return (0.0, 0.0, 0);
    }
    let at = |q: f64| v[((v.len() - 1) as f64 * q).round() as usize];
    (at(0.5), at(0.95), v.len())
}

fn post(hwnd: isize, msg: u32, wp: usize, lp: isize) {
    // SAFETY: posting to a window handle; no pointers are passed.
    unsafe { PostMessageW(Some(HWND(hwnd as *mut _)), msg, WPARAM(wp), LPARAM(lp)) }
        .expect("PostMessageW");
}

const KEY_A_DOWN: isize = 1 | (0x1E << 16);
const KEY_A_UP: isize = 1 | (0x1E << 16) | (1 << 30) | (1 << 31);

fn pause() {
    std::thread::sleep(Duration::from_millis(25));
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let samples: usize = args.first().and_then(|s| s.parse().ok()).unwrap_or(300);
    let hold: u64 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
    let exe = std::env::current_exe().unwrap();
    let probe = exe.with_file_name("aow_latency_probe.exe");
    assert!(
        probe.is_file(),
        "build the probe first: {} is missing",
        probe.display()
    );
    win::init_thread();
    let pkg = Pkg::install(&probe);
    println!("bench pid {}", std::process::id());

    // Today's path: sysd's compositor owns the window.
    let m0 = own_memory();
    let (c, events) = Compositor::start().expect("compositor");
    std::thread::sleep(Duration::from_millis(300));
    let m1 = own_memory();
    let spec = |t: &str| WindowSpec {
        title: t.into(),
        client_size: Some(Size::new(W as i32, H as i32)),
        no_activate: true,
        ..Default::default()
    };
    let w = c.create_window(spec("aow today")).unwrap();
    let (_sid, handle) = c
        .create_surface(w, 0, Rect::new(0, 0, W as i32, H as i32))
        .unwrap();
    let ch = c.create_input_channel(w).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let m2 = own_memory();
    println!(
        "MEM sysd-role compositor started: private WS {:+} KiB, commit {:+} KiB",
        m1.0 as i64 - m0.0 as i64,
        m1.1 as i64 - m0.1 as i64
    );
    println!(
        "MEM sysd-role first task window (window, surface, input channel): private WS {:+} KiB, commit {:+} KiB",
        m2.0 as i64 - m1.0 as i64,
        m2.1 as i64 - m1.1 as i64
    );
    let hwnd = c.native_window(w).unwrap().expect("native window");
    let input_h = ch.inheritable_handle().unwrap();
    let surface_h = inheritable(handle.handle);
    let mut today = Probe::start(
        &pkg,
        vec!["today".into(), W.to_string(), H.to_string()],
        &[input_h.as_handle(), surface_h.as_handle()],
    );
    drop(ch);
    today.setup("today-app");
    drop((input_h, surface_h));
    c.drive(w, Step::Focus(true)).unwrap();
    std::thread::sleep(Duration::from_millis(300));

    let mut keys = Series::default();
    for i in 0..samples + WARMUP {
        let t = uptime_ns();
        post(hwnd, WM_KEYDOWN, 0x41, KEY_A_DOWN);
        let s = today.sample("key");
        if i >= WARMUP {
            keys.push(t, s);
        }
        post(hwnd, WM_KEYUP, 0x41, KEY_A_UP);
        pause();
    }
    keys.report("today key (PostMessage to sysd's window)");

    let mut motion = Series::default();
    let touch = |x: f32, down: bool| {
        Step::Touch(vec![Contact {
            id: 0,
            at: Point::client(x, 300.0),
            down,
        }])
    };
    c.drive(w, touch(100.0, true)).unwrap();
    pause();
    for i in 0..samples + WARMUP {
        let t = uptime_ns();
        c.drive(w, touch(101.0 + (i % 400) as f32, true)).unwrap();
        let s = today.sample("motion");
        if i >= WARMUP {
            motion.push(t, s);
        }
        pause();
    }
    c.drive(w, touch(100.0, false)).unwrap();
    motion.report("today touch move (background driver)");

    let mut finished = Vec::new();
    while let Ok(e) = events.try_recv() {
        if let Event::InputReply {
            reply: Reply::Finished { latency_ns, .. },
            ..
        } = e
        {
            finished.push(latency_ns as f64 / 1000.0);
        }
    }
    let (med, p95, n) = stats(&finished);
    println!(
        "LAT today | compositor publish -> app's finished signal back | median {med:.1} us | p95 {p95:.1} us | n {n}"
    );
    drop(today);

    // What sysd holds per further window (no app attached).
    let mut prev = own_memory();
    let mut extra = Vec::new();
    for i in 0..4 {
        let w = c.create_window(spec(&format!("aow extra {i}"))).unwrap();
        let _ = c
            .create_surface(w, 0, Rect::new(0, 0, W as i32, H as i32))
            .unwrap();
        let _ = c.create_input_channel(w).unwrap();
        std::thread::sleep(Duration::from_millis(500));
        let m = own_memory();
        println!(
            "MEM sysd-role task window {}: private WS {:+} KiB, commit {:+} KiB",
            i + 2,
            m.0 as i64 - prev.0 as i64,
            m.1 as i64 - prev.1 as i64
        );
        prev = m;
        extra.push(w);
    }

    // The candidate: the app process owns its window.
    let mut own = Probe::start(&pkg, vec!["own".into(), W.to_string(), H.to_string()], &[]);
    let other = own.setup("own-app");
    let probe_hwnd: isize = other
        .iter()
        .find_map(|l| l.strip_prefix("HWND ").and_then(|v| v.parse().ok()))
        .expect("probe window handle");
    std::thread::sleep(Duration::from_millis(300));
    let mut keys = Series::default();
    for i in 0..samples + WARMUP {
        let t = uptime_ns();
        post(probe_hwnd, WM_KEYDOWN, 0x41, KEY_A_DOWN);
        let s = own.sample("key");
        if i >= WARMUP {
            keys.push(t, s);
        }
        post(probe_hwnd, WM_KEYUP, 0x41, KEY_A_UP);
        pause();
    }
    keys.report("own key (PostMessage to the app's window)");
    // Windows refuses posted pointer messages (to any window): pointer
    // input can only come from its input stack, so it is not sampled.
    // SAFETY: posting to a window handle; no pointers are passed.
    let r = unsafe {
        PostMessageW(
            Some(HWND(probe_hwnd as *mut _)),
            WM_POINTERUPDATE,
            WPARAM(1 | (0x6 << 16)),
            LPARAM(100 | (300 << 16)),
        )
    };
    println!("posting WM_POINTERUPDATE to the app's window: {r:?}");

    if hold > 0 {
        println!("HOLD {hold} s: bench pid {}", std::process::id());
        std::thread::sleep(Duration::from_secs(hold));
    }
    drop(own);
    for w in extra {
        let _ = c.close(w);
    }
    let _ = c.close(w);
}
