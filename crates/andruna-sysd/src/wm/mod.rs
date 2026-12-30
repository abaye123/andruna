//! Task windows: sysd's compositor thread and one Windows window per
//! running app ([ADR 0055](../../../../docs/decisions/0055-compositor-in-sysd.md)).
//!
//! [`WindowManager`] owns one andruna-compositor [`Compositor`], started
//! with the first task window and kept for the life of sysd. A task:
//!
//! 1. [`WindowManager::open_task`] opens the window (title, icon,
//!    AppUserModelID `Andruna.App.<package>`, the icon as splash) and its
//!    window channel. The app's end ([`OpenedTask::app_channel`]) goes into
//!    the app process's launch handle list; its values there go into the
//!    host's `Attach`.
//! 2. When the app process runs, [`WindowManager::attach_app`] adds the
//!    task's main surface over the content and hands it to the process
//!    (the composition surface handle is duplicated into it); the app's
//!    producer binds a swap chain to it through the surface handshake. Its
//!    first present ends the splash ([`WindowManager::first_frame`]).
//! 3. Configuration changes resize the main surface (the compositor sends
//!    the configuration to the app itself).
//! 4. A close request from the user calls the close handler: the supervisor
//!    hides the window ([`WindowManager::hide_for_close`]), has the app's
//!    activities destroyed and stops the app; when the app ends, it closes
//!    the window ([`WindowManager::close_package`]).
//!
//! 5. IME text the Windows input method composes in a task window, and
//!    keyboard layout changes, go to the input services
//!    ([`WindowManager::set_input_services`], andruna_inputd, ADR 0054),
//!    which deliver them to the focused editor and the apps' input device
//!    listeners.
//!
//! 6. The size a window opens at comes from the window size settings
//!    ([`settings`], ADR 0109): the app's preset or the global default,
//!    or where the user left the app's window last time; when the user
//!    moves or resizes a task window, the placement is saved for the app.
//!
//! 7. Every task window has the bottom bar with a back button below the
//!    app's window (ADR 0145), its chrome named in the UI language, and a
//!    location indicator while the app uses the location
//!    ([`WindowManager::location_used`]); clicking it calls the location
//!    choice handler ([`WindowManager::set_location_choice_handler`]),
//!    which opens the manual location choice (ADR 0136).
//!
//!    "Report a problem" in the title bar and the window menu calls the
//!    report handler ([`WindowManager::set_report_handler`]), which opens
//!    the manager's report page with a picture of the window (ADR 0261).
//!
//! 8. The title bar takes the app's color (ADR 0166): the cached theme
//!    color of the package's install when the window opens, then the
//!    color the window service reports for the resumed activity
//!    ([`WindowManager::set_app_color`]). The manager's setting
//!    (`titlebar=windows` in the window settings) turns it off; a change
//!    of the setting applies to open windows within a second.
//!
//! The window service (the system server's `window`, ADR 0085) builds on
//! the same calls: the supervisor tells it each task window's main surface
//! and frame ([`WindowNotice`], from [`WindowManager::set_listener`]), and
//! the window's `InputChannel` comes from [`WindowManager::input_channel`].
//!
//! With the window setting `window_owner=app` (ADR 0172) the app process
//! creates its own window and this manager is its broker ([`broker`]):
//! [`WindowManager::open_task`] opens no window but keeps the task, its
//! window spec ([`andruna_ipc::window::Spec`]) and the window channel; the
//! channel wiring connects an [`broker::AppLink`]
//! ([`WindowManager::connect`]) and passes the app's messages to
//! [`WindowManager::app_message`], which checks them and
//! turns them into the same notices, `window` lines, saved placements and
//! handler calls as sysd's own windows give. Both kinds of window can be
//! open at once; the setting applies to the next window opened. Until the
//! app's window replaces it, a launch without a launcher's starting window
//! shows sysd's splash, and the foreground goes to the app's window
//! ([`starting`]).

use std::collections::HashMap;
use std::io;
use std::os::windows::io::{AsRawHandle, BorrowedHandle};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

use andruna_compositor::channel::{DEFAULT_CAPACITY, InputChannel, InputPublisher};
use andruna_compositor::chrome::{ChromeText, LocationLight, LocationUse};
use andruna_compositor::compositor::{
    Compositor, Event, Splash, SplashColors, StartingWindow, SurfaceId, WindowId, WindowSpec,
};
use andruna_compositor::config::WindowLayout;
use andruna_compositor::geom::Rect;
use andruna_compositor::input::joystick::JoystickConfig;
use andruna_compositor::input::pointer::SwipeBack;
use andruna_compositor::sys::gfx::Image;
use andruna_compositor::sys::toast::{
    ToastPresenter, monitor_anchor_of, primary_anchor, window_anchor,
};
use andruna_compositor::toast::{Anchor, Toast};
use andruna_compositor::touch_keyboard::Cover;

use crate::framework::ActivityApplied;
use crate::processes::{ProcessKey, Run};
use crate::task_windows::{FIRST_WINDOW, WindowKey, WindowRun};
use crate::{info, warn};

pub mod above_manager;
pub mod accessibility;
mod app_drag;
pub mod app_input;
pub mod app_surface;
pub mod broker;
mod hardened;
mod placements;
mod report;
pub mod settings;
mod starting;
mod task_windows_of;
mod touch_keyboard;
pub mod window_state;

pub mod app_drive;

use andruna_ipc::broker::Secret;
use andruna_ipc::window::{self as proto, FromApp, ToApp};
use broker::{APP_MAIN_SURFACE, AppLink, Broker, Effect, Win32, to_proto};
pub use report::{REPORT_CAPTURES, clear_report_captures, drop_report_capture};
pub use settings::{WindowOpening, WindowOwner, WindowSettings, WindowSizeChoices};
pub use window_state::TaskWindowState;

/// How long forgetting an app's window settings waits for its window.
const CLOSE_WAIT: Duration = Duration::from_secs(5);

/// How long sysd's end waits for placements on their way to disk.
const PLACEMENTS_WAIT: Duration = Duration::from_secs(5);

/// What a task window shows.
#[derive(Clone, Debug, Default)]
pub struct TaskSpec {
    pub package: String,
    /// The process the window is for (ADR 0262; `None`: the one named as
    /// the package).
    pub process: Option<String>,
    /// The activity (`None`: the launcher activity).
    pub activity: Option<String>,
    /// The window title (the app's label).
    pub title: String,
    /// The app's `.ico` file.
    pub icon: Option<PathBuf>,
    /// The splash's icon (the app's icon, or its theme's
    /// `windowSplashScreenAnimatedIcon`) and colors in light and dark
    /// mode, from the package's `starting-window.txt` (ADR 0165).
    pub splash_icon: Option<PathBuf>,
    pub splash_light: SplashColors,
    pub splash_dark: SplashColors,
    /// The title bar's color in the app's theme, light and dark mode, from
    /// the same file (ADR 0166): the window starts with it until the
    /// window service reports the running activity's.
    pub caption_light: Option<u32>,
    pub caption_dark: Option<u32>,
    /// Client size in pixels instead of the default (tests).
    pub client_size: Option<andruna_compositor::geom::Size>,
    /// A further window of a process that runs (ADR 0270): its process id
    /// and the window's number.
    pub further: Option<(u32, u32)>,
}

impl TaskSpec {
    fn key(&self) -> ProcessKey {
        let process = self.process.as_deref().unwrap_or(&self.package);
        ProcessKey::new(&self.package, process)
    }

    fn number(&self) -> u32 {
        self.further.map_or(FIRST_WINDOW, |(_, n)| n)
    }
}

/// A task window opened for an app process that is about to start.
pub struct OpenedTask {
    pub window: WindowId,
    /// sysd's own window: the app's end of its window channel.
    app_end: Option<InputChannel>,
    /// A window the app owns (ADR 0172): the app's ends of the two pipes
    /// of its window channel, the one it reads first.
    app_pipes: Option<(io::PipeReader, io::PipeWriter)>,
    /// Which window of the process it is (ADR 0270).
    pub number: u32,
    wm: Weak<WindowManager>,
}

/// The environment entry naming the position of the app's read end of an
/// app-owned window's channel among the values of
/// [`crate::apps::CHANNEL_ENV`]; its write end follows (ADR 0172).
pub const WINDOW_CHANNEL_ENV: &str = "ANDRUNA_WINDOW_CHANNEL";

impl OpenedTask {
    /// The app's end of sysd's window channel (`None` for a window the
    /// app owns): its handles go into the launch handle list
    /// ([`InputChannel::handles`]); dropped once the process has its
    /// copies.
    pub fn app_channel(&self) -> Option<&InputChannel> {
        self.app_end.as_ref()
    }

    /// The app's ends of an app-owned window's channel, for the launch
    /// handle list in this order ([`WINDOW_CHANNEL_ENV`]).
    pub fn app_pipes(&self) -> Option<[BorrowedHandle<'_>; 2]> {
        use std::os::windows::io::AsHandle;
        let (r, w) = self.app_pipes.as_ref()?;
        Some([r.as_handle(), w.as_handle()])
    }

    /// What the app process inherits for this window, given that `first`
    /// handles come before them in the launch handle list, and the
    /// environment entry that names them: sysd's window channel's three
    /// handles and no entry for sysd's own window (the default); the two
    /// pipes and [`WINDOW_CHANNEL_ENV`] for a window the app owns.
    pub fn launch_handles(&self, first: usize) -> (Vec<BorrowedHandle<'_>>, Option<String>) {
        let mut v = Vec::new();
        if let Some(c) = self.app_channel() {
            v.extend(c.handles());
        }
        let entry = self.app_pipes().map(|p| {
            let at = first + v.len();
            v.extend(p);
            format!("{WINDOW_CHANNEL_ENV}={at}")
        });
        (v, entry)
    }

    /// The app process `pid` was created: for a window the app owns, sysd
    /// sends it the window's spec and reads its reports from now on, on a
    /// thread of its own (the process waits for the spec before it reports
    /// that it runs).
    pub fn app_started(&self, pid: u32) {
        if self.app_pipes.is_none() {
            return;
        }
        if let Some(wm) = self.wm.upgrade() {
            wm.serve_app(self.window, pid);
        }
    }

    /// The uid sysd gives the app process of an app-owned window, before
    /// [`OpenedTask::app_started`]: the window's IME text goes only to an
    /// editor of that uid (ADR 0172). Nothing for sysd's own window.
    pub fn set_app_uid(&self, uid: u32) {
        if self.app_pipes.is_none() {
            return;
        }
        if let Some(wm) = self.wm.upgrade() {
            wm.ime_apps().uids.insert(self.window, uid);
        }
    }

    /// The `--compositor` form of the channel for the child, from the
    /// values its three handles got there (in [`InputChannel::handles`]
    /// order); `None` for a window the app owns.
    pub fn child_arg(&self, values: &[usize]) -> Option<String> {
        let app_end = self.app_end.as_ref()?;
        let [section, to_app, to_compositor] = values else {
            return None;
        };
        Some(
            andruna_compositor::channel::ChannelHandles {
                section: *section,
                capacity: app_end.capacity(),
                to_app: *to_app,
                to_compositor: *to_compositor,
            }
            .to_arg(),
        )
    }
}

/// Called when the user closes a task window: which one it is, with the
/// process id 0 before its process runs. The handler also closes the window,
/// once the app had its time to end.
pub type CloseHandler = Box<dyn Fn(&WindowRun) + Send + Sync>;

/// Called when the user clicks a task window's location indicator:
/// (package, the window's title).
pub type LocationChoiceHandler = Box<dyn Fn(&str, &str) + Send + Sync>;

/// What happened to a task window whose app process has its surface.
#[derive(Clone, Debug)]
pub enum WindowNotice {
    /// The window's layout changed (configuration, size); the main
    /// surface was resized to it.
    Layout {
        run: WindowRun,
        surface: SurfaceId,
        layout: WindowLayout,
    },
    /// The window is gone.
    Closed { run: WindowRun },
    /// Windows' touch keyboard at the window, after its request `asked`
    /// (ADR 0271).
    Keyboard {
        run: WindowRun,
        asked: u32,
        cover: Cover,
    },
}

/// Receives [`WindowNotice`]s, on the compositor's event thread.
pub type WindowListener = Box<dyn Fn(WindowNotice) + Send + Sync>;

/// What changed about a package's task window, for the framework's
/// services (ADR 0088).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TaskChange {
    /// The window's configuration: the first one (`changes` 0) or a change
    /// (`ActivityInfo.CONFIG_*` bits).
    Configuration { layout: WindowLayout, changes: u32 },
    /// The window is on another monitor (or its first one).
    Display(TaskDisplay),
    /// Windows shows the window in another way (or for the first time).
    State(TaskWindowState),
    /// The background driver is about to give the window input (ADR 0164):
    /// it is the one used last, as one the user goes to.
    Input,
}

/// The monitor a task window is on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TaskDisplay {
    pub width: u32,
    pub height: u32,
    /// Effective DPI (96 at 100%).
    pub dpi: u32,
    /// Refresh rate in Hz.
    pub refresh_hz: f32,
}

/// A task window as the background driver lists it (ADR 0164).
#[derive(Clone, Debug)]
pub struct TaskInfo {
    pub window: WindowId,
    pub package: String,
    pub title: String,
    pub pid: Option<u32>,
    /// The app window's size in pixels, once laid out.
    pub size: Option<(i32, i32)>,
    /// The app showed its first frame.
    pub drawn: bool,
    /// Windows' window handle.
    pub native: Option<isize>,
}

/// Called with each [`TaskChange`] of a task window: which one it is, with
/// the process id 0 before its process runs.
pub type TaskHandler = Box<dyn Fn(&WindowRun, TaskChange) + Send + Sync>;

#[derive(Debug)]
struct Task {
    package: String,
    /// The process the window is for: a package has one for each of its
    /// processes that shows activities (ADR 0262).
    process: ProcessKey,
    /// Which window of that process it is (ADR 0270).
    number: u32,
    /// Whose place it opens at and leaves its own to: 0 for a process's
    /// first window, 1 for the first further one of the package that is
    /// open, 2 for the next.
    slot: usize,
    /// The app's label: its first window's title.
    title: String,
    pid: Option<u32>,
    /// The user closed it, and its activities are being destroyed.
    closing: bool,
    /// Its last activity is gone: it closes.
    given_up: bool,
    surface: Option<SurfaceId>,
    layout: Option<WindowLayout>,
    display: Option<TaskDisplay>,
    opened: Instant,
    /// When the user was in it last; when it opened before that.
    used: Instant,
    first_frame: Option<Instant>,
    /// Surfaces of the app's other windows (dialogs, popups; ADR 0108).
    children: Vec<SurfaceId>,
    /// Shown: false while the window waits hidden to replace a
    /// launcher's starting window (ADR 0165).
    shown: bool,
    /// The app's title bar color (ADR 0166), shown while the manager's
    /// setting is on.
    app_color: Option<u32>,
    /// Who owns the Windows window (ADR 0172).
    owner: WindowOwner,
    /// The window's joystick as last applied (ADR 0228).
    joystick: Option<JoystickConfig>,
}

