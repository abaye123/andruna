//! The broker for task windows the app process owns (ADR 0172, setting
//! `window_owner=app`).
//!
//! The app's process creates and draws its own Windows window. sysd keeps,
//! per task window, what the app reported over the window channel
//! ([`andruna_ipc::window`]): its window handle, configuration, display and
//! first frame, and turns it into what sysd's other parts need: the system
//! server's `window` lines, the saved placement, the close and location
//! choice handlers. It sends the app what only sysd knows: the window's
//! [`Spec`] (title in the UI language, saved placement, the icon bytes the
//! container cannot read), title and caption color changes, and the
//! manager's settings.
//!
//! The app is untrusted. Every message is checked before it reaches
//! anything else: its values ([`FromApp::validate`]), its order
//! ([`Session`]), its window handle (a window of the app's own process,
//! [`WindowCheck`], `GetWindowThreadProcessId`) and its rate (a token
//! bucket per window, [`BUDGET_BURST`] and [`BUDGET_PER_SECOND`]). Over the
//! rate, sysd reads the channel more slowly ([`Broker::pace`]): messages
//! also pile up when sysd got no processor for a while, which is not the
//! app's fault. One that goes on so for [`FLOOD_LIMIT`] is a violation.
//! Placement files are written at most every [`PLACEMENT_INTERVAL`] and
//! the location choice opens at most every [`LOCATION_CHOICE_INTERVAL`],
//! whatever the app sends. Any refusal is a protocol violation: the window
//! is cut off ([`Effect::CutOff`]) and its channel ends; sysd still closes
//! the window when the app ends.
//!
//! [`Broker`] is a state machine without Windows calls but
//! [`WindowCheck`]: each message gives [`Effect`]s that
//! [`super::WindowManager`] carries out. The channel wiring is a thin
//! layer on top ([`serve`], [`QueuedLink`]) over the two pipes sysd passes
//! to the app process ([`super::WINDOW_CHANNEL_ENV`]).

use std::collections::HashMap;
use std::fmt;
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use andruna_compositor::compositor::{SurfaceId, WindowId};
use andruna_compositor::config::{
    self as cconfig, Configuration, WindowConfiguration, WindowLayout,
};
use andruna_compositor::geom;
use andruna_ipc::window::{self as proto, FromApp, Invalid, Session, ToApp};

use super::{TaskChange, TaskDisplay};

/// Window ids of app-owned task windows start here, far above the
/// compositor's, so both kinds can be open at once.
pub const FIRST_APP_WINDOW: u64 = 1 << 48;

/// The id of an app-owned window's main surface in the system server's
/// `window` line: the app creates the surface; the id only names it to
/// the window service.
pub const APP_MAIN_SURFACE: SurfaceId = SurfaceId(1);

/// Messages a window may send at once, and per second after that.
pub const BUDGET_BURST: f64 = 256.0;
pub const BUDGET_PER_SECOND: f64 = 512.0;
/// A window over its budget waits until it has this many messages again.
const BUDGET_STEP: f64 = 16.0;
/// How long a window may stay over its budget: long enough to read what
/// piled up while sysd got no processor for many seconds, with the messages
/// that still come meanwhile.
pub const FLOOD_LIMIT: Duration = Duration::from_secs(30);

/// How often a window's placement file may be written.
pub const PLACEMENT_INTERVAL: Duration = Duration::from_secs(1);

/// How often a window may open the location choice.
pub const LOCATION_CHOICE_INTERVAL: Duration = Duration::from_secs(2);

/// Messages sysd lets an app's window send to sysd's own windows
/// (`ChangeWindowMessageFilterEx`, S9 part D item 9): registered messages
/// only (`RegisterWindowMessage`, 0xC000 to 0xFFFF). System messages
/// (`WM_COPYDATA`, `WM_SETTEXT`, input, `WM_CLOSE` and the rest) stay
/// blocked by UIPI.
pub fn may_accept_from_app(msg: u32) -> bool {
    (0xC000..=0xFFFF).contains(&msg)
}

/// Why a message from the app was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// No such app-owned task window.
    NoSuchWindow,
    /// Out of range or out of order ([`FromApp::validate`], [`Session`]).
    Protocol(Invalid),
    /// The handle is not a window.
    NotAWindow { hwnd: isize },
    /// The window belongs to another process.
    OtherProcess { hwnd: isize, owner: u32 },
    /// Over the window's message budget for [`FLOOD_LIMIT`].
    Flood,
    /// The window was cut off before.
    CutOff,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSuchWindow => write!(f, "no such app window"),
            Self::Protocol(e) => write!(f, "{e}"),
            Self::NotAWindow { hwnd } => write!(f, "{hwnd:#x} is not a window"),
            Self::OtherProcess { hwnd, owner } => {
                write!(f, "window {hwnd:#x} belongs to process {owner}")
            }
            Self::Flood => write!(f, "too many messages"),
            Self::CutOff => write!(f, "the window was cut off"),
        }
    }
}

/// What sysd does after a message from the app.
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// The task's configuration or display, for the framework's services.
    TaskChanged(TaskChange),
    /// The window service's `window` line (ADR 0085).
    WindowLine {
        pid: u32,
        layout: WindowLayout,
    },
    FirstFrame,
    Shown,
    /// Call the close handler (the activity manager decides).
    CloseRequested {
        pid: Option<u32>,
    },
    /// Open the manual location choice (ADR 0136).
    LocationChoice,
    /// The user chose "Report a problem" on the window, says the app
    /// (ADR 0261).
    ReportProblem,
    /// Save the window's placement (ADR 0109).
    SavePlacement(cconfig::Placement),
    /// The task window is gone; `announced`: the window service knew it.
    Gone {
        pid: Option<u32>,
        announced: bool,
    },
    /// The window broke the protocol: its channel ends.
    CutOff,
    /// A message other tasks handle (IME and keyboard layout: sysd's IME
    /// broker, [`crate::ime`]; driver replies), passed on as it came.
    Other(FromApp),
}

/// The result of one message.
#[derive(Debug, Default)]
pub struct Outcome {
    pub effects: Vec<Effect>,
    pub refused: Option<Refusal>,
}

