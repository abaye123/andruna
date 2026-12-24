//! The host's queues and its UI thread.
//!
//! One [`Host`] per process: the Java side's commands go into a queue the
//! UI thread ([`crate::ui`]) drains after a wake-up message; its events go
//! into a queue the Java bridge thread reads ([`Host::next_event`]). The
//! UI thread never waits for the Java side, so a slow or blocked app
//! thread cannot stall the WebView2 thread (whose windows are children of
//! the task window and share its input queue).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::proto::Command;

/// Puts a host window into the app's task window (the compositor's
/// `AdoptChild`); true when it is a child of the task window now.
pub type Adopter = Arc<dyn Fn(isize) -> bool + Send + Sync>;

/// Where the views' host windows go.
#[derive(Clone)]
pub enum Parent {
    /// They stay top-level windows of this process (tests, a process
    /// without a window).
    None,
    /// The process has no task window now and may get one: they are hidden
    /// top-level windows until then ([`set_parent`]).
    Hidden,
    /// sysd owns the task window (`window_owner = "sysd"`, ADR 0055): each
    /// host window starts as a hidden popup and another process makes it a
    /// child of the task window (sysd's compositor, over the window
    /// channel).
    Adopted(Adopter),
    /// The app process owns its task window (`window_owner = "app"`, ADR
    /// 0172): each host window is created as a child of this window, the
    /// handle of a window on the same desktop at the integrity level of
    /// this process. Nothing is adopted and no other process takes part.
    Window(isize),
}

/// The proxy the browser uses for as long as the process runs (ADR 0250).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Proxy {
    /// The one in Windows' settings.
    #[default]
    Windows,
    None,
    /// An HTTP proxy this process has at that port of the loopback.
    Loopback(u16),
    /// There should be one and is not: nothing is reached.
    Unavailable,
}

/// The process's WebView configuration, set by andruna-app at start.
pub struct Config {
    /// WebView2's user data folder: the app's own data directory
    /// (`app_webview`), so each package has its own profile.
    pub user_data: PathBuf,
    /// Whether a data directory suffix (`WebView.setDataDirectorySuffix`)
    /// gives the process a folder beside `user_data`.
    pub suffixes: bool,
    /// Where host windows go until [`set_parent`] changes it.
    pub parent: Parent,
    pub proxy: Proxy,
}

static CONFIG: OnceLock<Config> = OnceLock::new();

static LOCAL_NETWORK: OnceLock<fn() -> bool> = OnceLock::new();

/// Says whether the app may use the local network (ADR 0247), asked when the
/// first WebView starts the browser. Never called: it may.
pub fn set_local_network(allowed: fn() -> bool) {
    let _ = LOCAL_NETWORK.set(allowed);
}

pub(crate) fn local_network() -> bool {
    LOCAL_NETWORK.get().is_none_or(|f| f())
}

/// Where host windows go now, with the number of the change.
static PARENT: Mutex<(Parent, u64)> = Mutex::new((Parent::None, 0));
/// The last change the UI thread carried out.
static MOVED: (Mutex<u64>, Condvar) = (Mutex::new(0), Condvar::new());

/// How long [`set_parent`] waits for the views to move.
const MOVE_WAIT: Duration = Duration::from_secs(2);

/// The process's window changed: the views there are go to `parent`, and
/// those created later too. Waits until they moved, because the window
/// they leave takes its child windows with it when it is destroyed.
pub fn set_parent(parent: Parent) {
    let change = {
        let mut g = PARENT.lock().unwrap_or_else(|e| e.into_inner());
        g.0 = parent;
        g.1 += 1;
        g.1
    };
    let Some(h) = HOST.get() else {
        // No view yet.
        return;
    };
    h.send(Command::Rehome, Vec::new());
    let (m, c) = &MOVED;
    let _ = c.wait_timeout_while(
        m.lock().unwrap_or_else(|e| e.into_inner()),
        MOVE_WAIT,
        |done| *done < change,
    );
}

/// Where host windows go now, with the number of the change.
pub(crate) fn parent() -> (Parent, u64) {
    PARENT.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The UI thread moved the views for change `n`.
pub(crate) fn moved(n: u64) {
    let (m, c) = &MOVED;
    let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
    *g = (*g).max(n);
    drop(g);
    c.notify_all();
}

/// The task's surfaces above its main surface, in client pixels (the
/// compositor's occluders, ADR 0116).
static OCCLUDERS: Mutex<Vec<[i32; 4]>> = Mutex::new(Vec::new());

/// Sets the occluder rectangles; views in the main window are clipped by
/// them.
pub fn set_occluders(rects: Vec<[i32; 4]>) {
    *OCCLUDERS.lock().unwrap_or_else(|e| e.into_inner()) = rects;
    if let Some(h) = HOST.get() {
        h.send(Command::Reclip, Vec::new());
    }
}

pub(crate) fn occluders() -> Vec<[i32; 4]> {
    OCCLUDERS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Where the app's area is in the task window (the compositor's content
/// area, ADR 0163): views give their frames in app pixels, their host
/// windows are placed in client pixels and kept inside the area.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ContentArea {
    /// Left, top, right, bottom in the task window's client pixels: below
    /// the title bar, above the bottom bar, inside a letterbox.
    pub rect: [i32; 4],
    /// App pixels to client pixels.
    pub scale: f32,
}

/// The app's area, once the compositor sent it.
static CONTENT: Mutex<Option<ContentArea>> = Mutex::new(None);

/// Sets where the app's area is in the task window (`area`: left, top,
/// right, bottom; empty while the window is not laid out) and the
/// occluder rectangles, and places the views again.
pub fn set_task_layout(area: [i32; 4], scale: f32, rects: Vec<[i32; 4]>) {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let known = area[2] > area[0] && area[3] > area[1];
    *CONTENT.lock().unwrap_or_else(|e| e.into_inner()) =
        known.then_some(ContentArea { rect: area, scale });
    set_occluders(rects);
}

pub(crate) fn content() -> Option<ContentArea> {
    *CONTENT.lock().unwrap_or_else(|e| e.into_inner())
}

/// Sets the configuration (once; later calls are ignored).
pub fn configure(config: Config) -> bool {
    let parent = config.parent.clone();
    if CONFIG.set(config).is_err() {
        return false;
    }
    PARENT.lock().unwrap_or_else(|e| e.into_inner()).0 = parent;
    true
}

/// Whether [`configure`] was called.
pub fn is_configured() -> bool {
    CONFIG.get().is_some()
}

pub(crate) fn config() -> Option<&'static Config> {
    CONFIG.get()
}

