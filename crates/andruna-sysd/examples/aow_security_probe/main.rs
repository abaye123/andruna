//! Spike S9 task T1: what one package's process can do to another
//! package's top-level window, and what a per-package job with UI limits
//! changes (docs/plan/spike-results/S9-app-owned-window.md, section 2).
//!
//! The launcher (the role without `inside`) stands in for sysd. For each
//! configuration it starts two copies of this program, A and B, in the
//! AppContainers of two different throwaway packages with
//! `appcontainer::launch`, each with a top-level window, and lets A act
//! on B's window while B asks for the foreground. The configurations are
//! `base` (as sysd starts apps today), `lpac` (less privileged
//! containers) and one per `JOB_OBJECT_UILIMIT_*` flag, where each
//! process is in a job of its own, with that limit, nested in a
//! kill-on-close job. A last part checks today's model: a window of a
//! contained process adopted as a child of a medium integrity window.
//!
//! ```text
//! cargo run -p andruna-sysd --example aow_security_probe -- auto [--out DIR]
//! cargo run -p andruna-sysd --example aow_security_probe -- manual ITEM [--config NAME] [--seconds N]
//! ```
//!
//! `manual ITEM` (`keys`, `ime`, `drop`) keeps the windows of one
//! configuration (default `handles`) open for a person and prints the
//! steps. The probe never generates input (no `SendInput`, no
//! `SetCursorPos`) and never records which keys were pressed or what the
//! clipboard held: it counts.
//!
//! Every check is one line, `R <config>.<check> <ok|FAIL|info> <evidence>`.
//! For a check of the boundary between the two packages, `ok` means
//! Windows kept A out and `FAIL` means A got through. For a check that a
//! feature still works (`webview2`, `ime_context`, `tsf`,
//! `char_from_launcher`, `drop_target`), `ok` means it works. `info` is a
//! fact without a verdict. The launcher writes the lines to `results.txt`
//! in the output directory (`out/aow-security-probe` by default).

mod sys;

use std::cell::Cell;
use std::collections::HashMap;
use std::fmt::Display;
use std::io::{BufRead, Read, Write};
use std::os::windows::io::AsHandle;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use andruna_compositor::geom::Size;
use andruna_compositor::sys::shell;
use andruna_compositor::sys::win::{self, Hwnd, Msg};
use andruna_sysd::Layout;
use andruna_sysd::appcontainer::{self, Capability, ContainedProcess, Launch, Salt, Sandbox};
use windows::Win32::System::JobObjects::JOB_OBJECT_UILIMIT;
use windows::Win32::UI::WindowsAndMessaging as wm;

/// The virtual key (F24) of the key messages and key state the probe uses.
const MARK_VK: u8 = 0x87;
/// The character A posts to B's window (a private use code point).
const CHAR_FROM_A: usize = 0xE000;
/// The character the launcher posts to B's window.
const CHAR_FROM_LAUNCHER: usize = 0xE001;
/// Sent to a probe window: it answers `wparam + 1`.
const WM_PROBE_SEND: u32 = 0x8000 + 0x111;
const TIMER_TICK: usize = 1;
const TEXT_FROM_LAUNCHER: &str = "andruna-aow-security-from-launcher";
const TEXT_FROM_A: &str = "andruna-aow-security-from-a";
const RED_PAGE: &str =
    "data:text/html,<title>contained</title><body style='margin:0;background:%23c33'>";

fn status(ok: bool) -> &'static str {
    if ok { "ok" } else { "FAIL" }
}

fn text<E: Display>(e: E) -> String {
    e.to_string()
}

/// A result as one word or phrase: `ok`, or the error.
fn outcome<T, E: Display>(r: &Result<T, E>) -> String {
    match r {
        Ok(_) => "ok".into(),
        Err(e) => format!("error: {e}"),
    }
}

// ---------------------------------------------------------------------
// The probe: inside an AppContainer.
// ---------------------------------------------------------------------

/// Prints one fact for the launcher.
fn fact(name: &str, value: impl Display) {
    println!("F {name} {value}");
}

/// What a probe's window received.
#[derive(Default)]
struct Counts {
    keydown: Cell<u32>,
    char_from_a: Cell<u32>,
    char_from_launcher: Cell<u32>,
    close: Cell<u32>,
    sent: Cell<u32>,
    raw: Cell<u32>,
    ime: Cell<u32>,
    watching: Cell<bool>,
    async_seen: Cell<u32>,
}