/// Which process owns a window.
pub trait WindowCheck {
    /// The owner of `hwnd`; `None` when it is not a window.
    fn window_process(&self, hwnd: isize) -> Option<u32>;
}

/// Windows' answer ([`crate::sys::window_process`]).
pub struct Win32;

impl WindowCheck for Win32 {
    fn window_process(&self, hwnd: isize) -> Option<u32> {
        crate::sys::window_process(hwnd)
    }
}

/// Sends [`ToApp`] messages to one app's window.
pub trait AppLink: Send + Sync {
    fn send(&self, m: &ToApp) -> io::Result<()>;
}

/// Messages a [`QueuedLink`] holds for an app that does not read.
pub const LINK_QUEUE: usize = 64;

/// An [`AppLink`] over the window channel's pipe to the app (frames of
/// [`andruna_ipc::window::send`]). A thread of its own writes; sysd's
/// callers only queue, so an app that stops reading cannot block them: a
/// full queue is an error, and the link ends when it is dropped. Updates
/// of the accessibility tree take half of the queue at most: one that is
/// lost is asked for again, the window's other messages are not.
pub struct QueuedLink {
    tx: Mutex<mpsc::SyncSender<Vec<u8>>>,
    /// Frames in the queue, or a little more.
    queued: Arc<AtomicUsize>,
}

impl QueuedLink {
    /// Starts the writer thread for `w` (named after the app's `pid`).
    pub fn start<W: Write + Send + 'static>(mut w: W, pid: u32) -> io::Result<Self> {
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(LINK_QUEUE);
        let queued = Arc::new(AtomicUsize::new(0));
        let taken = queued.clone();
        std::thread::Builder::new()
            .name(format!("window-out-{pid}"))
            .spawn(move || {
                for frame in rx {
                    taken.fetch_sub(1, Ordering::Relaxed);
                    if proto::send(&mut w, &frame)
                        .and_then(|()| w.flush())
                        .is_err()
                    {
                        break;
                    }
                }
            })?;
        Ok(Self {
            tx: Mutex::new(tx),
            queued,
        })
    }
}

impl AppLink for QueuedLink {
    fn send(&self, m: &ToApp) -> io::Result<()> {
        let full = || {
            io::Error::new(
                io::ErrorKind::WouldBlock,
                "the app does not read its window channel",
            )
        };
        let tx = self.tx.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(m, ToApp::Accessibility(_))
            && self.queued.load(Ordering::Relaxed) >= LINK_QUEUE / 2
        {
            return Err(full());
        }
        // Counted before the writer can take it.
        self.queued.fetch_add(1, Ordering::Relaxed);
        tx.try_send(m.encode()).map_err(|e| {
            self.queued.fetch_sub(1, Ordering::Relaxed);
            match e {
                mpsc::TrySendError::Full(_) => full(),
                mpsc::TrySendError::Disconnected(_) => {
                    io::Error::new(io::ErrorKind::BrokenPipe, "the window channel is closed")
                }
            }
        })
    }
}

/// Reads `window`'s messages from the app until the stream ends or the
/// app breaks the protocol, passing each to `deliver`; returns why it
/// stopped. `deliver` returns false to stop (the window was cut off).
pub fn serve<R: Read>(mut r: R, mut deliver: impl FnMut(FromApp) -> bool) -> io::Result<()> {
    loop {
        // Decoded and validated; a message that is not is an error.
        match proto::recv_from_app(&mut r)? {
            None => return Ok(()),
            Some(m) => {
                if !deliver(m) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "the app broke the window protocol",
                    ));
                }
            }
        }
    }
}

/// The window handle in a message: Windows handles are 32-bit values,
/// sign-extended.
fn hwnd_of(v: u64) -> isize {
    v as i64 as isize
}

/// A token bucket.
#[derive(Debug)]
struct Budget {
    tokens: f64,
    at: Instant,
    /// Since when the window is over it; until half of it is back.
    over_since: Option<Instant>,
    flooded: bool,
}

/// When the next message of a window may be handled ([`Broker::pace`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pace {
    Now,
    /// Ask again after this time; nothing is read from the channel until
    /// then.
    After(Duration),
}

impl Budget {
    fn new(now: Instant) -> Self {
        Self {
            tokens: BUDGET_BURST,
            at: now,
            over_since: None,
            flooded: false,
        }
    }

    fn take(&mut self, now: Instant) -> Pace {
        let dt = now.saturating_duration_since(self.at).as_secs_f64();
        self.at = now;
        self.tokens = (self.tokens + dt * BUDGET_PER_SECOND).min(BUDGET_BURST);
        if self.tokens >= BUDGET_BURST / 2.0 {
            self.over_since = None;
        }
        if self
            .over_since
            .is_some_and(|t| now.saturating_duration_since(t) >= FLOOD_LIMIT)
        {
            // The message is refused ([`Refusal::Flood`]).
            self.flooded = true;
            return Pace::Now;
        }
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            return Pace::Now;
        }
        self.over_since.get_or_insert(now);
        Pace::After(Duration::from_secs_f64(
            (BUDGET_STEP - self.tokens) / BUDGET_PER_SECOND,
        ))
    }
}

#[derive(Debug)]
struct AppWindow {
    pid: Option<u32>,
    session: Session,
    /// The app's window, checked.
    hwnd: Option<isize>,
    /// The window it reported before its process id was known.
    pending: Option<isize>,
    layout: Option<WindowLayout>,
    display: Option<TaskDisplay>,
    first_frame: bool,
    shown: bool,
    close_requested: bool,
    budget: Budget,
    cut_off: bool,
    /// The placement last saved, when, and one that waits for
    /// [`PLACEMENT_INTERVAL`].
    saved: Option<cconfig::Placement>,
    saved_at: Option<Instant>,
    unsaved: Option<cconfig::Placement>,
    location_choice_at: Option<Instant>,
}

/// The app-owned task windows (see the module documentation).
#[derive(Debug)]
pub struct Broker {
    windows: HashMap<WindowId, AppWindow>,
    next: u64,
}

impl Default for Broker {
    fn default() -> Self {
        Self {
            windows: HashMap::new(),
            next: FIRST_APP_WINDOW,
        }
    }
}

fn rect(r: proto::Rect) -> geom::Rect {
    geom::Rect::new(r.left, r.top, r.right, r.bottom)
}

