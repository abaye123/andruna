//! The host's queues and its UI thread.
//!
//! One [`Host`] per process: the Java side's commands go into a queue the
//! UI thread ([`crate::ui`]) drains after a wake-up message; its events go
//! into a queue the Java bridge thread reads ([`Host::next_event`]). The
//! UI thread never waits for the Java side, so a slow or blocked app
//! thread cannot stall the WebView2 thread (whose windows are children of
//! the task window and share its input queue).

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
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
    /// top-level windows until then ([`window_opened`]).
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
    /// As `Loopback`, and nothing goes past it, WebRTC and lookups of names
    /// either (ADR 0289). `None`: there should be one and is not.
    Only(Option<u16>),
}

/// The process's WebView configuration, set by andruna-app at start.
pub struct Config {
    /// WebView2's user data folder: the app's own data directory
    /// (`app_webview`), so each package has its own profile.
    pub user_data: PathBuf,
    /// Whether a data directory suffix (`WebView.setDataDirectorySuffix`)
    /// gives the process a folder beside `user_data`.
    pub suffixes: bool,
    /// Where host windows go while the process has no window of its own
    /// ([`window_opened`]).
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

/// The devices pages may capture with now (ADR 0248).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InUse {
    pub camera: bool,
    pub microphone: bool,
}

/// A process nobody limits (Andruna's tools and tests) may use both.
static IN_USE: Mutex<InUse> = Mutex::new(InUse {
    camera: true,
    microphone: true,
});

/// The app is in use, or not any more, as sysd says it: a page's capture
/// with a device that is not allowed now ends, and none begins.
pub fn set_in_use(now: InUse) {
    *IN_USE.lock().unwrap_or_else(|e| e.into_inner()) = now;
    if let Some(h) = HOST.get() {
        h.send(Command::InUse, Vec::new());
    }
}

pub(crate) fn in_use() -> InUse {
    *IN_USE.lock().unwrap_or_else(|e| e.into_inner())
}

/// One of the process's task windows, by its number (ADR 0270).
#[derive(Clone, Debug, Default)]
struct Layout {
    /// The app's area, once the compositor sent it.
    area: Option<ContentArea>,
    /// The surfaces above the window's main surface, in client pixels
    /// (the compositor's occluders, ADR 0116), the lowest first, with their
    /// ids.
    occluders: Vec<(u64, [i32; 4])>,
}

/// The task windows views go into.
struct Windows {
    /// Where views go while the process has no window of its own.
    base: Parent,
    /// The process's own windows, by number.
    own: BTreeMap<u32, isize>,
    layouts: BTreeMap<u32, Layout>,
    /// Counts the changes of `base` and `own`.
    change: u64,
}

/// The number of the window sysd gives a process itself.
const FIRST_WINDOW: u32 = 1;

/// Where a view is shown.
#[derive(Clone)]
pub(crate) struct Place {
    pub parent: Parent,
    pub area: Option<ContentArea>,
    pub occluders: Vec<(u64, [i32; 4])>,
}

impl Windows {
    const fn new() -> Self {
        Self {
            base: Parent::None,
            own: BTreeMap::new(),
            layouts: BTreeMap::new(),
            change: 0,
        }
    }

    /// The place of a view that says it is in `window`; 0 when it has not
    /// said: a view that no window shows yet waits in the lowest one.
    fn place(&self, window: u32) -> Place {
        let number = match window {
            0 => self.own.keys().next().copied().unwrap_or(FIRST_WINDOW),
            n => n,
        };
        let parent = match self.own.get(&number) {
            Some(h) => Parent::Window(*h),
            None if self.own.is_empty() => self.base.clone(),
            // Its window closed, or is not there yet.
            None => Parent::Hidden,
        };
        let layout = self.layouts.get(&number).cloned().unwrap_or_default();
        Place {
            parent,
            area: layout.area,
            occluders: layout.occluders,
        }
    }
}

static WINDOWS: Mutex<Windows> = Mutex::new(Windows::new());
/// The last change the UI thread carried out.
static MOVED: (Mutex<u64>, Condvar) = (Mutex::new(0), Condvar::new());

/// How long [`window_opened`] and [`window_closed`] wait for the views to
/// move.
const MOVE_WAIT: Duration = Duration::from_secs(2);

fn windows() -> MutexGuard<'static, Windows> {
    WINDOWS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The process's window `number` is there, `hwnd`: the views that are in