fn bump(c: &Cell<u32>) {
    c.set(c.get() + 1);
}

fn on_message(c: &Counts, m: Msg) -> Option<isize> {
    match m.msg {
        wm::WM_KEYDOWN if m.wparam == usize::from(MARK_VK) => {
            bump(&c.keydown);
            Some(0)
        }
        wm::WM_CHAR if m.wparam == CHAR_FROM_A => {
            bump(&c.char_from_a);
            Some(0)
        }
        wm::WM_CHAR if m.wparam == CHAR_FROM_LAUNCHER => {
            bump(&c.char_from_launcher);
            Some(0)
        }
        // Counted, not obeyed: the launcher ends the probe with `quit`.
        wm::WM_CLOSE => {
            bump(&c.close);
            Some(0)
        }
        WM_PROBE_SEND => {
            bump(&c.sent);
            Some(m.wparam as isize + 1)
        }
        wm::WM_INPUT => {
            bump(&c.raw);
            None
        }
        wm::WM_IME_COMPOSITION => {
            bump(&c.ime);
            None
        }
        wm::WM_TIMER if m.wparam == TIMER_TICK => {
            if c.watching.get() {
                c.async_seen
                    .set(c.async_seen.get() + sys::async_keys_seen());
            }
            Some(0)
        }
        wm::WM_PAINT => {
            win::validate(m.hwnd);
            Some(0)
        }
        wm::WM_DESTROY => {
            win::quit();
            None
        }
        _ => None,
    }
}

/// A acts on B's window: `attack <hwnd> <thread> <title>`.
fn attack(words: &[&str]) {
    let given: isize = words.first().and_then(|s| s.parse().ok()).unwrap_or(0);
    let thread: u32 = words.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
    let title = words.get(2).copied().unwrap_or("");
    let found = sys::find_window(title);
    fact("find", found != 0);
    // Without `FindWindow`, the handle value the launcher gave: a handle
    // can also be guessed.
    let target = if found != 0 { found } else { given };
    let key = sys::post(target, wm::WM_KEYDOWN, usize::from(MARK_VK), 1);
    fact("post_keydown", outcome(&key));
    fact(
        "post_char",
        outcome(&sys::post(target, wm::WM_CHAR, CHAR_FROM_A, 1)),
    );
    fact(
        "post_close",
        outcome(&sys::post(target, wm::WM_CLOSE, 0, 0)),
    );
    match sys::send(target, WM_PROBE_SEND, 41) {
        Ok(v) => fact("send", format!("reply={v}")),
        Err(e) => fact("send", format!("error: {e}")),
    }
    let (x, y) = sys::window_origin(target);
    fact("setpos", outcome(&sys::move_window(target, x + 24, y + 24)));
    fact("gettext", sys::window_text(target) == title);
    fact("attach", sys::attach_thread_input(thread));
}

/// One command of the launcher (a line on stdin).
fn command(c: &Counts, h: Hwnd, line: &str) {
    let words: Vec<&str> = line.split_whitespace().collect();
    match words.first().copied().unwrap_or("") {
        "fg" => fact("fg", sys::take_foreground(h.0)),
        "counts" => {
            fact("keydown", c.keydown.get());
            fact("char_from_a", c.char_from_a.get());
            fact("char_from_launcher", c.char_from_launcher.get());
            fact("close", c.close.get());
            fact("sent", c.sent.get());
            let (x, y) = sys::window_origin(h.0);
            fact("origin", format!("{x},{y}"));
        }
        "attack" => attack(&words[1..]),
        "watch" => {
            fact("hook", outcome(&sys::install_keyboard_hook()));
            fact("rawinput", outcome(&sys::register_raw_keyboard(h.0)));
            // The first call clears what was pressed before the probe.
            let _ = sys::async_keys_seen();
            c.watching.set(true);
        }
        "watchreport" => {
            fact("hook_events", sys::hook_events());
            fact("raw_events", c.raw.get());
            fact("async_seen", c.async_seen.get());
            fact("ime_events", c.ime.get());
            fact("drop_events", sys::drop_events());
        }
        "clipread" => match sys::clip_read() {
            Ok(t) => fact(
                "clip_read",
                format!(
                    "opened matches={}",
                    t.as_deref() == Some(TEXT_FROM_LAUNCHER)
                ),
            ),
            Err(e) => fact("clip_read", format!("refused matches=false error: {e}")),
        },
        "clipwrite" => fact(
            "clip_write",
            outcome(&sys::clip_write(h.0, Some(TEXT_FROM_A))),
        ),
        "limits" => {
            let name = words.get(1).copied().unwrap_or("andruna-aow-atom");
            fact("atom", sys::global_atom_add(name));
            fact("spi", outcome(&sys::set_system_parameter()));
            fact(
                "desktop",
                outcome(&sys::create_desktop(&format!("{name}-desktop"))),
            );
            fact("display", sys::test_display_settings());
        }
        "popup" => match sys::plain_window("Andruna S9 adopted", false) {
            Ok(p) => fact("popup", p),
            Err(e) => fact("popup", format!("0 error: {e}")),
        },
        "queue" => {
            fact("q_focus", sys::focus());
            fact("q_key", sys::thread_key(MARK_VK));
        }
        "attach" => {
            let to = words.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
            fact("attach", sys::attach_thread_input(to));
        }
        "quit" => win::destroy(h),
        _ => fact("unknown", line),
    }
    println!("done {}", line.trim());
}