/// The compositor's form of a layout the app reported (validated).
pub fn window_layout(l: &proto::Layout) -> WindowLayout {
    let c = &l.config;
    WindowLayout {
        config: Configuration {
            font_scale: c.font_scale,
            density_dpi: c.density_dpi,
            screen_width_dp: c.screen_width_dp,
            screen_height_dp: c.screen_height_dp,
            smallest_screen_width_dp: c.smallest_screen_width_dp,
            orientation: c.orientation,
            screen_layout: c.screen_layout,
            ui_mode: c.ui_mode,
            touchscreen: c.touchscreen,
            keyboard: c.keyboard,
            keyboard_hidden: c.keyboard_hidden,
            hard_keyboard_hidden: c.hard_keyboard_hidden,
            navigation: c.navigation,
            navigation_hidden: c.navigation_hidden,
            window: WindowConfiguration {
                bounds: rect(c.bounds),
                app_bounds: rect(c.app_bounds),
                max_bounds: rect(c.max_bounds),
                windowing_mode: c.windowing_mode,
            },
        },
        content: rect(l.content),
        scale: l.scale,
        letterboxed: l.letterboxed,
    }
}

/// The display the app reported (validated).
pub fn task_display(d: &proto::Display) -> TaskDisplay {
    TaskDisplay {
        width: d.width.max(1) as u32,
        height: d.height.max(1) as u32,
        dpi: d.dpi,
        refresh_hz: d
            .refresh_period_ns
            .filter(|p| *p > 0)
            .map_or(60.0, |p| (1e9 / p as f64) as f32),
    }
}

impl Broker {
    pub fn new() -> Self {
        Self::default()
    }

    /// A new app-owned task window; its process is not known yet.
    pub fn open(&mut self, now: Instant) -> WindowId {
        let id = WindowId(self.next);
        self.next += 1;
        self.windows.insert(
            id,
            AppWindow {
                pid: None,
                session: Session::new(),
                hwnd: None,
                pending: None,
                layout: None,
                display: None,
                first_frame: false,
                shown: false,
                close_requested: false,
                budget: Budget::new(now),
                cut_off: false,
                saved: None,
                saved_at: None,
                unsaved: None,
                location_choice_at: None,
            },
        );
        id
    }

    pub fn contains(&self, window: WindowId) -> bool {
        self.windows.contains_key(&window)
    }

    pub fn is_empty(&self) -> bool {
        self.windows.is_empty()
    }

    pub fn pid(&self, window: WindowId) -> Option<u32> {
        self.windows.get(&window)?.pid
    }

    /// Records a message sysd sends to `window` ([`Session::sent`]);
    /// false when it must not be sent.
    pub fn sent(&mut self, window: WindowId, m: &ToApp) -> bool {
        self.windows
            .get_mut(&window)
            .is_some_and(|w| !w.cut_off && w.session.sent(m))
    }

    /// The app's window handle, checked again now (a handle can be reused
    /// by another process after the app's window is gone).
    pub fn hwnd(&self, window: WindowId, check: &dyn WindowCheck) -> Option<isize> {
        let w = self.windows.get(&window)?;
        let h = w.hwnd?;
        (check.window_process(h)? == w.pid?).then_some(h)
    }

    /// The app-owned task window whose handle is `hwnd`.
    pub fn window_of_hwnd(&self, hwnd: isize) -> Option<WindowId> {
        self.windows
            .iter()
            .find(|(_, w)| w.hwnd == Some(hwnd))
            .map(|(id, _)| *id)
    }

    /// The app process `pid` runs the window: a window it reported
    /// before is checked now.
    pub fn attach(&mut self, window: WindowId, pid: u32, check: &dyn WindowCheck) -> Outcome {
        let Some(w) = self.windows.get_mut(&window) else {
            return Outcome {
                effects: Vec::new(),
                refused: Some(Refusal::NoSuchWindow),
            };
        };
        w.pid = Some(pid);
        let mut out = Outcome::default();
        if let Some(h) = w.pending.take() {
            match check_window(check, h, pid) {
                Ok(()) => w.hwnd = Some(h),
                Err(r) => {
                    w.cut_off = true;
                    out.effects.push(Effect::CutOff);
                    out.refused = Some(r);
                }
            }
        }
        out
    }

    /// Whether the next message of `window` may be handled now. Every
    /// message from a channel asks first; [`Broker::handle`] refuses those
    /// of a window that stayed over its budget too long.
    pub fn pace(&mut self, window: WindowId, now: Instant) -> Pace {
        match self.windows.get_mut(&window) {
            Some(w) if !w.cut_off => w.budget.take(now),
            _ => Pace::Now,
        }
    }

    /// Handles one message of `window`'s app at `now`.
    pub fn handle(
        &mut self,
        window: WindowId,
        m: FromApp,
        now: Instant,
        check: &dyn WindowCheck,
    ) -> Outcome {
        let Some(w) = self.windows.get_mut(&window) else {
            return Outcome {
                effects: Vec::new(),
                refused: Some(Refusal::NoSuchWindow),
            };
        };
        if w.cut_off {
            return Outcome {
                effects: Vec::new(),
                refused: Some(Refusal::CutOff),
            };
        }
        let r = if w.budget.flooded {
            Err(Refusal::Flood)
        } else {
            m.validate()
                .and_then(|()| w.session.accept(&m))
                .map_err(Refusal::Protocol)
                .and_then(|()| w.apply(m, now, check))
        };
        let mut out = Outcome::default();
        match r {
            Ok(effects) => out.effects = effects,
            Err(refusal) => {
                w.cut_off = true;
                out.effects.push(Effect::CutOff);
                out.refused = Some(refusal);
            }
        }
        if out.effects.iter().any(|e| matches!(e, Effect::Gone { .. })) {
            self.windows.remove(&window);
        }
        out
    }

    /// Cuts `window` off after a check outside the broker found a
    /// violation (the IME broker, [`crate::ime`]): later messages are
    /// refused.
    pub fn cut_off(&mut self, window: WindowId) {
        if let Some(w) = self.windows.get_mut(&window) {
            w.cut_off = true;
        }
    }