/// it, and with the first window all there are, go into it.
pub fn window_opened(number: u32, hwnd: isize) {
    change(|w| {
        w.own.insert(number, hwnd);
    });
}

/// The process's window `number` is about to be destroyed: its views are
/// hidden top-level windows now, or wait in another window. Waits until
/// they moved, because the window takes its child windows with it.
pub fn window_closed(number: u32) {
    change(|w| {
        w.own.remove(&number);
        w.layouts.remove(&number);
    });
}

fn change(f: impl FnOnce(&mut Windows)) {
    let change = {
        let mut g = windows();
        f(&mut g);
        g.change += 1;
        g.change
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

/// Where a view in `window` goes now ([`Bounds::window`]).
///
/// [`Bounds::window`]: crate::proto::Bounds::window
pub(crate) fn place(window: u32) -> Place {
    windows().place(window)
}

/// The number of the last change of the windows.
pub(crate) fn last_change() -> u64 {
    windows().change
}

/// The UI thread moved the views for change `n`.
pub(crate) fn moved(n: u64) {
    let (m, c) = &MOVED;
    let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
    *g = (*g).max(n);
    drop(g);
    c.notify_all();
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

/// Sets where the app's area is in the window `number` (`area`: left, top,
/// right, bottom; empty while the window is not laid out) and the surfaces
/// above its main surface, the lowest first (their ids and rectangles), and
/// places the views again; a view in an activity's window is clipped by those
/// above that window's surface.
pub fn set_window_layout(number: u32, area: [i32; 4], scale: f32, rects: Vec<(u64, [i32; 4])>) {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let known = area[2] > area[0] && area[3] > area[1];
    windows().layouts.insert(
        number,
        Layout {
            area: known.then_some(ContentArea { rect: area, scale }),
            occluders: rects,
        },
    );
    if let Some(h) = HOST.get() {
        h.send(Command::Reclip, Vec::new());
    }
}

/// [`set_window_layout`] of the process's first window.
pub fn set_task_layout(area: [i32; 4], scale: f32, rects: Vec<(u64, [i32; 4])>) {
    set_window_layout(FIRST_WINDOW, area, scale, rects);
}

/// Sets the configuration (once; later calls are ignored).
pub fn configure(config: Config) -> bool {
    let parent = config.parent.clone();
    if CONFIG.set(config).is_err() {
        return false;
    }
    windows().base = parent;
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
    fn a_view_is_in_the_window_it_names() {
        let area = |n: i32| ContentArea {
            rect: [0, n, 10, 100],
            scale: 1.0,
        };
        let hwnd = |p: Place| match p.parent {
            Parent::Window(h) => Some(h),
            _ => None,
        };
        let mut w = Windows::new();
        w.base = Parent::Hidden;
        // No window: hidden.
        for n in 0..3 {
            assert!(matches!(w.place(n).parent, Parent::Hidden));
            assert_eq!(w.place(n).area, None);
        }
        // One: a view that has not said is in it.
        w.own.insert(1, 0x10);
        w.layouts.insert(
            1,
            Layout {
                area: Some(area(1)),
                occluders: vec![(2, [1, 2, 3, 4])],
            },
        );
        for n in 0..2 {
            assert_eq!(hwnd(w.place(n)), Some(0x10));
            assert_eq!(w.place(n).area, Some(area(1)));
            assert_eq!(w.place(n).occluders, [(2, [1, 2, 3, 4])]);
        }
        // Two, each with its own area and surfaces.
        w.own.insert(5, 0x50);
        w.layouts.insert(
            5,
            Layout {
                area: Some(area(5)),
                occluders: Vec::new(),
            },
        );
        assert_eq!(hwnd(w.place(5)), Some(0x50));
        assert_eq!(w.place(5).area, Some(area(5)));
        assert!(w.place(5).occluders.is_empty());
        assert_eq!(hwnd(w.place(1)), Some(0x10));
        // The first closed: its views hide, the others stay.
        w.own.remove(&1);
        w.layouts.remove(&1);
        assert!(matches!(w.place(1).parent, Parent::Hidden));
        assert_eq!(w.place(1).area, None);
        assert_eq!(hwnd(w.place(0)), Some(0x50));
        assert_eq!(hwnd(w.place(5)), Some(0x50));
    }

    #[test]
    fn without_windows_of_its_own_views_go_where_the_process_says() {
        let mut w = Windows::new();
        w.base = Parent::Window(0x77);
        for n in 0..2 {
            assert!(matches!(w.place(n).parent, Parent::Window(0x77)));
        }
    }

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