static SUFFIX: OnceLock<String> = OnceLock::new();

/// The app gave this process a data directory of its own
/// (`WebView.setDataDirectorySuffix`), said before the first view.
pub(crate) fn set_suffix(suffix: &str) {
    let _ = SUFFIX.set(suffix.to_string());
}

/// The user data folder of this process.
pub(crate) fn user_data(config: &Config) -> PathBuf {
    match SUFFIX.get() {
        Some(s) if config.suffixes => suffixed(&config.user_data, s),
        _ => config.user_data.clone(),
    }
}

/// The longest encoded suffix, in characters: the browser makes files deep
/// inside the folder, and not all of it takes long paths.
const MAX_SUFFIX: usize = 48;

/// The folder beside `base` for `suffix`: `<base>_<suffix>`, with each byte
/// Windows would refuse, drop or not tell from another written as `%XX`,
/// so that two suffixes never share a folder. A long one is hashed.
fn suffixed(base: &Path, suffix: &str) -> PathBuf {
    let mut name = String::new();
    for b in suffix.bytes() {
        match b {
            b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => name.push(b as char),
            _ => name.push_str(&format!("%{b:02X}")),
        }
    }
    if name.ends_with('.') {
        // Windows drops it there.
        name.pop();
        name.push_str("%2E");
    }
    if name.len() > MAX_SUFFIX {
        // FNV-1a; no encoded suffix has `%~`.
        let mut hash: u128 = 0x6c62272e07bb014262b821756295c58d;
        for b in suffix.bytes() {
            hash = (hash ^ u128::from(b)).wrapping_mul(0x0000000001000000000000000000013b);
        }
        name = format!("%~{hash:032x}");
    }
    let mut folder = base.as_os_str().to_os_string();
    folder.push("_");
    folder.push(name);
    folder.into()
}

pub(crate) struct Shared {
    commands: Mutex<VecDeque<(Command, Vec<u8>)>>,
    events: Mutex<VecDeque<Value>>,
    changed: Condvar,
    /// The UI thread's message window (0 until it exists).
    pub(crate) wake: AtomicIsize,
}

impl Shared {
    pub(crate) fn take_commands(&self) -> Vec<(Command, Vec<u8>)> {
        self.commands
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
            .collect()
    }

    pub(crate) fn emit(&self, event: Value) {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(event);
        self.changed.notify_all();
    }
}

/// The process's WebView host.
pub struct Host {
    shared: Arc<Shared>,
}

static HOST: OnceLock<Host> = OnceLock::new();

impl Host {
    /// The process's host, started on first use.
    pub fn get() -> &'static Host {
        HOST.get_or_init(|| {
            let shared = Arc::new(Shared {
                commands: Mutex::new(VecDeque::new()),
                events: Mutex::new(VecDeque::new()),
                changed: Condvar::new(),
                wake: AtomicIsize::new(0),
            });
            let s = shared.clone();
            let started = Arc::new((Mutex::new(false), Condvar::new()));
            let st = started.clone();
            let spawned = std::thread::Builder::new()
                .name("andruna-webview".into())
                .spawn(move || crate::ui::run(s, st));
            if spawned.is_ok() {
                // Wait for the message window, so the first command's
                // wake-up is not lost.
                let (m, c) = &*started;
                let g = m.lock().unwrap_or_else(|e| e.into_inner());
                let _ = c.wait_timeout_while(g, Duration::from_secs(10), |ready| !*ready);
            }
            Host { shared }
        })
    }

    /// Queues a command for the UI thread.
    pub fn send(&self, command: Command, data: Vec<u8>) {
        self.shared
            .commands
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back((command, data));
        crate::ui::wake(self.shared.wake.load(Ordering::Acquire));
    }

    /// The next event, waiting up to `timeout`.
    pub fn next_event(&self, timeout: Duration) -> Option<Value> {
        let end = Instant::now() + timeout;
        let mut q = self.shared.events.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(e) = q.pop_front() {
                return Some(e);
            }
            let left = end.checked_duration_since(Instant::now())?;
            q = self
                .shared
                .changed
                .wait_timeout(q, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_suffix_has_a_folder_of_its_own() {
        let name = |s: &str| {
            let p = suffixed(Path::new(r"C:\d\webview2"), s);
            p.file_name().unwrap().to_str().unwrap().to_string()
        };
        assert_eq!(name("page"), "webview2_page");
        assert_eq!(name("org.a:web"), "webview2_org.a%3Aweb");
        // Windows would take these for one.
        assert_ne!(name("a").to_lowercase(), name("A").to_lowercase());
        assert_ne!(name("a."), "webview2_a.");
        assert_ne!(name("a%2E"), name("a."));
        let long = "x".repeat(300);
        assert_eq!(name(&long).len(), "webview2_%~".len() + 32);
        assert_ne!(name(&long), name(&"x".repeat(301)));
    }
}