    /// Whether `window` was cut off.
    pub fn is_cut_off(&self, window: WindowId) -> bool {
        self.windows.get(&window).is_some_and(|w| w.cut_off)
    }

    /// Placements that waited for [`PLACEMENT_INTERVAL`] and may be saved
    /// now.
    pub fn tick(&mut self, now: Instant) -> Vec<(WindowId, Effect)> {
        let mut v = Vec::new();
        for (id, w) in &mut self.windows {
            if let Some(e) = w.flush_placement(now, false) {
                v.push((*id, e));
            }
        }
        v
    }

    /// Ends the task window (its app ended, or sysd closes it): the
    /// placement still unsaved, and what the window service must hear.
    pub fn remove(&mut self, window: WindowId, now: Instant) -> Option<Vec<Effect>> {
        let mut w = self.windows.remove(&window)?;
        let mut v = Vec::new();
        if let Some(e) = w.flush_placement(now, true) {
            v.push(e);
        }
        v.push(Effect::Gone {
            pid: w.pid,
            announced: w.pid.is_some(),
        });
        Some(v)
    }
}

fn check_window(check: &dyn WindowCheck, hwnd: isize, pid: u32) -> Result<(), Refusal> {
    match check.window_process(hwnd) {
        None => Err(Refusal::NotAWindow { hwnd }),
        Some(owner) if owner != pid => Err(Refusal::OtherProcess { hwnd, owner }),
        Some(_) => Ok(()),
    }
}

impl AppWindow {
    /// A message already validated and in order.
    fn apply(
        &mut self,
        m: FromApp,
        now: Instant,
        check: &dyn WindowCheck,
    ) -> Result<Vec<Effect>, Refusal> {
        match m {
            FromApp::Created { hwnd } => {
                let hwnd = hwnd_of(hwnd);
                match self.pid {
                    None => self.pending = Some(hwnd),
                    Some(pid) => {
                        check_window(check, hwnd, pid)?;
                        self.hwnd = Some(hwnd);
                    }
                }
                Ok(Vec::new())
            }
            FromApp::Configuration {
                layout,
                changes,
                display,
            } => {
                let layout = window_layout(&layout);
                self.layout = Some(layout);
                let mut v = vec![Effect::TaskChanged(TaskChange::Configuration {
                    layout,
                    changes,
                })];
                let d = task_display(&display);
                if self.display != Some(d) {
                    self.display = Some(d);
                    v.push(Effect::TaskChanged(TaskChange::Display(d)));
                }
                if let Some(pid) = self.pid {
                    v.push(Effect::WindowLine { pid, layout });
                }
                Ok(v)
            }
            FromApp::Placement(p) => {
                let p = cconfig::Placement {
                    left: p.left,
                    top: p.top,
                    width_dip: p.width_dip,
                    height_dip: p.height_dip,
                };
                if self.saved == Some(p) {
                    self.unsaved = None;
                    return Ok(Vec::new());
                }
                self.unsaved = Some(p);
                Ok(self.flush_placement(now, false).into_iter().collect())
            }
            FromApp::CloseRequested => {
                if self.close_requested {
                    return Ok(Vec::new());
                }
                self.close_requested = true;
                Ok(vec![Effect::CloseRequested { pid: self.pid }])
            }
            FromApp::LocationIndicator => {
                if self
                    .location_choice_at
                    .is_some_and(|at| now.saturating_duration_since(at) < LOCATION_CHOICE_INTERVAL)
                {
                    return Ok(Vec::new());
                }
                self.location_choice_at = Some(now);
                Ok(vec![Effect::LocationChoice])
            }
            FromApp::ReportProblem => Ok(vec![Effect::ReportProblem]),
            FromApp::FirstFrame { .. } => {
                if self.first_frame {
                    return Ok(Vec::new());
                }
                self.first_frame = true;
                Ok(vec![Effect::FirstFrame])
            }
            FromApp::Shown => {
                if self.shown {
                    return Ok(Vec::new());
                }
                self.shown = true;
                Ok(vec![Effect::Shown])
            }
            FromApp::Destroyed => {
                let mut v: Vec<Effect> = self.flush_placement(now, true).into_iter().collect();
                v.push(Effect::Gone {
                    pid: self.pid,
                    announced: self.pid.is_some(),
                });
                Ok(v)
            }
            other => Ok(vec![Effect::Other(other)]),
        }
    }

    /// The unsaved placement, when it may be written now (`force`: the
    /// window is going).
    fn flush_placement(&mut self, now: Instant, force: bool) -> Option<Effect> {
        let p = self.unsaved?;
        let due = force
            || self
                .saved_at
                .is_none_or(|at| now.saturating_duration_since(at) >= PLACEMENT_INTERVAL);
        if !due {
            return None;
        }
        self.unsaved = None;
        self.saved = Some(p);
        self.saved_at = Some(now);
        Some(Effect::SavePlacement(p))
    }
}

/// The protocol's form of the compositor's types, for [`proto::Spec`].
pub mod to_proto {
    use super::*;
    use andruna_compositor::chrome;
    use andruna_compositor::compositor::{SplashColors, StartingWindow};
    use andruna_compositor::config::{ActivitySpec, RequestedOrientation, SizePreset};
    use andruna_compositor::input::joystick::JoystickConfig;

    pub fn size_preset(p: SizePreset) -> proto::SizePreset {
        match p {
            SizePreset::PhonePortrait => proto::SizePreset::PhonePortrait,
            SizePreset::PhoneLandscape => proto::SizePreset::PhoneLandscape,
            SizePreset::TabletPortrait => proto::SizePreset::TabletPortrait,
            SizePreset::TabletLandscape => proto::SizePreset::TabletLandscape,
            SizePreset::Large => proto::SizePreset::Large,
        }
    }

    pub fn activity(a: &ActivitySpec) -> proto::ActivitySpec {
        proto::ActivitySpec {
            resizeable: a.resizeable,
            min_width_dp: a.min_width_dp,
            min_height_dp: a.min_height_dp,
            orientation: match a.orientation {
                RequestedOrientation::Unspecified => proto::Orientation::Unspecified,
                RequestedOrientation::Portrait => proto::Orientation::Portrait,
                RequestedOrientation::Landscape => proto::Orientation::Landscape,
            },
            min_aspect_ratio: a.min_aspect_ratio,
            max_aspect_ratio: a.max_aspect_ratio,
            target_sdk: a.target_sdk,
            hold: a.hold.map(|h| proto::Hold {
                id: h.id,
                size: h.size.map(|s| proto::HeldSize {
                    width: s.size.width,
                    height: s.size.height,
                    density_dpi: s.density_dpi,
                }),
            }),
        }
    }