impl Task {
    fn window(&self) -> WindowKey {
        WindowKey {
            key: self.process.clone(),
            number: self.number,
        }
    }

    /// With the process id 0 before its process runs.
    fn run(&self) -> WindowRun {
        window_run(self.window(), self.pid)
    }
}

fn window_run(w: WindowKey, pid: Option<u32>) -> WindowRun {
    WindowRun {
        run: Run {
            key: w.key,
            pid: pid.unwrap_or(0),
        },
        number: w.number,
    }
}

#[derive(Default)]
struct State {
    tasks: HashMap<WindowId, Task>,
    /// The window started but did not open (the compositor failed); not
    /// retried until sysd restarts.
    failed: Option<String>,
    /// The app-owned windows among `tasks` (ADR 0172).
    broker: Broker,
    /// Further windows the system server asked for that are not among
    /// `tasks` yet ([`WindowManager::reserve`]), and their slots.
    reserved: HashMap<WindowRun, usize>,
}

/// The sysd side of an app-owned window's channel.
struct AppSlot {
    /// sysd's ends of the window channel (to the app, from the app),
    /// until the app process starts.
    pipes: Option<(io::PipeWriter, io::PipeReader)>,
    link: Option<Arc<dyn AppLink>>,
    /// The spec as it stands now (title, color, activity and settings
    /// changes included), sent when the link connects.
    spec: proto::Spec,
    /// The latest location use, sent after the spec.
    location: Option<proto::LocationUse>,
    /// The window's joystick (ADR 0228), sent after the spec when on.
    joystick: Option<proto::Joystick>,
    /// The icon of its task (ADR 0270), sent after the spec.
    icon: Option<Vec<u8>>,
}

/// sysd's task windows (see the module documentation).
pub struct WindowManager {
    compositor: Mutex<Option<Arc<Compositor>>>,
    state: Mutex<State>,
    changed: Condvar,
    on_close: Mutex<Option<Arc<CloseHandler>>>,
    on_task: Mutex<Option<Arc<TaskHandler>>>,
    input: Mutex<Option<Arc<crate::input::InputServices>>>,
    listener: Mutex<Option<Arc<WindowListener>>>,
    /// The toast bubble's thread, started with the first toast.
    toasts: Mutex<Option<ToastPresenter>>,
    /// The monitor each package's window was last on (toasts of an app
    /// without a visible window go there).
    toast_monitors: Mutex<HashMap<String, Anchor>>,
    /// Window size settings (`None`: the compositor's defaults, nothing
    /// remembered).
    window_settings: Mutex<Option<WindowSettings>>,
    placements: placements::Placements,
    /// The location indicators by package, for windows that open later.
    location_lights: Mutex<HashMap<String, LocationLight>>,
    on_location_choice: Mutex<Option<Arc<LocationChoiceHandler>>>,
    /// The apps' windows for Windows' assistive technology (ADR 0269).
    accessibility: accessibility::Accessibility,
    /// "Report a problem" on a task window ([`report`]).
    reports: report::Reports,
    /// Starting windows offered by launchers for the next task window of
    /// a package (ADR 0165).
    starting: Mutex<HashMap<String, StartingWindow>>,
    /// Whether title bars take the app's color (ADR 0166), and the
    /// settings file's time when that was read.
    title_bar: Mutex<TitleBarSetting>,
    /// InputChannel requests to app-owned windows waiting for the app's
    /// answer ([`app_input`]).
    input_replies: app_input::Replies,
    /// The channels of app-owned windows (ADR 0172).
    apps: Mutex<HashMap<WindowId, AppSlot>>,
    /// The thread that watches the settings and saves placements for
    /// app-owned windows runs.
    broker_running: AtomicBool,
    /// sysd's splashes for app-owned windows ([`starting`]).
    splashes: starting::Splashes,

    /// The driver's requests to app-owned windows waiting for answers.
    requests: app_drive::Requests,
    /// What the apps drag themselves (ADR 0274).
    drags: app_drag::AppDrags,
    /// What the apps asked of the touch keyboard (ADR 0271).
    keyboards: touch_keyboard::Asked,

    /// The window watcher and sysd's location indicators of app-owned
    /// windows ([`crate::hardening`], [`hardened`]), started with the
    /// first app-owned window's process.
    hardening: std::sync::OnceLock<Option<Arc<crate::hardening::Hardening>>>,
    /// IME text and keyboard layouts of app-owned windows (ADR 0172).
    ime: Mutex<ImeApps>,
    /// Watches how Windows shows the task windows ([`window_state`]),
    /// started with the first one.
    watcher: std::sync::OnceLock<Option<window_state::Watcher>>,
}

/// What the window manager keeps for the IME of app-owned windows
/// ([`crate::ime`]).
struct ImeApps {
    broker: crate::ime::ImeBroker,
    /// The uid sysd gave each app-owned window's process.
    uids: HashMap<WindowId, u32>,
    /// The app-owned window last seen in the foreground.
    foreground: Option<WindowId>,
    /// The window manager, for the broker's answers to the apps.
    me: Weak<WindowManager>,
}

/// The manager's title bar setting as last read (ADR 0166).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TitleBarSetting {
    app_color: bool,
    swipe_back: SwipeBack,
    file_time: Option<std::time::SystemTime>,
}

/// How often open windows look for a change of the title bar setting.
const SETTINGS_POLL: Duration = Duration::from_millis(500);

/// Where a window is now; `None` for one that is minimized or maximized,
/// whose place is not the user's.
fn current_placement(h: isize) -> Option<andruna_compositor::config::Placement> {
    use andruna_compositor::sys::win;
    let h = win::Hwnd(h);
    // The window may be the app's, and sysd's threads are not DPI aware.
    let _physical = win::PhysicalPixels::enter();
    let size = win::client_size(h);
    (!win::is_minimized(h) && !win::is_maximized(h) && size.width > 0 && size.height > 0)
        .then(|| andruna_compositor::config::placement_of(win::window_rect(h), size, win::dpi(h)))
}

fn content_rect(l: &WindowLayout) -> Rect {
    let b = l.config.window.app_bounds;
    Rect::new(0, 0, b.width().max(1), b.height().max(1))
}

impl WindowManager {
    /// A window manager; the compositor thread starts with the first window.
    pub fn new() -> Arc<Self> {
        let wm = Arc::new(Self {
            compositor: Mutex::new(None),
            state: Mutex::new(State::default()),
            changed: Condvar::new(),
            on_close: Mutex::new(None),
            on_task: Mutex::new(None),
            input: Mutex::new(None),
            listener: Mutex::new(None),
            toasts: Mutex::new(None),
            toast_monitors: Mutex::new(HashMap::new()),
            window_settings: Mutex::new(None),
            placements: Default::default(),
            location_lights: Mutex::new(HashMap::new()),
            on_location_choice: Mutex::new(None),
            accessibility: Default::default(),
            reports: Default::default(),
            starting: Mutex::new(HashMap::new()),
            title_bar: Mutex::new(TitleBarSetting {
                app_color: true,
                swipe_back: SwipeBack::Off,
                file_time: None,
            }),
            input_replies: Default::default(),
            apps: Mutex::new(HashMap::new()),
            broker_running: AtomicBool::new(false),
            splashes: Default::default(),

            requests: Default::default(),
            drags: Default::default(),
            keyboards: Default::default(),
            hardening: std::sync::OnceLock::new(),
            ime: Mutex::new(ImeApps {
                broker: crate::ime::ImeBroker::system(),
                uids: HashMap::new(),
                foreground: None,
                me: Weak::new(),
            }),
            watcher: std::sync::OnceLock::new(),
        });
        wm.ime_apps().me = Arc::downgrade(&wm);
        wm
    }

    /// The requests of the apps' windows for their accessibility trees.
    pub fn accessibility(&self) -> &accessibility::Accessibility {
        &self.accessibility
    }

    /// Passes what the `accessibility` service says of the process `pid` of
    /// `package` to that process's task window `number`, and to no other.
    pub fn accessibility_update(&self, package: &str, pid: u32, number: u32, update: &Secret) {
        let window = self
            .state()
            .tasks
            .iter()
            .find(|(_, t)| t.package == package && t.pid == Some(pid) && t.number == number)
            .map(|(w, _)| *w);
        if let Some(w) = window
            && self.brokered(w)
        {
            self.send(w, ToApp::Accessibility(update.clone()));
        }
    }