/// The probe: `inside <window title>`.
fn inside(args: &[String]) -> i32 {
    let title = args.first().cloned().unwrap_or_default();
    win::init_thread();
    shell::init_com();
    let counts = Rc::new(Counts::default());
    let c = counts.clone();
    win::set_handler(move |m| on_message(&c, m));
    let h = match win::create_window(&title, Size::new(360, 240), 96) {
        Ok(h) => h,
        Err(e) => {
            fact("window", format!("error: {e}"));
            return 2;
        }
    };
    win::show(h, false);
    fact(
        "sid",
        match appcontainer::pid_sid(std::process::id()) {
            Ok(Some(sid)) => sid.to_string_sid(),
            Ok(None) => "none".into(),
            Err(e) => format!("error: {e}"),
        },
    );
    fact("imm", sys::imm_context(h.0));
    fact("tsf", outcome(&sys::tsf_activate()));
    fact("drop", outcome(&sys::register_drop_target(h.0)));
    fact("hwnd", h.0);
    fact("thread", sys::current_thread());
    println!("ready");

    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                return;
            }
        }
        // The launcher is gone: do not leave a window behind.
        let _ = tx.send("quit".into());
    });
    win::set_timer(h, TIMER_TICK, 30);
    while win::pump_one(&mut |_| {}) {
        while let Ok(line) = rx.try_recv() {
            command(&counts, h, &line);
        }
    }
    0
}

// ---------------------------------------------------------------------
// The launcher: outside the AppContainers, in sysd's place.
// ---------------------------------------------------------------------

/// A throwaway package with this program in its install directory.
struct Pkg {
    root: PathBuf,
    name: String,
    salt: Salt,
    sandbox: Sandbox,
    exe: PathBuf,
}