    pub fn placement(p: cconfig::Placement) -> proto::Placement {
        proto::Placement {
            left: p.left,
            top: p.top,
            width_dip: p.width_dip,
            height_dip: p.height_dip,
        }
    }

    pub fn splash_colors(c: SplashColors) -> proto::SplashColors {
        proto::SplashColors {
            background: c.background,
            icon_background: c.icon_background,
        }
    }

    pub fn starting_window(s: StartingWindow) -> proto::StartingWindow {
        proto::StartingWindow {
            hwnd: s.hwnd as i64 as u64,
            pid: s.pid,
        }
    }

    pub fn joystick(j: &JoystickConfig) -> proto::Joystick {
        proto::Joystick {
            anchor_x: j.anchor.0,
            anchor_y: j.anchor.1,
            radius: j.radius,
            wasd: j.wasd,
            menu_text: j.menu_text.clone(),
        }
    }

    pub fn chrome_text(t: &chrome::ChromeText) -> proto::ChromeText {
        proto::ChromeText {
            back: t.back.clone(),
            back_tip: t.back_tip.clone(),
            location: t.location.clone(),
            location_tip: t.location_tip.clone(),
            report: t.report.clone(),
            report_tip: t.report_tip.clone(),
            fit: t.fit.clone(),
            fit_tip: t.fit_tip.clone(),
            rtl: t.rtl,
        }
    }

    pub fn location_use(u: chrome::LocationUse) -> proto::LocationUse {
        match u {
            chrome::LocationUse::Position { hold } => proto::LocationUse::Position {
                hold_ms: hold.as_millis().min(u128::from(proto::MAX_HOLD_MS)) as u32,
            },
            chrome::LocationUse::Status => proto::LocationUse::Status,
            chrome::LocationUse::Stopped => proto::LocationUse::Stopped,
        }
    }
}

/// A link for tests: records what sysd sends.
#[cfg(test)]
#[derive(Default)]
pub struct ScriptedLink(pub Mutex<Vec<ToApp>>);

#[cfg(test)]
impl AppLink for ScriptedLink {
    fn send(&self, m: &ToApp) -> io::Result<()> {
        self.0.lock().unwrap().push(m.clone());
        Ok(())
    }
}

#[cfg(test)]
impl ScriptedLink {
    pub fn take(&self) -> Vec<ToApp> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Window owners as a script says.
    #[derive(Default)]
    struct Owners(HashMap<isize, u32>);

    impl WindowCheck for Owners {
        fn window_process(&self, hwnd: isize) -> Option<u32> {
            self.0.get(&hwnd).copied()
        }
    }

    const APP: u32 = 4242;
    const OTHER: u32 = 777;

    fn owners() -> Owners {
        Owners(HashMap::from([(0x100, APP), (0x900, OTHER)]))
    }

    /// A layout as an app at 150% reports it.
    pub(crate) fn layout() -> proto::Layout {
        proto::Layout {
            config: proto::AndroidConfig {
                font_scale: 1.0,
                density_dpi: 240,
                screen_width_dp: 412,
                screen_height_dp: 883,
                smallest_screen_width_dp: 412,
                orientation: 1,
                screen_layout: 0x12,
                ui_mode: 0x11,
                touchscreen: 1,
                keyboard: 2,
                keyboard_hidden: 1,
                hard_keyboard_hidden: 1,
                navigation: 1,
                navigation_hidden: 1,
                bounds: proto::Rect::new(100, 148, 718, 1472),
                app_bounds: proto::Rect::new(100, 148, 718, 1472),
                max_bounds: proto::Rect::new(0, 0, 2560, 1440),
                windowing_mode: 5,
            },
            content: proto::Rect::new(0, 48, 618, 1372),
            scale: 1.0,
            letterboxed: false,
        }
    }

    pub(crate) fn display() -> proto::Display {
        proto::Display {
            dpi: 144,
            width: 2560,
            height: 1440,
            refresh_period_ns: Some(16_666_667),
        }
    }

    pub(crate) fn configuration(changes: u32) -> FromApp {
        FromApp::Configuration {
            layout: layout(),
            changes,
            display: display(),
        }
    }

    fn placement(left: i32) -> FromApp {
        FromApp::Placement(proto::Placement {
            left,
            top: 40,
            width_dip: 412,
            height_dip: 915,
        })
    }

    fn saved(left: i32) -> Effect {
        Effect::SavePlacement(cconfig::Placement {
            left,
            top: 40,
            width_dip: 412,
            height_dip: 915,
        })
    }

    fn effects(o: Outcome) -> Vec<Effect> {
        assert_eq!(o.refused, None, "refused");
        o.effects
    }