    /// What happens when the user clicks a location indicator (the
    /// supervisor opens the manager's location choice).
    pub fn set_location_choice_handler(&self, h: LocationChoiceHandler) {
        *self
            .on_location_choice
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(h));
    }

    /// `package` used the device's location (sysd's location broker): its
    /// task windows show the location indicator while it does (ADR 0145).
    /// Nothing happens without a window.
    pub fn location_used(&self, package: &str, u: LocationUse) {
        self.keep_location(package, u);
        let mut hardened = false;
        for window in self.windows_of(package) {
            if self.brokered(window) {
                let m = to_proto::location_use(u);
                if let Some(s) = self.slots().get_mut(&window) {
                    s.location = Some(m);
                }
                self.send(window, ToApp::LocationUsed(m));
                hardened = true;
            } else if let Some(c) = self.running() {
                let _ = c.location_used(window, u);
            }
        }
        if hardened {
            self.hardening_location_used(package, u);
        }
    }

    /// Where window sizes are chosen and remembered (ADR 0109); `None`:
    /// every window opens at the default preset and nothing is saved.
    pub fn set_window_settings(&self, s: Option<WindowSettings>) {
        let setting = TitleBarSetting {
            app_color: s.as_ref().is_none_or(WindowSettings::app_title_bar),
            swipe_back: s
                .as_ref()
                .map_or(SwipeBack::Off, |s| s.choices().swipe_back),
            file_time: s.as_ref().and_then(WindowSettings::modified),
        };
        *self
            .window_settings
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = s;
        *self.title_bar.lock().unwrap_or_else(|e| e.into_inner()) = setting;
    }

    /// Whether title bars take the app's color now (ADR 0166).
    fn app_title_bar(&self) -> bool {
        self.title_bar
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .app_color
    }

    /// The touchpad swipe that goes back now (ADR 0290).
    fn swipe_back(&self) -> SwipeBack {
        self.title_bar
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .swipe_back
    }

    /// The color `window`'s title bar shows for the app's color `c`.
    fn shown_color(&self, c: Option<u32>) -> Option<u32> {
        c.filter(|_| self.app_title_bar())
    }

    /// The app's title bar color (ADR 0166): the resumed activity's status
    /// bar color, else its theme's primary color (`None`: neither, the
    /// Windows style). The window shows it while the manager's setting is
    /// on; the app is told nothing.
    pub fn set_app_color(&self, window: WindowId, color: Option<u32>) {
        match self.state().tasks.get_mut(&window) {
            Some(t) if t.app_color != color => t.app_color = color,
            _ => return,
        }
        self.apply_caption_color(window, self.shown_color(color));
    }

    /// Shows caption color `c` on `window`, whoever owns it.
    fn apply_caption_color(&self, window: WindowId, c: Option<u32>) {
        if self.brokered(window) {
            self.send(window, ToApp::SetCaptionColor(c));
        } else if let Some(comp) = self.running() {
            let _ = comp.set_caption_color(window, c);
        }
    }

    /// Reads the title bar setting again when the manager's file changed
    /// and applies a new value to every open window.
    fn check_title_bar_setting(&self) {
        let Some(s) = self.window_settings() else {
            return;
        };
        let file_time = s.modified();
        {
            let mut g = self.title_bar.lock().unwrap_or_else(|e| e.into_inner());
            if g.file_time == file_time {
                return;
            }
            g.file_time = file_time;
        }
        // The joysticks follow the file too (ADR 0228).
        self.apply_joysticks();
        {
            let mut g = self.title_bar.lock().unwrap_or_else(|e| e.into_inner());
            let choices = s.choices();
            let (app_color, swipe_back) = (choices.app_title_bar, choices.swipe_back);
            if g.app_color == app_color && g.swipe_back == swipe_back {
                return;
            }
            if g.app_color != app_color {
                info!("title_bar_setting", app_color = app_color);
            }
            if g.swipe_back != swipe_back {
                info!("swipe_back_setting", direction = format!("{swipe_back:?}"));
            }
            g.app_color = app_color;
            g.swipe_back = swipe_back;
        }
        let colors: Vec<(WindowId, Option<u32>)> = self
            .state()
            .tasks
            .iter()
            .map(|(w, t)| (*w, t.app_color))
            .collect();
        for (w, color) in colors {
            if self.brokered(w) {
                // The app's window follows the setting (ADR 0172).
                self.send(w, ToApp::Settings(self.app_settings()));
            } else if let Some(comp) = self.running() {
                let _ = comp.set_swipe_back(w, self.swipe_back());
            }
            self.apply_caption_color(w, self.shown_color(color));
        }
    }

    fn app_settings(&self) -> proto::Settings {
        proto::Settings {
            app_title_bar: self.app_title_bar(),
            swipe_back: match self.swipe_back() {
                SwipeBack::Off => proto::SwipeBack::Off,
                SwipeBack::Left => proto::SwipeBack::Left,
                SwipeBack::Right => proto::SwipeBack::Right,
            },
        }
    }

    pub(crate) fn window_settings(&self) -> Option<WindowSettings> {
        self.window_settings
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Forgets `package`'s window settings ([`WindowSettings::forget`]): it
    /// was uninstalled with its data. Its process has ended, but perhaps not
    /// its window yet, which saves its placement when it closes.
    pub fn forget_settings(&self, package: &str) -> io::Result<()> {
        let Some(s) = self.window_settings() else {
            return Ok(());
        };
        let windows = self.windows_of(package);
        self.close_package(package, None);
        for w in windows {
            if !self.wait_closed(w, CLOSE_WAIT) {
                warn!("window_not_closed", package = package, window = w.0);
            }
        }
        self.placements.forget(package);
        s.forget(package)
    }

    /// How `package`'s next window opens: over the one it has, when that
    /// is on the screen (an activity of another process, ADR 0262), else as
    /// the user left the last one. A further one (`slot` above 0, ADR 0270)
    /// opens where the user left the last such one, else beside the one it
    /// has.
    fn opening(&self, package: &str, slot: usize) -> WindowOpening {
        let mut o = self.opening_alone(package, slot);
        let now = self
            .window_of(package)
            .and_then(|w| self.native_window(w))
            .and_then(current_placement);
        match now {
            Some(p) if slot > 0 => {
                o.placement.get_or_insert(task_windows_of::beside(p));
            }
            Some(p) => o.placement = Some(p),
            None => {}
        }
        o
    }

    /// How the only window of `package` in `slot` opens.
    fn opening_alone(&self, package: &str, slot: usize) -> WindowOpening {
        let Some(s) = self.window_settings() else {
            return WindowOpening {
                preset: Default::default(),
                placement: None,
            };
        };
        // Asked first: what is written meanwhile is on disk then.
        let unwritten = self.placements.unwritten(package, slot);
        let mut o = s.opening_at(package, slot);
        if unwritten.is_some() && s.choices().remember {
            o.placement = unwritten;
        }
        o
    }

    /// Who hears about layout changes and closed windows of tasks whose
    /// app has its surface (`None`: nobody).
    pub fn set_listener(&self, l: Option<WindowListener>) {
        *self.listener.lock().unwrap_or_else(|e| e.into_inner()) = l.map(Arc::new);
    }

    fn notify(&self, n: WindowNotice) {
        let l = self
            .listener
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(l) = l {
            l(n);
        }
    }

    /// The main surface handed to the task's app and the window's current
    /// layout; `None` until [`WindowManager::attach_app`] succeeded.
    pub fn surface_of(&self, window: WindowId) -> Option<(SurfaceId, WindowLayout)> {
        let g = self.state();
        let t = g.tasks.get(&window)?;
        Some((t.surface?, t.layout?))
    }

    /// Waits until the window has its main surface and layout: an app-owned
    /// one is open then. `None` when it closed or `timeout` passed.
    pub fn wait_open(&self, window: WindowId, timeout: Duration) -> Option<()> {
        let end = Instant::now() + timeout;
        let mut g = self.state();
        loop {
            let t = g.tasks.get(&window)?;
            if t.surface.is_some() && t.layout.is_some() {
                return Some(());
            }
            let left = end.checked_duration_since(Instant::now())?;
            g = self
                .changed
                .wait_timeout(g, left.min(Duration::from_millis(20)))
                .unwrap_or_else(|e| e.into_inner())
                .0;
            if g.broker.is_cut_off(window) {
                return None;
            }
        }
    }

    /// Where IME text and keyboard layout changes go (`None`: nowhere).
    pub fn set_input_services(&self, s: Option<Arc<crate::input::InputServices>>) {
        // App-owned windows' text goes through sysd's checks (ADR 0172).
        self.ime().set_input_services(s.clone());
        if let Some(s) = &s {
            self.watch_editors(s.ime_channel());
        }
        *self.input.lock().unwrap_or_else(|e| e.into_inner()) = s;
    }

    /// Tells the windows of an editor's app that it started: text typed
    /// while their focus moved waits for that ([`Compositor::editor_ready`]).
    fn watch_editors(&self, channel: &crate::ime::Channel) {
        let me = self.ime_apps().me.clone();
        channel.set_editor_handler(Box::new(move |uid| {
            if let (Some(wm), Some(uid)) = (me.upgrade(), uid) {
                wm.editor_started(uid);
            }
        }));
    }

    fn editor_started(&self, uid: u32) {
        let windows: Vec<(WindowId, bool)> = self
            .state()
            .tasks
            .iter()
            .map(|(w, t)| (*w, t.owner == WindowOwner::App))
            .collect();
        let compositor = self
            .compositor
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        for (w, app) in windows {
            if !app {
                // sysd's compositor leaves out a window without the focus.
                if let Some(c) = &compositor {
                    let _ = c.editor_ready(w);
                }
                continue;
            }
            // The lock is released before the message goes out.
            let theirs = self.ime_apps().uids.get(&w) == Some(&uid);
            if theirs {
                self.send(w, ToApp::EditorReady);
            }
        }
    }

    /// Whether windows are in touch mode now, for every open window: one
    /// that opens learns it from the window service.
    pub fn set_touch_mode(&self, on: bool) {
        let windows: Vec<(WindowId, bool)> = self
            .state()
            .tasks
            .iter()
            .map(|(w, t)| (*w, t.owner == WindowOwner::App))
            .collect();
        let compositor = self.running();
        for (w, app) in windows {
            if app {
                self.send(w, ToApp::TouchMode { on });
            } else if let Some(c) = &compositor {
                let _ = c.set_touch_mode(w, on);
            }
        }
    }

    fn input_services(&self) -> Option<Arc<crate::input::InputServices>> {
        self.input.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// What happens when the user closes a task window (the window closes
    /// in any case).
    pub fn set_close_handler(&self, h: CloseHandler) {
        *self.on_close.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(h));
    }

    /// Who hears about task windows' configurations and displays (the
    /// system server, ADR 0088).
    pub fn set_task_handler(&self, h: TaskHandler) {
        *self.on_task.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(h));
    }

    fn task_changed(&self, window: &WindowRun, change: TaskChange) {
        let h = self
            .on_task
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(h) = h {
            h(window, change);
        }
    }

    /// The latest configuration and display of `package`'s task window, the
    /// front one of several.
    pub fn task_state(&self, package: &str) -> Option<(Option<WindowLayout>, Option<TaskDisplay>)> {
        self.window_task_state(self.window_of(package)?)
    }

    /// [`WindowManager::task_state`] of one window.
    pub fn window_task_state(
        &self,
        window: WindowId,
    ) -> Option<(Option<WindowLayout>, Option<TaskDisplay>)> {
        self.state()
            .tasks
            .get(&window)
            .map(|t| (t.layout, t.display))
    }

    /// The activity of a task window as its manifest declares it
    /// (the system server parsed it, ADR 0088): applied to the window
    /// (size compatibility for a non-resizable activity, minimum size),
    /// then the window's configuration afterwards. A window its app owns
    /// answers with its next configuration.
    pub fn set_activity(
        self: &Arc<Self>,
        window: WindowId,
        activity: andruna_compositor::config::ActivitySpec,
    ) -> io::Result<ActivityApplied> {
        if self.brokered(window) {
            // A window not connected yet gets it in its spec.
            self.send(window, ToApp::Activity(to_proto::activity(&activity)));
            return Ok(ActivityApplied::Later);
        }
        let c = self.compositor()?;
        c.set_activity(window, activity)?;
        // Commands run in order: this layout follows the new activity.
        let layout = c.layout(window)?;
        if let (Some(l), Some(t)) = (layout, self.state().tasks.get_mut(&window)) {
            t.layout = Some(l);
        }
        Ok(layout.map_or(ActivityApplied::NoWindow, ActivityApplied::Now))
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The compositor, started on first use.
    pub fn compositor(self: &Arc<Self>) -> io::Result<Arc<Compositor>> {
        let mut g = self.compositor.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = g.as_ref() {
            return Ok(c.clone());
        }
        if let Some(e) = &self.state().failed {
            return Err(io::Error::other(e.clone()));
        }
        let t = Instant::now();
        let (c, events) = Compositor::start().inspect_err(|e| {
            warn!("compositor_failed", error = e);
            self.state().failed = Some(format!("the compositor did not start: {e}"));
        })?;
        info!(
            "compositor_started",
            software = c.software,
            ms = format!("{:.1}", t.elapsed().as_secs_f64() * 1000.0)
        );
        let c = Arc::new(c);
        let me = Arc::downgrade(self);
        std::thread::Builder::new()
            .name("compositor-events".into())
            .spawn(move || event_loop(me, events))?;
        *g = Some(c.clone());
        Ok(c)
    }

    /// The running compositor, if it was started.
    fn running(&self) -> Option<Arc<Compositor>> {
        self.compositor
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// A launcher's starting window for the next task window of
    /// `package` (`None` withdraws an offer the window did not take): that
    /// window replaces it (ADR 0165).
    pub fn offer_starting_window(&self, package: &str, w: Option<StartingWindow>) {
        let mut g = self.starting.lock().unwrap_or_else(|e| e.into_inner());
        match w {
            Some(w) => g.insert(package.to_string(), w),
            None => g.remove(package),
        };
    }

    /// Waits up to `timeout` until `package`'s task window shows: at once
    /// for a window without a starting window, at the app's first frame
    /// for one that replaces a starting window.
    pub fn wait_shown(&self, package: &str, timeout: Duration) -> andruna_ipc::TaskWindowState {
        use andruna_ipc::TaskWindowState;
        let end = Instant::now() + timeout;
        let mut g = self.state();
        loop {
            // The one that opened last: another process of the package can
            // have a window already.
            match g
                .tasks
                .values()
                .filter(|t| t.package == package)
                .max_by_key(|t| t.opened)
            {
                None => return TaskWindowState::Gone,
                Some(t) if t.shown => return TaskWindowState::Shown,
                Some(_) => {}
            }
            let Some(left) = end.checked_duration_since(Instant::now()) else {
                return TaskWindowState::Pending;
            };
            g = self
                .changed
                .wait_timeout(g, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Who owns the next task window: the window settings, else
    /// `ANDRUNA_WINDOW_OWNER`, else the app (ADR 0172).
    pub fn window_owner(&self) -> WindowOwner {
        match self.window_settings() {
            Some(s) => s.window_owner(),
            None => WindowOwner::from_env().unwrap_or_default(),
        }
    }

    /// The chrome's names in the UI language for an app labeled `label`.
    fn chrome_text(label: &str) -> ChromeText {
        let lang = crate::l10n::Lang::current();
        let text = |key: &str| crate::l10n::text(lang, key, &[("app", label)]);
        ChromeText {
            back: text("chrome_back"),
            back_tip: text("chrome_back_tip"),
            location: text("chrome_location"),
            location_tip: text("chrome_location_tip"),
            report: text("chrome_report"),
            report_tip: text("chrome_report_tip"),
            rtl: lang.is_rtl(),
        }
    }

    /// `package`'s joystick (ADR 0228), when the manager turned it on, with
    /// the window menu's item in the UI language.
    fn joystick_for(&self, package: &str, label: &str) -> Option<JoystickConfig> {
        let lang = crate::l10n::Lang::current();
        let menu = crate::l10n::text(lang, "joystick_menu", &[("app", label)]);
        self.window_settings()?.joystick(package, &menu)
    }

    /// Applies the manager's joystick choices to the open windows whose
    /// joystick changed (turned on or off, other keys or radius).
    fn apply_joysticks(&self) {
        let tasks: Vec<(WindowId, String, String, Option<JoystickConfig>)> = self
            .state()
            .tasks
            .iter()
            .map(|(w, t)| (*w, t.package.clone(), t.title.clone(), t.joystick.clone()))
            .collect();
        for (w, package, title, old) in tasks {
            let new = self.joystick_for(&package, &title);
            if new == old {
                continue;
            }
            info!("joystick_setting", package = package, on = new.is_some());
            if let Some(t) = self.state().tasks.get_mut(&w) {
                t.joystick = new.clone();
            }
            self.apply_joystick(w, new);
        }
    }

    /// Shows joystick `j` on `window` (`None`: off), whoever owns it.
    fn apply_joystick(&self, window: WindowId, j: Option<JoystickConfig>) {
        if self.brokered(window) {
            self.send(window, ToApp::Joystick(j.as_ref().map(to_proto::joystick)));
        } else if let Some(c) = self.running() {
            let _ = c.set_joystick(window, j);
        }
    }

    /// The user chose `window`'s stick center (ADR 0228): saved for its
    /// app. The window already uses it.
    fn joystick_anchor(&self, window: WindowId, x: f32, y: f32) {
        let package = {
            let mut g = self.state();
            let Some(t) = g.tasks.get_mut(&window) else {
                return;
            };
            match t.joystick.as_mut() {
                Some(j) => j.anchor = (x, y),
                // Off meanwhile: nothing to keep.
                None => return,
            }
            t.package.clone()
        };
        if let Some(s) = self.slots().get_mut(&window)
            && let Some(j) = s.joystick.as_mut()
        {
            j.anchor_x = x;
            j.anchor_y = y;
        }
        let Some(settings) = self.window_settings() else {
            return;
        };
        match settings.save_joystick_anchor(&package, x, y) {
            Ok(()) => info!("joystick_anchor_saved", package = package),
            Err(e) => warn!("joystick_anchor_not_saved", package = package, error = e),
        }
    }

    /// Opens a task window with its splash and window channel; with
    /// `window_owner=app`, keeps the task and its spec for the app's own
    /// window instead ([`broker`]).
    pub fn open_task(self: &Arc<Self>, spec: &TaskSpec) -> io::Result<OpenedTask> {
        self.watch_windows();
        if spec.further.is_some() && self.window_owner() != WindowOwner::App {
            return Err(io::Error::other(
                "only an app that owns its windows has several",
            ));
        }
        if self.window_owner() == WindowOwner::App {
            return self.open_app_task(spec);
        }
        let c = self.compositor()?;
        let t = Instant::now();
        let splash = Splash::load(
            spec.splash_icon.as_deref().or(spec.icon.as_deref()),
            spec.splash_light,
            spec.splash_dark,
        );
        let starting = self
            .starting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&spec.package);
        let slot = self.slot_for(spec);
        let opening = self.opening(&spec.package, slot);
        // The theme's color until the app reports its own (ADR 0166).
        let app_color = if andruna_compositor::sys::win::apps_use_dark_theme() {
            spec.caption_dark
        } else {
            spec.caption_light
        };
        let label = if spec.title.is_empty() {
            spec.package.as_str()
        } else {
            spec.title.as_str()
        };
        let joystick = self.joystick_for(&spec.package, label);
        let window = c.create_window(WindowSpec {
            title: spec.title.clone(),
            // Always on: the manager has no setting for the window chrome
            // (ADR 0145).
            bottom_bar: true,
            chrome_text: Self::chrome_text(label),
            splash: Some(splash),
            starting_window: starting,
            client_size: spec.client_size,
            size_preset: opening.preset,
            placement: opening.placement,
            app_user_model_id: Some(andruna_pkg::desktop::app_user_model_id(&spec.package)),
            icon: spec.icon.clone(),
            caption_color: self.shown_color(app_color),
            joystick: joystick.clone(),
            swipe_back: self.swipe_back(),
            ..Default::default()
        })?;
        let (comp_end, app_end) =
            InputChannel::pair(DEFAULT_CAPACITY).map_err(|e| io::Error::other(e.to_string()))?;
        if let Err(e) = c.attach_input(window, InputPublisher::new(comp_end)) {
            let _ = c.close(window);
            return Err(e);
        }
        let layout = c.layout(window).ok().flatten();
        self.state().tasks.insert(
            window,
            Task {
                package: spec.package.clone(),
                process: spec.key(),
                number: spec.number(),
                slot,
                title: label.to_string(),
                pid: None,
                closing: false,
                given_up: false,
                surface: None,
                layout,
                display: None,
                opened: t,
                used: t,
                first_frame: None,
                children: Vec::new(),
                shown: starting.is_none(),
                app_color,
                owner: WindowOwner::Sysd,
                joystick: joystick.clone(),
            },
        );
        info!(
            "task_window_opened",
            package = spec.package,
            activity = spec.activity.as_deref().unwrap_or("-"),
            window = window.0,
            size = if starting.is_some() {
                "starting_window"
            } else if opening.placement.is_some() && spec.client_size.is_none() {
                "saved"
            } else {
                opening.preset.name()
            },
            ms = format!("{:.1}", t.elapsed().as_secs_f64() * 1000.0)
        );
        Ok(OpenedTask {
            window,
            app_end: Some(app_end),
            app_pipes: None,
            number: spec.number(),
            wm: Arc::downgrade(self),
        })
    }

    /// The app process `pid` (`process`: a handle with
    /// `PROCESS_DUP_HANDLE`) draws the task: its main surface is added over
    /// the content and handed to it.
    pub fn attach_app(
        self: &Arc<Self>,
        window: WindowId,
        pid: u32,
        process: BorrowedHandle<'_>,
    ) -> io::Result<SurfaceId> {
        if self.brokered(window) {
            return self.attach_app_process(window, pid);
        }
        let c = self.compositor()?;
        let layout = match self.state().tasks.get(&window) {
            None => return Err(io::Error::other("no such task window")),
            Some(t) => t.layout,
        };
        let layout = match layout {
            Some(l) => l,
            None => c
                .layout(window)?
                .ok_or_else(|| io::Error::other("the window has no layout"))?,
        };
        let sid = c.add_app_surface(
            window,
            0,
            content_rect(&layout),
            process.as_raw_handle() as usize,
            false,
        )?;
        if let Some(t) = self.state().tasks.get_mut(&window) {
            t.pid = Some(pid);
            t.surface = Some(sid);
            t.layout = Some(layout);
        }
        Ok(sid)
    }

    /// Creates the window's `InputChannel` (ADR 0053) and returns the
    /// app's end, for the window session to hand to the app (the
    /// framework's `addToDisplay` reply). From then on keys, motion and
    /// focus go there as `InputMessage`s, and IME text goes to the input
    /// services instead of the window channel. For a window the app owns,
    /// the app creates the channel and sysd takes its end ([`app_input`]).
    /// It gets the focus and the keys when [`Self::focus_input_channel`]
    /// names its `token`.
    pub fn input_channel(
        self: &Arc<Self>,
        window: WindowId,
        token: u64,
    ) -> io::Result<andruna_seqpacket::SeqPacket> {
        if !self.state().tasks.contains_key(&window) {
            return Err(io::Error::other("no such task window"));
        }
        if self.brokered(window) {
            return self.app_input_channel(window, token);
        }
        self.compositor()?.create_input_channel(window, Some(token))
    }

    /// Which channel from [`WindowManager::input_channel`] has the window's
    /// focus and gets its keys; `None`: keys wait for the next one.
    pub fn focus_input_channel(
        self: &Arc<Self>,
        window: WindowId,
        token: Option<u64>,
    ) -> io::Result<()> {
        if self.brokered(window) {
            return self.app_focus_input_channel(window, token);
        }
        self.compositor()?.focus_input_channel(window, token)
    }

    /// An InputChannel for another window of the task window's app (ADR
    /// 0108): its id and the app's end.
    pub fn child_input(
        self: &Arc<Self>,
        window: WindowId,
    ) -> io::Result<(u64, andruna_seqpacket::SeqPacket)> {
        if !self.state().tasks.contains_key(&window) {
            return Err(io::Error::other("no such task window"));
        }
        if self.brokered(window) {
            return self.app_child_input(window);
        }
        self.compositor()?.create_child_input(window)
    }

    /// Places a channel from [`WindowManager::child_input`]: its window's
    /// frame relative to the task window, the surface it draws into (a
    /// child surface of the window, or none) and its flags.
    pub fn bind_child_input(
        self: &Arc<Self>,
        window: WindowId,
        id: u64,
        surface: SurfaceId,
        rect: andruna_compositor::geom::Rect,
        flags: andruna_compositor::child_input::ChildFlags,
    ) -> io::Result<()> {
        if self.brokered(window) {
            return self.app_bind_child_input(window, id, surface, rect, flags);
        }
        let surface = self.is_child(window, surface).then_some(surface);
        self.compositor()?
            .bind_child_input(window, id, surface, rect, flags)
    }

    /// Removes a channel from [`WindowManager::child_input`].
    pub fn remove_child_input(self: &Arc<Self>, window: WindowId, id: u64) -> io::Result<()> {
        if self.brokered(window) {
            return self.app_remove_child_input(window, id);
        }
        self.compositor()?.remove_child_input(window, id)
    }

    /// A further window is hidden: its channel takes no input until it is
    /// placed again.
    pub fn unplace_child_input(self: &Arc<Self>, window: WindowId, id: u64) -> io::Result<()> {
        if self.brokered(window) {
            return self.app_unplace_child_input(window, id);
        }
        self.compositor()?.unplace_child_input(window, id)
    }

    /// Adds a surface for another window of the task window's app (a
    /// dialog, a popup; ADR 0108) at z order `z` (above the main surface's
    /// 0) and `rect` relative to the task window's frame, and hands it to
    /// the app's process on the window channel, as the main surface.
    pub fn add_child_surface(
        self: &Arc<Self>,
        window: WindowId,
        z: i32,
        rect: andruna_compositor::geom::Rect,
        translucent: bool,
        process: BorrowedHandle<'_>,
    ) -> io::Result<SurfaceId> {
        if z <= 0 {
            return Err(io::Error::other(
                "a child surface is above the main surface",
            ));
        }
        if !self.state().tasks.contains_key(&window) {
            return Err(io::Error::other("no such task window"));
        }
        // The app's own window: its compositor adds the surface.
        if self.brokered(window) {
            return self.app_add_surface(window, z, rect, translucent);
        }
        let c = self.compositor()?;
        let sid = c.add_app_surface(
            window,
            z,
            rect,
            process.as_raw_handle() as usize,
            translucent,
        )?;
        match self.state().tasks.get_mut(&window) {
            Some(t) => t.children.push(sid),
            None => {
                let _ = c.remove_surface(window, sid);
                return Err(io::Error::other("the task window closed"));
            }
        }
        Ok(sid)
    }

    fn is_child(&self, window: WindowId, sid: SurfaceId) -> bool {
        self.state()
            .tasks
            .get(&window)
            .is_some_and(|t| t.children.contains(&sid))
    }

    /// Moves and resizes a surface added with
    /// [`WindowManager::add_child_surface`].
    pub fn layout_child_surface(
        self: &Arc<Self>,
        window: WindowId,
        sid: SurfaceId,
        rect: andruna_compositor::geom::Rect,
    ) -> io::Result<()> {
        if !self.is_child(window, sid) {
            return Err(io::Error::other("not a child surface of the window"));
        }
        if self.brokered(window) {
            return self.app_layout_surface(window, sid, rect);
        }
        let c = self.compositor()?;
        c.move_surface(window, sid, rect.left, rect.top)?;
        c.resize_surface(
            window,
            sid,
            rect.width().max(1) as u32,
            rect.height().max(1) as u32,
        )?;
        // The app hears of the size before it is asked to draw in it.
        c.flush()
    }

    /// Sets the dim behind a surface added with
    /// [`WindowManager::add_child_surface`] (`FLAG_DIM_BEHIND`; 0: none).
    pub fn dim_child_surface(
        self: &Arc<Self>,
        window: WindowId,
        sid: SurfaceId,
        amount: f32,
    ) -> io::Result<()> {
        if !self.is_child(window, sid) {
            return Err(io::Error::other("not a child surface of the window"));
        }
        if self.brokered(window) {
            return self.app_dim_surface(window, sid, amount);
        }
        self.compositor()?.set_surface_dim(window, sid, amount)
    }

    /// Removes a surface added with [`WindowManager::add_child_surface`].
    pub fn remove_child_surface(
        self: &Arc<Self>,
        window: WindowId,
        sid: SurfaceId,
    ) -> io::Result<()> {
        let removed = match self.state().tasks.get_mut(&window) {
            Some(t) => {
                let before = t.children.len();
                t.children.retain(|c| *c != sid);
                t.children.len() != before
            }
            None => false,
        };
        if !removed {
            return Err(io::Error::other("not a child surface of the window"));
        }
        if self.brokered(window) {
            return self.app_remove_surface(window, sid);
        }
        self.compositor()?.remove_surface(window, sid)
    }

    /// The open task windows, oldest first (the background driver's
    /// `list`).
    pub fn tasks(&self) -> Vec<TaskInfo> {
        let mut v: Vec<(Instant, TaskInfo)> = self
            .state()
            .tasks
            .iter()
            .map(|(w, t)| {
                let size = t.layout.map(|l| {
                    let b = l.config.window.bounds;
                    (b.width(), b.height())
                });
                (
                    t.opened,
                    TaskInfo {
                        window: *w,
                        package: t.package.clone(),
                        title: t.title.clone(),
                        pid: t.pid,
                        size,
                        drawn: t.first_frame.is_some(),
                        native: None,
                    },
                )
            })
            .collect();
        v.sort_by_key(|(at, _)| *at);
        v.into_iter()
            .map(|(_, mut t)| {
                t.native = self.native_window(t.window);
                t
            })
            .collect()
    }

    /// The task windows a drag from Windows can go to (ADR 0241), with
    /// where the app's content is in them.
    pub fn drop_targets(&self) -> Vec<crate::drag::win::Target> {
        self.tasks()
            .into_iter()
            .filter_map(|t| {
                let layout = self.state().tasks.get(&t.window)?.layout?;
                let c = layout.content;
                (layout.scale > 0.0).then_some(crate::drag::win::Target {
                    window: self.key_of(t.window)?,
                    hwnd: t.native?,
                    content: [c.left, c.top, c.right, c.bottom],
                    scale: layout.scale,
                })
            })
            .collect()
    }

    /// Input for the task's app straight into its window's input path,
    /// without Windows' input stack: no foreground change, no activation,
    /// no cursor move (ADR 0164, [`andruna_compositor::drive`]).
    pub fn drive(
        &self,
        window: WindowId,
        g: &andruna_compositor::drive::Gesture,
    ) -> io::Result<()> {
        if !matches!(g, andruna_compositor::drive::Gesture::Focus(false)) {
            let run = self.state().tasks.get(&window).map(Task::run);
            if let Some(run) = run {
                self.task_changed(&run, TaskChange::Input);
            }
        }
        if self.brokered(window) {
            return self.app_drive(window, g);
        }
        let c = self
            .running()
            .ok_or_else(|| io::Error::other("no compositor"))?;
        andruna_compositor::drive::perform(&c, window, g)
    }

    /// Waits until the window's input is all handled and its picture
    /// stays the same for `quiet` (two screenshots that far apart are
    /// equal). False when `timeout` passed first.
    pub fn wait_idle(
        &self,
        window: WindowId,
        quiet: Duration,
        timeout: Duration,
    ) -> io::Result<bool> {
        if self.brokered(window) {
            return self.app_wait_idle(window, quiet, timeout);
        }
        let c = self
            .running()
            .ok_or_else(|| io::Error::other("no compositor"))?;
        let end = Instant::now() + timeout;
        let mut last: Option<Image> = None;
        loop {
            let idle = c.input_idle(window)?;
            let shot = c.screenshot(window)?;
            let same = last.as_ref().is_some_and(|l| {
                (l.width, l.height) == (shot.width, shot.height) && l.bgra == shot.bgra
            });
            if idle && same {
                return Ok(true);
            }
            last = Some(shot);
            if Instant::now() + quiet > end {
                return Ok(false);
            }
            std::thread::sleep(quiet);
        }
    }

    /// The task window of `package`: of several, the one the user is in,
    /// else the one that opened last. One that is about to close only when
    /// there is no other.
    pub fn window_of(&self, package: &str) -> Option<WindowId> {
        let mut all = self.windows_of(package);
        {
            let g = self.state();
            let stays = |w: &WindowId| g.tasks.get(w).is_some_and(|t| !t.closing && !t.given_up);
            if all.iter().any(stays) {
                all.retain(stays);
            }
        }
        if all.len() < 2 {
            return all.first().copied();
        }
        let front = crate::sys::foreground_root_owner();
        let focused = all
            .iter()
            .find(|w| front.is_some() && self.native_window(**w) == front);
        // A dialog or another program is in front: the one the user was in.
        let g = self.state();
        let last = || all.iter().max_by_key(|w| g.tasks.get(w).map(|t| t.used));
        focused.or_else(last).copied()
    }

    /// The package's task windows, the one that opened last first.
    pub fn windows_of(&self, package: &str) -> Vec<WindowId> {
        let mut all: Vec<(Instant, WindowId)> = self
            .state()
            .tasks
            .iter()
            .filter(|(_, t)| t.package == package)
            .map(|(w, t)| (t.opened, *w))
            .collect();
        all.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
        all.into_iter().map(|(_, w)| w).collect()
    }

    /// The task windows of the package's process `pid`. One that is open for
    /// a process still starting belongs to none yet.
    pub fn windows_of_process(&self, package: &str, pid: u32) -> Vec<WindowId> {
        self.state()
            .tasks
            .iter()
            .filter(|(_, t)| t.package == package && t.pid == Some(pid))
            .map(|(w, _)| *w)
            .collect()
    }

    /// The process a task window is for.
    pub fn process_of(&self, window: WindowId) -> Option<ProcessKey> {
        self.state().tasks.get(&window).map(|t| t.process.clone())
    }

    /// Which window of which process it is.
    pub fn key_of(&self, window: WindowId) -> Option<WindowKey> {
        self.state().tasks.get(&window).map(Task::window)
    }

    /// Brings the package's window forward: `None` when it has none.
    pub fn focus_package(&self, package: &str) -> Option<bool> {
        self.focus_window(self.window_of(package)?)
    }

    /// Brings a task window forward.
    pub fn focus_window(&self, w: WindowId) -> Option<bool> {
        if self.brokered(w) {
            // sysd holds the foreground right from the launcher's request:
            // it passes it on to the app before asking it to come forward
            // (S9 part C, "Window focus and bring forward").
            if let Some(pid) = self.state().broker.pid(w) {
                crate::sys::allow_foreground(pid);
            }
            // While the app's window waits to replace sysd's splash, the
            // splash comes forward (ADR 0172, [`starting`]).
            self.focus_splash(w);
            let sent = self.send(w, ToApp::Focus);
            self.keep_above_manager(w);
            return Some(sent);
        }
        let c = self.running()?;
        let focused = c.focus(w).unwrap_or(false);
        self.keep_above_manager(w);
        Some(focused)
    }

    /// Whether process `pid` of `package` has a task window, and since when
    /// it shows something of the app (its first frame).
    pub fn shown_since(&self, package: &str, pid: u32) -> Option<Option<Instant>> {
        let g = self.state();
        let mut mine = g
            .tasks
            .values()
            .filter(|t| t.package == package && t.pid == Some(pid))
            .map(|t| t.first_frame)
            .peekable();
        mine.peek()?;
        Some(mine.flatten().min())
    }

    /// Minimizes the package's window (its task moved to the back), without
    /// waiting for it: the handle is checked as for every other use, and
    /// the window's own thread does it. False when it has none.
    pub fn minimize_package(&self, package: &str) -> bool {
        self.window_of(package)
            .is_some_and(|w| self.minimize_window(w))
    }

    /// [`WindowManager::minimize_package`] of one window.
    pub fn minimize_window(&self, window: WindowId) -> bool {
        self.native_window(window)
            .is_some_and(crate::sys::minimize_window)
    }

    /// Closes the package's windows (its app ended, or its last activity
    /// finished and the process goes on); `pid` limits it to the
    /// windows of that process.
    pub fn close_package(&self, package: &str, pid: Option<u32>) {
        let ws = match pid {
            Some(pid) => self.windows_of_process(package, pid),
            None => self.windows_of(package),
        };
        for w in ws {
            self.close(w);
        }
    }

    /// Closes the task windows that are open for the process `key` while it
    /// starts, and no other one of the package.
    pub fn close_starting(&self, key: &ProcessKey) {
        let mine: Vec<WindowId> = self
            .state()
            .tasks
            .iter()
            .filter(|(_, t)| t.process == *key && t.pid.is_none())
            .map(|(w, _)| *w)
            .collect();
        for w in mine {
            self.close(w);
        }
    }

    /// Closes a task window. An app-owned one is asked to close and is
    /// gone for sysd at once (its window ends with the process).
    pub fn close(&self, window: WindowId) {
        if self.brokered(window) {
            self.send(window, ToApp::Close);
            let effects = self.state().broker.remove(window, Instant::now());
            if let Some(effects) = effects {
                self.apply_effects(window, effects);
            }
            return;
        }
        if let Some(c) = self.running() {
            let _ = c.close(window);
        }
    }

    /// The Windows window handle of a task window.
    /// Shows a text toast of `package` (ADR 0096): the bubble at the bottom
    /// center of its window, or of the monitor it last used when it has no
    /// visible window. One toast shows at a time; they queue.
    pub fn show_toast(self: &Arc<Self>, package: &str, text: String, duration: Duration) {
        let mut g = self.toasts.lock().unwrap_or_else(|e| e.into_inner());
        if g.is_none() {
            let me = Arc::downgrade(self);
            let anchor = Box::new(move |package: &str| {
                me.upgrade()
                    .map(|wm| wm.toast_anchor(package))
                    .unwrap_or_else(primary_anchor)
            });
            match ToastPresenter::start(anchor) {
                Ok(p) => *g = Some(p),
                Err(e) => {
                    warn!("toast_failed", package = package, error = e);
                    return;
                }
            }
        }
        if let Some(p) = g.as_ref() {
            p.show(Toast {
                package: package.to_string(),
                text,
                duration,
            });
        }
    }

    /// Takes the toasts of `package` away before their time.
    pub fn cancel_toast(&self, package: &str) {
        let g = self.toasts.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = g.as_ref() {
            p.remove_package(package);
        }
    }

    /// Where a toast of `package` goes now.
    fn toast_anchor(&self, package: &str) -> Anchor {
        let hwnd = self.window_of(package).and_then(|w| self.native_window(w));
        let mut last = self
            .toast_monitors
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(h) = hwnd {
            // Remembered for when the window is gone or minimized.
            last.insert(package.to_string(), monitor_anchor_of(h));
            if let Some(a) = window_anchor(h) {
                return a;
            }
        }
        last.get(package).copied().unwrap_or_else(primary_anchor)
    }

    pub fn native_window(&self, window: WindowId) -> Option<isize> {
        if self.brokered(window) {
            // Checked again: still a window of the app's process.
            return self.state().broker.hwnd(window, &Win32);
        }
        self.running()?.native_window(window).ok().flatten()
    }

    /// The package whose task window is the Windows window `hwnd`.
    pub fn package_of_native(&self, hwnd: isize) -> Option<String> {
        let app = self.state().broker.window_of_hwnd(hwnd);
        if let Some(w) = app
            && self.native_window(w) == Some(hwnd)
        {
            return self.state().tasks.get(&w).map(|t| t.package.clone());
        }
        let tasks: Vec<(WindowId, String)> = self
            .state()
            .tasks
            .iter()
            .map(|(w, t)| (*w, t.package.clone()))
            .collect();
        tasks
            .into_iter()
            .find(|(w, _)| self.native_window(*w) == Some(hwnd))
            .map(|(_, p)| p)
    }

    /// The window as displayed.
    pub fn screenshot(&self, window: WindowId) -> io::Result<Image> {
        if self.brokered(window) {
            return self.app_screenshot(window);
        }
        self.running()
            .ok_or_else(|| io::Error::other("no compositor"))?
            .screenshot(window)
    }

    /// Waits up to `timeout` for the task's first frame; returns when the
    /// compositor applied it.
    pub fn first_frame(&self, window: WindowId, timeout: Duration) -> Option<Instant> {
        let end = Instant::now() + timeout;
        let mut g = self.state();
        loop {
            match g.tasks.get(&window) {
                None => return None,
                Some(t) if t.first_frame.is_some() => return t.first_frame,
                Some(_) => {}
            }
            let left = end.checked_duration_since(Instant::now())?;
            g = self
                .changed
                .wait_timeout(g, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Waits up to `timeout` until the window is gone; true when it is.
    pub fn wait_closed(&self, window: WindowId, timeout: Duration) -> bool {
        let end = Instant::now() + timeout;
        let mut g = self.state();
        loop {
            if !g.tasks.contains_key(&window) {
                return true;
            }
            let Some(left) = end.checked_duration_since(Instant::now()) else {
                return false;
            };
            g = self
                .changed
                .wait_timeout(g, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Number of open task windows.
    pub fn count(&self) -> usize {
        self.state().tasks.len()
    }

    /// Closes every window and stops the compositor thread.
    pub fn shutdown(&self) {
        let c = self
            .compositor
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        drop(c);
        if !self.placements.flush(PLACEMENTS_WAIT) {
            warn!("window_placements_not_written");
        }
    }

    fn handle(&self, e: Event) {
        match e {
            Event::Configuration {
                window,
                layout,
                changes,
            } => {
                let (surface, run) = {
                    let mut g = self.state();
                    let Some(t) = g.tasks.get_mut(&window) else {
                        return;
                    };
                    t.layout = Some(layout);
                    (t.surface, t.run())
                };
                if let (Some(sid), true, Some(c)) = (surface, changes != 0, self.running()) {
                    let r = content_rect(&layout);
                    let _ = c.resize_surface(window, sid, r.width() as u32, r.height() as u32);
                }
                // The task's configuration first: the window service's
                // IWindow.resized for the new frame carries it (ADR 0088).
                self.task_changed(&run, TaskChange::Configuration { layout, changes });
                if changes == 0 {
                    self.look_at_windows();
                }
                if let Some(sid) = surface.filter(|_| run.pid != 0) {
                    self.notify(WindowNotice::Layout {
                        run,
                        surface: sid,
                        layout,
                    });
                }
            }
            Event::Display {
                window,
                dpi,
                size,
                refresh_period_ns,
                ..
            } => {
                let d = TaskDisplay {
                    width: size.width.max(1) as u32,
                    height: size.height.max(1) as u32,
                    dpi,
                    refresh_hz: refresh_period_ns
                        .filter(|p| *p > 0)
                        .map_or(60.0, |p| (1e9 / p as f64) as f32),
                };
                let run = {
                    let mut g = self.state();
                    let Some(t) = g.tasks.get_mut(&window) else {
                        return;
                    };
                    t.display = Some(d);
                    t.run()
                };
                info!(
                    "task_display",
                    package = run.package(),
                    width = d.width,
                    height = d.height,
                    dpi = d.dpi,
                    hz = format!("{:.2}", d.refresh_hz)
                );
                self.task_changed(&run, TaskChange::Display(d));
            }
            Event::SurfacePresented {
                window,
                width,
                height,
                ..
            } => {
                let mut g = self.state();
                if let Some(t) = g.tasks.get_mut(&window)
                    && t.first_frame.is_none()
                {
                    let now = Instant::now();
                    t.first_frame = Some(now);
                    info!(
                        "first_frame",
                        package = t.package,
                        pid = t.pid.unwrap_or(0),
                        width = width,
                        height = height,
                        ms = format!("{:.1}", (now - t.opened).as_secs_f64() * 1000.0)
                    );
                    self.changed.notify_all();
                }
            }
            Event::Placement { window, placement } => {
                let of = self
                    .state()
                    .tasks
                    .get(&window)
                    .map(|t| (t.package.clone(), t.slot));
                if let (Some((package, slot)), Some(s)) = (of, self.window_settings()) {
                    self.placements.save(s, &package, slot, placement);
                }
            }
            Event::JoystickAnchor { window, x, y } => self.joystick_anchor(window, x, y),
            Event::Drag { window, motion } => {
                self.app_dragged(window, app_drag::step_of(motion));
            }
            Event::TouchKeyboard {
                window,
                asked,
                cover,
            } => self.keyboard_changed(window, asked, cover),
            Event::LocationIndicator { window } => {
                let task = self
                    .state()
                    .tasks
                    .get(&window)
                    .map(|t| (t.package.clone(), t.title.clone()));
                if let Some((package, title)) = task {
                    info!("location_choice_requested", package = package);
                    let h = self
                        .on_location_choice
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    if let Some(h) = h {
                        let _ = std::thread::Builder::new()
                            .name("location-choice".into())
                            .spawn(move || h(&package, &title));
                    }
                }
            }
            Event::ReportProblem { window } => self.report_problem(window, false),
            Event::CloseRequested { window } => {
                if self.splash_close_requested(window) {
                    return;
                }
                let task = self.state().tasks.get(&window).map(Task::run);
                if let Some(run) = task {
                    info!(
                        "task_window_close_requested",
                        package = run.package(),
                        window = window.0
                    );
                    let h = self
                        .on_close
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    if let Some(h) = h {
                        // The handler may wait for the app to end.
                        let _ = std::thread::Builder::new()
                            .name("task-close".into())
                            .spawn(move || h(&run));
                        return;
                    }
                }
                self.close(window);
            }
            Event::ImeCommit { window, id, text } => {
                // Committed text: the compositor holds the key events typed
                // after it until the editor took it (andruna_inputd's
                // acknowledgement), so both arrive in the typed order.
                let comp = self
                    .compositor
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                let release = move |id: u32| {
                    if let Some(c) = &comp {
                        let _ = c.ime_committed(id);
                    }
                };
                let known = self.state().tasks.contains_key(&window);
                match self.input_services() {
                    Some(s) if known => {
                        s.set_commit_handler(Box::new(release));
                        if let Err(e) = s.send_commit(id, text) {
                            warn!("ime_text_lost", window = window.0, error = e);
                        }
                    }
                    _ => {
                        if known {
                            warn!(
                                "ime_text_lost",
                                window = window.0,
                                error = "no input services"
                            );
                        }
                        release(id);
                    }
                }
            }
            Event::Input {
                window,
                event: andruna_compositor::input::InputEvent::Ime(ime),
                ..
            } => {
                if !self.state().tasks.contains_key(&window) {
                    return;
                }
                match self.input_services() {
                    Some(s) => {
                        if let Err(e) = s.send_ime(ime) {
                            warn!("ime_text_lost", window = window.0, error = e);
                        }
                    }
                    None => warn!(
                        "ime_text_lost",
                        window = window.0,
                        error = "no input services"
                    ),
                }
            }
            Event::KeyboardLayout { layout, kcm } => {
                if let Some(s) = self.input_services()
                    && s.set_layout(&kcm)
                {
                    info!("keyboard_layout", layout = format!("{layout:#x}"));
                }
            }
            Event::Shown { window } => {
                let mut g = self.state();
                if let Some(t) = g.tasks.get_mut(&window) {
                    t.shown = true;
                    info!(
                        "task_window_shown",
                        package = t.package,
                        window = window.0,
                        ms = format!("{:.1}", t.opened.elapsed().as_secs_f64() * 1000.0)
                    );
                }
                drop(g);
                self.keep_above_manager(window);
                self.changed.notify_all();
            }
            Event::Destroyed { window } => {
                self.drag_window_gone(window);
                self.keyboards.forget(window);
                let gone = self.state().tasks.remove(&window);
                if let Some(t) = gone {
                    info!("task_window_closed", package = t.package, window = window.0);
                    if t.pid.is_some() && t.surface.is_some() {
                        self.notify(WindowNotice::Closed { run: t.run() });
                    }
                }
                self.changed.notify_all();
            }
            _ => {}
        }
    }
}

/// Windows the app process owns (ADR 0172): see [`broker`].
impl WindowManager {
    /// Whether the app process owns `window`.
    fn brokered(&self, window: WindowId) -> bool {
        self.state()
            .tasks
            .get(&window)
            .is_some_and(|t| t.owner == WindowOwner::App)
    }

    fn slots(&self) -> std::sync::MutexGuard<'_, HashMap<WindowId, AppSlot>> {
        self.apps.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Sends `m` to an app-owned window; title, color and settings also
    /// update the spec a later connection gets. False when it was not
    /// sent (not connected, refused by the session, or the link failed).
    fn send(&self, window: WindowId, m: ToApp) -> bool {
        let link = {
            let mut g = self.slots();
            let Some(s) = g.get_mut(&window) else {
                return false;
            };
            match &m {
                ToApp::SetTitle(t) => s.spec.title = t.clone(),
                ToApp::SetCaptionColor(c) => s.spec.caption_color = *c,
                ToApp::Settings(x) => s.spec.settings = *x,
                ToApp::Activity(a) => s.spec.activity = *a,
                ToApp::Joystick(j) => s.joystick = j.clone(),
                ToApp::SetIcon(ico) => s.icon = Some(ico.clone()),
                _ => {}
            }
            s.link.clone()
        };
        let Some(link) = link else {
            return false;
        };
        if !self.state().broker.sent(window, &m) {
            return false;
        }
        match link.send(&m) {
            Ok(()) => true,
            Err(e) => {
                warn!("app_window_send_failed", window = window.0, error = e);
                false
            }
        }
    }

    /// `open_task` for a window the app process owns: no window, a task,
    /// its spec and the window channel.
    fn open_app_task(self: &Arc<Self>, spec: &TaskSpec) -> io::Result<OpenedTask> {
        let t = Instant::now();
        let starting = self
            .starting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&spec.package);
        let slot = self.slot_for(spec);
        let opening = self.opening(&spec.package, slot);
        let app_color = if andruna_compositor::sys::win::apps_use_dark_theme() {
            spec.caption_dark
        } else {
            spec.caption_light
        };
        let label = if spec.title.is_empty() {
            spec.package.as_str()
        } else {
            spec.title.as_str()
        };
        // The container cannot read sysd's copy of the icon: its bytes go
        // in the spec, when not too large.
        let icon = spec
            .icon
            .as_deref()
            .and_then(|p| std::fs::read(p).ok())
            .filter(|b| b.len() <= proto::MAX_ICON_BYTES)
            .unwrap_or_default();
        let joystick = self.joystick_for(&spec.package, label);
        let mut wire = proto::Spec {
            title: spec.title.clone(),
            activity: to_proto::activity(&Default::default()),
            caption_color: self.shown_color(app_color),
            splash: Some(proto::Splash {
                light: to_proto::splash_colors(spec.splash_light),
                dark: to_proto::splash_colors(spec.splash_dark),
            }),
            client_size: spec.client_size.map(|s| (s.width, s.height)),
            size_preset: to_proto::size_preset(opening.preset),
            placement: opening.placement.map(to_proto::placement),
            no_activate: false,
            app_user_model_id: andruna_pkg::desktop::app_user_model_id(&spec.package),
            icon,
            starting_window: starting.map(to_proto::starting_window),
            // Always on, as for sysd's windows (ADR 0145).
            bottom_bar: true,
            chrome_text: to_proto::chrome_text(&Self::chrome_text(label)),
            settings: self.app_settings(),
        };
        // The window channel: two pipes, frames of the window protocol
        // (ADR 0172).
        let (app_reads, to_app) = io::pipe()?;
        let (from_app, app_writes) = io::pipe()?;
        // Without a launcher's starting window, sysd's splash shows until
        // the app's window replaces it ([`starting`]).
        let splash = if starting.is_none() {
            self.open_splash(spec, opening, app_color, label)
        } else {
            None
        };
        if let Some((_, sw)) = splash {
            wire.starting_window = Some(to_proto::starting_window(sw));
        }
        let window = {
            let mut g = self.state();
            if let Some((pid, number)) = spec.further {
                let window = WindowKey {
                    key: spec.key(),
                    number,
                };
                if g.reserved.remove(&window_run(window, Some(pid))).is_none() {
                    drop(g);
                    if let Some((s, _)) = splash
                        && let Some(c) = self.running()
                    {
                        let _ = c.close(s);
                    }
                    return Err(io::Error::other("nothing waits for the window any more"));
                }
            }
            let window = g.broker.open(t);
            g.tasks.insert(
                window,
                Task {
                    package: spec.package.clone(),
                    process: spec.key(),
                    number: spec.number(),
                    slot,
                    title: label.to_string(),
                    // A further window is its running process's from the
                    // start: what is asked for it finds it.
                    pid: spec.further.map(|(pid, _)| pid),
                    closing: false,
                    given_up: false,
                    surface: None,
                    layout: None,
                    display: None,
                    opened: t,
                    used: t,
                    first_frame: None,
                    children: Vec::new(),
                    shown: starting.is_none() && splash.is_none(),
                    app_color,
                    owner: WindowOwner::App,
                    joystick: joystick.clone(),
                },
            );
            window
        };
        if let Some((s, _)) = splash {
            self.keep_splash(window, s);
        }
        self.slots().insert(
            window,
            AppSlot {
                pipes: Some((to_app, from_app)),
                link: None,
                spec: wire,
                location: spec
                    .further
                    .and_then(|_| self.location_now(&spec.package))
                    .map(to_proto::location_use),
                joystick: joystick.as_ref().map(to_proto::joystick),
                icon: None,
            },
        );
        self.start_broker_thread();
        info!(
            "task_window_opened",
            package = spec.package,
            activity = spec.activity.as_deref().unwrap_or("-"),
            window = window.0,
            owner = "app",
            size = if starting.is_some() {
                "starting_window"
            } else if opening.placement.is_some() && spec.client_size.is_none() {
                "saved"
            } else {
                opening.preset.name()
            }
        );
        Ok(OpenedTask {
            window,
            app_end: None,
            app_pipes: Some((app_reads, app_writes)),
            number: spec.number(),
            wm: Arc::downgrade(self),
        })
    }

    /// `attach_app` for an app-owned window: the process is known, so the
    /// window it reported can be checked.
    fn attach_app_process(&self, window: WindowId, pid: u32) -> io::Result<SurfaceId> {
        let o = self.state().broker.attach(window, pid, &Win32);
        if let Some(r) = &o.refused {
            warn!(
                "app_window_refused",
                window = window.0,
                pid = pid,
                error = r
            );
        }
        {
            let mut g = self.state();
            let Some(t) = g.tasks.get_mut(&window) else {
                return Err(io::Error::other("no such task window"));
            };
            t.pid = Some(pid);
            t.surface = Some(APP_MAIN_SURFACE);
        }
        self.apply_effects(window, o.effects);
        // A window reported before the process was known is checked now.
        self.ime_open(window);
        // The supervisor announces the window when its layout is known
        // ([`WindowManager::surface_of`]); otherwise the app's first
        // configuration does.
        Ok(APP_MAIN_SURFACE)
    }

    /// The app process `pid` of `window` was created
    /// ([`OpenedTask::app_started`]): the process is known to the broker,
    /// and a thread sends the spec and serves the window channel until it
    /// ends or the app breaks the protocol.
    fn serve_app(self: &Arc<Self>, window: WindowId, pid: u32) {
        if let Err(e) = self.attach_app_process(window, pid) {
            warn!("app_window_failed", window = window.0, error = e);
            return;
        }
        let Some((to_app, from_app)) = self.slots().get_mut(&window).and_then(|s| s.pipes.take())
        else {
            return;
        };
        // Before the spec: the app's window takes the foreground when it
        // shows ([`starting`]).
        self.allow_activation(window, pid);
        let me = Arc::downgrade(self);
        let spawned = std::thread::Builder::new()
            .name(format!("window-{pid}"))
            .spawn(move || {
                let connected = me.upgrade().map(|wm| {
                    let link = broker::QueuedLink::start(to_app, pid)?;
                    wm.connect(window, Arc::new(link))
                });
                match connected {
                    Some(Ok(())) => {}
                    Some(Err(e)) => {
                        warn!("app_window_failed", window = window.0, pid = pid, error = e);
                        return;
                    }
                    None => return,
                }
                let r = broker::serve(from_app, |m| {
                    me.upgrade().is_some_and(|wm| wm.app_message(window, m))
                });
                let closed = me.upgrade().is_none_or(|wm| wm.app_window_closed(window));
                match r {
                    Ok(()) => info!("app_window_channel_closed", window = window.0, pid = pid),
                    Err(_) if closed => {
                        info!("app_window_channel_closed", window = window.0, pid = pid)
                    }
                    Err(e) => warn!(
                        "app_window_channel_ended",
                        window = window.0,
                        pid = pid,
                        error = e
                    ),
                }
                // Whatever the app did, sysd sends nothing more; the window
                // goes when the process ends (the supervisor closes it).
                if let Some(wm) = me.upgrade()
                    && let Some(s) = wm.slots().get_mut(&window)
                {
                    s.link = None;
                }
            });
        if let Err(e) = spawned {
            warn!("app_window_failed", window = window.0, pid = pid, error = e);
        }
    }

    /// Whether sysd closed the app-owned `window` or is closing it: the
    /// broker forgets it first ([`WindowManager::close`]), the task goes
    /// right after. A message of the app in between is no violation (issue
    /// 94's log said "the app broke the window protocol" for every app
    /// whose last activity finished).
    fn app_window_closed(&self, window: WindowId) -> bool {
        let g = self.state();
        !g.tasks.contains_key(&window) || !g.broker.contains(window)
    }

    /// Connects the app's side of `window`: `link` carries what sysd sends
    /// from now on, starting with the window's spec (and the location
    /// indicator's state, when the app already used the location).
    ///
    /// Others get the link once all of that is queued: the app refuses a
    /// channel that starts with anything but the spec. A change that comes
    /// before that is in what is sent here, a later one follows it.
    pub fn connect(&self, window: WindowId, link: Arc<dyn AppLink>) -> io::Result<()> {
        // Not one that was cut off. The broker counts none of these messages.
        if !self.state().broker.sent(window, &ToApp::Focus) {
            return Err(io::Error::other("the window spec was not sent"));
        }
        let mut g = self.slots();
        let s = g
            .get_mut(&window)
            .ok_or_else(|| io::Error::other("no such app window"))?;
        link.send(&ToApp::Spec(Box::new(s.spec.clone())))?;
        let state = [
            s.joystick.clone().map(|j| ToApp::Joystick(Some(j))),
            s.icon.clone().map(ToApp::SetIcon),
            s.location.map(ToApp::LocationUsed),
        ];
        for m in state.into_iter().flatten() {
            if let Err(e) = link.send(&m) {
                warn!("app_window_send_failed", window = window.0, error = e);
            }
        }
        s.link = Some(link);
        Ok(())
    }

    /// A message from the app that owns `window`, as the wiring decoded it
    /// ([`andruna_ipc::window::FromApp::decode_untrusted`]). False when the
    /// window was cut off: the wiring ends its channel.
    pub fn app_message(&self, window: WindowId, m: FromApp) -> bool {
        if self.app_window_closed(window) {
            // Sent before the app heard that its window was closed.
            return false;
        }
        let created = matches!(m, FromApp::Created { .. });
        loop {
            let pace = self.state().broker.pace(window, Instant::now());
            match pace {
                broker::Pace::Now => break,
                // This thread reads nothing else of the window meanwhile.
                broker::Pace::After(d) => std::thread::sleep(d),
            }
        }
        let o = self
            .state()
            .broker
            .handle(window, m, Instant::now(), &Win32);
        let o = self.take_input_replies(window, o);
        if o.refused == Some(broker::Refusal::NoSuchWindow) {
            // sysd closed the window meanwhile ([`WindowManager::close`]):
            // the app is not at fault, and its channel ends with the window.
            return false;
        }
        if let Some(r) = &o.refused {
            let package = self.state().tasks.get(&window).map(|t| t.package.clone());
            warn!(
                "app_window_refused",
                package = package.as_deref().unwrap_or("-"),
                window = window.0,
                error = r
            );
        }
        let cut = o.refused.is_some();
        self.apply_effects(window, o.effects);
        if created && !cut {
            self.hardening_window_created(window);
            self.ime_open(window);
        }
        // The IME broker may have cut the window off too.
        !cut && !self.state().broker.is_cut_off(window)
    }

    /// Carries out what the broker decided for `window`.
    fn apply_effects(&self, window: WindowId, effects: Vec<Effect>) {
        for e in effects {
            let Some((key, title, pid, slot)) = self
                .state()
                .tasks
                .get(&window)
                .map(|t| (t.window(), t.title.clone(), t.pid, t.slot))
            else {
                return;
            };
            let package = key.package.clone();
            match e {
                Effect::TaskChanged(change) => {
                    if let Some(t) = self.state().tasks.get_mut(&window) {
                        match change {
                            TaskChange::Configuration { layout, .. } => t.layout = Some(layout),
                            TaskChange::Display(d) => t.display = Some(d),
                            TaskChange::State(_) | TaskChange::Input => {}
                        }
                    }
                    if matches!(change, TaskChange::Configuration { changes: 0, .. }) {
                        self.look_at_windows();
                    }
                    self.task_changed(&window_run(key, pid), change);
                }
                Effect::WindowLine { pid, layout } => self.notify(WindowNotice::Layout {
                    run: window_run(key, Some(pid)),
                    surface: APP_MAIN_SURFACE,
                    layout,
                }),
                Effect::FirstFrame => {
                    let mut g = self.state();
                    if let Some(t) = g.tasks.get_mut(&window)
                        && t.first_frame.is_none()
                    {
                        let now = Instant::now();
                        t.first_frame = Some(now);
                        info!(
                            "first_frame",
                            package = t.package,
                            pid = t.pid.unwrap_or(0),
                            owner = "app",
                            ms = format!("{:.1}", (now - t.opened).as_secs_f64() * 1000.0)
                        );
                    }
                    self.changed.notify_all();
                }
                Effect::Shown => {
                    if let Some(t) = self.state().tasks.get_mut(&window) {
                        t.shown = true;
                    }
                    info!("task_window_shown", package = package, window = window.0);
                    self.look_at_windows();
                    self.end_splash(window, true);
                    self.changed.notify_all();
                }
                Effect::CloseRequested { pid } => {
                    info!(
                        "task_window_close_requested",
                        package = package,
                        window = window.0
                    );
                    let h = self
                        .on_close
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    if let Some(h) = h {
                        let _ = std::thread::Builder::new()
                            .name("task-close".into())
                            .spawn(move || h(&window_run(key, pid)));
                    }
                }
                Effect::LocationChoice => {
                    info!("location_choice_requested", package = package);
                    let h = self
                        .on_location_choice
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    if let Some(h) = h {
                        let _ = std::thread::Builder::new()
                            .name("location-choice".into())
                            .spawn(move || h(&package, &title));
                    }
                }
                Effect::ReportProblem => self.report_problem(window, true),
                Effect::SavePlacement(p) => {
                    if let Some(s) = self.window_settings() {
                        self.placements.save(s, &package, slot, p);
                    }
                }
                Effect::Gone { pid, announced } => {
                    if let Some(pid) = pid {
                        self.hardening_window_gone(window, pid);
                    }
                    self.ime_close(window);
                    self.drag_window_gone(window);
                    self.keyboards.forget(window);
                    self.state().tasks.remove(&window);
                    self.slots().remove(&window);
                    info!("task_window_closed", package = package, window = window.0);
                    if let (true, Some(pid)) = (announced, pid) {
                        self.notify(WindowNotice::Closed {
                            run: window_run(key, Some(pid)),
                        });
                    }
                    self.end_splash(window, false);
                    self.changed.notify_all();
                }
                Effect::CutOff => {
                    // Nothing more is sent either; sysd still closes the
                    // window when the app ends.
                    if let Some(s) = self.slots().get_mut(&window) {
                        s.link = None;
                    }
                    self.drag_window_gone(window);
                    self.end_splash(window, false);
                    warn!(
                        "app_window_cut_off",
                        package = package,
                        pid = pid.unwrap_or(0),
                        window = window.0
                    );
                }
                Effect::Other(m) if is_ime(&m) => self.ime_message(window, &package, m),
                Effect::Other(FromApp::Accessibility(request)) => {
                    let from = {
                        let g = self.state();
                        g.broker
                            .pid(window)
                            .zip(g.tasks.get(&window).map(|t| t.number))
                    };
                    if let Some((pid, number)) = from {
                        self.accessibility
                            .request(package.clone(), pid, number, request);
                    }
                }
                Effect::Other(FromApp::JoystickAnchor { x, y }) => {
                    self.joystick_anchor(window, x, y)
                }
                Effect::Other(FromApp::Drag(m)) => {
                    self.app_dragged(window, app_drag::step_of_app(m));
                }
                Effect::Other(FromApp::Keyboard {
                    asked,
                    visible,
                    bottom,
                }) => self.keyboard_changed(window, asked, Cover { visible, bottom }),
                Effect::Other(m) => {
                    // The driver's answers go to their requests.
                    let Some(m) = self.driver_answer(window, m) else {
                        continue;
                    };
                    warn!(
                        "app_window_message_unhandled",
                        package = package,
                        message = andruna_ipc::variant(&m)
                    );
                }
            }
        }
    }

    /// Starts the thread that, for app-owned windows, watches the
    /// manager's settings (sysd's compositor thread does it for its own
    /// windows) and saves placements that waited; it ends with the last
    /// app-owned window.
    fn start_broker_thread(self: &Arc<Self>) {
        if self.broker_running.swap(true, Ordering::SeqCst) {
            return;
        }
        let me = Arc::downgrade(self);
        let spawned = std::thread::Builder::new()
            .name("window-broker".into())
            .spawn(move || {
                loop {
                    std::thread::sleep(SETTINGS_POLL);
                    let Some(wm) = me.upgrade() else { break };
                    wm.check_title_bar_setting();
                    wm.accessibility.poll();
                    let due = wm.state().broker.tick(Instant::now());
                    for (w, e) in due {
                        wm.apply_effects(w, vec![e]);
                    }
                    wm.ime_tick();
                    // Checked and cleared under the state lock, so a
                    // window opened meanwhile starts a new thread.
                    let g = wm.state();
                    if g.broker.is_empty() {
                        wm.broker_running.store(false, Ordering::SeqCst);
                        break;
                    }
                }
            });
        if let Err(e) = spawned {
            self.broker_running.store(false, Ordering::SeqCst);
            warn!("window_broker_failed", error = e);
        }
    }

    /// Lets app-owned windows send the registered message `msg` to `hwnd`,
    /// a window of sysd (S9 part D item 9). Other messages stay blocked.
    pub fn accept_app_message(&self, hwnd: isize, msg: u32) -> io::Result<()> {
        if !broker::may_accept_from_app(msg) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "only registered messages may come from an app's window",
            ));
        }
        crate::sys::allow_message_from_lower(hwnd, msg)
    }
}

/// Whether `m` is for sysd's IME broker ([`crate::ime`]).
fn is_ime(m: &FromApp) -> bool {
    matches!(
        m,
        FromApp::ImeEvent(_) | FromApp::ImeCommit { .. } | FromApp::KeyboardLayout { .. }
    )
}

/// The IME broker's name for an app-owned task window.
fn ime_window(window: WindowId) -> crate::ime::WindowId {
    crate::ime::WindowId(window.0)
}

/// IME text and keyboard layouts of app-owned windows (ADR 0172): the
/// window channel's messages go to sysd's IME broker ([`crate::ime`]),
/// which forwards text only while the window has the focus and only to an
/// editor of the window's uid, and takes a layout only from Windows' list.
impl WindowManager {
    fn ime_apps(&self) -> std::sync::MutexGuard<'_, ImeApps> {
        self.ime.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn ime(&self) -> crate::ime::ImeBroker {
        self.ime_apps().broker.clone()
    }

    /// Whether sysd's window manager takes `window` for a live task window
    /// of its app: brokered, not cut off, and its window handle checked
    /// again as one of the app's process. Whether it is Windows'
    /// foreground window is the IME broker's own check.
    fn ime_task_focused(&self, window: WindowId) -> bool {
        if !self.brokered(window) {
            return false;
        }
        // The state is unlocked before `native_window` locks it again.
        let cut_off = self.state().broker.is_cut_off(window);
        !cut_off && self.native_window(window).is_some()
    }

    /// Registers `window` with the IME broker once sysd knows its process,
    /// its checked window handle and its uid; nothing before that, and
    /// nothing again.
    fn ime_open(&self, window: WindowId) {
        let ime = self.ime();
        if ime.is_open(ime_window(window)) {
            return;
        }
        let (uid, me) = {
            let a = self.ime_apps();
            (a.uids.get(&window).copied(), a.me.clone())
        };
        let Some(uid) = uid else {
            return;
        };
        let (pid, package) = {
            let g = self.state();
            let package = g.tasks.get(&window).map(|t| t.package.clone());
            (g.broker.pid(window), package)
        };
        let (Some(pid), Some(package), Some(hwnd)) = (pid, package, self.native_window(window))
        else {
            return;
        };
        // Answers go out like sysd's own messages: through the window's
        // session, on a link that never waits for the app.
        let reply: crate::ime::Reply = Arc::new(move |m| {
            if let Some(wm) = me.upgrade() {
                wm.send(window, m);
            }
        });
        let registration = crate::ime::Registration {
            package,
            uid,
            pid,
            hwnd: hwnd as i64 as u64,
        };
        if let Err(e) = ime.open(ime_window(window), registration, reply) {
            warn!("ime_window_refused", window = window.0, error = e);
        }
    }

    /// An IME message or a keyboard layout of an app-owned window, already
    /// checked by the window's broker.
    fn ime_message(&self, window: WindowId, package: &str, m: FromApp) {
        let ime = self.ime();
        let id = ime_window(window);
        if !ime.is_open(id) {
            self.ime_open(window);
        }
        if !ime.is_open(id) {
            // No uid or no checked window: nothing is forwarded. The
            // package and the reason, never the text.
            warn!(
                "ime_dropped",
                package = package,
                reason = "window_not_registered"
            );
            if let FromApp::ImeCommit { id: commit, .. } = m {
                self.send(window, ToApp::ImeCommitted { id: commit });
            }
            return;
        }
        let focused = self.ime_task_focused(window);
        if let Err(e) = ime.handle(id, focused, m) {
            self.state().broker.cut_off(window);
            if let Some(s) = self.slots().get_mut(&window) {
                s.link = None;
            }
            self.drag_window_gone(window);
            warn!(
                "app_window_cut_off",
                package = package,
                window = window.0,
                error = e
            );
        }
    }

    /// The broker thread's periodic part: unanswered commits are answered,
    /// and an app-owned window that came to the foreground gets its
    /// keyboard layout's map.
    fn ime_tick(&self) {
        let ime = self.ime();
        ime.tick();
        let fg = ime
            .foreground()
            .and_then(|f| self.state().broker.window_of_hwnd(f.hwnd));
        let changed = {
            let mut a = self.ime_apps();
            let changed = a.foreground != fg;
            a.foreground = fg;
            changed
        };
        if let (true, Some(w)) = (changed, fg) {
            ime.focused(ime_window(w), self.ime_task_focused(w));
        }
    }

    /// The window is gone: the IME broker forgets it.
    fn ime_close(&self, window: WindowId) {
        let ime = {
            let mut a = self.ime_apps();
            a.uids.remove(&window);
            if a.foreground == Some(window) {
                a.foreground = None;
            }
            a.broker.clone()
        };
        ime.close(ime_window(window));
    }
}

fn event_loop(wm: Weak<WindowManager>, events: Receiver<Event>) {
    use std::sync::mpsc::RecvTimeoutError;
    // Ends when the compositor thread ends (its sender is dropped).
    let mut checked = Instant::now();
    loop {
        let e = events.recv_timeout(SETTINGS_POLL);
        let Some(wm) = wm.upgrade() else { break };
        // The manager's title bar setting, at most every SETTINGS_POLL (a
        // file time read).
        if checked.elapsed() >= SETTINGS_POLL {
            checked = Instant::now();
            wm.check_title_bar_setting();
        }
        match e {
            Ok(e) => wm.handle(e),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    if let Some(wm) = wm.upgrade() {
        // The compositor is gone: so are its windows.
        wm.state().tasks.clear();
        wm.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::broker::{ScriptedLink, tests as b};
    use super::*;

    /// What changes a window while its app connects comes after the spec: an
    /// app refuses a channel that starts with anything else, and its window
    /// never opens.
    #[test]
    fn nothing_overtakes_the_spec_of_a_connecting_app() {
        let dir = std::env::temp_dir().join(format!("andruna-wm-spec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("window-settings.txt"), "window_owner=app\n").unwrap();
        let wm = WindowManager::new();
        wm.set_window_settings(Some(WindowSettings::new(dir.clone())));
        if WindowOwner::from_env().is_some_and(|o| o != WindowOwner::App) {
            return;
        }
        let opened = wm
            .open_task(&TaskSpec {
                package: "org.example.notes".into(),
                title: "Notes".into(),
                ..Default::default()
            })
            .unwrap();
        let w = opened.window;
        let done = std::sync::atomic::AtomicBool::new(false);
        let colors = std::sync::atomic::AtomicU32::new(0);
        std::thread::scope(|s| {
            s.spawn(|| {
                while !done.load(Ordering::SeqCst) {
                    let c = colors.fetch_add(1, Ordering::SeqCst) & 0xff_ffff;
                    wm.set_app_color(w, Some(c));
                }
            });
            let mut wrong = 0;
            for _ in 0..20_000 {
                let link = Arc::new(ScriptedLink::default());
                wm.connect(w, link.clone()).unwrap();
                wrong += usize::from(!matches!(link.take().first(), Some(ToApp::Spec(_))));
            }
            done.store(true, Ordering::SeqCst);
            assert_eq!(wrong, 0, "channels that did not start with the spec");
        });
        wm.close(w);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The app path end to end, with a scripted app: sysd opens no window,
    /// sends the spec when the app connects, turns the app's messages into
    /// task changes, `window` notices and saved placements, refuses a
    /// window of another process, and forgets the task when it ends.
    #[test]
    fn an_app_owned_window_is_brokered() {
        let dir = std::env::temp_dir().join(format!("andruna-wm-broker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("window-settings.txt"), "window_owner=app\n").unwrap();
        let wm = WindowManager::new();
        wm.set_window_settings(Some(WindowSettings::new(dir.clone())));
        if WindowOwner::from_env().is_some_and(|o| o != WindowOwner::App) {
            return;
        }
        let changes = Arc::new(Mutex::new(Vec::new()));
        let notices = Arc::new(Mutex::new(Vec::new()));
        let c2 = changes.clone();
        wm.set_task_handler(Box::new(move |w: &WindowRun, c| {
            // How Windows shows the window is told from another thread, at
            // any time (tests of its own: `window_state`).
            if !matches!(c, TaskChange::State(_)) {
                c2.lock().unwrap().push((w.key.to_string(), c));
            }
        }));
        let n2 = notices.clone();
        wm.set_listener(Some(Box::new(move |n| n2.lock().unwrap().push(n))));

        let opened = wm
            .open_task(&TaskSpec {
                package: "org.example.notes".into(),
                title: "Notes".into(),
                ..Default::default()
            })
            .unwrap();
        let w = opened.window;
        // The app owns the window; sysd's compositor shows only the splash
        // until the app's window replaces it ([`starting`]).
        assert!(wm.splash_of(w).is_some());
        assert!(wm.brokered(w));
        assert_eq!(wm.window_of("org.example.notes"), Some(w));
        // The window channel is two pipes for the launch handle list.
        assert!(opened.app_channel().is_none());
        assert!(opened.app_pipes().is_some());
        assert_eq!(opened.child_arg(&[1, 2, 3]), None);
        // Before the app reported its window there is no picture.
        assert_eq!(
            wm.screenshot(w).unwrap_err().kind(),
            io::ErrorKind::NotConnected
        );

        let link = Arc::new(ScriptedLink::default());
        wm.connect(w, link.clone()).unwrap();
        match &link.take()[..] {
            [ToApp::Spec(s)] => {
                assert_eq!(s.title, "Notes");
                assert_eq!(s.app_user_model_id, "Andruna.App.org.example.notes");
                assert!(s.bottom_bar);
            }
            other => panic!("{other:?}"),
        }

        // The app's window is checked once sysd knows the process: here
        // the test's own window, owned by this process.
        let own = crate::sys::TestWindow::new().unwrap();
        let me = std::process::id();
        assert!(wm.app_message(w, FromApp::Created { hwnd: own.0 as u64 }));
        assert_eq!(wm.attach_app_process(w, me).unwrap(), APP_MAIN_SURFACE);
        assert_eq!(wm.native_window(w), Some(own.0));
        assert_eq!(
            wm.package_of_native(own.0).as_deref(),
            Some("org.example.notes")
        );

        assert!(wm.app_message(w, b::configuration(0)));
        let got = changes.lock().unwrap().clone();
        assert_eq!(got.len(), 2);
        assert!(matches!(
            got[0].1,
            TaskChange::Configuration { changes: 0, .. }
        ));
        assert!(matches!(got[1].1, TaskChange::Display(_)));
        assert!(matches!(
            notices.lock().unwrap()[..],
            [WindowNotice::Layout { ref run, surface: APP_MAIN_SURFACE, .. }] if run.pid == me
        ));
        assert!(wm.surface_of(w).is_some());

        // Title color and focus go to the app.
        wm.set_app_color(w, Some(0x336699));
        assert_eq!(wm.focus_package("org.example.notes"), Some(true));
        assert_eq!(
            link.take(),
            vec![ToApp::SetCaptionColor(Some(0x336699)), ToApp::Focus]
        );

        // A placement is saved for the package.
        assert!(wm.app_message(
            w,
            FromApp::Placement(proto::Placement {
                left: 10,
                top: 20,
                width_dip: 412,
                height_dip: 915
            })
        ));
        assert!(wm.placements.flush(Duration::from_secs(10)));
        let s = WindowSettings::new(dir.clone());
        assert_eq!(s.saved("org.example.notes").map(|p| p.left), Some(10));

        // The first frame wakes waiters.
        assert!(wm.app_message(w, FromApp::FirstFrame { at_ns: 1 }));
        assert!(wm.first_frame(w, Duration::ZERO).is_some());

        // The window ends: the task is gone, the window service hears it.
        assert!(wm.app_message(w, FromApp::Destroyed));
        assert_eq!(wm.window_of("org.example.notes"), None);
        assert!(matches!(
            notices.lock().unwrap().last(),
            Some(WindowNotice::Closed { run }) if run.pid == me
        ));

        // A second window claims a window of another process: refused, cut
        // off, and closed by sysd when the app ends.
        let w2 = wm
            .open_task(&TaskSpec {
                package: "org.example.evil".into(),
                ..Default::default()
            })
            .unwrap()
            .window;
        let link2 = Arc::new(ScriptedLink::default());
        wm.connect(w2, link2.clone()).unwrap();
        wm.attach_app_process(w2, me ^ 0x4000_0000).unwrap();
        assert!(!wm.app_message(w2, FromApp::Created { hwnd: own.0 as u64 }));
        assert_eq!(wm.native_window(w2), None);
        assert!(!wm.app_message(w2, FromApp::Shown));
        link2.take();
        assert_eq!(wm.focus_package("org.example.evil"), Some(false));
        assert!(link2.take().is_empty());
        wm.close_package("org.example.evil", None);
        assert_eq!(wm.count(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A message the app sent while sysd closes its window (the broker
    /// forgot the window, the task is not gone yet) ends the channel as a
    /// closed window's, not as a violation (issue 94).
    #[test]
    fn a_message_while_the_window_closes_is_no_violation() {
        if WindowOwner::from_env().is_some_and(|o| o != WindowOwner::App) {
            return;
        }
        let wm = WindowManager::new();
        let package = "org.example.closing";
        let w = wm
            .open_task(&TaskSpec {
                package: package.into(),
                ..Default::default()
            })
            .unwrap()
            .window;
        wm.connect(w, Arc::new(ScriptedLink::default())).unwrap();
        wm.attach_app_process(w, std::process::id()).unwrap();
        assert!(!wm.app_window_closed(w));
        // The first half of `close`.
        let effects = wm.state().broker.remove(w, Instant::now()).unwrap();
        assert!(wm.app_window_closed(w));
        assert!(!wm.app_message(w, FromApp::Shown));
        assert!(!wm.state().broker.contains(w));
        // The second half.
        wm.apply_effects(w, effects);
        assert!(wm.app_window_closed(w));
        assert_eq!(wm.window_of(package), None);
    }

    /// An app is opened again at once: the new process's window is not one
    /// of the process that ended, which the system server may still tell of.
    #[test]
    fn a_process_has_only_its_own_windows() {
        if WindowOwner::from_env().is_some_and(|o| o != WindowOwner::App) {
            return;
        }
        let wm = WindowManager::new();
        let package = "org.example.again";
        let (me, ended) = (std::process::id(), std::process::id() ^ 0x4000_0000);
        let w = wm
            .open_task(&TaskSpec {
                package: package.into(),
                ..Default::default()
            })
            .unwrap()
            .window;
        // Its process is still starting.
        assert!(wm.windows_of_process(package, ended).is_empty());
        wm.connect(w, Arc::new(ScriptedLink::default())).unwrap();
        wm.attach_app_process(w, me).unwrap();
        assert!(wm.windows_of_process(package, ended).is_empty());
        assert_eq!(wm.windows_of_process(package, me), [w]);
        wm.close_package(package, Some(ended));
        assert_eq!(wm.window_of(package), Some(w));
        wm.close_package(package, Some(me));
        assert_eq!(wm.window_of(package), None);
    }

    /// The user closes the splash of a second process of the app: the
    /// window of the first one stays.
    #[test]
    fn a_starting_process_loses_only_its_own_window() {
        if WindowOwner::from_env().is_some_and(|o| o != WindowOwner::App) {
            return;
        }
        let wm = WindowManager::new();
        let package = "org.example.pages";
        let open = |process: &str| {
            wm.open_task(&TaskSpec {
                package: package.into(),
                process: Some(process.into()),
                ..Default::default()
            })
            .unwrap()
            .window
        };
        let page = ProcessKey::new(package, "org.example.pages:page");
        let (main, other) = (open(package), open("org.example.pages:other"));
        wm.connect(main, Arc::new(ScriptedLink::default())).unwrap();
        wm.attach_app_process(main, std::process::id()).unwrap();
        open(&page.process);
        assert_eq!(wm.windows_of(package).len(), 3);
        wm.close_starting(&page);
        let mut left = wm.windows_of(package);
        left.sort();
        let mut want = vec![main, other];
        want.sort();
        assert_eq!(left, want);
        // Not the window of a process that runs.
        wm.close_starting(&ProcessKey::new(package, package));
        assert_eq!(wm.windows_of(package).len(), 2);
        wm.close_package(package, None);
    }

    /// An app is uninstalled while its window still closes: the placement
    /// the window saves then does not bring the file back.
    #[test]
    fn forgotten_settings_stay_forgotten() {
        if WindowOwner::from_env().is_some_and(|o| o != WindowOwner::App) {
            return;
        }
        let dir = std::env::temp_dir().join(format!("andruna-wm-forget-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("window-settings.txt"),
            "window_owner=app\napp.org.example.notes=large\n",
        )
        .unwrap();
        let s = WindowSettings::new(dir.clone());
        let wm = WindowManager::new();
        wm.set_window_settings(Some(s.clone()));
        let w = wm
            .open_task(&TaskSpec {
                package: "org.example.notes".into(),
                ..Default::default()
            })
            .unwrap()
            .window;
        wm.connect(w, Arc::new(ScriptedLink::default())).unwrap();
        let own = crate::sys::TestWindow::new().unwrap();
        assert!(wm.app_message(w, FromApp::Created { hwnd: own.0 as u64 }));
        wm.attach_app_process(w, std::process::id()).unwrap();
        assert!(wm.app_message(w, b::configuration(0)));
        // The first is saved at once, the second when the window closes.
        for left in [10, 20] {
            assert!(wm.app_message(
                w,
                FromApp::Placement(proto::Placement {
                    left,
                    top: 20,
                    width_dip: 412,
                    height_dip: 915
                })
            ));
        }
        wm.forget_settings("org.example.notes").unwrap();
        assert_eq!(wm.window_of("org.example.notes"), None);
        assert!(wm.placements.flush(Duration::from_secs(10)));
        assert_eq!(s.saved("org.example.notes"), None);
        assert!(s.choices().apps.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The window channel over its two pipes, as andruna-app sees it: the
    /// spec arrives first, the app's reports reach the task, sysd's
    /// changes arrive as messages, and the window's end ends the task.
    #[test]
    fn the_window_channel_runs_over_the_pipes() {
        if WindowOwner::from_env().is_some_and(|o| o != WindowOwner::App) {
            return;
        }
        let dir = std::env::temp_dir().join(format!("andruna-wm-pipes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("window-settings.txt"), "window_owner=app\n").unwrap();
        let wm = WindowManager::new();
        wm.set_window_settings(Some(WindowSettings::new(dir.clone())));
        let mut opened = wm
            .open_task(&TaskSpec {
                package: "org.example.pipes".into(),
                title: "Pipes".into(),
                ..Default::default()
            })
            .unwrap();
        let w = opened.window;
        let (mut from_sysd, mut to_sysd) = opened.app_pipes.take().unwrap();
        let me = std::process::id();
        wm.serve_app(w, me);

        match proto::recv_to_app(&mut from_sysd).unwrap() {
            Some(ToApp::Spec(s)) => assert_eq!(s.title, "Pipes"),
            m => panic!("{m:?}"),
        }
        let own = crate::sys::TestWindow::new().unwrap();
        let send = |w: &mut io::PipeWriter, m: FromApp| proto::send(w, &m.encode()).unwrap();
        send(&mut to_sysd, FromApp::Created { hwnd: own.0 as u64 });
        send(&mut to_sysd, b::configuration(0));
        send(&mut to_sysd, FromApp::FirstFrame { at_ns: 1 });
        assert!(wm.first_frame(w, Duration::from_secs(5)).is_some());
        assert_eq!(wm.native_window(w), Some(own.0));
        assert!(wm.task_state("org.example.pipes").unwrap().0.is_some());

        // The activity as the manifest declares it reaches the window.
        let a = andruna_compositor::config::ActivitySpec {
            resizeable: false,
            ..Default::default()
        };
        assert_eq!(
            wm.set_activity(w, a).unwrap(),
            ActivityApplied::Later,
            "the app answers"
        );
        match proto::recv_to_app(&mut from_sysd).unwrap() {
            Some(ToApp::Activity(x)) => assert!(!x.resizeable),
            m => panic!("{m:?}"),
        }

        send(&mut to_sysd, FromApp::Destroyed);
        assert!(wm.wait_closed(w, Duration::from_secs(5)));
        // sysd lets go of its end: the app reads the end of the channel.
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            match proto::recv_to_app(&mut from_sysd) {
                Ok(None) | Err(_) => break,
                Ok(Some(_)) => assert!(Instant::now() < end, "the channel stays open"),
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The fallback path is unchanged: without settings windows are the
    /// apps' (ADR 0172); with `window_owner=sysd` they are sysd's, and the
    /// app process inherits sysd's window channel only, with no pipes and
    /// no `ANDRUNA_WINDOW_CHANNEL`.
    #[test]
    fn sysd_windows_pass_no_window_pipes() {
        if WindowOwner::from_env().is_none() {
            let wm = WindowManager::new();
            assert_eq!(wm.window_owner(), WindowOwner::App);
            let dir =
                std::env::temp_dir().join(format!("andruna-wm-default-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            wm.set_window_settings(Some(WindowSettings::new(dir.clone())));
            assert_eq!(wm.window_owner(), WindowOwner::App);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("window-settings.txt"), "window_owner=sysd\n").unwrap();
            assert_eq!(wm.window_owner(), WindowOwner::Sysd);
            let _ = std::fs::remove_dir_all(&dir);
        }

        // sysd's own window, as `open_task` builds it on the sysd path.
        let (_, app_end) = InputChannel::pair(DEFAULT_CAPACITY).unwrap();
        let sysd = OpenedTask {
            window: WindowId(1),
            app_end: Some(app_end),
            app_pipes: None,
            number: FIRST_WINDOW,
            wm: Weak::new(),
        };
        assert!(sysd.app_pipes().is_none());
        let (handles, entry) = sysd.launch_handles(2);
        assert_eq!(handles.len(), 3);
        assert_eq!(entry, None);
        assert!(sysd.child_arg(&[1, 2, 3]).is_some());
        // Nothing is served for it.
        sysd.app_started(42);

        // A window the app owns: the two pipes, named by the entry.
        let (r, _) = io::pipe().unwrap();
        let (_, w) = io::pipe().unwrap();
        let app = OpenedTask {
            window: WindowId(2),
            app_end: None,
            app_pipes: Some((r, w)),
            number: FIRST_WINDOW,
            wm: Weak::new(),
        };
        let (handles, entry) = app.launch_handles(2);
        assert_eq!(handles.len(), 2);
        assert_eq!(entry.as_deref(), Some("ANDRUNA_WINDOW_CHANNEL=2"));
        assert_eq!(app.child_arg(&[1, 2, 3]), None);
    }

    /// IME text and layouts of an app-owned window through the window
    /// manager (ADR 0172): the window channel's messages pass the window's
    /// broker and reach sysd's IME broker, which forwards Hebrew text with
    /// the window's uid only while the window is in the foreground, answers
    /// over the window's link, and takes only a loaded layout. The test
    /// plays andruna_inputd on the IME channel and sets the foreground.
    #[test]
    fn ime_of_an_app_owned_window_goes_through_sysds_checks() {
        use andruna_seqpacket::{Send as How, SeqPacket};

        use crate::ime::channel::{KIND_EDITOR, KIND_IME_FOR_UID};
        use crate::ime::{Backend, Channel, Desktop, Foreground, ImeBroker, read_loop};
        use crate::input::KIND_COMMIT_ACK;

        if WindowOwner::from_env().is_some_and(|o| o != WindowOwner::App) {
            return;
        }
        struct Seen(Arc<Mutex<Option<Foreground>>>);
        impl Desktop for Seen {
            fn foreground(&self) -> Option<Foreground> {
                *self.0.lock().unwrap()
            }
            fn loaded_layouts(&self) -> Vec<isize> {
                vec![0x040D_040D]
            }
            fn overlay(&self, hkl: isize) -> String {
                format!("{hkl:#x}")
            }
        }
        let header = |kind: u16, seq: u32| {
            let mut v = Vec::new();
            v.extend_from_slice(&12u32.to_le_bytes());
            v.extend_from_slice(&kind.to_le_bytes());
            v.extend_from_slice(&1u16.to_le_bytes());
            v.extend_from_slice(&seq.to_le_bytes());
            v
        };
        const UID: u32 = 10_078;
        let wait = Duration::from_secs(10);

        let dir = std::env::temp_dir().join(format!("andruna-wm-ime-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("window-settings.txt"), "window_owner=app\n").unwrap();
        let wm = WindowManager::new();
        wm.set_window_settings(Some(WindowSettings::new(dir.clone())));
        let fg = Arc::new(Mutex::new(None));
        wm.ime_apps().broker = ImeBroker::new(Box::new(Seen(fg.clone())));
        let (ours, inputd) = SeqPacket::pair().unwrap();
        let ours = Arc::new(ours);
        let channel = Arc::new(Channel::new(ours.clone(), true));
        {
            let channel = channel.clone();
            std::thread::spawn(move || read_loop(&ours, &channel, |_| {}));
        }
        let layouts = Arc::new(Mutex::new(Vec::<String>::new()));
        let l2 = layouts.clone();
        wm.ime().set_backend(Some(Backend {
            channel: channel.clone(),
            set_layout: Arc::new(move |o: &str| {
                l2.lock().unwrap().push(o.to_string());
                Ok(true)
            }),
        }));

        let opened = wm
            .open_task(&TaskSpec {
                package: "org.example.hebrew".into(),
                ..Default::default()
            })
            .unwrap();
        let w = opened.window;
        opened.set_app_uid(UID);
        let link = Arc::new(ScriptedLink::default());
        wm.connect(w, link.clone()).unwrap();
        link.take();
        let own = crate::sys::TestWindow::new().unwrap();
        let me = std::process::id();
        wm.attach_app_process(w, me).unwrap();
        assert!(wm.app_message(w, FromApp::Created { hwnd: own.0 as u64 }));
        assert!(wm.ime().is_open(ime_window(w)));
        // Only an editor of the app's own uid is the window's.
        wm.watch_editors(&channel);
        for uid in [crate::ime::channel::NO_EDITOR, UID + 1, UID] {
            inputd.send(&header(KIND_EDITOR, uid), How::Block).unwrap();
        }
        let t = Instant::now();
        while channel.editor_uid() != Some(UID) {
            assert!(t.elapsed() < wait, "no editor report");
            std::thread::sleep(Duration::from_millis(2));
        }
        let mut told = link.take();
        while told.is_empty() {
            assert!(t.elapsed() < wait, "the app was not told of its editor");
            std::thread::sleep(Duration::from_millis(2));
            told = link.take();
        }
        std::thread::sleep(Duration::from_millis(50));
        told.extend(link.take());
        assert_eq!(told, [ToApp::EditorReady]);

        // Not in the foreground: dropped, and the commit answered at once.
        let hello = "\u{05E9}\u{05DC}\u{05D5}\u{05DD}";
        let commit = |id: u32| FromApp::ImeCommit {
            id,
            text: hello.into(),
        };
        assert!(wm.app_message(w, commit(1)));
        assert_eq!(link.take(), vec![ToApp::ImeCommitted { id: 1 }]);
        assert!(inputd.recv(Some(Duration::from_millis(150))).is_err());

        // In the foreground: forwarded with the window's uid, answered
        // once the editor took it.
        *fg.lock().unwrap() = Some(Foreground {
            hwnd: own.0,
            pid: me,
        });
        assert!(wm.app_message(w, commit(2)));
        let m = inputd.recv(Some(wait)).unwrap();
        assert_eq!(u16::from_le_bytes([m[4], m[5]]), KIND_IME_FOR_UID);
        assert_eq!(u32::from_le_bytes(m[12..16].try_into().unwrap()), UID);
        assert_eq!(&m[33..], hello.as_bytes());
        assert!(link.take().is_empty());
        let seq = u32::from_le_bytes(m[8..12].try_into().unwrap());
        inputd
            .send(&header(KIND_COMMIT_ACK, seq), How::Block)
            .unwrap();
        let t = Instant::now();
        loop {
            let got = link.take();
            if !got.is_empty() {
                assert_eq!(got, vec![ToApp::ImeCommitted { id: 2 }]);
                break;
            }
            assert!(t.elapsed() < wait, "no ImeCommitted");
            std::thread::sleep(Duration::from_millis(2));
        }

        // A loaded layout becomes the map; another one is refused, and
        // neither cuts the window off.
        let hebrew = FromApp::KeyboardLayout { hkl: 0x040D_040D };
        assert!(wm.app_message(w, hebrew));
        let russian = FromApp::KeyboardLayout { hkl: 0x0419_0419 };
        assert!(wm.app_message(w, russian));
        assert_eq!(*layouts.lock().unwrap(), vec!["0x40d040d".to_string()]);

        // The window ends: the IME broker forgets it.
        wm.close(w);
        assert!(!wm.ime().is_open(ime_window(w)));
        inputd.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