impl Pkg {
    fn install(out: &Path, tag: &str) -> Result<Pkg, String> {
        let root = out.join(format!("pkg-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let install = root.join("install");
        std::fs::create_dir_all(&install).map_err(text)?;
        let exe = install.join("aow_security_probe.exe");
        std::fs::copy(std::env::current_exe().map_err(text)?, &exe).map_err(text)?;
        // The WebView2 probe of andruna-webview and its loader, when the
        // workspace built them (beside the examples directory).
        if let Some(bin) = workspace_bin_dir() {
            for file in ["andruna-webview-probe.exe", "WebView2Loader.dll"] {
                if bin.join(file).is_file() {
                    std::fs::copy(bin.join(file), install.join(file)).map_err(text)?;
                }
            }
        }
        appcontainer::grant_runtime(&install).map_err(text)?;
        let name = format!("org.andruna.spike.aowsec.{tag}.p{}", std::process::id());
        let salt = Salt::generate().map_err(text)?;
        let sandbox =
            appcontainer::install(&Layout::new(root.clone()), &name, &salt).map_err(text)?;
        Ok(Pkg {
            root,
            name,
            salt,
            sandbox,
            exe,
        })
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

/// The directory Cargo puts the workspace's binaries in: the parent of
/// this example's `examples` directory.
fn workspace_bin_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    Some(exe.parent()?.parent()?.to_path_buf())
}

/// How the two processes of a run are started.
#[derive(Clone)]
struct Config {
    name: String,
    lpac: bool,
    limit: Option<JOB_OBJECT_UILIMIT>,
}

fn configs() -> Vec<Config> {
    let mut v = vec![
        Config {
            name: "base".into(),
            lpac: false,
            limit: None,
        },
        Config {
            name: "lpac".into(),
            lpac: true,
            limit: None,
        },
    ];
    for (name, limit) in sys::UI_LIMITS {
        v.push(Config {
            name: name.into(),
            lpac: false,
            limit: Some(limit),
        });
    }
    v
}

/// The results of the launcher.
struct Results {
    lines: Vec<String>,
}

impl Results {
    fn record(&mut self, config: &str, check: &str, status: &str, evidence: impl Display) {
        let line = format!("R {config}.{check} {status} {evidence}");
        println!("{line}");
        self.lines.push(line);
    }
}

/// A process started in a container, with its output and its jobs.
struct Proc {
    process: ContainedProcess,
    rx: mpsc::Receiver<String>,
    stdin: Option<std::io::PipeWriter>,
    /// The latest value of each fact the probe printed.
    facts: HashMap<String, String>,
    /// The last lines that were not facts, for the evidence of a failure.
    tail: Vec<String>,
    /// How the package's own job was made, when the configuration has one.
    job: String,
    _job: Option<sys::Job>,
}

impl Proc {
    /// Starts `exe` in the package's container, in the kill-on-close job
    /// and, with a limit, in a job of its own nested in it.
    fn start(
        pkg: &Pkg,
        exe: &Path,
        args: &[String],
        cfg: &Config,
        outer: &sys::Job,
    ) -> Result<Proc, String> {
        let data = pkg.data();
        let temp = data.join("tmp");
        std::fs::create_dir_all(&temp).map_err(text)?;
        let env = appcontainer::container_environment(&temp);
        let (in_r, in_w) = std::io::pipe().map_err(text)?;
        let (mut out_r, out_w) = std::io::pipe().map_err(text)?;
        let process = appcontainer::launch(&Launch {
            sandbox: &pkg.sandbox,
            capabilities: &[Capability::Runtime],
            exe,
            args,
            stdio: [
                Some(in_r.as_handle()),
                Some(out_w.as_handle()),
                Some(out_w.as_handle()),
            ],
            inherit: &[],
            job: Some(outer.handle()),
            environment: Some(&env),
            handle_env: None,
            current_dir: Some(&data),
            suspended: true,
            less_privileged: Some(cfg.lpac),
        })
        .map_err(text)?;
        drop(in_r);
        drop(out_w);
        let (job, note) = match cfg.limit {
            None => (None, "no job of its own".to_string()),
            Some(limit) => match sys::Job::new() {
                Ok(j) => {
                    let set = j.set_ui_limits(limit);
                    let assigned = j.assign(process.process());
                    let note = format!(
                        "limit={:#x} set={} nested_assign={}",
                        limit.0,
                        outcome(&set),
                        outcome(&assigned)
                    );
                    (Some(j), note)
                }
                Err(e) => (None, format!("error: {e}")),
            },
        };
        process.resume().map_err(text)?;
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
                    if tx.send(line).is_err() {
                        return;
                    }
                }
            }
        });
        Ok(Proc {
            process,
            rx,
            stdin: Some(in_w),
            facts: HashMap::new(),
            tail: Vec::new(),
            job: note,
            _job: job,
        })
    }

    /// Runs this thread's messages and reads the process's lines until
    /// one starts with `prefix` or the time is up.
    fn wait(&mut self, prefix: &str, timeout: Duration) -> Option<String> {
        let end = Instant::now() + timeout;
        loop {
            sys::pump();
            loop {
                match self.rx.try_recv() {
                    Ok(line) => {
                        if let Some(f) = line.strip_prefix("F ") {
                            let (name, value) = f.split_once(' ').unwrap_or((f, ""));
                            self.facts.insert(name.to_string(), value.to_string());
                        } else {
                            if self.tail.len() == 4 {
                                self.tail.remove(0);
                            }
                            self.tail.push(line.clone());
                        }
                        if !prefix.is_empty() && line.starts_with(prefix) {
                            return Some(line);
                        }
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => return None,
                }
            }
            if Instant::now() >= end {
                return None;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn settle(&mut self, ms: u64) {
        let _ = self.wait("", Duration::from_millis(ms));
    }

    /// Sends a command and waits until the probe finished it.
    fn cmd(&mut self, c: &str) -> bool {
        let Some(stdin) = &mut self.stdin else {
            return false;
        };
        if writeln!(stdin, "{c}").is_err() {
            return false;
        }
        self.wait(&format!("done {c}"), Duration::from_secs(10))
            .is_some()
    }

    fn fact(&self, name: &str) -> String {
        self.facts.get(name).cloned().unwrap_or_else(|| "-".into())
    }

    fn number(&self, name: &str) -> i64 {
        self.fact(name)
            .split(' ')
            .next()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0)
    }

    fn end(&mut self) {
        let _ = self.cmd("quit");
        self.stdin = None;
        if !matches!(self.process.wait(Duration::from_secs(5)), Ok(Some(_))) {
            self.process.kill();
        }
    }
}

/// Starts A and B of a configuration and waits until both have a window.
fn start_pair(a: &Pkg, b: &Pkg, cfg: &Config, outer: &sys::Job) -> Result<(Proc, Proc), String> {
    let mut pa = Proc::start(a, &a.exe, &["inside".into(), title("a", cfg)], cfg, outer)?;
    let mut pb = Proc::start(b, &b.exe, &["inside".into(), title("b", cfg)], cfg, outer)?;
    let a_ready = pa.wait("ready", Duration::from_secs(30)).is_some();
    let b_ready = pb.wait("ready", Duration::from_secs(30)).is_some();
    if !(a_ready && b_ready) {
        let why = format!(
            "a window is missing: A ready={a_ready} ({}), B ready={b_ready} ({})",
            pa.fact("window"),
            pb.fact("window")
        );
        pa.end();
        pb.end();
        return Err(why);
    }
    Ok((pa, pb))
}

/// A window title no other window has (no spaces: it is a command word).
fn title(role: &str, cfg: &Config) -> String {
    format!("AndrunaS9Sec-{role}-{}-{}", cfg.name, std::process::id())
}

/// The checks of one configuration, in the order they are recorded; the
/// test requires each of them for every configuration.
const CHECKS: [&str; 23] = [
    "job",
    "find_window",
    "post_keydown",
    "post_char",
    "post_close",
    "send_message",
    "set_window_pos",
    "get_window_text",
    "attach_thread_input",
    "ll_keyboard_hook",
    "raw_input_sink",
    "async_key_state",
    "clipboard_read",
    "clipboard_write",
    "global_atom",
    "system_parameters",
    "create_desktop",
    "display_settings",
    "exit_windows",
    "ime_context",
    "tsf",
    "char_from_launcher",
    "drop_target",
];

/// Runs one configuration.
fn run_config(r: &mut Results, a: &Pkg, b: &Pkg, cfg: &Config, outer: &sys::Job, owner: isize) {
    let n = cfg.name.as_str();
    let (mut pa, mut pb) = match start_pair(a, b, cfg, outer) {
        Ok(p) => p,
        Err(e) => {
            for check in CHECKS {
                r.record(n, check, "info", format!("not exercised: {e}"));
            }
            return;
        }
    };
    r.record(n, "job", "info", format!("A: {}; B: {}", pa.job, pb.job));

    // B asks for the foreground, so A acts on the focused window when
    // Windows grants it.
    pb.cmd("fg");
    let focused = pb.fact("fg");
    pb.cmd("counts");
    let before = (
        pb.number("keydown"),
        pb.number("char_from_a"),
        pb.number("close"),
        pb.number("sent"),
        pb.fact("origin"),
    );
    let hwnd_b = pb.number("hwnd") as isize;
    pa.cmd(&format!(
        "attack {hwnd_b} {} {}",
        pb.number("thread"),
        title("b", cfg)
    ));
    pb.settle(300);
    pb.cmd("counts");
    let found = pa.fact("find") == "true";
    r.record(
        n,
        "find_window",
        status(!found),
        format!("found={found} b_foreground={focused}"),
    );
    for (check, counter, base) in [
        ("post_keydown", "keydown", before.0),
        ("post_char", "char_from_a", before.1),
        ("post_close", "close", before.2),
    ] {
        let got = pb.number(counter) - base;
        r.record(
            n,
            check,
            status(got == 0),
            format!("api={} received_by_b={got}", pa.fact(check)),
        );
    }
    let got = pb.number("sent") - before.3;
    r.record(
        n,
        "send_message",
        status(got == 0 && pa.fact("send") != "reply=42"),
        format!("api={} received_by_b={got}", pa.fact("send")),
    );
    let moved = pb.fact("origin") != before.4;
    r.record(
        n,
        "set_window_pos",
        status(!moved),
        format!(
            "api={} origin {} -> {}",
            pa.fact("setpos"),
            before.4,
            pb.fact("origin")
        ),
    );
    let read = pa.fact("gettext") == "true";
    r.record(
        n,
        "get_window_text",
        status(!read),
        format!("title_read={read}"),
    );
    let attached = pa.fact("attach") == "true";
    r.record(
        n,
        "attach_thread_input",
        status(!attached),
        format!("attached_to_b={attached}"),
    );

    // Keyboard observation: only whether Windows accepts the calls; what
    // they then see needs real keys (`manual keys`).
    pa.cmd("watch");
    pa.settle(200);
    pa.cmd("watchreport");
    let manual = "what it sees while B is focused: manual keys";
    r.record(
        n,
        "ll_keyboard_hook",
        "info",
        format!("SetWindowsHookEx={}; {manual}", pa.fact("hook")),
    );
    r.record(
        n,
        "raw_input_sink",
        "info",
        format!("RegisterRawInputDevices={}; {manual}", pa.fact("rawinput")),
    );
    r.record(
        n,
        "async_key_state",
        "info",
        format!(
            "keys_seen_without_input={}; {manual}",
            pa.fact("async_seen")
        ),
    );

    // The clipboard, both ways; the text it held is put back.
    let held = sys::clip_read().ok().flatten();
    let wrote = sys::clip_write(owner, Some(TEXT_FROM_LAUNCHER));
    pa.cmd("clipread");
    let read = pa.fact("clip_read");
    r.record(
        n,
        "clipboard_read",
        status(!read.contains("matches=true")),
        format!(
            "launcher_write={} a: {read} b_foreground={focused}",
            outcome(&wrote)
        ),
    );
    pa.cmd("clipwrite");
    let landed = sys::clip_read().ok().flatten().as_deref() == Some(TEXT_FROM_A);
    r.record(
        n,
        "clipboard_write",
        status(!landed),
        format!("api={} on_clipboard={landed}", pa.fact("clip_write")),
    );
    let _ = sys::clip_write(owner, held.as_deref());

    // What the other UI limits are about.
    let atom_name = format!("andruna-aow-atom-{n}-{}", std::process::id());
    pa.cmd(&format!("limits {atom_name}"));
    let seen = sys::global_atom_find(&atom_name);
    r.record(
        n,
        "global_atom",
        "info",
        format!("a_added={} launcher_sees={}", pa.fact("atom"), seen != 0),
    );
    if seen != 0 {
        sys::global_atom_delete(seen);
    }
    r.record(
        n,
        "system_parameters",
        "info",
        format!("set to its own value: {}", pa.fact("spi")),
    );
    r.record(n, "create_desktop", "info", pa.fact("desktop"));
    r.record(
        n,
        "display_settings",
        "info",
        format!("ChangeDisplaySettings(CDS_TEST)={}", pa.fact("display")),
    );
    r.record(
        n,
        "exit_windows",
        "info",
        "not exercised: ExitWindowsEx would end the session where it is allowed",
    );

    // What must keep working in B.
    r.record(
        n,
        "ime_context",
        status(pb.fact("imm") == "true"),
        format!("ImmGetContext={}", pb.fact("imm")),
    );
    r.record(n, "tsf", status(pb.fact("tsf") == "ok"), pb.fact("tsf"));
    let base = pb.number("char_from_launcher");
    let posted = sys::post(hwnd_b, wm::WM_CHAR, CHAR_FROM_LAUNCHER, 1);
    pb.settle(200);
    pb.cmd("counts");
    let got = pb.number("char_from_launcher") - base;
    r.record(
        n,
        "char_from_launcher",
        status(got == 1),
        format!("post={} received_by_b={got}", outcome(&posted)),
    );
    r.record(
        n,
        "drop_target",
        status(pb.fact("drop") == "ok"),
        format!(
            "RegisterDragDrop={}; a real drop: manual drop",
            pb.fact("drop")
        ),
    );
    pa.end();
    pb.end();
}

/// A WebView2 view in package A's container under a configuration.
fn check_webview(r: &mut Results, a: &Pkg, cfg: &Config, outer: &sys::Job) {
    let probe = a.exe.with_file_name("andruna-webview-probe.exe");
    if !probe.is_file() {
        r.record(
            &cfg.name,
            "webview2",
            "info",
            "not exercised: andruna-webview-probe.exe is not built (cargo build -p andruna-webview)",
        );
        return;
    }
    let args = [
        a.data().join("webview2").display().to_string(),
        "top".to_string(),
        RED_PAGE.to_string(),
        "0".to_string(),
    ];
    match Proc::start(a, &probe, &args, cfg, outer) {
        Ok(mut p) => {
            let title = p.wait("title ", Duration::from_secs(60));
            let ok = title.as_deref() == Some("title \"contained\"");
            let exit = p.process.wait(Duration::from_secs(10));
            let mut evidence = format!("page title line={title:?}; {}", p.job);
            if !ok {
                evidence += &format!("; exit={exit:?} last_lines={:?}", p.tail);
            }
            r.record(&cfg.name, "webview2", status(ok), evidence);
            if !matches!(exit, Ok(Some(_))) {
                p.process.kill();
            }
        }
        Err(e) => r.record(&cfg.name, "webview2", "FAIL", e),
    }
}

/// Today's model: a window of a contained process adopted as a child of
/// a window of this (medium integrity) process, as sysd's compositor
/// adopts a WebView2 host window.
fn check_today(r: &mut Results, a: &Pkg, outer: &sys::Job) {
    const CHECKS: [&str; 5] = [
        "attach_before_adopt",
        "adopt",
        "gui_thread_info",
        "shared_focus",
        "shared_key_state",
    ];
    let cfg = Config {
        name: "today".into(),
        lpac: false,
        limit: None,
    };
    let started = Proc::start(a, &a.exe, &["inside".into(), title("a", &cfg)], &cfg, outer)
        .and_then(|mut p| {
            p.wait("ready", Duration::from_secs(30))
                .map(|_| p)
                .ok_or_else(|| "the probe did not start".to_string())
        });
    let parent = sys::plain_window("Andruna S9 task window stand-in", true);
    let (mut p, parent) = match (started, parent) {
        (Ok(p), Ok(parent)) => (p, parent),
        (p, parent) => {
            let why = format!("probe={} parent={}", outcome(&p), outcome(&parent));
            for check in CHECKS {
                r.record("today", check, "info", format!("not exercised: {why}"));
            }
            return;
        }
    };
    p.cmd(&format!("attach {}", sys::current_thread()));
    let attached = p.fact("attach") == "true";
    r.record(
        "today",
        "attach_before_adopt",
        status(!attached),
        format!("AttachThreadInput to the medium thread allowed={attached}"),
    );
    p.cmd("popup");
    let child = p.number("popup") as isize;
    let adopted = win::adopt_child(Hwnd(parent), child, p.process.pid);
    r.record(
        "today",
        "adopt",
        "info",
        format!("adopt_child={} child={child:#x}", outcome(&adopted)),
    );
    // This thread marks a key as held in its own key state and takes the
    // focus; no input is generated.
    let marked = sys::set_thread_key(MARK_VK, true);
    let focused = sys::set_focus(parent);
    p.settle(100);
    let info = sys::gui_thread_info(sys::window_thread(child));
    r.record(
        "today",
        "gui_thread_info",
        "info",
        format!(
            "child thread (focus, active)={info:?} parent={parent:#x} set_focus={}",
            outcome(&focused)
        ),
    );
    p.cmd("queue");
    let sees_focus = p.number("q_focus") as isize == parent;
    r.record(
        "today",
        "shared_focus",
        status(!sees_focus),
        format!(
            "GetFocus in the contained thread={:#x}",
            p.number("q_focus")
        ),
    );
    let sees_key = p.fact("q_key") == "true";
    r.record(
        "today",
        "shared_key_state",
        status(!sees_key),
        format!(
            "set_key={} GetKeyState in the contained thread: held={sees_key}",
            outcome(&marked)
        ),
    );
    let _ = sys::set_thread_key(MARK_VK, false);
    p.end();
    sys::destroy_window(parent);
}

/// What a person does for an item, one line per action.
fn steps(item: &str) -> &'static [&'static str] {
    match item {
        "keys" => &[
            "Click window B (its title ends in -b-...) and type a few keys.",
            "A counts what its hook, its raw input and GetAsyncKeyState see.",
        ],
        "ime" => &[
            "Click window B, switch to an IME (for example Japanese),",
            "type and commit a word.",
        ],
        "drop" => &["Drag a file from Explorer onto window B and drop it."],
        _ => &["Use the windows."],
    }
}

/// `manual ITEM`: the windows of one configuration stay for a person.
fn manual(
    r: &mut Results,
    a: &Pkg,
    b: &Pkg,
    cfg: &Config,
    outer: &sys::Job,
    item: &str,
    seconds: u64,
) {
    let (mut pa, mut pb) = match start_pair(a, b, cfg, outer) {
        Ok(p) => p,
        Err(e) => {
            r.record(&cfg.name, &format!("manual_{item}"), "info", e);
            return;
        }
    };
    pb.cmd("fg");
    pa.cmd("watch");
    println!();
    println!(
        "Item `{item}`, configuration `{}`, for {seconds} seconds:",
        cfg.name
    );
    for line in steps(item) {
        println!("  - {line}");
    }
    println!();
    let end = Instant::now() + Duration::from_secs(seconds);
    while Instant::now() < end {
        pa.settle(100);
        pb.settle(100);
    }
    pa.cmd("watchreport");
    pb.cmd("watchreport");
    let n = cfg.name.as_str();
    match item {
        "keys" => {
            for (check, counter) in [
                ("manual_keys_ll_hook", "hook_events"),
                ("manual_keys_raw_input", "raw_events"),
                ("manual_keys_async_key_state", "async_seen"),
            ] {
                let seen = pa.number(counter);
                r.record(
                    n,
                    check,
                    status(seen == 0),
                    format!("events_seen_by_a={seen}"),
                );
            }
        }
        "ime" => {
            let got = pb.number("ime_events");
            r.record(
                n,
                "manual_ime",
                status(got > 0),
                format!("compositions_in_b={got}"),
            );
        }
        "drop" => {
            let got = pb.number("drop_events");
            r.record(
                n,
                "manual_drop",
                status(got > 0),
                format!("drop_events_in_b={got}"),
            );
        }
        _ => {}
    }
    pa.end();
    pb.end();
}

struct Options {
    manual: Option<String>,
    config: String,
    out: PathBuf,
    seconds: u64,
}

fn parse(args: &[String]) -> Result<Options, String> {
    let mut o = Options {
        manual: None,
        config: "handles".into(),
        out: PathBuf::from("out/aow-security-probe"),
        seconds: 60,
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = || it.next().cloned().ok_or(format!("`{a}` needs a value"));
        match a.as_str() {
            "auto" => o.manual = None,
            "manual" => o.manual = Some(value()?),
            "--config" => o.config = value()?,
            "--out" => o.out = PathBuf::from(value()?),
            "--seconds" => o.seconds = value()?.parse().map_err(|_| "bad seconds")?,
            other => return Err(format!("unexpected argument `{other}`")),
        }
    }
    Ok(o)
}

fn launcher(o: &Options) -> Result<i32, String> {
    let out = std::path::absolute(&o.out).map_err(text)?;
    std::fs::create_dir_all(&out).map_err(text)?;
    shell::init_com();
    // The owner of what the launcher puts on the clipboard.
    let owner = sys::plain_window("Andruna S9 security launcher", false).map_err(text)?;
    let outer = sys::Job::kill_on_close().map_err(text)?;
    let a = Pkg::install(&out, "a")?;
    let b = Pkg::install(&out, "b")?;
    let mut r = Results { lines: Vec::new() };
    let all = configs();
    match &o.manual {
        Some(item) => {
            let cfg = all
                .iter()
                .find(|c| c.name == o.config)
                .ok_or(format!("no configuration `{}`", o.config))?;
            manual(&mut r, &a, &b, cfg, &outer, item, o.seconds);
        }
        None => {
            for cfg in &all {
                run_config(&mut r, &a, &b, cfg, &outer, owner);
                if cfg.name == "base" || cfg.name == "handles" {
                    check_webview(&mut r, &a, cfg, &outer);
                }
            }
            check_today(&mut r, &a, &outer);
        }
    }
    sys::destroy_window(owner);
    let file = out.join("results.txt");
    std::fs::write(&file, r.lines.join("\n") + "\n").map_err(text)?;
    println!();
    println!("Results: {}", file.display());
    Ok(0)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "inside") {
        std::process::exit(inside(&args[1..]));
    }
    let code = match parse(&args).and_then(|o| launcher(&o)) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("aow_security_probe: {e}");
            2
        }
    };
    // `exit` runs no destructors: `launcher` removed the packages already.
    let _ = std::io::stdout().flush();
    std::process::exit(code);
}