    #[test]
    fn a_window_goes_from_open_to_gone() {
        let c = owners();
        let t = Instant::now();
        let mut b = Broker::new();
        let w = b.open(t);
        assert!(w.0 >= FIRST_APP_WINDOW);
        assert!(b.contains(w));

        // The app reports its window before sysd knows its pid: kept
        // until attach, then checked.
        assert!(effects(b.handle(w, FromApp::Created { hwnd: 0x100 }, t, &c)).is_empty());
        assert_eq!(b.hwnd(w, &c), None);
        // A configuration before attach: the task hears it, the window
        // service waits for the pid.
        let l = window_layout(&layout());
        let d = task_display(&display());
        assert_eq!(d.refresh_hz.round(), 60.0);
        assert_eq!(
            effects(b.handle(w, configuration(0), t, &c)),
            vec![
                Effect::TaskChanged(TaskChange::Configuration {
                    layout: l,
                    changes: 0
                }),
                Effect::TaskChanged(TaskChange::Display(d)),
            ]
        );
        assert!(effects(b.attach(w, APP, &c)).is_empty());
        assert_eq!(b.pid(w), Some(APP));
        assert_eq!(b.hwnd(w, &c), Some(0x100));
        assert_eq!(b.window_of_hwnd(0x100), Some(w));

        // After attach, a configuration also gives the window line; the
        // same display is not repeated.
        assert_eq!(
            effects(b.handle(w, configuration(0x400), t, &c)),
            vec![
                Effect::TaskChanged(TaskChange::Configuration {
                    layout: l,
                    changes: 0x400
                }),
                Effect::WindowLine {
                    pid: APP,
                    layout: l
                }
            ]
        );

        // First frame and shown, once each.
        let ff = FromApp::FirstFrame { at_ns: 5 };
        assert_eq!(
            effects(b.handle(w, ff.clone(), t, &c)),
            vec![Effect::FirstFrame]
        );
        assert!(effects(b.handle(w, ff, t, &c)).is_empty());
        assert_eq!(
            effects(b.handle(w, FromApp::Shown, t, &c)),
            vec![Effect::Shown]
        );
        assert!(effects(b.handle(w, FromApp::Shown, t, &c)).is_empty());

        // Close requested: once, with the pid.
        assert_eq!(
            effects(b.handle(w, FromApp::CloseRequested, t, &c)),
            vec![Effect::CloseRequested { pid: Some(APP) }]
        );
        assert!(effects(b.handle(w, FromApp::CloseRequested, t, &c)).is_empty());

        // IME and layout messages are passed on as they came.
        let k = FromApp::KeyboardLayout { hkl: 0x0409_0409 };
        assert_eq!(
            effects(b.handle(w, k.clone(), t, &c)),
            vec![Effect::Other(k)]
        );

        // The window's end ends the task.
        assert_eq!(
            effects(b.handle(w, FromApp::Destroyed, t, &c)),
            vec![Effect::Gone {
                pid: Some(APP),
                announced: true
            }]
        );
        assert!(!b.contains(w));
        assert!(b.is_empty());
        assert_eq!(
            b.handle(w, FromApp::Shown, t, &c).refused,
            Some(Refusal::NoSuchWindow)
        );
    }

    #[test]
    fn windows_of_other_processes_are_refused_and_cut_off() {
        let c = owners();
        let t = Instant::now();
        for (hwnd, want) in [
            (
                0x900,
                Refusal::OtherProcess {
                    hwnd: 0x900,
                    owner: OTHER,
                },
            ),
            (0x555, Refusal::NotAWindow { hwnd: 0x555 }),
        ] {
            // Reported after attach.
            let mut b = Broker::new();
            let w = b.open(t);
            assert!(b.attach(w, APP, &c).effects.is_empty());
            let o = b.handle(w, FromApp::Created { hwnd: hwnd as u64 }, t, &c);
            assert_eq!(o.refused, Some(want.clone()));
            assert_eq!(o.effects, vec![Effect::CutOff]);
            assert_eq!(b.hwnd(w, &c), None);
            assert_eq!(b.window_of_hwnd(hwnd), None);
            // Nothing more is heard; sysd still ends the window.
            assert_eq!(
                b.handle(w, FromApp::CloseRequested, t, &c).refused,
                Some(Refusal::CutOff)
            );
            assert!(!b.sent(w, &ToApp::Focus));
            assert!(b.remove(w, t).is_some());

            // Reported before attach: refused at attach.
            let w = b.open(t);
            assert!(effects(b.handle(w, FromApp::Created { hwnd: hwnd as u64 }, t, &c)).is_empty());
            let o = b.attach(w, APP, &c);
            assert_eq!(o.refused, Some(want));
            assert_eq!(o.effects, vec![Effect::CutOff]);
            assert_eq!(b.hwnd(w, &c), None);
        }

        // A handle reused by another process after the app's window is
        // gone is no longer the app's window.
        let mut b = Broker::new();
        let w = b.open(t);
        b.attach(w, APP, &c);
        assert!(effects(b.handle(w, FromApp::Created { hwnd: 0x100 }, t, &c)).is_empty());
        let moved = Owners(HashMap::from([(0x100, OTHER)]));
        assert_eq!(b.hwnd(w, &moved), None);
    }

    #[test]
    fn protocol_violations_cut_the_window_off() {
        let c = owners();
        let t = Instant::now();
        let mut bad_layout = layout();
        bad_layout.scale = f32::NAN;
        let cases: Vec<(Vec<FromApp>, FromApp)> = vec![
            // Anything before Created.
            (vec![], FromApp::Shown),
            // A second Created.
            (
                vec![FromApp::Created { hwnd: 0x100 }],
                FromApp::Created { hwnd: 0x100 },
            ),
            // Values out of range.
            (
                vec![FromApp::Created { hwnd: 0x100 }],
                FromApp::Configuration {
                    layout: bad_layout,
                    changes: 0,
                    display: display(),
                },
            ),
            (vec![FromApp::Created { hwnd: 0x100 }], placement(i32::MIN)),
            // A reply to a request sysd did not make.
            (
                vec![FromApp::Created { hwnd: 0x100 }],
                FromApp::Idle { id: 7, idle: true },
            ),
            // A message after Destroyed is impossible: the window is gone.
        ];
        for (before, m) in cases {
            let mut b = Broker::new();
            let w = b.open(t);
            b.attach(w, APP, &c);
            for x in before {
                assert_eq!(b.handle(w, x, t, &c).refused, None);
            }
            let o = b.handle(w, m.clone(), t, &c);
            assert!(
                matches!(o.refused, Some(Refusal::Protocol(_))),
                "{m:?}: {:?}",
                o.refused
            );
            assert_eq!(o.effects, vec![Effect::CutOff]);
        }
        // A request sysd made may be answered once.
        let mut b = Broker::new();
        let w = b.open(t);
        b.attach(w, APP, &c);
        b.handle(w, FromApp::Created { hwnd: 0x100 }, t, &c);
        assert!(b.sent(w, &ToApp::InputIdle { id: 7 }));
        let idle = FromApp::Idle { id: 7, idle: true };
        assert_eq!(
            effects(b.handle(w, idle.clone(), t, &c)),
            vec![Effect::Other(idle.clone())]
        );
        assert!(matches!(
            b.handle(w, idle, t, &c).refused,
            Some(Refusal::Protocol(_))
        ));
    }

    #[test]
    fn placements_are_saved_at_most_once_a_second() {
        let c = owners();
        let t = Instant::now();
        let mut b = Broker::new();
        let w = b.open(t);
        b.attach(w, APP, &c);
        b.handle(w, FromApp::Created { hwnd: 0x100 }, t, &c);

        assert_eq!(effects(b.handle(w, placement(1), t, &c)), vec![saved(1)]);
        // A drag: many placements within the interval, none saved...
        for x in 2..50 {
            let at = t + Duration::from_millis(x as u64 * 10);
            assert!(effects(b.handle(w, placement(x), at, &c)).is_empty());
        }
        assert!(b.tick(t + Duration::from_millis(900)).is_empty());
        // ...the last one is, when the interval has passed.
        assert_eq!(b.tick(t + PLACEMENT_INTERVAL), vec![(w, saved(49))]);
        assert!(b.tick(t + PLACEMENT_INTERVAL * 3).is_empty());
        // The same placement again: nothing to save.
        let later = t + PLACEMENT_INTERVAL * 4;
        assert!(effects(b.handle(w, placement(49), later, &c)).is_empty());

        // One still waiting is saved when the window goes.
        let soon = later + Duration::from_millis(10);
        assert_eq!(
            effects(b.handle(w, placement(60), later, &c)),
            vec![saved(60)]
        );
        assert!(effects(b.handle(w, placement(61), soon, &c)).is_empty());
        assert_eq!(
            b.remove(w, soon).unwrap(),
            vec![
                saved(61),
                Effect::Gone {
                    pid: Some(APP),
                    announced: true
                }
            ]
        );
        assert!(b.remove(w, soon).is_none());
    }

    #[test]
    fn the_location_choice_opens_at_most_every_two_seconds() {
        let c = owners();
        let t = Instant::now();
        let mut b = Broker::new();
        let w = b.open(t);
        b.attach(w, APP, &c);
        b.handle(w, FromApp::Created { hwnd: 0x100 }, t, &c);
        let click = |b: &mut Broker, at| effects(b.handle(w, FromApp::LocationIndicator, at, &c));
        assert_eq!(click(&mut b, t), vec![Effect::LocationChoice]);
        assert!(click(&mut b, t + Duration::from_millis(500)).is_empty());
        assert_eq!(
            click(&mut b, t + LOCATION_CHOICE_INTERVAL),
            vec![Effect::LocationChoice]
        );
    }

    #[test]
    fn a_report_request_is_passed_on() {
        let c = owners();
        let t = Instant::now();
        let mut b = Broker::new();
        let w = b.open(t);
        b.attach(w, APP, &c);
        b.handle(w, FromApp::Created { hwnd: 0x100 }, t, &c);
        assert_eq!(
            effects(b.handle(w, FromApp::ReportProblem, t, &c)),
            vec![Effect::ReportProblem]
        );
    }

    /// Reads `count` messages that are in the channel at `t`, as the
    /// wiring does; when the last one was handled, or the refusal.
    fn read(
        b: &mut Broker,
        w: WindowId,
        c: &Owners,
        mut t: Instant,
        count: usize,
    ) -> Result<Instant, (Instant, Refusal)> {
        for _ in 0..count {
            while let Pace::After(d) = b.pace(w, t) {
                assert!(d > Duration::ZERO && d < Duration::from_millis(100));
                t += d;
            }
            if let Some(r) = b.handle(w, FromApp::Shown, t, c).refused {
                return Err((t, r));
            }
        }
        Ok(t)
    }

    #[test]
    fn a_flood_is_slowed_down_then_cuts_the_window_off() {
        let c = owners();
        let t = Instant::now();
        let mut b = Broker::new();
        let w = b.open(t);
        b.attach(w, APP, &c);
        b.handle(w, FromApp::Created { hwnd: 0x100 }, t, &c);
        // The burst passes at one instant, what follows at the rate.
        assert_eq!(read(&mut b, w, &c, t, BUDGET_BURST as usize), Ok(t));
        assert!(matches!(b.pace(w, t), Pace::After(_)));
        let (end, refused) = read(&mut b, w, &c, t, 1_000_000).unwrap_err();
        assert_eq!(refused, Refusal::Flood);
        let took = end - t;
        assert!(
            took >= FLOOD_LIMIT && took < FLOOD_LIMIT + Duration::from_secs(1),
            "{took:?}"
        );
        // Time does not bring it back.
        let later = end + Duration::from_secs(60);
        assert_eq!(b.pace(w, later), Pace::Now);
        assert_eq!(
            b.handle(w, FromApp::Shown, later, &c).refused,
            Some(Refusal::CutOff)
        );
    }

    /// sysd got no processor for some seconds while the user resized the
    /// window: what piled up is read, and the window stays.
    #[test]
    fn messages_that_piled_up_are_no_flood() {
        let c = owners();
        let t = Instant::now();
        let mut b = Broker::new();
        let w = b.open(t);
        b.attach(w, APP, &c);
        b.handle(w, FromApp::Created { hwnd: 0x100 }, t, &c);
        // 300 messages a second all the time; none of them read for the
        // first 10 s, and again and again for 4 s.
        let mut now = t;
        let mut read_so_far = 0;
        for round in 1..=20u64 {
            now = now.max(t + Duration::from_secs(round * 10));
            while (now - t).as_secs_f64() * 300.0 - read_so_far as f64 >= 1.0 {
                let waiting = (now - t).as_secs_f64() * 300.0 - read_so_far as f64;
                now = read(&mut b, w, &c, now, waiting as usize).expect("the window stays");
                read_so_far += waiting as usize;
            }
            // Then at the pace they come, up to the next stall.
            while now < t + Duration::from_secs(round * 10 + 6) {
                now += Duration::from_millis(10);
                now = read(&mut b, w, &c, now, 3).expect("the window stays");
                read_so_far += 3;
            }
        }
    }

    #[test]
    fn only_registered_messages_pass_the_filter() {
        assert!(may_accept_from_app(0xC000));
        assert!(may_accept_from_app(0xC123));
        assert!(may_accept_from_app(0xFFFF));
        // WM_CLOSE, WM_SETTEXT, WM_COPYDATA, WM_KEYDOWN, WM_USER, WM_APP.
        for m in [0x0010, 0x000C, 0x004A, 0x0100, 0x0400, 0x8000, 0x1_0000] {
            assert!(!may_accept_from_app(m), "{m:#x}");
        }
    }

    /// Windows' own answer: a window of another process (here the test's
    /// own window, claimed by an app of another pid; and the desktop) or a
    /// handle that is no window is refused; the app's own is taken.
    #[test]
    fn a_bogus_created_window_from_another_process_is_refused() {
        let own = crate::sys::TestWindow::new().unwrap();
        let me = std::process::id();
        let desktop = crate::sys::desktop_window();
        assert_ne!(crate::sys::window_process(desktop), Some(me));
        let bogus: isize = 0x7ffe_1234;
        assert_eq!(crate::sys::window_process(bogus), None);
        let t = Instant::now();
        let mut b = Broker::new();

        let app_pid = me ^ 0x4000_0000;
        for (hwnd, mine) in [(own.0, true), (desktop, false), (bogus, false)] {
            let w = b.open(t);
            b.attach(w, app_pid, &Win32);
            let o = b.handle(w, FromApp::Created { hwnd: hwnd as u64 }, t, &Win32);
            match o.refused {
                Some(Refusal::OtherProcess { owner, .. }) => {
                    assert!(hwnd != bogus);
                    assert_eq!(owner == me, mine);
                }
                Some(Refusal::NotAWindow { hwnd: h }) => assert_eq!(h, bogus),
                r => panic!("{hwnd:#x}: {r:?}"),
            }
            assert_eq!(o.effects, vec![Effect::CutOff]);
            assert_eq!(b.hwnd(w, &Win32), None);
        }

        // The process that owns the window is taken.
        let w = b.open(t);
        b.attach(w, me, &Win32);
        assert_eq!(
            b.handle(w, FromApp::Created { hwnd: own.0 as u64 }, t, &Win32)
                .refused,
            None
        );
        assert_eq!(b.hwnd(w, &Win32), Some(own.0));
        drop(own);
        // Gone: no longer a window of the app.
        assert_eq!(b.hwnd(w, &Win32), None);
    }

    /// A spec with the largest icon goes through the pipe in one frame; an
    /// app that does not read fills the queue, and the link says so
    /// instead of blocking.
    #[test]
    fn the_queued_link_carries_a_full_spec_and_never_blocks() {
        let spec = proto::Spec {
            title: "Notes".into(),
            activity: to_proto::activity(&Default::default()),
            caption_color: None,
            splash: None,
            client_size: None,
            size_preset: proto::SizePreset::PhonePortrait,
            placement: None,
            no_activate: false,
            app_user_model_id: "Andruna.App.org.example.notes".into(),
            icon: vec![7; proto::MAX_ICON_BYTES],
            starting_window: None,
            bottom_bar: true,
            chrome_text: proto::ChromeText::default(),
            settings: proto::Settings::default(),
        };
        let (mut r, w) = io::pipe().unwrap();
        let link = QueuedLink::start(w, 1).unwrap();
        link.send(&ToApp::Spec(Box::new(spec.clone()))).unwrap();
        link.send(&ToApp::Focus).unwrap();
        match proto::recv_to_app(&mut r).unwrap() {
            Some(ToApp::Spec(s)) => assert_eq!(*s, spec),
            m => panic!("{m:?}"),
        }
        assert_eq!(proto::recv_to_app(&mut r).unwrap(), Some(ToApp::Focus));

        // Nobody reads: the writer blocks in the pipe, the queue fills,
        // and send refuses at once.
        let mut full = None;
        for i in 0..LINK_QUEUE * 4 {
            if let Err(e) = link.send(&ToApp::Spec(Box::new(spec.clone()))) {
                full = Some((i, e.kind()));
                break;
            }
        }
        let (i, kind) = full.expect("the queue never filled");
        assert!(i <= LINK_QUEUE + 2, "{i}");
        assert_eq!(kind, io::ErrorKind::WouldBlock);
        // The reader goes: the writer ends, the link is closed.
        drop(r);
        let end = Instant::now() + Duration::from_secs(5);
        while link.send(&ToApp::Focus).is_ok() || Instant::now() < end {
            if link
                .send(&ToApp::Focus)
                .is_err_and(|e| e.kind() == io::ErrorKind::BrokenPipe)
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the link did not close");
    }

    /// An app that does not read loses updates of its accessibility tree,
    /// not what its window is told.
    #[test]
    fn accessibility_updates_leave_room_for_the_rest() {
        let (_r, w) = io::pipe().unwrap();
        let link = QueuedLink::start(w, 1).unwrap();
        // Larger than the pipe: the writer blocks in the first one.
        let update = ToApp::Accessibility(andruna_ipc::broker::Secret::new(vec![0; 64 << 10]));
        let refused = (0..LINK_QUEUE * 4)
            .find_map(|_| link.send(&update).err())
            .expect("the queue never filled");
        assert_eq!(refused.kind(), io::ErrorKind::WouldBlock);
        for i in 0..LINK_QUEUE / 2 {
            assert!(link.send(&ToApp::Focus).is_ok(), "{i}");
        }
        assert!(link.send(&update).is_err());
    }

    #[test]
    fn serve_ends_on_a_broken_frame() {
        let mut bytes = Vec::new();
        proto::send(&mut bytes, &FromApp::Created { hwnd: 0x100 }.encode()).unwrap();
        proto::send(&mut bytes, &FromApp::Shown.encode()).unwrap();
        let mut got = Vec::new();
        serve(&bytes[..], |m| {
            got.push(m);
            true
        })
        .unwrap();
        assert_eq!(got, vec![FromApp::Created { hwnd: 0x100 }, FromApp::Shown]);

        // Out of range (validated on reading): an error.
        let mut bytes = Vec::new();
        proto::send(&mut bytes, &FromApp::Created { hwnd: 0 }.encode()).unwrap();
        assert!(serve(&bytes[..], |_| true).is_err());
        // The broker said stop.
        let mut bytes = Vec::new();
        proto::send(&mut bytes, &FromApp::Shown.encode()).unwrap();
        assert!(serve(&bytes[..], |_| false).is_err());
    }
}
