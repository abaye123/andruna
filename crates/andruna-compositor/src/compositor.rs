//! The compositor: one thread that owns the task windows, their
//! DirectComposition trees and their input.
//!
//! [`Compositor::start`] starts the thread and returns a handle for
//! commands (create a window, add a surface, ...) and a receiver of
//! [`Event`]s (configuration changes, input, close requests). In sysd the
//! activity manager drives the handle; the test host and the tests drive
//! it directly.
//!
//! Windows sends some messages synchronously from inside Win32 calls the
//! compositor makes (resizing sends `WM_GETMINMAXINFO`, `WM_NCCALCSIZE`,
//! `WM_SIZE`). Those are handled without the compositor state (frame and
//! hit testing are stateless; the minimum size is kept aside), and a
//! layout pass is posted for later, so the state is never borrowed twice.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use crate::android::keycode;
use crate::app_drag::{AppDrag, DragMotion};
use crate::channel::InputPublisher;
use crate::chrome::{self, Button, ChromeLayout, ChromeText, LocationLight, LocationUse};
use crate::clock;
use crate::config::{
    self, ActivitySpec, CAPTION_HEIGHT_DIP, DeviceTraits, WindowLayout, WindowMetrics,
};
use crate::display_event::{Connection as DisplayEventConnection, DisplayEventServer};
use crate::drive::{Point, Step};
use crate::editor_wait::{EditorWait, FOCUS_WAIT_NS};
use crate::geom::{Rect, Size};
use crate::input::joystick::{JoystickConfig, Stick, TouchMix};
use crate::input::kcm::{self, Mods};
use crate::input::keys::{self, KeyTracker, SCAN_PAUSE, system_back};
use crate::input::pointer::{
    PointerFrame, PointerKind, PointerSample, PointerTracker, SCROLL_DP_PER_DETENT, SwipeBack,
    TouchpadGestures, TouchpadUpdate,
};
use crate::input::{ImeEvent, InputEvent};
use crate::sys::gfx::{
    Bar, Caption, GLYPH_BACK, GLYPH_BACK_RTL, GLYPH_FIT, GLYPH_LOCATION, GLYPH_REPORT, Gfx, Glyph,
    Image, Layer, Rgb, SurfaceVisual, WindowTree,
};
use crate::sys::shm::EventWatch;
use crate::sys::toast::Tooltip;
use crate::sys::touch_keyboard::{WM_APP_TOUCH_KEYBOARD, WindowsPane};
use crate::sys::win::{self, Hwnd, Msg};
use crate::sys::{capture, dmanip, ime, pointer, shell, uia, uia_app, vsync};
use crate::touch_keyboard::{self, Cover, Keyboard, Pane};
use crate::wire::{ChildGeometry, SurfaceMessage, WireConfiguration};

pub use crate::sys::vsync::TargetId;

/// A task window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WindowId(pub u64);

/// A surface (a visual) in a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SurfaceId(pub u64);

/// The splash's colors in one of Windows' app modes, 0xRRGGBB.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SplashColors {
    /// `windowSplashScreenBackground`, else `windowBackground`; white or
    /// dark gray ([`SPLASH_LIGHT`], [`SPLASH_DARK`]) when absent.
    pub background: Option<u32>,
    /// `windowSplashScreenIconBackgroundColor`: a disc behind the icon.
    pub icon_background: Option<u32>,
}

/// The splash shown until the app's first frame: what Android's starting
/// window shows (ADR 0165). The launcher's starting window and the task
/// window draw the same splash, so the one replaces the other unseen.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Splash {
    /// The app icon, premultiplied BGRA.
    pub icon: Option<Image>,
    /// The colors in light mode.
    pub light: SplashColors,
    /// The colors in dark mode.
    pub dark: SplashColors,
}

/// The splash background without a color from the app's theme, in light
/// and in dark mode.
pub const SPLASH_LIGHT: u32 = 0xFF_FFFF;
pub const SPLASH_DARK: u32 = 0x20_2020;

/// The size the splash icon is loaded at (it is drawn at 160 dp).
pub const SPLASH_ICON_PX: u32 = 256;

impl Splash {
    /// The splash of an app: its icon (an `.ico` file) and colors.
    pub fn load(icon: Option<&std::path::Path>, light: SplashColors, dark: SplashColors) -> Self {
        Self {
            icon: icon.and_then(|p| match shell::icon_image(p, SPLASH_ICON_PX) {
                Ok(i) => Some(i),
                Err(e) => {
                    eprintln!("andruna-compositor: splash icon {}: {e}", p.display());
                    None
                }
            }),
            light,
            dark,
        }
    }

    /// [`Splash::load`] from an `.ico` file's bytes (a window drawn in the
    /// app's process, which cannot read the package's files; ADR 0172).
    pub fn from_ico(icon: Option<&[u8]>, light: SplashColors, dark: SplashColors) -> Self {
        Self {
            icon: icon.and_then(|b| match shell::icon_image_bytes(b, SPLASH_ICON_PX) {
                Ok(i) => Some(i),
                Err(e) => {
                    eprintln!("andruna-compositor: splash icon: {e}");
                    None
                }
            }),
            light,
            dark,
        }
    }

    /// The background and icon background in the app mode.
    pub fn colors(&self, night: bool) -> (u32, Option<u32>) {
        let c = if night { self.dark } else { self.light };
        let default = if night { SPLASH_DARK } else { SPLASH_LIGHT };
        (c.background.unwrap_or(default), c.icon_background)
    }
}

/// A launcher's starting window that a task window replaces (ADR 0165).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StartingWindow {
    /// Its window handle.
    pub hwnd: isize,
    /// The process it must belong to (the launcher that asked).
    pub pid: u32,
}

/// What a new task window shows.
#[derive(Clone, Debug, Default)]
pub struct WindowSpec {
    pub title: String,
    pub activity: ActivitySpec,
    /// The color the app requests for its status bar (title bar), 0xRRGGBB.
    pub caption_color: Option<u32>,
    pub splash: Option<Splash>,
    /// Client size in pixels instead of the default size (tests).
    pub client_size: Option<Size>,
    /// The size the window opens at when it has no `placement` (ADR
    /// 0109); an activity that requests an orientation turns it.
    pub size_preset: config::SizePreset,
    /// Where the user left the app's window last time (ADR 0109): the
    /// window opens there, on the monitor at that position, its size in
    /// DIP at that monitor's scale, kept inside the work area.
    pub placement: Option<config::Placement>,
    /// Show without taking focus.
    pub no_activate: bool,
    /// The AppUserModelID (`Andruna.App.<package>`, ADR 0034): the taskbar
    /// groups the app's windows under it and matches its Start menu
    /// shortcut.
    pub app_user_model_id: Option<String>,
    /// The app's `.ico` file: caption, Alt+Tab and taskbar icon.
    pub icon: Option<std::path::PathBuf>,
    /// The same icon as the `.ico` file's bytes, used when `icon` is
    /// `None`: a window drawn in the app's process, which cannot read the
    /// package's files (ADR 0172).
    pub icon_bytes: Option<Arc<[u8]>>,
    /// The launcher's starting window this window replaces (ADR 0165):
    /// the window opens hidden at its place and shows over it with the
    /// app's first frame (or after [`STARTING_REVEAL_MS`]); when the
    /// starting window goes away first (the user closed it), the window
    /// reports [`Event::CloseRequested`].
    pub starting_window: Option<StartingWindow>,
    /// A bottom bar with a back button below the app's window (ADR 0145);
    /// the app's window is the client area above it.
    pub bottom_bar: bool,
    /// The chrome's names and tooltips in the UI language, and whether it
    /// reads right to left.
    pub chrome_text: ChromeText,
    /// The arrow keys as a touch joystick (ADR 0228); `None`: off.
    pub joystick: Option<JoystickConfig>,
    /// The two-finger touchpad swipe that goes back (ADR 0290).
    pub swipe_back: SwipeBack,
}

/// A drag the window's app starts ([`Compositor::start_drag`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DragSpec {
    /// The Android device and pointer id whose gesture drags.
    pub device: i32,
    pub pointer: i32,
    /// The child surface (ADR 0120) with the picture shown at the pointer.
    /// The drag owns it from its start on: what the app still says of it
    /// does not matter, and it goes when the drag ends. `None`: no
    /// picture.
    pub shadow: Option<SurfaceId>,
    /// The picture's pixel at the pointer.
    pub hot: (i32, i32),
    /// 0 to 1.
    pub opacity: f32,
}

/// What the compositor reports.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The window's configuration (first layout, or a change). `changes`
    /// is the `ActivityInfo.CONFIG_*` mask, 0 for the first one.
    Configuration {
        window: WindowId,
        layout: WindowLayout,
        changes: u32,
    },
    /// The window moved to another display (also sent for its first
    /// one): the monitor's size in pixels, its DPI and refresh period.
    Display {
        window: WindowId,
        target: Option<TargetId>,
        dpi: u32,
        size: Size,
        refresh_period_ns: Option<i64>,
    },
    /// Input for the window (when no input channel is attached).
    /// `delivered_ns` is when the compositor produced it, on the uptime
    /// clock.
    Input {
        window: WindowId,
        event: InputEvent,
        delivered_ns: i64,
    },
    /// Committed text for the focused editor's input connection (the
    /// input services): `id` comes back through
    /// [`Compositor::ime_committed`] once the editor took it, and key
    /// events typed after it wait until then, so both arrive in the order
    /// they were typed.
    ImeCommit {
        window: WindowId,
        id: u32,
        text: String,
    },
    /// The keyboard layout changed: Android key character map overlay.
    KeyboardLayout {
        layout: isize,
        kcm: String,
    },
    /// The user moved or resized the window (a drag, Snap, or any move
    /// the compositor did not make itself); not sent while the window is
    /// minimized or maximized (ADR 0109).
    Placement {
        window: WindowId,
        placement: config::Placement,
    },
    /// The user asked to close the window (Android decides what happens).
    CloseRequested {
        window: WindowId,
    },
    /// The user clicked (or invoked) the location indicator: the manual
    /// location choice opens for the window's app (ADR 0136, ADR 0145).
    LocationIndicator {
        window: WindowId,
    },
    /// The user clicked (or invoked) the title bar's report button, or
    /// chose "Report a problem" in the window menu (ADR 0261).
    ReportProblem {
        window: WindowId,
    },
    /// The user clicked the joystick's new center after choosing "Set
    /// stick position" in the window menu (ADR 0228): fractions of the
    /// app's window width and height. The window uses it at once.
    JoystickAnchor {
        window: WindowId,
        x: f32,
        y: f32,
    },
    Destroyed {
        window: WindowId,
    },
    /// What the pointer of a drag the app started did
    /// ([`Compositor::start_drag`]).
    Drag {
        window: WindowId,
        motion: DragMotion,
    },
    /// The touch keyboard came, went or covers another part of the window,
    /// or the answer to [`Compositor::show_touch_keyboard`] number `asked`
    /// (0: none yet), the last one the window handled (ADR 0271).
    TouchKeyboard {
        window: WindowId,
        asked: u32,
        cover: Cover,
    },
    /// A window that replaces a starting window was shown over it
    /// ([`WindowSpec::starting_window`]); the starting window can go.
    Shown {
        window: WindowId,
    },
    /// A reply from the app on the window's `InputChannel` (ADR 0053):
    /// finished signals with their latency, frame timelines, or the app
    /// closing its end.
    InputReply {
        window: WindowId,
        reply: crate::input_channel::Reply,
    },
    /// The producer of a surface (through the window's channel) presented
    /// a buffer of a new size or orientation; the first one of a surface
    /// is its first frame. `at_ns` is when the compositor applied it, on
    /// the uptime clock.
    SurfacePresented {
        window: WindowId,
        surface: SurfaceId,
        width: u32,
        height: u32,
        bottom_up: bool,
        at_ns: i64,
    },
}

enum Cmd {
    CreateWindow(Box<WindowSpec>, Sender<io::Result<WindowId>>),
    CreateSurface {
        window: WindowId,
        z: i32,
        rect: Rect,
        reply: Sender<io::Result<(SurfaceId, crate::surface::SurfaceHandle)>>,
    },
    AddAppSurface {
        window: WindowId,
        z: i32,
        rect: Rect,
        /// `None`: this process.
        process: Option<usize>,
        translucent: bool,
        reply: Sender<io::Result<SurfaceId>>,
    },
    MoveSurface(WindowId, SurfaceId, i32, i32),
    SetSurfaceDim(WindowId, SurfaceId, f32),
    RemoveSurface(WindowId, SurfaceId),
    OfferSurface {
        window: WindowId,
        surface: SurfaceId,
        process: Option<usize>,
        reply: Sender<io::Result<()>>,
    },
    ResizeSurface(WindowId, SurfaceId, u32, u32),
    SetSurfaceOrientation(WindowId, SurfaceId, Option<u32>),
    SetCaptionColor(WindowId, Option<u32>),
    SetJoystick(WindowId, Option<JoystickConfig>),
    SetSwipeBack(WindowId, SwipeBack),
    PickJoystickAnchor(WindowId),
    SetActivity(WindowId, ActivitySpec),
    SetAppProcess(WindowId, usize),
    SetTitle(WindowId, String),
    SetIcon(WindowId, Vec<u8>),
    LocationUsed(WindowId, LocationUse),
    /// The window's app makes its child windows itself (ADR 0172).
    ClipChildWindows(WindowId),
    /// Input straight into the window's input path (ADR 0164).
    Drive(WindowId, Step, Sender<io::Result<()>>),
    /// Whether the window's input is all handled (`None`: no window).
    InputIdle(WindowId, Sender<Option<bool>>),
    StartDrag(WindowId, DragSpec, Sender<Option<(i32, i32)>>),
    EndDrag(WindowId),
    ShowTouchKeyboard(WindowId, u32, bool),
    SetTouchKeyboard(WindowId, Box<dyn Pane + Send>),
    TouchKeyboardChanged(WindowId),
    FirstFrame(WindowId),
    SetImeCaret(WindowId, Rect),
    FinishComposition(WindowId),
    AttachInput(WindowId, Box<InputPublisher>),
    OfferInputChannel {
        window: WindowId,
        process: Option<usize>,
        reply: Sender<io::Result<()>>,
    },
    CreateInputChannel(
        WindowId,
        Option<u64>,
        Sender<io::Result<andruna_seqpacket::SeqPacket>>,
    ),
    FocusInputChannel(WindowId, Option<u64>),
    EditorReady(WindowId),
    TouchMode(WindowId, bool),
    InputMethod(WindowId, ImeEvent),
    CreateChildInput(
        WindowId,
        Sender<io::Result<(u64, andruna_seqpacket::SeqPacket)>>,
    ),
    BindChildInput {
        window: WindowId,
        id: u64,
        surface: Option<SurfaceId>,
        frame: Rect,
        flags: crate::child_input::ChildFlags,
    },
    RemoveChildInput(WindowId, u64),
    UnplaceChildInput(WindowId, u64),
    SetClientSize(WindowId, Size),
    Maximize(WindowId, bool),
    Close(WindowId),
    Screenshot(WindowId, Sender<io::Result<Image>>),
    Layout(WindowId, Sender<Option<WindowLayout>>),
    Native(WindowId, Sender<Option<isize>>),
    Focus(WindowId, Sender<bool>),
    ImeCommitted(u32),
    Quit,
}

const WM_APP_CMD: u32 = 0x8000 + 1;
const WM_APP_RELAYOUT: u32 = 0x8000 + 2;
/// A window's app sent something on its channel.
const WM_APP_CHANNEL: u32 = 0x8000 + 3;
/// Shows a window that replaces a starting window.
const WM_APP_REVEAL: u32 = 0x8000 + 4;
/// Posted to a window that got the focus on a PC with a touch screen.
const WM_APP_NEED_KEYBOARD: u32 = 0x8000 + 5;
/// Ends the input method's composition, which began in another editor.
const WM_APP_END_COMPOSITION: u32 = 0x8000 + 8;
/// Windows' accent color changed (`WM_DWMCOLORIZATIONCOLORCHANGED`).
const WM_DWMCOLORIZATIONCOLORCHANGED: u32 = 0x0320;
const SPLASH_TIMER: usize = 1;
/// Shows or hides the chrome's tooltip.
const TOOLTIP_TIMER: usize = 3;
/// Turns the location indicator off when its time is up.
const LOCATION_TIMER: usize = 4;
const SPLASH_FADE_MS: u32 = 200;
/// Checks that the starting window a hidden task window replaces is
/// still there.
const STARTING_POLL_TIMER: usize = 5;
const STARTING_POLL_MS: u32 = 100;
/// Shows a task window that replaces a starting window although the app
/// has not drawn yet.
const STARTING_REVEAL_TIMER: usize = 6;
/// How long a hidden task window waits for the app's first frame.
pub const STARTING_REVEAL_MS: u32 = 20_000;
/// Pulls a touchpad gesture's updates while it runs.
const TOUCHPAD_TIMER: usize = 7;
/// Reports the last move of the app's drag (ADR 0274).
const DRAG_TIMER: usize = 8;
/// Ends the wait for a touch keyboard that is to come or go (ADR 0271).
const KEYBOARD_TIMER: usize = 9;
const KEYBOARD_WAIT_MS: u32 = 1500;
/// Looks where the touch keyboard is, while it shows.
const KEYBOARD_PLACE_TIMER: usize = 10;
const KEYBOARD_PLACE_MS: u32 = 300;
/// About a frame; Windows' timers round it up to their resolution.
const TOUCHPAD_UPDATE_MS: u32 = 8;
/// How long a touchpad contact may show nothing before the pulling stops.
const TOUCHPAD_IDLE: Duration = Duration::from_millis(500);
/// Set to `0`, touchpad gestures stay Windows' wheel messages (a pinch is
/// then Ctrl+wheel, a scroll to the app).
pub const TOUCHPAD_GESTURES_ENV: &str = "ANDRUNA_TOUCHPAD_GESTURES";

/// The handle to the compositor thread.
pub struct Compositor {
    tx: Sender<Cmd>,
    thread: u32,
    join: Option<std::thread::JoinHandle<()>>,
    /// Whether the thread uses the WARP software renderer.
    pub software: bool,
    /// Whether the thread draws with the [`SharedDevice`] it was given.
    pub shared_device: bool,
}

/// A Direct3D 11 device the compositor draws with instead of a device of
/// its own: the device another user in the process (ANGLE in an app
/// process) draws with, created with BGRA support (ADR 0172).
pub struct SharedDevice {
    device: windows::Win32::Graphics::Direct3D11::ID3D11Device,
    warp: bool,
}

// SAFETY: an ID3D11Device is free-threaded; the compositor thread uses its
// immediate context under the device's lock (`Gfx::on`).
unsafe impl Send for SharedDevice {}

impl SharedDevice {
    /// `device` must have been created with
    /// `D3D11_CREATE_DEVICE_BGRA_SUPPORT`; `warp` says whether it is WARP.
    pub fn new(device: windows::Win32::Graphics::Direct3D11::ID3D11Device, warp: bool) -> Self {
        SharedDevice { device, warp }
    }
}

impl Compositor {
    /// Starts the compositor thread, with a Direct3D device of its own.
    pub fn start() -> io::Result<(Compositor, Receiver<Event>)> {
        Compositor::start_on(None)
    }

    /// Starts the compositor thread, drawing with `device` when given (and
    /// not removed), else with a device of its own.
    pub fn start_on(device: Option<SharedDevice>) -> io::Result<(Compositor, Receiver<Event>)> {
        let (tx, rx) = mpsc::channel::<Cmd>();
        let (etx, erx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let join = std::thread::Builder::new()
            .name("compositor".into())
            .spawn(move || run(rx, etx, ready_tx, device))?;
        let (thread, software, shared_device) = ready_rx
            .recv()
            .map_err(|_| io::Error::other("compositor thread failed"))??;
        Ok((
            Compositor {
                tx,
                thread,
                join: Some(join),
                software,
                shared_device,
            },
            erx,
        ))
    }

    fn send(&self, c: Cmd) -> io::Result<()> {
        self.tx
            .send(c)
            .map_err(|_| io::Error::other("compositor stopped"))?;
        if win::post_thread(self.thread, WM_APP_CMD) {
            Ok(())
        } else {
            Err(io::Error::other("compositor stopped"))
        }
    }

    fn call<T>(&self, f: impl FnOnce(Sender<T>) -> Cmd) -> io::Result<T> {
        let (tx, rx) = mpsc::channel();
        self.send(f(tx))?;
        rx.recv_timeout(Duration::from_secs(30))
            .map_err(|_| io::Error::other("compositor did not answer"))
    }

    /// Opens a task window (shown at once, with its splash if any).
    pub fn create_window(&self, spec: WindowSpec) -> io::Result<WindowId> {
        self.call(|r| Cmd::CreateWindow(Box::new(spec), r))?
    }

    /// Adds a surface at `rect` (app pixels) with z order `z`. The handle
    /// is a composition surface handle in this process, owned by the
    /// caller: duplicate it into the producer, then close it.
    pub fn create_surface(
        &self,
        window: WindowId,
        z: i32,
        rect: Rect,
    ) -> io::Result<(SurfaceId, crate::surface::SurfaceHandle)> {
        self.call(|reply| Cmd::CreateSurface {
            window,
            z,
            rect,
            reply,
        })?
    }

    /// [`Compositor::create_surface`] and [`Compositor::offer_surface`] in
    /// one step, for a producer in another process: the surface is added
    /// and handed to `process` (a process handle with
    /// `PROCESS_DUP_HANDLE`) on the window's channel; no copy of its
    /// handle stays with the caller. A `translucent` surface's producer
    /// presents premultiplied alpha; otherwise alpha is ignored.
    pub fn add_app_surface(
        &self,
        window: WindowId,
        z: i32,
        rect: Rect,
        process: usize,
        translucent: bool,
    ) -> io::Result<SurfaceId> {
        self.call(|reply| Cmd::AddAppSurface {
            window,
            z,
            rect,
            process: Some(process),
            translucent,
            reply,
        })?
    }

    /// [`Compositor::add_app_surface`] for a producer in this process (an
    /// app that runs its own window, ADR 0172): the surface goes to the
    /// window's channel with a handle of this process; nothing crosses to
    /// another process.
    pub fn add_own_surface(
        &self,
        window: WindowId,
        z: i32,
        rect: Rect,
        translucent: bool,
    ) -> io::Result<SurfaceId> {
        self.call(|reply| Cmd::AddAppSurface {
            window,
            z,
            rect,
            process: None,
            translucent,
            reply,
        })?
    }

    pub fn move_surface(&self, w: WindowId, s: SurfaceId, x: i32, y: i32) -> io::Result<()> {
        self.send(Cmd::MoveSurface(w, s, x, y))
    }

    /// Dims what is below a surface (a window with `FLAG_DIM_BEHIND`, its
    /// `dimAmount`; 0: no dim): black at that opacity over the whole app
    /// area, just below the surface. Only the topmost surface that dims
    /// shows its dim, as the window manager keeps one dim layer per task.
    pub fn set_surface_dim(&self, w: WindowId, s: SurfaceId, amount: f32) -> io::Result<()> {
        self.send(Cmd::SetSurfaceDim(w, s, amount))
    }

    pub fn remove_surface(&self, w: WindowId, s: SurfaceId) -> io::Result<()> {
        self.send(Cmd::RemoveSurface(w, s))
    }

    /// Hands a surface to the app on the window's channel (attached with
    /// [`Compositor::attach_input`]): duplicates its composition surface
    /// handle into `process` (a process handle with `PROCESS_DUP_HANDLE`,
    /// valid until this returns; `None`: this process) and sends
    /// [`SurfaceMessage::Attach`] with the handle value there and the
    /// surface's size. The app owns that handle from then on.
    pub fn offer_surface(
        &self,
        window: WindowId,
        surface: SurfaceId,
        process: Option<usize>,
    ) -> io::Result<()> {
        self.call(|reply| Cmd::OfferSurface {
            window,
            surface,
            process,
            reply,
        })?
    }

    /// The buffer size the window wants for a surface (after a
    /// configuration change): sent to its producer as
    /// [`SurfaceMessage::Resize`]; the producer resizes its swap chain at
    /// its next frame.
    pub fn resize_surface(
        &self,
        w: WindowId,
        s: SurfaceId,
        width: u32,
        height: u32,
    ) -> io::Result<()> {
        self.send(Cmd::ResizeSurface(w, s, width, height))
    }

    /// How an in-process producer stores its buffers: `Some(height)` for
    /// bottom-up content (OpenGL), `None` for top-down. Producers on the
    /// window's channel report it with [`SurfaceMessage::Presented`].
    pub fn set_surface_orientation(
        &self,
        w: WindowId,
        s: SurfaceId,
        bottom_up_height: Option<u32>,
    ) -> io::Result<()> {
        self.send(Cmd::SetSurfaceOrientation(w, s, bottom_up_height))
    }

    /// The title bar color (the app's status bar color), or the backdrop.
    /// The window's activity as its manifest declares it (resizability,
    /// minimum size, orientation, aspect limits, target SDK; ADR 0031),
    /// known once the framework parsed the package. A non-resizable
    /// activity gets its fixed content size (size compatibility mode) and
    /// a window without a resize border; the window is laid out again,
    /// which reports a configuration change when one results.
    pub fn set_activity(&self, w: WindowId, activity: ActivitySpec) -> io::Result<()> {
        self.send(Cmd::SetActivity(w, activity))
    }

    /// The window's app process (a handle with `PROCESS_DUP_HANDLE` the
    /// caller keeps open while the app runs): handles the app asks for on
    /// the window channel (display event connections, ADR 0087) are
    /// duplicated into it. Also taken from the first surface or input
    /// channel offered with a process.
    pub fn set_app_process(&self, w: WindowId, process: usize) -> io::Result<()> {
        self.send(Cmd::SetAppProcess(w, process))
    }

    pub fn set_caption_color(&self, w: WindowId, rgb: Option<u32>) -> io::Result<()> {
        self.send(Cmd::SetCaptionColor(w, rgb))
    }

    /// Sets which way a two-finger touchpad swipe goes back (ADR 0290).
    pub fn set_swipe_back(&self, w: WindowId, s: SwipeBack) -> io::Result<()> {
        self.send(Cmd::SetSwipeBack(w, s))
    }

    /// Turns the window's joystick on with `j` or off (`None`; ADR 0228).
    /// A finger the stick holds down lifts when it goes off.
    pub fn set_joystick(&self, w: WindowId, j: Option<JoystickConfig>) -> io::Result<()> {
        self.send(Cmd::SetJoystick(w, j.map(JoystickConfig::clamped)))
    }

    /// The next click or touch in the app's window sets the joystick's
    /// center ([`Event::JoystickAnchor`]) instead of reaching the app, as
    /// after "Set stick position" in the window menu. Nothing when the
    /// joystick is off.
    pub fn pick_joystick_anchor(&self, w: WindowId) -> io::Result<()> {
        self.send(Cmd::PickJoystickAnchor(w))
    }

    /// One synthetic touch for `w`'s app (sysd's test automation): it goes
    /// through the window's touch tracking and InputChannel as Windows'
    /// touch input does, without the window having to be in front.
    /// `action` is 0 down, 1 move, 2 up; `x`, `y` are the app's window
    /// coordinates in pixels. See [`Compositor::drive`].
    pub fn inject_touch(&self, w: WindowId, action: u8, x: f32, y: f32) -> io::Result<()> {
        if action > 2 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "action is 0, 1 or 2",
            ));
        }
        self.drive(
            w,
            Step::Touch(vec![crate::drive::Contact {
                id: 0,
                at: Point::app(x, y),
                down: action != 2,
            }]),
        )
    }

    /// Input for `w`'s app straight into the window's input path, as if
    /// it came from Windows' input stack but without it (ADR 0164): no
    /// foreground change, no activation, the cursor stays. See
    /// [`crate::drive`]; [`crate::drive::perform`] runs whole gestures.
    pub fn drive(&self, w: WindowId, step: Step) -> io::Result<()> {
        self.call(|r| Cmd::Drive(w, step, r))?
    }

    /// Whether every input event sent to the window's app was handled
    /// (each InputChannel has its finished signals, committed text was
    /// taken). An error when the window does not exist.
    pub fn input_idle(&self, w: WindowId) -> io::Result<bool> {
        self.call(|r| Cmd::InputIdle(w, r))?
            .ok_or_else(|| io::Error::other("no such window"))
    }

    /// The gesture in progress on `w` becomes a drag of its app
    /// (`View.startDragAndDrop`, ADR 0274): the app's window gets its
    /// `ACTION_CANCEL`, the shadow shows above all of the app's content
    /// and follows the pointer, and [`Event::Drag`] says where that is,
    /// until [`Compositor::end_drag`]. Returns the pointer's place in the
    /// app's pixels, or `None` when there is no drag: the pointer named is
    /// not down, the shadow is no surface of the app's, or another drag
    /// has not ended.
    pub fn start_drag(&self, w: WindowId, d: DragSpec) -> io::Result<Option<(i32, i32)>> {
        self.call(|r| Cmd::StartDrag(w, d, r))
    }

    /// The window's app asks for the touch keyboard or lets go of it
    /// (`WindowInsets.Type.ime()`, ADR 0271), with a number of its own.
    /// [`Event::TouchKeyboard`] says what came of it: the keyboard opens
    /// only after a tap with a finger or a pen, and when Windows agrees.
    pub fn show_touch_keyboard(&self, w: WindowId, asked: u32, show: bool) -> io::Result<()> {
        self.send(Cmd::ShowTouchKeyboard(w, asked, show))
    }

    /// Gives the window another touch keyboard than Windows' (tests); its
    /// changes are told with [`Compositor::touch_keyboard_changed`].
    pub fn set_touch_keyboard(&self, w: WindowId, pane: Box<dyn Pane + Send>) -> io::Result<()> {
        self.send(Cmd::SetTouchKeyboard(w, pane))
    }

    /// The keyboard of [`Compositor::set_touch_keyboard`] changed.
    pub fn touch_keyboard_changed(&self, w: WindowId) -> io::Result<()> {
        self.send(Cmd::TouchKeyboardChanged(w))
    }

    /// The window's drag is over: its shadow goes. When the pointer is
    /// still down, the rest of its gesture does not reach the app.
    pub fn end_drag(&self, w: WindowId) -> io::Result<()> {
        self.send(Cmd::EndDrag(w))
    }

    /// The window's app used the device's location (sysd's location
    /// broker): the location indicator shows while it does (ADR 0145).
    pub fn location_used(&self, w: WindowId, u: LocationUse) -> io::Result<()> {
        self.send(Cmd::LocationUsed(w, u))
    }

    /// The window's app creates child windows (its WebViews, ADR 0116) in
    /// the window itself, without asking to adopt them (the app's own task
    /// window, ADR 0172): the app gets the occluder rectangles from now
    /// on, as after an adoption.
    pub fn clip_child_windows(&self, w: WindowId) -> io::Result<()> {
        self.send(Cmd::ClipChildWindows(w))
    }

    pub fn set_title(&self, w: WindowId, title: &str) -> io::Result<()> {
        self.send(Cmd::SetTitle(w, title.to_owned()))
    }

    /// The window's icon from an `.ico` file's bytes; empty: the one of its
    /// [`WindowSpec`] again. Bytes that are no icon change nothing.
    pub fn set_icon(&self, w: WindowId, ico: &[u8]) -> io::Result<()> {
        self.send(Cmd::SetIcon(w, ico.to_vec()))
    }

    /// The app drew its first frame: the splash fades out.
    pub fn first_frame(&self, w: WindowId) -> io::Result<()> {
        self.send(Cmd::FirstFrame(w))
    }

    /// Where the focused text field's cursor is (window pixels), for the
    /// IME's candidate window.
    pub fn set_ime_caret(&self, w: WindowId, caret: Rect) -> io::Result<()> {
        self.send(Cmd::SetImeCaret(w, caret))
    }

    /// Commits the IME composition (`finishComposingText`).
    pub fn finish_composition(&self, w: WindowId) -> io::Result<()> {
        self.send(Cmd::FinishComposition(w))
    }

    /// Gives the window an `InputChannel` (ADR 0053) and sends the app's
    /// end on the window's channel ([`Compositor::attach_input`]) as
    /// [`SurfaceMessage::InputChannel`], duplicated into `process` (a
    /// process handle with `PROCESS_DUP_HANDLE`; `None`: this process).
    /// Key, motion and focus events then go to the app as Android's
    /// `InputMessage`s for libinput's `InputConsumer`; IME events still
    /// come out as [`Event::Input`] (they belong to the input method
    /// service). Replies come out as [`Event::InputReply`].
    pub fn offer_input_channel(&self, window: WindowId, process: Option<usize>) -> io::Result<()> {
        self.call(|reply| Cmd::OfferInputChannel {
            window,
            process,
            reply,
        })?
    }

    /// Gives the window an `InputChannel` and returns the app's end, for a
    /// host that passes it on itself (an inherited handle, Binder). With
    /// `id` the window's keys and focus go where
    /// [`Compositor::focus_input_channel`] says, and to no channel before;
    /// without, to the newest one.
    pub fn create_input_channel(
        &self,
        window: WindowId,
        id: Option<u64>,
    ) -> io::Result<andruna_seqpacket::SeqPacket> {
        self.call(|reply| Cmd::CreateInputChannel(window, id, reply))?
    }

    /// Which of the window's `InputChannel`s (its `id`) has the focus and
    /// gets the keys: that of the activity in front, once its window is laid
    /// out. `None`: no activity is ready, and keys wait for the next one, up
    /// to 5 seconds, as in Android's dispatcher.
    pub fn focus_input_channel(&self, window: WindowId, id: Option<u64>) -> io::Result<()> {
        self.send(Cmd::FocusInputChannel(window, id))
    }

    /// An editor of the window's app has started its input connection. After
    /// the focus moved to another of the app's windows, text waits for this
    /// report, up to a second from when that window handled its focus event
    /// and 5 seconds in all: until then the connection may be the one of
    /// the window that lost the focus.
    pub fn editor_ready(&self, window: WindowId) -> io::Result<()> {
        self.send(Cmd::EditorReady(window))
    }

    /// Whether windows are in touch mode now, for each of the app's windows
    /// in this one that has an `InputChannel`, as Android's dispatcher tells
    /// every window of a change.
    pub fn set_touch_mode(&self, window: WindowId, on: bool) -> io::Result<()> {
        self.send(Cmd::TouchMode(window, on))
    }

    /// What an input method does to the window's text, as from Windows'
    /// `WM_IME_COMPOSITION`: for harnesses, beside [`Compositor::drive`].
    pub fn input_method(&self, window: WindowId, event: ImeEvent) -> io::Result<()> {
        self.send(Cmd::InputMethod(window, event))
    }

    /// An `InputChannel` for a further window of the task window (a dialog,
    /// a popup; ADR 0108), and its id; it gets input once bound
    /// ([`Compositor::bind_child_input`]).
    pub fn create_child_input(
        &self,
        window: WindowId,
    ) -> io::Result<(u64, andruna_seqpacket::SeqPacket)> {
        self.call(|reply| Cmd::CreateChildInput(window, reply))?
    }

    /// Places a further window's channel: its frame in the task window's
    /// pixels, the surface it draws into (its z order) and its flags
    /// (`crate::child_input`).
    pub fn bind_child_input(
        &self,
        window: WindowId,
        id: u64,
        surface: Option<SurfaceId>,
        frame: Rect,
        flags: crate::child_input::ChildFlags,
    ) -> io::Result<()> {
        self.send(Cmd::BindChildInput {
            window,
            id,
            surface,
            frame,
            flags,
        })
    }

    /// Removes a further window's channel.
    pub fn remove_child_input(&self, window: WindowId, id: u64) -> io::Result<()> {
        self.send(Cmd::RemoveChildInput(window, id))
    }

    /// The editor took committed text `id` ([`Event::ImeCommit`]): the key
    /// events typed after it go on.
    pub fn ime_committed(&self, id: u32) -> io::Result<()> {
        self.send(Cmd::ImeCommitted(id))
    }

    /// Takes a further window's channel out of input while the window is
    /// hidden: it gets no touches, keys or focus until it is placed again
    /// ([`Compositor::bind_child_input`]).
    pub fn unplace_child_input(&self, window: WindowId, id: u64) -> io::Result<()> {
        self.send(Cmd::UnplaceChildInput(window, id))
    }

    /// Delivers the window's input through a channel instead of
    /// [`Event::Input`]. The channel also carries the window's
    /// configuration and the surface handshake ([`crate::producer`]): the
    /// current configuration is sent at once.
    pub fn attach_input(&self, w: WindowId, p: InputPublisher) -> io::Result<()> {
        self.send(Cmd::AttachInput(w, Box::new(p)))
    }

    pub fn set_client_size(&self, w: WindowId, size: Size) -> io::Result<()> {
        self.send(Cmd::SetClientSize(w, size))
    }

    pub fn maximize(&self, w: WindowId, maximized: bool) -> io::Result<()> {
        self.send(Cmd::Maximize(w, maximized))
    }

    pub fn close(&self, w: WindowId) -> io::Result<()> {
        self.send(Cmd::Close(w))
    }

    /// The client area as DWM composes it (DirectComposition content
    /// included), whether the window is in front, covered, on another
    /// virtual desktop or minimized (then composed off screen at its
    /// restored size, ADR 0164). Never a grab of the screen.
    pub fn screenshot(&self, w: WindowId) -> io::Result<Image> {
        self.call(|r| Cmd::Screenshot(w, r))?
    }

    /// The Windows window handle (tests, the shell integration).
    pub fn native_window(&self, w: WindowId) -> io::Result<Option<isize>> {
        self.call(|r| Cmd::Native(w, r))
    }

    /// Restores the window if minimized and brings it to the foreground.
    /// False when the window does not exist or Windows refused the
    /// foreground change (this process lacks the foreground right).
    pub fn focus(&self, w: WindowId) -> io::Result<bool> {
        self.call(|r| Cmd::Focus(w, r))
    }

    /// The window's current layout.
    pub fn layout(&self, w: WindowId) -> io::Result<Option<WindowLayout>> {
        self.call(|r| Cmd::Layout(w, r))
    }
}

impl Drop for Compositor {
    fn drop(&mut self) {
        let _ = self.send(Cmd::Quit);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

/// Where a window's size came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sizing {
    /// The size preset: follows the activity's orientation and
    /// resizability when they become known, until the app's first frame.
    Preset,
    /// The caller's size, the saved placement, or the user's: kept.
    Kept,
}

/// The size of an activity that keeps the one it opened with (ADR 0293).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Held {
    /// The next layout's size is kept.
    Next,
    Size(config::HeldSize),
}

struct Win {
    id: WindowId,
    hwnd: Hwnd,
    spec: WindowSpec,
    fixed_dp: Option<Size>,
    held: Option<Held>,
    sizing: Sizing,
    /// The last placement seen (reported when the user changes it).
    placement: Option<config::Placement>,
    tree: WindowTree,
    layout: Option<WindowLayout>,
    dpi: u32,
    monitor: isize,
    origin: (i32, i32),
    /// The window's surfaces, in the order they were added.
    surfaces: Vec<Surf>,
    mouse: PointerTracker,
    touch: PointerTracker,
    pen: PointerTracker,
    /// Touchpad scrolls and pinches through DirectManipulation; `None`
    /// when it could not be set up (they come as wheel messages then).
    touchpad: Option<dmanip::Touchpad>,
    gestures: TouchpadGestures,
    /// When the touchpad last showed activity (a contact, an update, a
    /// running gesture), while its updates are pulled.
    touchpad_seen: Option<Instant>,
    keys: KeyTracker,
    /// The arrow keys as a touch joystick (ADR 0228): its settings while
    /// on, the stick keys held, and the touch screen's contacts from the
    /// stick, the mouse and touch.
    joystick: Option<JoystickConfig>,
    stick: Stick,
    mix: TouchMix,
    /// The next contact sets the joystick's center; then the contact's
    /// events are dropped until it ends.
    picking: bool,
    pick_swallow: bool,
    /// Keys of the virtual keyboard a driver holds down (ADR 0164), with
    /// their down times.
    virtual_keys: Vec<(i32, i64)>,
    last_touch_frame: Option<u32>,
    /// The chrome's buttons and bars as last laid out.
    chrome: ChromeLayout,
    /// The chrome button under the pointer, and the one pressed.
    hover: Option<Button>,
    pressed: Option<Button>,
    /// The button whose tooltip shows (or will after the delay), and
    /// since when the pointer rests on it.
    tip: Option<(Button, Instant)>,
    /// The location indicator.
    location: LocationLight,
    /// What the bottom bar shows (drawn when it changes).
    bar: Option<Bar>,
    /// The `WM_CHAR`s key downs will produce, which the app gets through
    /// the key events (`None`: any, after a dead key), oldest first.
    expect_chars: std::collections::VecDeque<Option<u16>>,
    after_dead: bool,
    high_surrogate: Option<u16>,
    composing: bool,
    /// The app's editor shows a composition the input method has not ended.
    composition_sent: bool,
    /// The composition began in an editor that lost the focus: what is left
    /// of it is for nobody.
    composition_over: bool,
    publisher: Option<Box<InputPublisher>>,
    /// The window's `InputChannel` (ADR 0053); takes key, motion and focus
    /// events from the window channel when set.
    ///
    /// One for each activity in the window, the newest last. [`KeysTo`] says
    /// which one has the focus and the keys, and where a gesture starts.
    /// When an activity's end closes (its window is gone), its channel goes.
    main_channels: Vec<MainChannel>,
    keys_to: KeysTo,
    /// The main channel the last gesture started in, where it stays
    /// ([`pointer_channel`]).
    pointer_to: Option<u64>,
    /// Where each key that is down went: its release goes there too.
    keys_down: Vec<KeyDown>,
    /// Wakes the compositor thread when the app sends on the channel.
    watch: Option<EventWatch>,
    /// The InputChannels of the task's further windows (ADR 0108).
    children: Vec<ChildChannel>,
    next_child: u64,
    /// Key events and committed texts in the order they were typed, with
    /// the time, while a committed text is on its way to the editor or waits
    /// for earlier key events to be finished, or while no activity has the
    /// focus yet (see [`pump_typed`]).
    typed: std::collections::VecDeque<(i64, Typed)>,
    /// The committed text the editor has not taken yet, and when it went.
    commit_wait: Option<(u32, i64)>,
    /// Since when another of the app's windows has the focus, until its
    /// editor's report ([`Compositor::editor_ready`]).
    editor_late: Option<EditorWait>,
    /// Where the current pointer gesture goes.
    gesture: crate::child_input::Target,
    /// The app's drag (ADR 0274), with its shadow while that shows.
    drag: Option<(AppDrag, Option<SurfaceId>)>,
    /// The touch keyboard (ADR 0271), from when the window may need it on.
    keyboard: Option<Box<dyn Pane>>,
    /// It is being called, or made.
    keyboard_busy: bool,
    /// It changed meanwhile.
    keyboard_missed: bool,
    /// What it said last.
    keyboard_now: Keyboard,
    /// The app's last request for it, and what that waits for.
    keyboard_asked: u32,
    keyboard_wait: KeyboardWait,
    /// What the app was told of it last.
    keyboard_cover: Cover,
    /// What the user pressed last in the app's window.
    last_pointer: Option<PointerKind>,
    /// Whether the Windows window has the keyboard focus, and which of
    /// the task's windows gets it.
    has_focus: bool,
    focus: crate::child_input::Target,
    /// Surfaces whose producer presented at least once.
    presented: Vec<SurfaceId>,
    /// The app process (a handle with `PROCESS_DUP_HANDLE` that sysd
    /// keeps open while the app runs), as given with its first surface or
    /// input channel; `None`: this process (tests, in-process producers).
    app_process: Option<usize>,
    /// Whether the app has child windows in this window (WebViews, ADR
    /// 0116), and the occluder rectangles last sent to it.
    adopted: bool,
    /// The starting window this hidden window replaces, until it shows.
    starting: Option<Hwnd>,
    occluders_sent: Option<(Vec<Occluder>, [i32; 4], f32)>,
    /// The dim layer below the topmost surface that dims, made when one
    /// first does.
    dim: Option<crate::sys::gfx::DimVisual>,
    /// The window's display event connections (ADR 0087).
    display_events: Vec<Arc<DisplayEventConnection>>,
    caption: Option<Caption>,
    /// Small and big icons from [`WindowSpec::icon`], alive as long as the
    /// window.
    _icons: Option<(shell::Icon, shell::Icon)>,
}

struct State {
    gfx: Gfx,
    wins: HashMap<isize, Win>,
    ids: HashMap<WindowId, isize>,
    /// The next window id.
    next_id: u64,
    /// The next surface id: its own count, so the first surface of a
    /// compositor is 1 whatever windows it opened before (an app's own
    /// window names its main surface 1 to the window service, ADR 0172).
    next_surface: u64,
    events: Sender<Event>,
    traits: DeviceTraits,
    layout_kcm: Option<isize>,
    /// The chrome's tooltip window (one for all windows), made when first
    /// shown.
    tooltip: Option<Tooltip>,
    /// Windows' accent color (the location indicator's).
    accent: Option<u32>,
    /// Display event connections of every window, started with the first.
    display_events: std::cell::OnceCell<DisplayEventServer>,
    /// The window minimized windows are composed in for screenshots
    /// (ADR 0164), made when first needed.
    capture_host: Option<(Hwnd, crate::sys::gfx::CaptureTarget)>,
}

/// The id of the last committed text sent ([`Event::ImeCommit`]).
static LAST_COMMIT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    /// Minimum client sizes, readable while the state is borrowed.
    static MIN_SIZE: RefCell<HashMap<isize, Size>> = RefCell::new(HashMap::new());
    /// Nonzero while the compositor itself moves or sizes a window: those
    /// changes are not the user's placement.
    static PROGRAMMATIC: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    /// True inside the user's move or size loop (reported once at its end).
    static IN_SIZE_MOVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `f`, a move or resize the compositor makes itself.
fn programmatic<R>(f: impl FnOnce() -> R) -> R {
    PROGRAMMATIC.with(|p| p.set(p.get() + 1));
    let r = f();
    PROGRAMMATIC.with(|p| p.set(p.get() - 1));
    r
}

/// Records the window's placement; reports it when the user changed it
/// (ADR 0109). Minimized and maximized windows keep their last one.
fn track_placement(h: Hwnd) {
    if IN_SIZE_MOVE.with(|c| c.get()) || win::is_minimized(h) || win::is_maximized(h) {
        return;
    }
    let size = win::client_size(h);
    if size.width <= 0 || size.height <= 0 {
        return;
    }
    let p = config::placement_of(win::window_rect(h), size, win::dpi(h));
    let user = PROGRAMMATIC.with(|c| c.get()) == 0;
    with_state(|s| {
        if let Some(w) = s.wins.get_mut(&h.0)
            && w.placement != Some(p)
        {
            w.placement = Some(p);
            if user {
                w.sizing = Sizing::Kept;
                let _ = s.events.send(Event::Placement {
                    window: w.id,
                    placement: p,
                });
            }
        }
    });
}

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| match s.try_borrow_mut() {
        Ok(mut g) => g.as_mut().map(f),
        Err(_) => None,
    })
}

fn device_traits() -> DeviceTraits {
    DeviceTraits {
        touchscreen: win::has_touch(),
        keyboard: true,
        night: win::apps_use_dark_theme(),
        rtl: false,
        font_scale: 1.0,
    }
}

fn run(
    rx: Receiver<Cmd>,
    events: Sender<Event>,
    ready: Sender<io::Result<(u32, bool, bool)>>,
    device: Option<SharedDevice>,
) {
    win::init_thread();
    win::ensure_queue();
    shell::init_com();
    let gfx = match Gfx::on(device.map(|d| (d.device, d.warp))) {
        Ok(g) => g,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let (software, shared) = (gfx.warp, gfx.shared());
    STATE.with(|s| {
        *s.borrow_mut() = Some(State {
            gfx,
            wins: HashMap::new(),
            ids: HashMap::new(),
            next_id: 1,
            next_surface: 1,
            events,
            traits: device_traits(),
            layout_kcm: None,
            tooltip: None,
            accent: win::accent_color(),
            display_events: std::cell::OnceCell::new(),
            capture_host: None,
        })
    });
    win::set_handler(handle_message);
    let _ = ready.send(Ok((win::current_thread_id(), software, shared)));
    let mut quit = false;
    while !quit
        && win::pump_one(&mut |m| {
            if m == WM_APP_CHANNEL {
                drain_channels();
            } else if m == WM_APP_CMD {
                while let Ok(c) = rx.try_recv() {
                    if matches!(c, Cmd::Quit) {
                        quit = true;
                        win::quit();
                        break;
                    }
                    command(c);
                }
            }
        })
    {}
    if let Some(Some((h, _))) = with_state(|s| s.capture_host.take()) {
        win::destroy(h);
    }
    let hwnds: Vec<isize> = with_state(|s| s.wins.keys().copied().collect()).unwrap_or_default();
    for h in hwnds {
        win::destroy(Hwnd(h));
    }
    win::clear_handler();
    STATE.with(|s| *s.borrow_mut() = None);
}

fn emit(s: &State, e: Event) {
    let _ = s.events.send(e);
}

fn command(c: Cmd) {
    match c {
        Cmd::CreateWindow(spec, reply) => {
            let _ = reply.send(create_window(*spec));
        }
        Cmd::CreateSurface {
            window,
            z,
            rect,
            reply,
        } => {
            let r = with_state(|s| {
                let id = add_surface(s, window, z, rect, false)?;
                let w = s.ids.get(&window).and_then(|h| s.wins.get(h));
                let w = w.ok_or_else(|| io::Error::other("no such window"))?;
                let v = w.surfaces.iter().find(|v| v.id == id);
                let v = v.ok_or_else(|| io::Error::other("no such surface"))?;
                let handle = crate::surface::SurfaceHandle {
                    handle: v.visual.handle().duplicate_into(None)?,
                    width: v.size.0,
                    height: v.size.1,
                };
                Ok((id, handle))
            })
            .unwrap_or_else(|| Err(io::Error::other("compositor busy")));
            let _ = reply.send(r);
        }
        Cmd::AddAppSurface {
            window,
            z,
            rect,
            process,
            translucent,
            reply,
        } => {
            let r = with_state(|s| add_surface(s, window, z, rect, !translucent))
                .unwrap_or_else(|| Err(io::Error::other("compositor busy")))
                .and_then(|id| {
                    let offered = with_window(window, |_, w| offer_surface(w, id, process))
                        .unwrap_or_else(|| Err(io::Error::other("no such window")));
                    if offered.is_err() {
                        command(Cmd::RemoveSurface(window, id));
                    }
                    offered.map(|()| id)
                });
            let _ = reply.send(r);
        }
        Cmd::MoveSurface(w, sid, x, y) => {
            with_window(w, |s, win| {
                if let Some(v) = win.surfaces.iter().find(|v| v.id == sid) {
                    let _ = v.visual.set_position(x, y);
                    // Its child surfaces move with it (ADR 0120).
                    for c in &win.surfaces {
                        if let Some(p) = c.child.filter(|p| p.parent == sid) {
                            let _ = c.visual.set_position(x + p.x, y + p.y);
                        }
                    }
                    let _ = s.gfx.commit();
                }
                send_occluders(win, false);
            });
        }
        Cmd::SetSurfaceDim(w, sid, amount) => {
            with_window(w, |s, win| {
                let amount = if amount.is_finite() {
                    amount.clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let Some(v) = win
                    .surfaces
                    .iter_mut()
                    .find(|v| v.id == sid && v.child.is_none())
                else {
                    return;
                };
                if v.dim == amount {
                    return;
                }
                v.dim = amount;
                if amount > 0.0 && win.dim.is_none() {
                    match s.gfx.create_dim() {
                        Ok(d) => win.dim = Some(d),
                        Err(e) => eprintln!("andruna-compositor: no dim layer: {e}"),
                    }
                }
                if restack(win).is_ok() {
                    let _ = s.gfx.commit();
                }
            });
        }
        Cmd::RemoveSurface(w, sid) => {
            with_window(w, |s, win| remove_surface(s, win, sid));
        }
        Cmd::OfferSurface {
            window,
            surface,
            process,
            reply,
        } => {
            let r = with_window(window, |_, win| offer_surface(win, surface, process))
                .unwrap_or_else(|| Err(io::Error::other("no such window")));
            let _ = reply.send(r);
        }
        Cmd::ResizeSurface(w, sid, width, height) => {
            with_window(w, |_, win| {
                if let Some(v) = win.surfaces.iter_mut().find(|v| v.id == sid) {
                    v.size = (width.max(1), height.max(1));
                    if let Some(p) = win.publisher.as_ref() {
                        let _ = p.send_surface(SurfaceMessage::Resize {
                            surface: sid.0,
                            width: v.size.0,
                            height: v.size.1,
                        });
                    }
                }
            });
        }
        Cmd::SetSurfaceOrientation(w, sid, flip) => {
            with_window(w, |s, win| {
                if let Some(v) = win.surfaces.iter().find(|v| v.id == sid)
                    && v.visual
                        .set_orientation(flip.map(clamp_rows))
                        .unwrap_or(false)
                {
                    let _ = s.gfx.commit();
                }
            });
        }
        Cmd::SetAppProcess(w, process) => {
            with_window(w, |_, win| win.app_process = Some(process));
        }
        Cmd::SetActivity(w, activity) => {
            let before = with_window(w, |_, win| win.layout).flatten();
            // The same opening keeps what it has; another one takes its
            // size once the window has its own.
            let mut held = None;
            let changed = with_window(w, |_, win| {
                if win.spec.activity == activity {
                    return None;
                }
                // As in a new window: the bottom bar is not the app's.
                let bar = chrome::bar_height(win.spec.bottom_bar, win.dpi);
                let mon = win::monitor_of(win.hwnd);
                let work = Size::new(mon.work.width(), mon.work.height() - bar);
                win.fixed_dp = (!activity.resizeable).then(|| {
                    config::fixed_content_dp(&activity, work, win.dpi, win.spec.size_preset)
                });
                let id = |h: config::Hold| h.id;
                held = if activity.hold.map(id) == win.spec.activity.hold.map(id) {
                    win.held
                } else {
                    win.held = None;
                    activity.hold.map(held_from)
                };
                win.spec.activity = activity;
                Some((
                    win.hwnd,
                    win.fixed_dp,
                    win.dpi,
                    work,
                    bar,
                    win.sizing,
                    win.spec.size_preset,
                ))
            })
            .flatten();
            if let Some((h, fixed_dp, dpi, work, bar, sizing, preset)) = changed {
                // Every window stays resizable (ADR 0110).
                let min = config::min_client_size(&activity, dpi);
                MIN_SIZE.with(|m| m.borrow_mut().insert(h.0, min));
                programmatic(|| {
                    if sizing == Sizing::Preset && !win::is_maximized(h) {
                        // Still the preset's size: it follows the activity
                        // (a landscape game opens landscape, a fixed app
                        // at its content size).
                        let size =
                            config::initial_client_size(&activity, fixed_dp, work, dpi, preset);
                        win::set_client_size(h, Size::new(size.width, size.height + bar));
                        win::center_on_monitor(h);
                    } else {
                        let now = win::client_size(h);
                        if now.width < min.width || now.height < min.height {
                            win::set_client_size(
                                h,
                                Size::new(now.width.max(min.width), now.height.max(min.height)),
                            );
                        }
                    }
                    with_window(w, |_, win| win.held = held);
                    relayout(h);
                });
            }
            // Always answered with a configuration, in order with the
            // window's other changes: who asked waits for it.
            with_window(w, |s, win| {
                let told = |l: &WindowLayout| {
                    before.is_some_and(|b| config::diff(&b.config, &l.config) != 0)
                };
                if let Some(layout) = win.layout.filter(|l| !told(l)) {
                    let _ = s.events.send(Event::Configuration {
                        window: w,
                        layout,
                        changes: 0,
                    });
                }
            });
        }
        Cmd::SetCaptionColor(w, c) => {
            // The same color again changes nothing (an app may report its
            // colors many times).
            let h = with_window(w, |s, win| {
                (win.spec.caption_color != c).then(|| {
                    win.spec.caption_color = c;
                    win.caption = None;
                    (win.hwnd, frame_dark(&s.traits, c), win.spec.chrome_text.rtl)
                })
            })
            .flatten();
            if let Some((h, dark, rtl)) = h {
                win::style_frame(h, dark, c, rtl);
                relayout(h);
            }
        }
        Cmd::StartDrag(w, d, reply) => {
            let _ = reply.send(with_window(w, |s, win| start_drag(s, win, d)).flatten());
        }
        Cmd::ShowTouchKeyboard(w, asked, show) => show_touch_keyboard(w, asked, show),
        Cmd::SetTouchKeyboard(w, pane) => {
            // The one before goes here, outside the state.
            drop(with_window(w, |_, win| win.keyboard.replace(pane)));
        }
        Cmd::TouchKeyboardChanged(w) => {
            if let Some(h) = with_window(w, |_, win| win.hwnd) {
                keyboard_changed(h);
            }
        }
        Cmd::EndDrag(w) => {
            with_window(w, end_drag);
        }
        Cmd::SetSwipeBack(w, b) => {
            with_window(w, |_, win| win.gestures.set_swipe_back(b));
        }
        Cmd::SetJoystick(w, j) => {
            let h = with_window(w, |s, win| {
                if j.is_none() {
                    win.picking = false;
                    let held = win.stick.release_all();
                    let mouse = win.mix.lift_mouse(clock::uptime_ns()).is_some();
                    if held || mouse {
                        stick_input(s, win, clock::uptime_ns());
                    }
                }
                let text = j.as_ref().map(|j| j.menu_text.clone());
                win.joystick = j;
                if win.stick.is_held() {
                    // The stick moves to its new place at once.
                    stick_input(s, win, clock::uptime_ns());
                }
                (win.hwnd, text)
            });
            if let Some((h, text)) = h {
                win::set_menu_item(h, STICK_MENU_ID, text.as_deref());
            }
        }
        Cmd::PickJoystickAnchor(w) => {
            with_window(w, |_, win| win.picking = win.joystick.is_some());
        }
        Cmd::Drive(w, step, reply) => {
            let r = with_window(w, |s, win| drive_step(s, win, step))
                .unwrap_or_else(|| Err(io::Error::other("no such window")));
            let _ = reply.send(r);
        }
        Cmd::InputIdle(w, reply) => {
            let _ = reply.send(with_window(w, |_, win| input_idle(win)));
        }
        Cmd::LocationUsed(w, u) => {
            let h = with_window(w, |_, win| {
                let now = Instant::now();
                let changed = win.location.record(now, u);
                match win.location.remaining(now) {
                    Some(d) => win::set_timer(win.hwnd, LOCATION_TIMER, timer_ms(d)),
                    None => win::kill_timer(win.hwnd, LOCATION_TIMER),
                }
                changed.then_some(win.hwnd)
            })
            .flatten();
            if let Some(h) = h {
                relayout(h);
            }
        }
        Cmd::ClipChildWindows(w) => {
            with_window(w, |_, win| {
                if !win.adopted {
                    win.adopted = true;
                    win.occluders_sent = None;
                    send_occluders(win, true);
                }
            });
        }
        Cmd::SetTitle(w, t) => {
            if let Some(h) = with_window(w, |_, win| {
                win.spec.title = t.clone();
                win.caption = None;
                win.hwnd
            }) {
                win::set_title(h, &t);
                relayout(h);
            }
        }
        Cmd::SetIcon(w, ico) => {
            let at = with_window(w, |_, win| (win.hwnd, win.dpi, win.spec.clone()));
            if let Some((h, dpi, spec)) = at {
                let icons = if ico.is_empty() {
                    spec_icons(&spec, dpi)
                } else {
                    let (small, big) = icon_sizes(dpi);
                    let r = shell::load_icon_bytes(&ico, small)
                        .and_then(|s| Ok((s, shell::load_icon_bytes(&ico, big)?)));
                    r.inspect_err(|e| eprintln!("andruna-compositor: a task's icon: {e}"))
                        .ok()
                };
                if let Some((s, b)) = icons {
                    shell::set_window_icons(h, &s, &b);
                    // The ones before go only now: the window used them.
                    with_window(w, |_, win| win._icons = Some((s, b)));
                }
            }
        }
        Cmd::FirstFrame(w) => {
            with_window(w, |s, win| {
                if win.starting.is_some() {
                    win::post(win.hwnd, WM_APP_REVEAL);
                }
                if win.tree.has_splash() {
                    let _ = s.gfx.fade_splash(&mut win.tree, SPLASH_FADE_MS);
                    let _ = s.gfx.commit();
                    win::set_timer(win.hwnd, SPLASH_TIMER, SPLASH_FADE_MS + 50);
                }
            });
        }
        Cmd::SetImeCaret(w, r) => {
            if let Some((h, origin)) = with_window(w, |_, win| {
                let l = win.layout.map(|l| (l.content, l.scale));
                (win.hwnd, l)
            }) {
                let (content, scale) = origin.unwrap_or((Rect::default(), 1.0));
                let map = |v: i32, o: i32| o + (v as f32 * scale) as i32;
                ime::set_caret(
                    h,
                    Rect::new(
                        map(r.left, content.left),
                        map(r.top, content.top),
                        map(r.right, content.left),
                        map(r.bottom, content.top),
                    ),
                );
            }
        }
        Cmd::FinishComposition(w) => {
            if let Some(h) = with_window(w, |_, win| win.hwnd) {
                ime::complete(h);
            }
        }
        Cmd::AttachInput(w, p) => {
            with_window(w, |s, win| {
                win.watch = p
                    .channel()
                    .watch(win::current_thread_id(), WM_APP_CHANNEL)
                    .ok();
                if let Some(l) = win.layout {
                    let _ = p.send_surface(SurfaceMessage::Configuration(wire_configuration(
                        &s.gfx, &l, 0,
                    )));
                }
                win.publisher = Some(p);
            });
            // Anything the app sent before the watch existed.
            drain_channels();
        }
        Cmd::OfferInputChannel {
            window,
            process,
            reply,
        } => {
            let r = (|| {
                let app = new_input_channel(window, None)?;
                let value = app.duplicate_into(
                    process.map_or_else(current_process, |p| p as *mut core::ffi::c_void),
                    false,
                )?;
                let sent = with_window(window, |_, win| {
                    if process.is_some() {
                        win.app_process = process;
                    }
                    match win.publisher.as_ref() {
                        Some(p) => p
                            .send_surface(SurfaceMessage::InputChannel {
                                handle: value as u64,
                            })
                            .map_err(|e| io::Error::other(e.to_string())),
                        None => Err(io::Error::other("the window has no app channel")),
                    }
                })
                .unwrap_or_else(|| Err(io::Error::other("no such window")));
                if sent.is_err() && process.is_none() {
                    // Not delivered: the copy in this process is closed again.
                    // SAFETY: the duplicate made above, owned by nobody else.
                    drop(unsafe {
                        <std::os::windows::io::OwnedHandle as std::os::windows::io::FromRawHandle>::from_raw_handle(value as *mut _)
                    });
                }
                sent
            })();
            let _ = reply.send(r);
        }
        Cmd::CreateInputChannel(window, id, reply) => {
            let _ = reply.send(new_input_channel(window, id));
        }
        Cmd::FocusInputChannel(window, id) => {
            with_window(window, |s, w| {
                move_keys(s, w, id.map_or(KeysTo::Nobody, KeysTo::Channel));
            });
        }
        Cmd::EditorReady(window) => {
            with_window(window, |s, w| {
                // A report before the app was told of the focus is not the
                // editor's that gets it.
                if w.has_focus && !keys_wait(w) {
                    w.editor_late = None;
                    pump_typed(s, w);
                }
            });
        }
        Cmd::TouchMode(window, on) => {
            with_window(window, |_, w| {
                let now = clock::uptime_ns();
                let main = w.main_channels.iter_mut().map(|c| &mut c.publisher);
                let children = w.children.iter_mut().map(|c| &mut c.publisher);
                for p in main.chain(children) {
                    // A full or closed channel drops it, as other events.
                    let _ = p.publish_touch_mode(on, now);
                }
            });
        }
        Cmd::InputMethod(window, event) => {
            with_window(window, |s, w| input_method(s, w, event));
        }
        Cmd::CreateChildInput(window, reply) => {
            let _ = reply.send(new_child_input(window));
        }
        Cmd::BindChildInput {
            window,
            id,
            surface,
            frame,
            flags,
        } => {
            with_window(window, |s, w| {
                let z = surface
                    .and_then(|sid| w.surfaces.iter().find(|v| v.id == sid).map(|v| v.z))
                    .unwrap_or(1);
                if let Some(c) = w.children.iter_mut().find(|c| c.id == id) {
                    c.placement = Some(crate::child_input::Placement { frame, z, flags });
                }
                refocus(s, w);
            });
        }
        Cmd::UnplaceChildInput(window, id) => {
            with_window(window, |s, w| {
                if let Some(c) = w.children.iter_mut().find(|c| c.id == id) {
                    c.placement = None;
                }
                if w.gesture == crate::child_input::Target::Child(id) {
                    w.gesture = crate::child_input::Target::Main;
                }
                refocus(s, w);
            });
        }
        Cmd::ImeCommitted(id) => {
            with_state(|s| {
                let keys: Vec<isize> = s
                    .wins
                    .iter()
                    .filter(|(_, w)| w.commit_wait.is_some_and(|(c, _)| c == id))
                    .map(|(k, _)| *k)
                    .collect();
                for k in keys {
                    if let Some(mut w) = s.wins.remove(&k) {
                        w.commit_wait = None;
                        win::kill_timer(w.hwnd, COMMIT_TIMER);
                        pump_typed(s, &mut w);
                        s.wins.insert(k, w);
                    }
                }
            });
        }
        Cmd::RemoveChildInput(window, id) => {
            with_window(window, |s, w| {
                w.children.retain(|c| c.id != id);
                if w.gesture == crate::child_input::Target::Child(id) {
                    w.gesture = crate::child_input::Target::Main;
                }
                refocus(s, w);
            });
        }
        Cmd::SetClientSize(w, size) => {
            if let Some(h) = with_window(w, |_, win| {
                win.sizing = Sizing::Kept;
                win.hwnd
            }) {
                programmatic(|| {
                    win::set_client_size(h, size);
                    relayout(h);
                });
            }
        }
        Cmd::Maximize(w, m) => {
            if let Some(h) = with_window(w, |_, win| win.hwnd) {
                programmatic(|| {
                    if m {
                        win::maximize(h);
                    } else {
                        win::restore(h);
                    }
                    relayout(h);
                });
            }
        }
        Cmd::Close(w) => {
            if let Some(h) = with_window(w, |_, win| win.hwnd) {
                win::destroy(h);
            }
        }
        Cmd::Screenshot(w, reply) => {
            let r = match with_window(w, |_, win| win.hwnd) {
                Some(h) if win::is_minimized(h) => screenshot_minimized(w),
                Some(h) => screenshot(h),
                None => Err(io::Error::other("no such window")),
            };
            let _ = reply.send(r);
        }
        Cmd::Layout(w, reply) => {
            let _ = reply.send(with_window(w, |_, win| win.layout).flatten());
        }
        Cmd::Focus(w, reply) => {
            let h = with_window(w, |_, win| win.hwnd);
            let _ = reply.send(h.is_some_and(shell::focus));
        }
        Cmd::Native(w, reply) => {
            let _ = reply.send(with_window(w, |_, win| win.hwnd.0));
        }
        Cmd::Quit => {}
    }
}

/// Adds a surface visual to a window's tree.
/// A surface of a task window.
struct Surf {
    id: SurfaceId,
    /// The z order among the window's surfaces (a child has its
    /// parent's).
    z: i32,
    visual: SurfaceVisual,
    /// The buffer size the window wants.
    size: (u32, u32),
    /// Set for a child surface (ADR 0120).
    child: Option<ChildPlace>,
    /// The dim behind it (0: none), see [`Compositor::set_surface_dim`].
    dim: f32,
}

/// Where a child surface is, relative to its parent (ADR 0120).
#[derive(Clone, Copy, Debug, PartialEq)]
struct ChildPlace {
    parent: SurfaceId,
    /// The order among the parent's children; below the parent when
    /// negative.
    sub_z: i32,
    /// The offset from the parent's position.
    x: i32,
    y: i32,
    visible: bool,
}

fn add_surface(
    s: &mut State,
    window: WindowId,
    z: i32,
    rect: Rect,
    opaque: bool,
) -> io::Result<SurfaceId> {
    let h = *s
        .ids
        .get(&window)
        .ok_or_else(|| io::Error::other("no such window"))?;
    let mut w = s
        .wins
        .remove(&h)
        .ok_or_else(|| io::Error::other("no such window"))?;
    let r = new_surface(s, &mut w, z, rect, opaque, None);
    s.wins.insert(h, w);
    r
}

fn new_surface(
    s: &mut State,
    w: &mut Win,
    z: i32,
    rect: Rect,
    opaque: bool,
    child: Option<ChildPlace>,
) -> io::Result<SurfaceId> {
    let v = s.gfx.create_surface(opaque)?;
    v.set_position(rect.left, rect.top)?;
    let id = SurfaceId(s.next_surface);
    s.next_surface += 1;
    let size = (rect.width().max(1) as u32, rect.height().max(1) as u32);
    v.set_size(size)?;
    w.surfaces.push(Surf {
        id,
        z,
        visual: v,
        size,
        child,
        dim: 0.0,
    });
    restack(w)?;
    s.gfx.commit()?;
    send_occluders(w, false);
    Ok(id)
}

/// The window's main surface (its lowest one) and its z order.
fn main_surface(w: &Win) -> Option<(SurfaceId, i32)> {
    w.surfaces
        .iter()
        .filter(|v| v.child.is_none())
        .min_by_key(|v| v.z)
        .map(|v| (v.id, v.z))
}

/// A surface above a window's main one: its id and rectangle.
type Occluder = (u64, [i32; 4]);

/// The window's surfaces drawn above its main surface (its lowest one), the
/// lowest first, with their rectangles in client pixels: surfaces of further
/// windows (another activity, dialogs, popups) and child surfaces on top of
/// their parent (ADR 0120), right after it. An app's WebView windows are
/// child windows above all composed content, so the app clips them by those
/// above the surface of the window they are in (ADR 0116). With more than a
/// message carries the topmost ones are kept: a surface that is not among
/// them is below them all.
fn occluders(w: &Win) -> Vec<Occluder> {
    let Some(main) = main_surface(w) else {
        return Vec::new();
    };
    let (ox, oy) = w.layout.map_or((0, 0), |l| (l.content.left, l.content.top));
    let scale = w.layout.map_or(1.0, |l| l.scale);
    let mut tops: Vec<&Surf> = w.surfaces.iter().filter(|v| v.child.is_none()).collect();
    tops.sort_by_key(|v| v.z);
    let mut above: Vec<&Surf> = Vec::new();
    for t in tops {
        if t.id != main.0 {
            above.push(t);
        }
        let mut kids: Vec<(i32, &Surf)> = w
            .surfaces
            .iter()
            .filter_map(|v| v.child.map(|c| (c, v)))
            .filter(|(c, _)| c.parent == t.id && c.visible && c.sub_z >= 0)
            .map(|(c, v)| (c.sub_z, v))
            .collect();
        kids.sort_by_key(|k| k.0);
        above.extend(kids.into_iter().map(|k| k.1));
    }
    let skip = above.len().saturating_sub(crate::wire::MAX_OCCLUDERS);
    above[skip..]
        .iter()
        .map(|v| {
            let (x, y) = v.visual.position();
            let (cw, ch) = (v.size.0 as f32 * scale, v.size.1 as f32 * scale);
            let l = ox + (x as f32 * scale) as i32;
            let t = oy + (y as f32 * scale) as i32;
            (v.id.0, [l, t, l + cw as i32, t + ch as i32])
        })
        .collect()
}

/// Sends the window's app, if it has WebView windows, its occluders and
/// its area (where its WebView windows go and which they must not leave,
/// so they never cover the title bar or the bottom bar; ADR 0163) when
/// they changed (`force`: always).
fn send_occluders(w: &mut Win, force: bool) {
    if !w.adopted {
        return;
    }
    let rects = occluders(w);
    // The app's area in the client area and its scale: the app's WebView
    // windows are placed in client pixels and cut to the area. Empty
    // before the first layout (the app keeps its WebView windows hidden).
    let area = w.layout.map_or([0, 0, 0, 0], |l| {
        [
            l.content.left,
            l.content.top,
            l.content.right,
            l.content.bottom,
        ]
    });
    let scale = w.layout.map_or(1.0, |l| l.scale);
    let now = (rects, area, scale);
    if !force && w.occluders_sent.as_ref() == Some(&now) {
        return;
    }
    let mut surfaces = [0u64; crate::wire::MAX_OCCLUDERS];
    let mut wire = [[0i32; 4]; crate::wire::MAX_OCCLUDERS];
    for (i, (id, rect)) in now.0.iter().enumerate() {
        surfaces[i] = *id;
        wire[i] = *rect;
    }
    if let Some(p) = w.publisher.as_ref()
        && p.send_surface(SurfaceMessage::Occluders {
            count: now.0.len() as u8,
            surfaces,
            rects: wire,
            area,
            scale,
        })
        .is_ok()
    {
        w.occluders_sent = Some(now);
    }
}

/// Puts the window's surfaces in their visual order: by z order, each
/// with its backing at the bottom, then its child surfaces below it, the
/// surface itself, its child surfaces above it (ADR 0120). The shadow of a
/// drag is above everything (ADR 0274).
fn restack(w: &Win) -> io::Result<()> {
    let mut tops: Vec<&Surf> = w.surfaces.iter().filter(|v| v.child.is_none()).collect();
    tops.sort_by_key(|v| v.z);
    let mut layers = Vec::with_capacity(w.surfaces.len() * 2 + 1);
    let shadow = w.drag.as_ref().and_then(|(_, s)| *s);
    // One dim layer, below the topmost surface that dims (the window
    // manager's dimmer), set to its amount.
    let dim_below = dim_target(&tops);
    for t in tops {
        if let (Some(id), Some(d)) = (dim_below.map(|(id, _)| id), &w.dim)
            && id == t.id
        {
            let _ = d.set_amount(dim_below.map_or(0.0, |(_, a)| a));
            layers.push(Layer::Dim(d));
        }
        let mut kids: Vec<(&Surf, i32)> = w
            .surfaces
            .iter()
            .filter(|v| Some(v.id) != shadow)
            .filter_map(|v| {
                v.child
                    .filter(|c| c.parent == t.id && c.visible)
                    .map(|c| (v, c.sub_z))
            })
            .collect();
        kids.sort_by_key(|k| k.1);
        layers.push(Layer::Backing(&t.visual));
        for (k, _) in kids.iter().filter(|k| k.1 < 0) {
            layers.push(Layer::Backing(&k.visual));
            layers.push(Layer::Content(&k.visual));
        }
        layers.push(Layer::Content(&t.visual));
        for (k, _) in kids.iter().filter(|k| k.1 >= 0) {
            layers.push(Layer::Backing(&k.visual));
            layers.push(Layer::Content(&k.visual));
        }
    }
    if let Some(v) = w.surfaces.iter().find(|v| Some(v.id) == shadow) {
        layers.push(Layer::Backing(&v.visual));
        layers.push(Layer::Content(&v.visual));
    }
    w.tree.set_surfaces(&layers)
}

/// The surface the task's dim goes below, with its amount: the topmost
/// one (of `tops`, sorted bottom first) that dims.
fn dim_target(tops: &[&Surf]) -> Option<(SurfaceId, f32)> {
    tops.iter()
        .rev()
        .find(|v| v.dim > 0.0)
        .map(|v| (v.id, v.dim))
}

/// Removes a surface and its child surfaces; their producers get
/// [`SurfaceMessage::Detach`].
fn remove_surface(s: &State, win: &mut Win, sid: SurfaceId) {
    let gone: Vec<SurfaceId> = win
        .surfaces
        .iter()
        .filter(|v| v.id == sid || v.child.is_some_and(|c| c.parent == sid))
        .map(|v| v.id)
        .collect();
    if gone.is_empty() {
        return;
    }
    win.surfaces.retain(|v| !gone.contains(&v.id));
    win.presented.retain(|v| !gone.contains(v));
    let _ = restack(win);
    send_occluders(win, false);
    let _ = s.gfx.commit();
    if let Some(p) = win.publisher.as_ref() {
        for g in gone {
            let _ = p.send_surface(SurfaceMessage::Detach { surface: g.0 });
        }
    }
}

/// A child surface of `parent` for the window's app (ADR 0120): added
/// hidden, at the parent's z order, and offered to the app; its id or 0.
fn create_child(
    s: &mut State,
    w: &mut Win,
    parent: u64,
    width: u32,
    height: u32,
    opaque: bool,
) -> u64 {
    // Only a surface of this window that is not itself a child.
    let Some((pid, z, (px, py))) = w
        .surfaces
        .iter()
        .find(|v| v.id.0 == parent && v.child.is_none())
        .map(|v| (v.id, v.z, v.visual.position()))
    else {
        return 0;
    };
    let place = ChildPlace {
        parent: pid,
        sub_z: 0,
        x: 0,
        y: 0,
        visible: false,
    };
    let rect = Rect::new(px, py, px + width.max(1) as i32, py + height.max(1) as i32);
    let Ok(id) = new_surface(s, w, z, rect, opaque, Some(place)) else {
        return 0;
    };
    if offer_surface(w, id, w.app_process).is_err() {
        remove_surface(s, w, id);
        return 0;
    }
    id.0
}

/// Whether `surface` is the shadow of a drag: the drag places it and
/// keeps it, as SurfaceFlinger keeps a layer the window manager holds
/// after the app let go of it.
fn is_shadow(w: &Win, surface: u64) -> bool {
    w.drag
        .as_ref()
        .is_some_and(|(_, s)| s.is_some_and(|s| s.0 == surface))
}

/// Places a child surface of the window (ADR 0120).
fn place_child(s: &State, w: &mut Win, g: ChildGeometry) {
    if is_shadow(w, g.surface) {
        return;
    }
    let Some(i) = w
        .surfaces
        .iter()
        .position(|v| v.id.0 == g.surface && v.child.is_some())
    else {
        return;
    };
    let Some(old) = w.surfaces[i].child else {
        return;
    };
    let Some((px, py)) = w
        .surfaces
        .iter()
        .find(|v| v.id == old.parent)
        .map(|v| v.visual.position())
    else {
        return;
    };
    let place = ChildPlace {
        sub_z: g.sub_z,
        x: g.x,
        y: g.y,
        visible: g.visible && g.alpha > 0.0,
        ..old
    };
    let size = (g.width.clamp(1, 16384), g.height.clamp(1, 16384));
    let crop = g.crop.map(|(l, t, r, b)| Rect::new(l, t, r, b));
    let scale = (g.scale_x.clamp(-1e4, 1e4), g.scale_y.clamp(-1e4, 1e4));
    {
        let v = &mut w.surfaces[i];
        v.child = Some(place);
        v.size = size;
        let _ = v.visual.set_position(px + g.x, py + g.y);
        let _ = v.visual.set_geometry(scale, crop, size);
        let _ = s.gfx.set_surface_opacity(&v.visual, g.alpha);
    }
    if (old.sub_z, old.visible) != (place.sub_z, place.visible) {
        let _ = restack(w);
    }
    let _ = s.gfx.commit();
    send_occluders(w, false);
}

fn with_window<R>(id: WindowId, f: impl FnOnce(&State, &mut Win) -> R) -> Option<R> {
    with_state(|s| {
        let h = *s.ids.get(&id)?;
        let mut w = s.wins.remove(&h)?;
        let r = f(s, &mut w);
        s.wins.insert(h, w);
        Some(r)
    })
    .flatten()
}

/// Caption buttons are white on dark caption backgrounds.
/// Whether the frame is drawn dark: Windows' dark mode without a caption
/// color, else whether the caption color takes white glyphs (WCAG
/// contrast, ADR 0166). DWM draws its caption buttons' glyphs, hover and
/// pressed states for the mode.
fn frame_dark(traits: &DeviceTraits, caption: Option<u32>) -> bool {
    match caption {
        Some(c) => Rgb(c).foreground() == Rgb(0xFF_FFFF),
        None => traits.night,
    }
}

/// The caption's text and glyph color.
fn caption_foreground(traits: &DeviceTraits, caption: Option<u32>) -> Rgb {
    match caption {
        Some(c) => Rgb(c).foreground(),
        None if traits.night => Rgb(0xFF_FFFF),
        None => Rgb(0),
    }
}

fn screenshot(h: Hwnd) -> io::Result<Image> {
    capture::client(h)
}

/// A minimized window's client area: its content tree is shown for a
/// moment in the capture host (a cloaked window that is never seen) at
/// the window's restored size, composed there and taken back (ADR 0164).
fn screenshot_minimized(w: WindowId) -> io::Result<Image> {
    let (host, size, caption) = with_state(|s| -> io::Result<(Hwnd, Size, Option<Caption>)> {
        let h = *s
            .ids
            .get(&w)
            .ok_or_else(|| io::Error::other("no such window"))?;
        let size = win::restored_client_size(Hwnd(h));
        let host = match &s.capture_host {
            Some((host, _)) => *host,
            None => {
                let host = win::create_capture_host(size)?;
                match s.gfx.capture_target(host) {
                    Ok(t) => s.capture_host = Some((host, t)),
                    Err(e) => {
                        win::destroy(host);
                        return Err(e);
                    }
                }
                host
            }
        };
        win::set_window_rect(host, Rect::new(0, 0, size.width, size.height));
        let Some((_, target)) = s.capture_host.as_ref() else {
            return Err(io::Error::other("no capture host"));
        };
        let win = s
            .wins
            .get(&h)
            .ok_or_else(|| io::Error::other("no such window"))?;
        win.tree.show_in(Some(target))?;
        s.gfx.commit()?;
        Ok((host, size, win.caption.clone()))
    })
    .unwrap_or_else(|| Err(io::Error::other("compositor busy")))?;
    // Two compositions: the first applies the commit, the second draws.
    crate::sys::gfx::dwm_flush();
    crate::sys::gfx::dwm_flush();
    let shot = capture::window(host, size.width, size.height);
    let back = with_state(|s| -> io::Result<()> {
        if let Some((_, target)) = &s.capture_host {
            target.clear()?;
        }
        if let Some(win) = s.ids.get(&w).and_then(|h| s.wins.get(h)) {
            win.tree.show_in(None)?;
        }
        s.gfx.commit()
    });
    if let Some(Err(e)) = back {
        return Err(e);
    }
    let mut shot = shot?;
    if let Some(c) = caption {
        c.fill_buttons_area(&mut shot);
    }
    Ok(shot)
}

/// Applies one driver step to a window (ADR 0164): the same trackers and
/// delivery Windows' input goes through, with the coordinates given.
fn drive_step(s: &State, w: &mut Win, step: Step) -> io::Result<()> {
    use crate::android::key as ak;
    use crate::android::keycode as kc;
    let (content, scale, density) = w.layout.map_or((Rect::default(), 1.0, 160), |l| {
        (l.content, l.scale, l.config.density_dpi)
    });
    let app = |p: Point| p.to_app(content.left, content.top, scale, density);
    let now = clock::uptime_ns();
    let meta = w.keys.meta_state(win::locks());
    // Android's window focus, without Windows' keyboard focus: what a
    // click on the window gives it.
    let focus = |s: &State, w: &mut Win| {
        if !w.has_focus {
            deliver(s, w, InputEvent::Focus { has_focus: true });
        }
    };
    match step {
        Step::Touch(contacts) => {
            if !w.touch.is_down() && contacts.iter().any(|c| c.down) && !w.picking {
                focus(s, w);
            }
            let frames = vec![PointerFrame {
                time_ns: now,
                pointers: contacts
                    .iter()
                    .map(|c| {
                        let (x, y) = app(c.at);
                        PointerSample {
                            id: SYNTHETIC_TOUCH_ID.wrapping_add(c.id),
                            x,
                            y,
                            in_contact: c.down,
                            in_range: c.down,
                            ..Default::default()
                        }
                    })
                    .collect(),
            }];
            pointer_input(s, w, PointerKind::Touch, frames, meta);
        }
        Step::Mouse {
            at,
            buttons,
            in_range,
        } => {
            if buttons != 0 && !w.mouse.is_down() && !w.mix.mouse_down() && !w.picking {
                focus(s, w);
            }
            let (x, y) = app(at);
            let frames = vec![PointerFrame {
                time_ns: now,
                pointers: vec![PointerSample {
                    id: SYNTHETIC_TOUCH_ID - 1,
                    x,
                    y,
                    in_range,
                    buttons,
                    ..Default::default()
                }],
            }];
            pointer_input(s, w, PointerKind::Mouse, frames, meta);
        }
        Step::Scroll {
            at,
            vertical,
            horizontal,
        } => {
            let (x, y) = app(at);
            let e = w.mouse.scroll(now, x, y, vertical, horizontal, meta);
            deliver(s, w, InputEvent::Motion(e));
        }
        Step::Key { code, down } => {
            if down {
                focus(s, w);
            }
            if let Some(scan) = crate::drive::scan_code_of(code) {
                key_input(s, w, now, scan, down);
            } else if (1..=400).contains(&code) {
                // A key no PC keyboard has (Back, Home, Menu, ...): the
                // virtual keyboard's, as the system sends it.
                let down_time = if down {
                    w.virtual_keys.retain(|k| k.0 != code);
                    w.virtual_keys.push((code, now));
                    now
                } else {
                    match w.virtual_keys.iter().position(|k| k.0 == code) {
                        Some(i) => w.virtual_keys.remove(i).1,
                        None => now,
                    }
                };
                let mut e = keys::system_back(down_time)[usize::from(!down)].clone();
                e.key_code = code;
                e.event_time_ns = now;
                if code != kc::BACK {
                    e.flags = ak::FLAG_FROM_SYSTEM;
                }
                deliver(s, w, InputEvent::Key(e));
            } else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("no such key code: {code}"),
                ));
            }
        }
        Step::Text(text) => {
            if text.is_empty() {
                return Ok(());
            }
            focus(s, w);
            deliver(s, w, InputEvent::Ime(ImeEvent::Commit { text }));
        }
        Step::Focus(has_focus) => {
            if has_focus != w.has_focus {
                if !has_focus {
                    for k in w.keys.cancel_all(now, win::locks()) {
                        deliver(s, w, InputEvent::Key(k));
                    }
                }
                deliver(s, w, InputEvent::Focus { has_focus });
            }
        }
    }
    Ok(())
}

/// Whether everything sent to the window's app was handled.
fn input_idle(w: &Win) -> bool {
    w.typed.is_empty()
        && w.commit_wait.is_none()
        && w.main_channels.iter().all(|c| c.publisher.pending() == 0)
        && w.children.iter().all(|c| c.publisher.pending() == 0)
}

fn create_window(spec: WindowSpec) -> io::Result<WindowId> {
    programmatic(|| create_window_inner(spec))
}

/// SM_CXSMICON and SM_CXICON at `dpi`.
fn icon_sizes(dpi: u32) -> (u32, u32) {
    (16 * dpi / 96, 32 * dpi / 96)
}

/// The small and the big icon of a window's spec.
fn spec_icons(spec: &WindowSpec, dpi: u32) -> Option<(shell::Icon, shell::Icon)> {
    let (small, big) = icon_sizes(dpi);
    let loaded = match (spec.icon.as_deref(), spec.icon_bytes.as_deref()) {
        (Some(p), _) => Some((
            shell::load_icon(p, small).and_then(|s| Ok((s, shell::load_icon(p, big)?))),
            p.display().to_string(),
        )),
        (None, Some(b)) => Some((
            shell::load_icon_bytes(b, small).and_then(|s| Ok((s, shell::load_icon_bytes(b, big)?))),
            "(bytes)".to_string(),
        )),
        (None, None) => None,
    };
    loaded.and_then(|(r, name)| match r {
        Ok(icons) => Some(icons),
        Err(e) => {
            eprintln!("andruna-compositor: icon {name}: {e}");
            None
        }
    })
}

fn create_window_inner(spec: WindowSpec) -> io::Result<WindowId> {
    // Size from the work area of the monitor the window opens on (the
    // saved placement's, or the default one) at its DPI; the window is
    // re-laid out on its real monitor right after creation.
    let probe = win::create_window(&spec.title, Size::new(100, 100), 96)?;
    // A starting window of the launcher that asked: this window takes its
    // place. One that is already gone (the user closed it) still gives a
    // hidden window, which reports the close at the first poll.
    let starting = spec.starting_window.and_then(|sw| {
        let h = Hwnd(sw.hwnd);
        if !win::is_window(h) {
            return Some((h, None));
        }
        win::is_window_of(h, sw.pid).then(|| (h, Some(win::window_rect(h))))
    });
    let saved = spec.placement.filter(|_| spec.client_size.is_none());
    let (dpi, monitor) = match (starting, saved) {
        (Some((_, Some(r))), _) => {
            let m = win::monitor_at(r.left + r.width() / 2, r.top + r.height() / 2);
            (win::monitor_dpi(m.handle), m)
        }
        (_, Some(p)) => {
            let m = win::monitor_at(p.left + p.width_dip / 2, p.top + CAPTION_HEIGHT_DIP / 2);
            (win::monitor_dpi(m.handle), m)
        }
        _ => (win::dpi(probe), win::monitor_of(probe)),
    };
    // The bottom bar is outside the app's window (ADR 0145): a preset's
    // content keeps its size and the window grows by the bar.
    let bar = chrome::bar_height(spec.bottom_bar, dpi);
    let work = Size::new(monitor.work.width(), monitor.work.height() - bar);
    let fixed_dp = (!spec.activity.resizeable)
        .then(|| config::fixed_content_dp(&spec.activity, work, dpi, spec.size_preset));
    let client = spec.client_size.unwrap_or_else(|| {
        let c = config::initial_client_size(&spec.activity, fixed_dp, work, dpi, spec.size_preset);
        Size::new(c.width, c.height + bar)
    });
    let saved =
        saved.map(|p| config::update_saved(p, &spec.activity, work, dpi, spec.size_preset, bar));
    let hwnd = probe;
    let night = with_state(|s| s.traits.night).unwrap_or(false);
    win::style_frame(
        hwnd,
        match spec.caption_color {
            Some(c) => Rgb(c).foreground() == Rgb(0xFF_FFFF),
            None => night,
        },
        spec.caption_color,
        spec.chrome_text.rtl,
    );
    let min = min_client_size(&spec, dpi);
    MIN_SIZE.with(|m| m.borrow_mut().insert(hwnd.0, min));
    match (starting, saved) {
        (Some((_, Some(r))), _) => {
            // The same rectangle; twice, as for a saved placement.
            win::set_window_rect(hwnd, r);
            win::set_window_rect(hwnd, r);
        }
        (_, Some(p)) => {
            let frame = Size::new(2 * win::frame_x(dpi), win::frame_y(dpi));
            let outer = config::restore_placement(&p, dpi, monitor.work, frame, min);
            // The first move may cross to a monitor of another scale, and
            // Windows then rescales the window: the second one sets the
            // size at the window's final DPI.
            win::set_window_rect(hwnd, outer);
            win::set_window_rect(hwnd, outer);
        }
        _ => {
            win::set_client_size(hwnd, client);
            win::center_on_monitor(hwnd);
        }
    }
    let starting = starting.map(|(h, _)| h);
    let sizing = if spec.client_size.is_some() || saved.is_some() || starting.is_some() {
        Sizing::Kept
    } else {
        Sizing::Preset
    };
    // Before the window is shown, so the taskbar button appears in the
    // app's group with its icon.
    if let Some(id) = &spec.app_user_model_id
        && let Err(e) = shell::set_app_user_model_id(hwnd, id)
    {
        eprintln!("andruna-compositor: AppUserModelID {id}: {e}");
    }
    let icons = spec_icons(&spec, dpi);
    if let Some((s, b)) = &icons {
        shell::set_window_icons(hwnd, s, b);
    }

    let id = with_state(|s| -> io::Result<WindowId> {
        let tree = s.gfx.create_tree(hwnd)?;
        let id = WindowId(s.next_id);
        s.next_id += 1;
        s.ids.insert(id, hwnd.0);
        s.wins.insert(
            hwnd.0,
            Win {
                id,
                hwnd,
                spec: spec.clone(),
                fixed_dp,
                held: spec.activity.hold.map(held_from),
                sizing,
                placement: None,
                tree,
                layout: None,
                dpi,
                monitor: 0,
                origin: (0, 0),
                surfaces: Vec::new(),
                mouse: PointerTracker::new(PointerKind::Mouse),
                touch: PointerTracker::new(PointerKind::Touch),
                pen: PointerTracker::new(PointerKind::Pen),
                touchpad: touchpad_viewport(hwnd),
                gestures: {
                    let mut g = TouchpadGestures::default();
                    g.set_swipe_back(spec.swipe_back);
                    g
                },
                touchpad_seen: None,
                keys: KeyTracker::new(),
                joystick: spec.joystick.clone().map(JoystickConfig::clamped),
                stick: Stick::default(),
                mix: TouchMix::default(),
                picking: false,
                pick_swallow: false,
                virtual_keys: Vec::new(),
                last_touch_frame: None,
                chrome: ChromeLayout::default(),
                hover: None,
                pressed: None,
                tip: None,
                location: LocationLight::default(),
                bar: None,
                expect_chars: Default::default(),
                after_dead: false,
                high_surrogate: None,
                composing: false,
                composition_sent: false,
                composition_over: false,
                publisher: None,
                main_channels: Vec::new(),
                pointer_to: None,
                keys_to: KeysTo::Newest,
                keys_down: Vec::new(),
                watch: None,
                children: Vec::new(),
                next_child: 1,
                typed: std::collections::VecDeque::new(),
                commit_wait: None,
                editor_late: None,
                gesture: crate::child_input::Target::Main,
                drag: None,
                keyboard: None,
                keyboard_busy: false,
                keyboard_missed: false,
                keyboard_now: Keyboard::default(),
                keyboard_asked: 0,
                keyboard_wait: KeyboardWait::None,
                keyboard_cover: Cover::default(),
                last_pointer: None,
                has_focus: false,
                focus: crate::child_input::Target::Main,
                presented: Vec::new(),
                app_process: None,
                display_events: Vec::new(),
                adopted: false,
                starting,
                occluders_sent: None,
                dim: None,
                caption: None,
                _icons: icons,
            },
        );
        Ok(id)
    })
    .unwrap_or_else(|| Err(io::Error::other("compositor busy")));
    let id = match id {
        Ok(id) => id,
        Err(e) => {
            win::destroy(hwnd);
            return Err(e);
        }
    };
    win::set_menu_item(
        hwnd,
        STICK_MENU_ID,
        spec.joystick.as_ref().map(|j| j.menu_text.as_str()),
    );
    win::set_menu_item(
        hwnd,
        REPORT_MENU_ID,
        Some(spec.chrome_text.report.as_str()).filter(|t| !t.is_empty()),
    );
    relayout(hwnd);
    with_state(|s| {
        if let Some(w) = s.wins.get_mut(&hwnd.0)
            && let (Some(splash), Some(l)) = (w.spec.splash.clone(), w.layout)
        {
            let _ = show_splash(&s.gfx, s.traits.night, w, &splash, l.content);
            let _ = s.gfx.commit();
        }
        update_keyboard_layout(s);
    });
    if starting.is_some() {
        // Shown over the starting window later (`reveal`).
        win::set_timer(hwnd, STARTING_POLL_TIMER, STARTING_POLL_MS);
        win::set_timer(hwnd, STARTING_REVEAL_TIMER, STARTING_REVEAL_MS);
        return Ok(id);
    }
    win::show(hwnd, !spec.no_activate);
    relayout(hwnd);
    Ok(id)
}

/// Draws the splash of `w` over `area` in the current app mode.
fn show_splash(gfx: &Gfx, night: bool, w: &mut Win, splash: &Splash, area: Rect) -> io::Result<()> {
    let px = config::dp_to_px(160, config::density_dpi(w.dpi));
    let (background, icon_background) = splash.colors(night);
    gfx.show_splash(
        &mut w.tree,
        area,
        Rgb(background),
        icon_background.map(Rgb),
        splash.icon.as_ref(),
        px,
    )
}

/// Shows a hidden window that replaces a starting window: at the
/// starting window's current place (the user may have moved it), above
/// it, active if it was; then waits for DWM to compose it and reports
/// [`Event::Shown`].
fn reveal(h: Hwnd) {
    let Some(start) =
        with_state(|s| s.wins.get_mut(&h.0).and_then(|w| w.starting.take())).flatten()
    else {
        return;
    };
    win::kill_timer(h, STARTING_POLL_TIMER);
    win::kill_timer(h, STARTING_REVEAL_TIMER);
    if win::is_window(start) {
        let r = win::window_rect(start);
        if !win::is_minimized(start) && r != win::window_rect(h) {
            programmatic(|| win::set_window_rect(h, r));
        }
        if win::is_minimized(start) {
            win::show_minimized(h);
        } else if win::is_foreground(start) {
            win::show(h, true);
        } else {
            win::show_above(h, start);
        }
    } else {
        win::show(h, true);
    }
    relayout(h);
    with_state(|s| {
        let _ = s.gfx.commit();
    });
    // The starting window goes once DWM shows this one.
    crate::sys::gfx::dwm_flush();
    with_state(|s| {
        if let Some(w) = s.wins.get(&h.0) {
            emit(s, Event::Shown { window: w.id });
        }
    });
}

fn update_keyboard_layout(s: &mut State) {
    let layout = ime::current_layout();
    if s.layout_kcm == Some(layout) {
        return;
    }
    s.layout_kcm = Some(layout);
    let kcm = kcm::generate(|scan, mods: Mods| ime::key_output(layout, scan, mods));
    emit(s, Event::KeyboardLayout { layout, kcm });
}

/// The caption height of a window at `dpi`.
fn caption_height(dpi: u32) -> i32 {
    config::dip_to_px(CAPTION_HEIGHT_DIP, dpi)
}

/// The smallest client size of a window: the app's minimum, the caption
/// and the bottom bar.
fn min_client_size(spec: &WindowSpec, dpi: u32) -> Size {
    let m = config::min_client_size(&spec.activity, dpi);
    Size::new(m.width, m.height + chrome::bar_height(spec.bottom_bar, dpi))
}

/// A timer's period for a duration, at least 1 ms.
fn timer_ms(d: Duration) -> u32 {
    d.as_millis().clamp(1, u32::MAX as u128) as u32
}

/// The color of the location indicator on a chrome whose text is `fg`:
/// Windows' accent, lightened on dark chrome and darkened on light chrome
/// so it stays legible, as Windows' own accent text is.
fn indicator_color(accent: Option<u32>, fg: Rgb) -> Option<Rgb> {
    let a = accent?;
    let mix = |c: u32, to: u32, f: f32| -> u32 {
        let ch = |s: u32| {
            let x = ((c >> s) & 0xFF) as f32;
            let y = ((to >> s) & 0xFF) as f32;
            ((x + (y - x) * f).round() as u32).min(255) << s
        };
        ch(16) | ch(8) | ch(0)
    };
    Some(Rgb(if fg.0 == 0xFFFFFF {
        mix(a, 0xFFFFFF, 0.45)
    } else {
        mix(a, 0x000000, 0.2)
    }))
}

/// The chrome's buttons as drawn: their icon, hover and pressed state.
fn glyphs(w: &Win, accent: Option<u32>, fg: Rgb, in_bar: bool) -> Vec<Glyph> {
    w.chrome
        .buttons
        .iter()
        .filter(|(_, r)| w.chrome.bar.is_some_and(|bar| bar.contains(r.left, r.top)) == in_bar)
        .map(|(b, r)| Glyph {
            rect: *r,
            glyph: match b {
                Button::Location => GLYPH_LOCATION,
                Button::Report => GLYPH_REPORT,
                Button::Fit => GLYPH_FIT,
                _ if w.spec.chrome_text.rtl => GLYPH_BACK_RTL,
                _ => GLYPH_BACK,
            },
            hover: w.hover == Some(*b),
            pressed: w.pressed == Some(*b) && w.hover == Some(*b),
            color: (*b == Button::Location)
                .then(|| indicator_color(accent, fg))
                .flatten(),
        })
        .collect()
}

fn held_from(h: config::Hold) -> Held {
    h.size.map_or(Held::Next, Held::Size)
}

/// Measures the window and updates its layout, tree and caption; reports
/// configuration changes.
fn relayout(h: Hwnd) {
    let done = with_state(|s| {
        let Some(w) = s.wins.get_mut(&h.0) else {
            return;
        };
        let dpi = win::dpi(h);
        let mon = win::monitor_of(h);
        let (ox, oy) = win::client_origin(h);
        let size = win::client_size(h);
        if size.width <= 0 || size.height <= 0 {
            return; // minimized
        }
        let caption_px = caption_height(dpi);
        let bar_px = chrome::bar_height(w.spec.bottom_bar, dpi);
        let m = WindowMetrics {
            client: size,
            dpi,
            caption_px,
            bottom_bar_px: bar_px,
        };
        let fresh = config::compute(&m, &w.spec.activity, w.fixed_dp, &s.traits);
        if w.held == Some(Held::Next) {
            w.held = Some(Held::Size(config::HeldSize {
                size: fresh.config.window.bounds.size(),
                density_dpi: fresh.config.density_dpi,
            }));
        }
        let (layout, fit) = match w.held {
            Some(Held::Size(held)) => (
                config::compute_held(&m, held, &s.traits),
                config::offers_fit(held, &fresh.config),
            ),
            _ => (fresh, false),
        };
        let changes = w
            .layout
            .map(|old| config::diff(&old.config, &layout.config));
        w.origin = (ox, oy);
        let placed = w.layout != Some(layout);
        if placed {
            let bar_top = (bar_px > 0).then_some(size.height - bar_px);
            let _ = w
                .tree
                .set_content(layout.content, layout.scale, Some(caption_px), bar_top);
        }
        let mut other_display = false;
        if w.dpi != dpi || w.monitor != mon.handle {
            w.dpi = dpi;
            w.monitor = mon.handle;
            other_display = true;
            let target = vsync::monitor_target(mon.handle);
            let period = display_period(&s.gfx, target);
            for c in &w.display_events {
                c.set_display(target, period);
            }
            MIN_SIZE.with(|ms| ms.borrow_mut().insert(h.0, min_client_size(&w.spec, dpi)));
            let _ = s.events.send(Event::Display {
                window: w.id,
                target,
                dpi,
                size: mon.rect.size(),
                refresh_period_ns: period,
            });
        }
        let rtl = w.spec.chrome_text.rtl;
        let buttons = win::caption_button_bounds(h).map_or_else(
            || {
                let width = config::dip_to_px(138, dpi);
                let left = if rtl { 0 } else { size.width - width };
                (left, left + width)
            },
            |b| (b.left, b.right),
        );
        let fg = caption_foreground(&s.traits, w.spec.caption_color);
        w.chrome = chrome::layout(
            size,
            dpi,
            caption_px,
            buttons,
            w.spec.bottom_bar,
            rtl,
            w.location.is_on(Instant::now()),
        );
        if w.spec.chrome_text.report.is_empty() {
            w.chrome = std::mem::take(&mut w.chrome).without(Button::Report);
        }
        if !fit {
            w.chrome = std::mem::take(&mut w.chrome).without(Button::Fit);
        }
        uia::set(h, &w.chrome.buttons, &w.spec.chrome_text);
        uia_app::set_content(h.0, layout.content, layout.scale);
        let caption = Caption {
            width: size.width,
            height: caption_px,
            dpi,
            background: w.spec.caption_color.map(Rgb),
            foreground: fg,
            title: w.spec.title.clone(),
            glyphs: glyphs(w, s.accent, fg, false),
            buttons,
            rtl,
        };
        if w.caption.as_ref() != Some(&caption) {
            let _ = s.gfx.draw_caption(&mut w.tree, &caption);
            w.caption = Some(caption);
        }
        let bar = w.chrome.bar.map(|r| Bar {
            top: r.top,
            width: r.width(),
            height: r.height(),
            dpi,
            background: w.spec.caption_color.map(Rgb),
            foreground: fg,
            glyphs: glyphs(w, s.accent, fg, true),
        });
        if w.bar != bar {
            let _ = s.gfx.draw_bar(&mut w.tree, bar.as_ref());
            w.bar = bar;
        }
        if w.tree.has_splash()
            && let (Some(sp), Some(old)) = (w.spec.splash.clone(), w.layout)
            && old.content != layout.content
        {
            let _ = show_splash(&s.gfx, s.traits.night, w, &sp, layout.content);
        }
        let _ = s.gfx.commit();
        let first = w.layout.is_none();
        w.layout = Some(layout);
        // The app area moved or was scaled: the app's WebView windows
        // follow (ADR 0116).
        send_occluders(w, false);
        let changes = match changes {
            _ if first => Some(0),
            Some(c) if c != 0 => Some(c),
            // Nothing the app knows of its window changed, but sysd learns
            // where the content is in the window, and of the display of an
            // app's own window, with this event.
            _ if placed || other_display => Some(0),
            _ => None,
        };
        if let Some(changes) = changes {
            if let Some(p) = w.publisher.as_ref() {
                let c = wire_configuration(&s.gfx, &layout, changes);
                let _ = p.send_surface(SurfaceMessage::Configuration(c));
            }
            let _ = s.events.send(Event::Configuration {
                window: w.id,
                layout,
                changes,
            });
        }
        // The window moved or has another size: the keyboard covers
        // another part of it.
        if let Some(mut w) = s.wins.remove(&h.0) {
            tell_keyboard(s, &mut w, false);
            s.wins.insert(h.0, w);
        }
    });
    if done.is_none() {
        // The state is in use further up the stack: lay out later.
        win::post(h, WM_APP_RELAYOUT);
    }
}

fn clamp_rows(h: u32) -> u32 {
    h.clamp(1, 16384)
}

/// The compact configuration of a layout for the app's channel.
fn wire_configuration(gfx: &Gfx, l: &WindowLayout, changes: u32) -> WireConfiguration {
    let period = gfx
        .frame_statistics()
        .filter(|f| f.2 > 0)
        .map_or(0, |f| clock::qpc_duration_ns(f.2));
    let app = l.config.window.app_bounds;
    WireConfiguration {
        changes,
        width_px: app.width(),
        height_px: app.height(),
        density_dpi: l.config.density_dpi,
        width_dp: l.config.screen_width_dp,
        height_dp: l.config.screen_height_dp,
        orientation: l.config.orientation,
        vsync_period_ns: period,
    }
}

/// Duplicates a surface's handle into the app and sends it.
fn offer_surface(win: &mut Win, sid: SurfaceId, process: Option<usize>) -> io::Result<()> {
    if process.is_some() {
        win.app_process = process;
    }
    let p = win
        .publisher
        .as_ref()
        .ok_or_else(|| io::Error::other("the window has no app channel"))?;
    let v = win
        .surfaces
        .iter()
        .find(|v| v.id == sid)
        .ok_or_else(|| io::Error::other("no such surface"))?;
    let value = v.visual.handle().duplicate_into(process)?;
    // Every producer presents premultiplied alpha; an opaque surface's
    // backing makes it look as if alpha were ignored (ADR 0120).
    let msg = SurfaceMessage::Attach {
        surface: sid.0,
        handle: value as u64,
        width: v.size.0,
        height: v.size.1,
        z: v.z,
        translucent: true,
    };
    if let Err(e) = p.send_surface(msg) {
        // Not handed over: close the copy where it is.
        match process {
            Some(proc_) => crate::sys::shm::close_in(proc_, value),
            // SAFETY: the value was just duplicated into this process.
            None => drop(unsafe { crate::sys::shm::Handle::from_raw(value) }),
        }
        return Err(io::Error::other(e.to_string()));
    }
    Ok(())
}

/// Reads what every window's app sent.
fn drain_channels() {
    with_state(|s| {
        let hs: Vec<isize> = s.wins.keys().copied().collect();
        for h in hs {
            if let Some(mut w) = s.wins.remove(&h) {
                drain_channel(s, &mut w);
                s.wins.insert(h, w);
            }
        }
    });
}

/// Reads finished replies and surface messages from the window's app.
fn drain_channel(s: &mut State, w: &mut Win) {
    let now = clock::uptime_ns();
    let mut closed = false;
    for c in w.main_channels.iter_mut() {
        for reply in c.publisher.take_replies() {
            if matches!(reply, crate::input_channel::Reply::Closed) {
                c.closed = true;
                closed = true;
            }
            emit(
                s,
                Event::InputReply {
                    window: w.id,
                    reply,
                },
            );
        }
    }
    if closed {
        drop_closed_channels(w);
    }
    for c in w.children.iter_mut() {
        for reply in c.publisher.take_replies() {
            emit(
                s,
                Event::InputReply {
                    window: w.id,
                    reply,
                },
            );
        }
    }
    hear_of_focus(w, now);
    if !w.typed.is_empty() {
        pump_typed(s, w);
    }
    let Some(p) = w.publisher.as_mut() else {
        return;
    };
    let msgs = match p.poll(now) {
        Ok((_, m)) => m,
        // A corrupted channel: the app's input and surface messages stop,
        // other windows are not affected.
        Err(_) => return,
    };
    for m in msgs {
        match m {
            SurfaceMessage::Presented {
                surface,
                width,
                height,
                bottom_up,
                scale_to_window,
            } => presented(
                s,
                w,
                SurfaceId(surface),
                (width, height),
                bottom_up,
                scale_to_window,
            ),
            SurfaceMessage::CreateChild {
                request,
                parent,
                width,
                height,
                opaque,
            } => {
                let surface = create_child(s, w, parent, width, height, opaque);
                if let Some(p) = w.publisher.as_ref() {
                    let _ = p.send_surface(SurfaceMessage::ChildCreated { request, surface });
                }
            }
            SurfaceMessage::ChildGeometry(g) => place_child(s, w, g),
            SurfaceMessage::RemoveChild { surface } => {
                // Only child surfaces: the window service owns the others.
                if !is_shadow(w, surface)
                    && let Some(id) = w
                        .surfaces
                        .iter()
                        .find(|v| v.id.0 == surface && v.child.is_some())
                        .map(|v| v.id)
                {
                    remove_surface(s, w, id);
                }
            }
            SurfaceMessage::OpenDisplayEvents { request } => {
                let handle = open_display_events(s, w).unwrap_or_else(|e| {
                    eprintln!("andruna-compositor: no display event connection: {e}");
                    0
                });
                if let Some(p) = w.publisher.as_ref()
                    && p.send_surface(SurfaceMessage::DisplayEvents { request, handle })
                        .is_err()
                    && handle != 0
                {
                    close_app_handle(w.app_process, handle as usize);
                }
            }
            SurfaceMessage::AdoptChild { request, hwnd } => {
                let ok = adopt_child(w, hwnd as isize);
                if let Some(p) = w.publisher.as_ref() {
                    let _ = p.send_surface(SurfaceMessage::ChildAdopted { request, ok });
                }
                if ok {
                    w.adopted = true;
                    w.occluders_sent = None;
                    send_occluders(w, true);
                }
            }
            // Other surface messages go to the app, not from it.
            _ => {}
        }
    }
}

/// The refresh period of display `target` from the compositor's latest
/// frame, else the compositor clock's.
fn display_period(gfx: &Gfx, target: Option<TargetId>) -> Option<i64> {
    if let (Some(t), Some((_, targets))) = (target, vsync::latest_frame())
        && let Some(tt) = targets.iter().find(|x| x.id == t && x.vblank > 0)
    {
        return Some(clock::qpc_duration_ns(tt.vblank));
    }
    gfx.frame_statistics()
        .filter(|f| f.2 > 0)
        .map(|f| clock::qpc_duration_ns(f.2))
}

/// A new display event connection for the window's app (ADR 0087): its
/// end duplicated into the app process, or 0 on failure.
fn open_display_events(s: &State, w: &mut Win) -> io::Result<u64> {
    if s.display_events.get().is_none() {
        let _ = s.display_events.set(DisplayEventServer::start()?);
    }
    let server = s
        .display_events
        .get()
        .ok_or_else(|| io::Error::other("no display event server"))?;
    let target = vsync::monitor_target(w.monitor);
    let period = display_period(&s.gfx, target);
    let (conn, app) = server.connect(target, period)?;
    let value = app.duplicate_into(
        w.app_process
            .map_or_else(current_process, |p| p as *mut core::ffi::c_void),
        false,
    )?;
    w.display_events.retain(|c| !c.is_closed());
    w.display_events.push(conn);
    Ok(value as u64)
}

/// Makes a top-level window of the window's app a child window of the
/// task window (ADR 0116).
fn adopt_child(w: &Win, child: isize) -> bool {
    let pid = w
        .app_process
        .map_or_else(std::process::id, crate::sys::win::process_id);
    match crate::sys::win::adopt_child(w.hwnd, child, pid) {
        Ok(()) => true,
        Err(e) => {
            eprintln!("andruna-compositor: window {child:#x} not adopted: {e}");
            false
        }
    }
}

/// Closes a handle duplicated into the app that could not be handed over.
fn close_app_handle(process: Option<usize>, value: usize) {
    match process {
        Some(p) => crate::sys::shm::close_in(p, value),
        // SAFETY: the value was just duplicated into this process.
        None => drop(unsafe { crate::sys::shm::Handle::from_raw(value) }),
    }
}

/// A producer presented: the visual follows its orientation, and the
/// first frame of the window ends the splash.
fn presented(
    s: &State,
    w: &mut Win,
    sid: SurfaceId,
    (width, height): (u32, u32),
    bottom_up: bool,
    scale_to_window: bool,
) {
    // Only this window's surfaces: the app cannot reach others.
    let Some(v) = w.surfaces.iter().find(|v| v.id == sid) else {
        return;
    };
    let mut commit = v
        .visual
        .set_orientation(bottom_up.then_some(clamp_rows(height)))
        .unwrap_or(false);
    // The backing covers what is shown.
    commit |= v.visual.set_size((width, height)).unwrap_or(false);
    // A window surface whose producer sized its buffers itself and asked
    // for them to be stretched (scale-to-window) fills the surface's size;
    // child surfaces are scaled by their layer tree.
    if v.child.is_none() {
        let scale = if scale_to_window && width > 0 && height > 0 {
            (
                v.size.0 as f32 / width as f32,
                v.size.1 as f32 / height as f32,
            )
        } else {
            (1.0, 1.0)
        };
        commit |= v
            .visual
            .set_geometry(scale, None, (width, height))
            .unwrap_or(false);
    }
    let first = !w.presented.contains(&sid);
    if first {
        w.presented.push(sid);
        if w.starting.is_some() {
            // Shown over the starting window, outside this borrow.
            win::post(w.hwnd, WM_APP_REVEAL);
        }
        if w.tree.has_splash() {
            let _ = s.gfx.fade_splash(&mut w.tree, SPLASH_FADE_MS);
            win::set_timer(w.hwnd, SPLASH_TIMER, SPLASH_FADE_MS + 50);
            commit = true;
        }
    }
    if commit {
        let _ = s.gfx.commit();
    }
    // The app drew at this size: the window no longer turns with the
    // activity on top of it, which is letterboxed instead (ADR 0110).
    w.sizing = Sizing::Kept;
    emit(
        s,
        Event::SurfacePresented {
            window: w.id,
            surface: sid,
            width,
            height,
            bottom_up,
            at_ns: clock::uptime_ns(),
        },
    );
}

/// The pointer id of synthetic touches (no Windows pointer has it).
const SYNTHETIC_TOUCH_ID: u32 = 0xFFFF_0001;
/// The window menu's "Set stick position" (ADR 0228), a `WM_SYSCOMMAND`
/// id: below `0xF000`, its low four bits clear.
const STICK_MENU_ID: usize = 0x0A10;
/// The window menu's "Report a problem" (ADR 0261), likewise.
const REPORT_MENU_ID: usize = 0x0A20;
/// `WM_NCHITTEST`'s client area.
const HTCLIENT: u32 = 1;

fn current_process() -> *mut core::ffi::c_void {
    // The pseudo handle of this process (GetCurrentProcess).
    -1isize as *mut core::ffi::c_void
}

/// The channel of one activity's window.
struct MainChannel {
    /// The window service's name for it; `None`: it has none.
    id: Option<u64>,
    publisher: Box<crate::input_channel::InputChannelPublisher>,
    /// The app closed its end.
    closed: bool,
}

/// Which of the window's main channels has the focus and gets the keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeysTo {
    /// The newest: nobody says which.
    Newest,
    /// None yet: the activity in front has no window that can take them.
    Nobody,
    Channel(u64),
}

/// Where a key went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeyPlace {
    Main(KeysTo),
    Child(u64),
    /// Its window lost the focus and was told the key is up: the rest of it
    /// is for nobody.
    Released,
}

/// A key that is down.
struct KeyDown {
    /// Its press.
    key: crate::input::KeyEvent,
    place: KeyPlace,
}

/// A new `InputChannel` pair for the window: the dispatcher's end goes to
/// the window, the app's end is returned.
fn new_input_channel(
    window: WindowId,
    id: Option<u64>,
) -> io::Result<andruna_seqpacket::SeqPacket> {
    let (disp, app) = andruna_seqpacket::SeqPacket::pair()?;
    let thread = win::current_thread_id();
    let waker: Box<dyn Fn() + Send + Sync> = Box::new(move || {
        win::post_thread(thread, WM_APP_CHANNEL);
    });
    let p = crate::input_channel::InputChannelPublisher::new(disp, Some(waker))?;
    with_window(window, |_, win| {
        let mut p = p;
        if id.is_some() && win.keys_to == KeysTo::Newest {
            win.keys_to = KeysTo::Nobody;
        }
        // The window may have taken the focus before the app had its
        // channel (the task window is shown, then the activity attaches):
        // the app is told now, or it never starts its input connection.
        if win.keys_to == KeysTo::Newest
            && win.has_focus
            && win.focus == crate::child_input::Target::Main
        {
            let _ = p.publish(&InputEvent::Focus { has_focus: true }, clock::uptime_ns());
        }
        win.main_channels.push(MainChannel {
            id,
            publisher: Box::new(p),
            closed: false,
        });
    })
    .ok_or_else(|| io::Error::other("no such window"))?;
    Ok(app)
}

/// Forgets the main channels whose activity's window is gone, but the last
/// one (input for it is dropped). Without someone who says where the focus
/// is, the one below the newest gets it back.
fn drop_closed_channels(w: &mut Win) {
    let newest_closed = w.main_channels.last().is_some_and(|c| c.closed);
    if w.main_channels.iter().all(|c| c.closed) {
        w.main_channels.drain(..w.main_channels.len() - 1);
        return;
    }
    w.main_channels.retain(|c| !c.closed);
    if newest_closed
        && w.keys_to == KeysTo::Newest
        && w.has_focus
        && w.focus == crate::child_input::Target::Main
        && let Some(c) = w.main_channels.last_mut()
    {
        let _ = c
            .publisher
            .publish(&InputEvent::Focus { has_focus: true }, clock::uptime_ns());
    }
}

/// The main channel that has the focus and gets the keys.
fn key_channel(w: &mut Win) -> Option<&mut crate::input_channel::InputChannelPublisher> {
    let c = match w.keys_to {
        KeysTo::Newest => w.main_channels.last_mut(),
        KeysTo::Nobody => None,
        KeysTo::Channel(id) => w.main_channels.iter_mut().find(|c| c.id == Some(id)),
    };
    c.map(|c| &mut *c.publisher)
}

/// The main channel a pointer event is for: a gesture starts in the window
/// that has the focus and stays there. One that was left can still have the
/// newest channel, until the app removes its window, but takes no more
/// presses. While nobody has the focus, the newest gets it.
fn pointer_channel<'a>(
    w: &'a mut Win,
    m: &crate::input::MotionEvent,
) -> Option<&'a mut crate::input_channel::InputChannelPublisher> {
    if crate::child_input::starts_gesture(m) {
        w.pointer_to = match w.keys_to {
            KeysTo::Channel(id) if w.main_channels.iter().any(|c| c.id == Some(id)) => Some(id),
            _ => w.main_channels.last().and_then(|c| c.id),
        };
    }
    let c = match w.pointer_to {
        Some(id) => w.main_channels.iter_mut().find(|c| c.id == Some(id)),
        None => w.main_channels.last_mut(),
    };
    c.map(|c| &mut *c.publisher)
}

/// Whether the keys are for an activity whose window cannot take them yet.
fn keys_wait(w: &Win) -> bool {
    w.focus == crate::child_input::Target::Main
        && match w.keys_to {
            KeysTo::Newest => false,
            KeysTo::Nobody => true,
            KeysTo::Channel(id) => !w.main_channels.iter().any(|c| c.id == Some(id)),
        }
}

/// Moves the focus and the keys to another activity's window (or takes them
/// from the last one, until the next is ready), telling both.
fn move_keys(s: &State, w: &mut Win, to: KeysTo) {
    if to == w.keys_to {
        return;
    }
    let main = w.focus == crate::child_input::Target::Main;
    if main {
        leave_window(s, w);
    }
    let focused = w.has_focus && main;
    if focused {
        deliver_main(s, w, InputEvent::Focus { has_focus: false });
    }
    w.keys_to = to;
    if focused {
        deliver_main(s, w, InputEvent::Focus { has_focus: true });
    }
    if main && to != KeysTo::Nobody {
        w.editor_late = Some(EditorWait::new(clock::uptime_ns()));
    }
    pump_typed(s, w);
}

/// The window that has the focus is about to lose it to another one of the
/// app: it is told that the keys pressed in it are up, and its editor that
/// the input method's composition ended.
fn leave_window(s: &State, w: &mut Win) {
    let mut down = std::mem::take(&mut w.keys_down);
    for d in &mut down {
        let went = std::mem::replace(&mut d.place, KeyPlace::Released);
        release_key(w, went, &d.key);
    }
    w.keys_down = down;

    if !std::mem::take(&mut w.composition_sent) {
        return;
    }
    // Its end may wait behind keys. What was typed after it is not of it.
    let end = w.typed.iter().position(|(_, t)| {
        matches!(
            t,
            Typed::Ime(ImeEvent::Commit { .. } | ImeEvent::FinishComposing)
        )
    });
    let last = end.map_or(w.typed.len(), |i| i + 1);
    let mut text = None;
    let mut rest = std::collections::VecDeque::new();
    for (i, (at, t)) in std::mem::take(&mut w.typed).into_iter().enumerate() {
        match t {
            Typed::Ime(e) if i < last => {
                if let ImeEvent::Commit { text: t } = e {
                    text = Some(t);
                }
            }
            t => rest.push_back((at, t)),
        }
    }
    w.typed = rest;
    match text {
        Some(text) => {
            emit_commit(s, w, text);
        }
        None => deliver_main(s, w, InputEvent::Ime(ImeEvent::FinishComposing)),
    }
    if end.is_none() && std::mem::take(&mut w.composing) {
        w.composition_over = true;
        // Not from here: Windows answers with messages to this window.
        win::post(w.hwnd, WM_APP_END_COMPOSITION);
    }
}

/// Tells the window a key's press went to that the key is up, canceled.
fn release_key(w: &mut Win, went: KeyPlace, key: &crate::input::KeyEvent) {
    use crate::android::key as ak;
    let now = clock::uptime_ns();
    let mut up = key.clone();
    up.action = ak::ACTION_UP;
    up.flags |= ak::FLAG_CANCELED;
    up.repeat_count = 0;
    up.event_time_ns = now;
    let up = InputEvent::Key(up);
    let c = match went {
        KeyPlace::Child(id) => return publish_child(w, id, &up),
        KeyPlace::Main(KeysTo::Channel(id)) => {
            w.main_channels.iter_mut().find(|c| c.id == Some(id))
        }
        KeyPlace::Main(KeysTo::Newest) => w.main_channels.last_mut(),
        KeyPlace::Main(KeysTo::Nobody) | KeyPlace::Released => None,
    };
    if let Some(c) = c {
        let _ = c.publisher.publish(&up, now);
    }
}

/// A further window's channel (ADR 0108).
struct ChildChannel {
    id: u64,
    publisher: Box<crate::input_channel::InputChannelPublisher>,
    /// Unplaced channels get no input.
    placement: Option<crate::child_input::Placement>,
}

/// A new `InputChannel` for a further window of the task window.
fn new_child_input(window: WindowId) -> io::Result<(u64, andruna_seqpacket::SeqPacket)> {
    let (disp, app) = andruna_seqpacket::SeqPacket::pair()?;
    let thread = win::current_thread_id();
    let waker: Box<dyn Fn() + Send + Sync> = Box::new(move || {
        win::post_thread(thread, WM_APP_CHANNEL);
    });
    let p = crate::input_channel::InputChannelPublisher::new(disp, Some(waker))?;
    let id = with_window(window, |_, w| {
        let id = w.next_child;
        w.next_child += 1;
        w.children.push(ChildChannel {
            id,
            publisher: Box::new(p),
            placement: None,
        });
        id
    })
    .ok_or_else(|| io::Error::other("no such window"))?;
    Ok((id, app))
}

fn placements(w: &Win) -> Vec<(u64, crate::child_input::Placement)> {
    w.children
        .iter()
        .filter_map(|c| c.placement.map(|p| (c.id, p)))
        .collect()
}

/// Publishes to a further window's channel; a full or closed channel
/// drops the event, as for the main channel.
fn publish_child(w: &mut Win, id: u64, event: &InputEvent) {
    if let Some(c) = w.children.iter_mut().find(|c| c.id == id) {
        let _ = c.publisher.publish(event, clock::uptime_ns());
    }
}

/// Moves the focus to the topmost focusable window when it changed (a
/// dialog shown or gone), telling the old and the new one.
fn refocus(s: &State, w: &mut Win) {
    use crate::child_input::Target;
    let target = crate::child_input::key_target(&placements(w));
    if target == w.focus {
        return;
    }
    leave_window(s, w);
    w.editor_late = Some(EditorWait::new(clock::uptime_ns()));
    let old = std::mem::replace(&mut w.focus, target);
    if !w.has_focus {
        return;
    }
    for (t, has_focus) in [(old, false), (target, true)] {
        match t {
            Target::Main => deliver_main(s, w, InputEvent::Focus { has_focus }),
            Target::Child(id) => publish_child(w, id, &InputEvent::Focus { has_focus }),
        }
    }
    // What waited for an activity goes to the dialog that has the focus now.
    pump_typed(s, w);
}

/// What the user typed, in order: a key event or an input method's text.
enum Typed {
    Key(crate::input::KeyEvent),
    Ime(ImeEvent),
}

/// How long a committed text may wait for the editor's answer before the
/// key events after it go on regardless (an editor that does not answer).
const COMMIT_WAIT_NS: i64 = 1_000_000_000;
const COMMIT_TIMER: usize = 2;
const FOCUS_WAIT_TIMER: usize = 11;
const EDITOR_WAIT_TIMER: usize = 12;

/// The channel key events go to now: its key events not yet finished.
fn key_channel_pending(w: &mut Win) -> usize {
    match w.focus {
        crate::child_input::Target::Child(id) => w
            .children
            .iter()
            .find(|c| c.id == id)
            .map_or(0, |c| c.publisher.pending_keys()),
        crate::child_input::Target::Main => key_channel(w).map_or(0, |c| c.pending_keys()),
    }
}

/// Notes when the window that got the focus has handled the focus event:
/// its editor's time runs from then on.
fn hear_of_focus(w: &mut Win, now: i64) {
    if w.editor_late.is_none() || !w.has_focus || keys_wait(w) {
        return;
    }
    let unfinished = match w.focus {
        crate::child_input::Target::Child(id) => w
            .children
            .iter()
            .find(|c| c.id == id)
            .is_some_and(|c| c.publisher.pending_focus()),
        crate::child_input::Target::Main => key_channel(w).is_some_and(|c| c.pending_focus()),
    };
    if let Some(e) = w.editor_late.as_mut() {
        e.focus_event(unfinished, now);
    }
}

/// Forgets what waits. A key whose press was delivered and whose release
/// waited is up all the same.
fn drop_typed(w: &mut Win) {
    for (_, t) in std::mem::take(&mut w.typed) {
        if let Typed::Key(k) = t
            && k.action == crate::android::key::ACTION_UP
            && let Some(i) = key_down(w, &k)
        {
            let d = w.keys_down.swap_remove(i);
            release_key(w, d.place, &d.key);
        }
    }
}

/// Sends committed text to the editor; its id.
fn emit_commit(s: &State, w: &Win, text: String) -> u32 {
    let id = LAST_COMMIT
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        .wrapping_add(1);
    emit(
        s,
        Event::ImeCommit {
            window: w.id,
            id,
            text,
        },
    );
    id
}

/// Sends what was typed in order. Key events go to the focused window's
/// channel and text to the editor's input connection, two paths with their
/// own delays: text waits until the key events before it are finished, and
/// what comes after a committed text waits until the editor took it
/// ([`Event::ImeCommit`], [`Compositor::ime_committed`]). While no activity
/// has the focus all of it waits, for [`FOCUS_WAIT_NS`]. After the focus
/// moved, text waits for the new window's editor ([`EditorWait`]): the input
/// connection is the old window's until then.
fn pump_typed(s: &State, w: &mut Win) {
    let now = clock::uptime_ns();
    hear_of_focus(w, now);
    if let Some((_, since)) = w.commit_wait
        && now - since > COMMIT_WAIT_NS
    {
        w.commit_wait = None;
    }
    if keys_wait(w) {
        let Some((at, _)) = w.typed.front() else {
            return;
        };
        let left = at + FOCUS_WAIT_NS - now;
        if left < 0 {
            // All of it: the rest of a word is not a word.
            drop_typed(w);
        } else {
            win::set_timer(w.hwnd, FOCUS_WAIT_TIMER, (left / 1_000_000) as u32 + 50);
        }
        return;
    }
    while w.commit_wait.is_none() {
        match w.typed.front() {
            Some((_, Typed::Key(_))) => {
                if let Some((_, Typed::Key(k))) = w.typed.pop_front() {
                    deliver_now(s, w, InputEvent::Key(k));
                }
            }
            Some((_, Typed::Ime(_))) => {
                if let Some(late) = w.editor_late {
                    let left = late.left(now);
                    if left < 0 || !w.has_focus {
                        w.typed.pop_front();
                        continue;
                    }
                    win::set_timer(w.hwnd, EDITOR_WAIT_TIMER, (left / 1_000_000) as u32 + 50);
                    return;
                }
                if key_channel_pending(w) > 0 {
                    // Finished replies call this again.
                    return;
                }
                if let Some((_, Typed::Ime(e))) = w.typed.pop_front() {
                    send_text(s, w, e, now);
                }
            }
            None => return,
        }
    }
}

/// Sends an input method's text to the editor.
fn send_text(s: &State, w: &mut Win, event: ImeEvent, now: i64) {
    w.composition_sent = matches!(&event, ImeEvent::Composing { text, .. } if !text.is_empty());
    if let ImeEvent::Commit { text } = event {
        w.commit_wait = Some((emit_commit(s, w, text), now));
        win::set_timer(
            w.hwnd,
            COMMIT_TIMER,
            (COMMIT_WAIT_NS / 1_000_000) as u32 + 50,
        );
    } else {
        deliver_main(s, w, InputEvent::Ime(event));
    }
}

/// What Windows' input method did: its composition's text now, the text it
/// took, or the composition's end.
fn input_method(s: &State, w: &mut Win, event: ImeEvent) {
    if w.composition_over {
        w.composition_over = matches!(event, ImeEvent::Composing { .. });
        return;
    }
    match &event {
        ImeEvent::Composing { text, .. } => w.composing = !text.is_empty(),
        ImeEvent::Commit { .. } => w.composing = false,
        ImeEvent::FinishComposing => {
            if !std::mem::take(&mut w.composing) {
                return;
            }
        }
    }
    deliver(s, w, InputEvent::Ime(event));
}

/// Delivers an input event to the task's window it is for (ADR 0108):
/// pointer gestures to the window under the pointer, keys and focus to
/// the focused one; the main window's events go on as before.
fn deliver(s: &State, w: &mut Win, event: InputEvent) {
    let now = clock::uptime_ns();
    let waits = !w.typed.is_empty() || keys_wait(w);
    let event = match event {
        InputEvent::Ime(e)
            if waits || w.editor_late.is_some() || matches!(e, ImeEvent::Commit { .. }) =>
        {
            w.typed.push_back((now, Typed::Ime(e)));
            return pump_typed(s, w);
        }
        InputEvent::Ime(e) => return send_text(s, w, e, now),
        InputEvent::Key(k) if waits || w.commit_wait.is_some() => {
            w.typed.push_back((now, Typed::Key(k)));
            return pump_typed(s, w);
        }
        event => event,
    };
    deliver_now(s, w, event);
}

/// Starts a drag of the window's app ([`Compositor::start_drag`]).
fn start_drag(s: &State, w: &mut Win, d: DragSpec) -> Option<(i32, i32)> {
    if w.drag.is_some() {
        return None;
    }
    let size = app_window_size(w)?;
    let main = main_surface(w)?;
    let shadow = match d.shadow {
        Some(id) => Some(
            w.surfaces
                .iter()
                .position(|v| v.id == id && v.child.is_some())?,
        ),
        None => None,
    };
    let meta = w.keys.meta_state(win::locks());
    let held = [&w.touch, &w.pen, &w.mouse]
        .into_iter()
        .find(|t| t.device_id() == d.device)?
        .held(clock::uptime_ns(), meta)?;
    let drag = AppDrag::new(&held, d.pointer, d.hot, size)?;
    let at = drag.at();
    deliver(s, w, InputEvent::Motion(held));
    if let Some(i) = shadow {
        // Under the main surface's root, whatever window of the app made
        // it: that one may close while the drag goes on.
        let v = &mut w.surfaces[i];
        v.z = main.1;
        v.child = Some(ChildPlace {
            parent: main.0,
            sub_z: i32::MAX,
            x: 0,
            y: 0,
            visible: true,
        });
        let _ = s.gfx.set_surface_opacity(&v.visual, d.opacity);
    }
    w.drag = Some((drag, d.shadow));
    let _ = restack(w);
    move_shadow(s, w);
    Some(at)
}

/// Puts the drag's shadow at the pointer.
fn move_shadow(s: &State, w: &mut Win) {
    let Some((d, Some(id))) = &w.drag else {
        return;
    };
    let (x, y) = d.shadow_at();
    let Some(v) = w.surfaces.iter_mut().find(|v| v.id == *id) else {
        return;
    };
    if let Some(c) = v.child.as_mut() {
        (c.x, c.y) = (x, y);
    }
    let _ = v.visual.set_position(x, y);
    let _ = s.gfx.commit();
    send_occluders(w, false);
}

/// What a window waits for from its touch keyboard. Windows says later
/// that it came or went; until then what it shows is not the answer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum KeyboardWait {
    #[default]
    None,
    /// Windows agreed to show it.
    Show,
    /// It was closed; `seen` once it showed. One that is closed before it
    /// came may still come, and is closed then.
    Hide { seen: bool },
    /// Asked for again while it closes: shown once it is gone.
    Reshow,
}

/// Makes the window's touch keyboard ([`WindowsPane`]) if it has none.
/// Windows' calls run without the state: they may send the window messages.
fn need_keyboard(h: Hwnd) {
    let missing = with_state(|s| {
        s.wins.get_mut(&h.0).is_some_and(|w| {
            let missing = w.keyboard.is_none() && !w.keyboard_busy;
            w.keyboard_busy |= missing;
            missing
        })
    });
    if missing != Some(true) {
        return;
    }
    let mut made = WindowsPane::new(h)
        .inspect_err(|e| eprintln!("andruna-compositor: no touch keyboard: {e}"))
        .ok()
        .map(|p| Box::new(p) as Box<dyn Pane>);
    let now = made.as_ref().map(|p| p.keyboard()).unwrap_or_default();
    // Without its window it goes here, outside the state.
    with_state(|s| {
        if let Some(w) = s.wins.get_mut(&h.0) {
            w.keyboard_busy = false;
            w.keyboard_now = now;
            w.keyboard = made.take();
        }
    });
}

/// The touch keyboard came, went or moved.
fn keyboard_changed(h: Hwnd) {
    let busy = with_state(|s| {
        s.wins.get_mut(&h.0).is_some_and(|w| {
            w.keyboard_missed |= w.keyboard_busy;
            w.keyboard_busy
        })
    });
    if busy == Some(true) {
        // Looked at again when the call that is running returns.
        return;
    }
    with_keyboard(h, |p| {
        p.refresh();
        true
    });
    let now = with_state(|s| {
        s.wins
            .get(&h.0)
            .map(|w| (w.id, w.keyboard_asked, w.keyboard_wait, w.keyboard_now))
    });
    let Some((id, asked, wait, k)) = now.flatten() else {
        return;
    };
    match wait {
        KeyboardWait::Hide { seen: false } if k.visible => {
            with_keyboard(h, |p| p.try_hide());
        }
        KeyboardWait::Reshow if !k.visible => {
            with_window(id, |_, w| w.keyboard_wait = KeyboardWait::None);
            show_touch_keyboard(id, asked, true);
            return;
        }
        _ => {}
    }
    with_window(id, |s, w| tell_keyboard(s, w, false));
}

/// Windows said nothing for [`KEYBOARD_WAIT_MS`]: what it shows now is the
/// answer.
fn keyboard_timeout(h: Hwnd) {
    win::kill_timer(h, KEYBOARD_TIMER);
    keyboard_changed(h);
    with_state(|s| {
        if let Some(mut w) = s.wins.remove(&h.0) {
            let late = KeyboardWait::Hide { seen: false };
            match std::mem::take(&mut w.keyboard_wait) {
                KeyboardWait::None => {}
                // Answered when it was asked.
                wait if wait == late && !w.keyboard_now.visible => {}
                _ => tell_keyboard(s, &mut w, true),
            }
            s.wins.insert(h.0, w);
        }
    });
}

/// Calls the window's touch keyboard, without the state.
fn with_keyboard(h: Hwnd, f: impl FnOnce(&mut dyn Pane) -> bool) -> bool {
    let pane = with_state(|s| {
        s.wins.get_mut(&h.0).and_then(|w| {
            let pane = w.keyboard.take();
            w.keyboard_busy |= pane.is_some();
            pane
        })
    })
    .flatten();
    let Some(mut pane) = pane else { return false };
    let r = f(pane.as_mut());
    let now = pane.keyboard();
    // Without its window it goes here, outside the state.
    let mut pane = Some(pane);
    let missed = with_state(|s| {
        s.wins.get_mut(&h.0).is_some_and(|w| {
            w.keyboard_busy = false;
            w.keyboard_now = now;
            w.keyboard = pane.take();
            std::mem::take(&mut w.keyboard_missed)
        })
    });
    if missed == Some(true) {
        win::post(h, WM_APP_TOUCH_KEYBOARD);
    }
    r
}

/// [`Compositor::show_touch_keyboard`].
fn show_touch_keyboard(window: WindowId, asked: u32, show: bool) {
    let known = with_window(window, |_, w| {
        w.keyboard_asked = asked;
        let waited = std::mem::take(&mut w.keyboard_wait);
        (w.hwnd, touch_keyboard::opens_for(w.last_pointer), waited)
    });
    let Some((h, may_open, waited)) = known else {
        return;
    };
    win::kill_timer(h, KEYBOARD_TIMER);
    let closing = matches!(waited, KeyboardWait::Hide { .. } | KeyboardWait::Reshow);
    let mut visible = false;
    let wait = if show && closing {
        KeyboardWait::Reshow
    } else if show {
        let agreed = may_open && {
            need_keyboard(h);
            with_keyboard(h, |p| !p.keyboard().visible && p.try_show())
        };
        // Windows took the request, which is not yet a keyboard: with a
        // hardware keyboard there none comes.
        if agreed {
            KeyboardWait::Show
        } else {
            KeyboardWait::None
        }
    } else {
        // Also one that Windows agreed to and that is still to come.
        let pending = waited != KeyboardWait::None;
        let hides = with_keyboard(h, |p| {
            visible = p.keyboard().visible;
            (visible || pending) && p.try_hide()
        });
        if if visible { hides || closing } else { pending } {
            KeyboardWait::Hide { seen: visible }
        } else {
            KeyboardWait::None
        }
    };
    if wait != KeyboardWait::None {
        win::set_timer(h, KEYBOARD_TIMER, KEYBOARD_WAIT_MS);
    }
    let answer = matches!(
        wait,
        KeyboardWait::None | KeyboardWait::Hide { seen: false }
    );
    with_window(window, |s, w| {
        w.keyboard_wait = wait;
        tell_keyboard(s, w, answer);
    });
}

/// Tells the app what the touch keyboard covers, when that is new or
/// `answer`s a request. While a request waits for Windows, that nothing
/// happened yet is no news.
fn tell_keyboard(s: &State, w: &mut Win, mut answer: bool) {
    let k = w.keyboard_now;
    if k.visible {
        // Windows does not say when the user moves or docks it.
        win::set_timer(w.hwnd, KEYBOARD_PLACE_TIMER, KEYBOARD_PLACE_MS);
    } else {
        win::kill_timer(w.hwnd, KEYBOARD_PLACE_TIMER);
    }
    if !answer {
        match (w.keyboard_wait, k.visible) {
            (KeyboardWait::Hide { .. }, true) => {
                w.keyboard_wait = KeyboardWait::Hide { seen: true };
                return;
            }
            (KeyboardWait::Show, false) | (KeyboardWait::Reshow, _) => return,
            (KeyboardWait::Show, true) | (KeyboardWait::Hide { seen: true }, false) => {
                w.keyboard_wait = KeyboardWait::None;
                win::kill_timer(w.hwnd, KEYBOARD_TIMER);
                answer = true;
            }
            (KeyboardWait::None, _) | (KeyboardWait::Hide { seen: false }, false) => {}
        }
    }
    let cover = w.layout.map_or_else(Cover::default, |l| {
        let m = win::monitor_of(w.hwnd);
        let place = touch_keyboard::Place {
            app: l.content.offset(w.origin.0, w.origin.1),
            scale: l.scale,
            size: l.config.window.app_bounds.size(),
            work: m.work,
            monitor: m.rect,
        };
        touch_keyboard::cover(&place, k)
    });
    if answer || cover != w.keyboard_cover {
        w.keyboard_cover = cover;
        emit(
            s,
            Event::TouchKeyboard {
                window: w.id,
                asked: w.keyboard_asked,
                cover,
            },
        );
    }
}

/// The window's drag is over ([`Compositor::end_drag`]).
fn end_drag(s: &State, w: &mut Win) {
    let Some((d, shadow)) = w.drag.as_mut() else {
        return;
    };
    d.end();
    let shadow = shadow.take();
    drag_done(w);
    if let Some(id) = shadow {
        remove_surface(s, w, id);
    }
}

fn drag_done(w: &mut Win) {
    if w.drag.as_ref().is_some_and(|(d, _)| d.done()) {
        w.drag = None;
    }
}

/// A pointer event while the app drags; whether it is the drag's and not
/// the app's.
fn drag_motion(s: &State, w: &mut Win, m: &crate::input::MotionEvent) -> bool {
    let size = app_window_size(w);
    let Some((d, _)) = w.drag.as_mut() else {
        return false;
    };
    if let Some(size) = size {
        d.resized(size);
    }
    let before = d.at();
    let Some(said) = d.motion(m) else {
        return false;
    };
    let moved = d.at() != before;
    if d.waits() {
        win::set_timer(
            w.hwnd,
            DRAG_TIMER,
            (crate::app_drag::MOVE_INTERVAL_NS / 1_000_000) as u32,
        );
    }
    if let Some(motion) = said {
        emit(
            s,
            Event::Drag {
                window: w.id,
                motion,
            },
        );
    }
    if moved {
        move_shadow(s, w);
    }
    drag_done(w);
    true
}

/// [`deliver`] without the typing order.
fn deliver_now(s: &State, w: &mut Win, event: InputEvent) {
    use crate::child_input::{self as ci, Target};
    if let InputEvent::Motion(m) = &event
        && w.drag.is_some()
        && drag_motion(s, w, m)
    {
        return;
    }
    match &event {
        InputEvent::Motion(m) if !w.children.is_empty() => {
            if ci::starts_gesture(m) {
                let placed = placements(w);
                if let Some((x, y)) = ci::position(m) {
                    let (target, outside) = ci::pick(&placed, x, y);
                    for id in outside {
                        if let Some((_, p)) = placed.iter().find(|(i, _)| *i == id) {
                            let o = ci::outside(m, p.frame.left as f32, p.frame.top as f32);
                            publish_child(w, id, &InputEvent::Motion(o));
                        }
                    }
                    w.gesture = target;
                }
            }
            let target = w.gesture;
            if ci::ends_gesture(m) {
                w.gesture = Target::Main;
            }
            if let Target::Child(id) = target {
                let frame = placements(w)
                    .into_iter()
                    .find(|(i, _)| *i == id)
                    .map(|(_, p)| p.frame);
                if let Some(f) = frame {
                    let t = ci::translated(m, f.left as f32, f.top as f32);
                    publish_child(w, id, &InputEvent::Motion(t));
                }
                return;
            }
        }
        InputEvent::Key(k) => {
            if !key_goes_on(w, k) {
                return;
            }
            if let Target::Child(id) = w.focus {
                publish_child(w, id, &event);
                return;
            }
        }
        InputEvent::Focus { has_focus } => {
            w.has_focus = *has_focus;
            if !has_focus && (keys_wait(w) || w.editor_late.is_some()) {
                // The user went to another window: what waited is not for it.
                drop_typed(w);
            }
            if *has_focus && w.editor_late.is_some() {
                // The app starts the editor when it hears of the focus.
                w.editor_late = Some(EditorWait::new(clock::uptime_ns()));
            }
            if let Target::Child(id) = w.focus {
                publish_child(w, id, &event);
                return;
            }
        }
        _ => {}
    }
    deliver_main(s, w, event);
}

/// Where a key that is down is in `keys_down`.
fn key_down(w: &Win, k: &crate::input::KeyEvent) -> Option<usize> {
    w.keys_down
        .iter()
        .position(|d| (d.key.device_id, d.key.key_code) == (k.device_id, k.key_code))
}

/// Whether a key event goes to the window that has the focus. The rest of a
/// key pressed in another one does not (the press may have closed that one,
/// which was told the key is up: [`leave_window`]).
fn key_goes_on(w: &mut Win, k: &crate::input::KeyEvent) -> bool {
    use crate::android::key as ak;
    let place = match w.focus {
        crate::child_input::Target::Main => KeyPlace::Main(w.keys_to),
        crate::child_input::Target::Child(id) => KeyPlace::Child(id),
    };
    let known = key_down(w, k);
    if k.action == ak::ACTION_DOWN {
        if k.repeat_count > 0
            && let Some(i) = known
        {
            return w.keys_down[i].place == place;
        }
        let down = KeyDown {
            key: k.clone(),
            place,
        };
        match known {
            Some(i) => w.keys_down[i] = down,
            None => w.keys_down.push(down),
        }
        return true;
    }
    let Some(i) = known else {
        // Its press waited too long for a window, or came before this one.
        return w.keys_to == KeysTo::Newest;
    };
    let d = w.keys_down.swap_remove(i);
    if d.place == place {
        return true;
    }
    release_key(w, d.place, &d.key);
    false
}

/// Delivers an input event to the window's app (its main window).
fn deliver_main(s: &State, w: &mut Win, event: InputEvent) {
    let now = clock::uptime_ns();
    if !w.main_channels.is_empty() {
        if matches!(event, InputEvent::Ime(_)) {
            // For the input method service, which talks to the focused
            // editor's InputConnection (not the window's channel).
            emit(
                s,
                Event::Input {
                    window: w.id,
                    event,
                    delivered_ns: now,
                },
            );
        } else {
            let c = match &event {
                InputEvent::Motion(m) => pointer_channel(w, m),
                _ => key_channel(w),
            };
            // A full or closed channel drops the event, as Android's
            // dispatcher drops events for an unresponsive window.
            if let Some(c) = c {
                let _ = c.publish(&event, now);
            }
        }
        return;
    }
    if let Some(p) = w.publisher.as_mut() {
        if p.publish(event, now).is_ok() {
            // Read what the app sent so far on the next turn of the loop
            // (child surface requests need the state mutably).
            win::post_thread(win::current_thread_id(), WM_APP_CHANNEL);
            return;
        }
        // A full or broken channel drops the event, as Android's
        // dispatcher drops events for an unresponsive window.
        return;
    }
    emit(
        s,
        Event::Input {
            window: w.id,
            event,
            delivered_ns: now,
        },
    );
}

fn lo(v: usize) -> u32 {
    (v & 0xFFFF) as u32
}

fn hi_i16(v: usize) -> i16 {
    ((v >> 16) & 0xFFFF) as u16 as i16
}

fn point_lparam(l: isize) -> (i32, i32) {
    (
        (l & 0xFFFF) as u16 as i16 as i32,
        ((l >> 16) & 0xFFFF) as u16 as i16 as i32,
    )
}

/// Hit testing of the custom caption, without state.
fn hit_test(m: Msg) -> isize {
    const HTCLIENT: isize = 1;
    const HTCAPTION: isize = 2;
    const HTTOP: isize = 12;
    const HTTOPLEFT: isize = 13;
    const HTTOPRIGHT: isize = 14;
    let (sx, sy) = point_lparam(m.lparam);
    let (x, y) = win::screen_to_client(m.hwnd, sx, sy);
    let dpi = win::dpi(m.hwnd);
    let caption = caption_height(dpi);
    let size = win::client_size(m.hwnd);
    if y < 0 || x < 0 || x >= size.width {
        return win::def_window_proc(m);
    }
    if y >= caption {
        return HTCLIENT;
    }
    // DWM's caption buttons, which DwmDefWindowProc did not claim (it
    // does not for a maximized window): the system's minimize, maximize
    // and close, so clicks and Snap Layouts work.
    if let Some(ht) = win::caption_button_at(m.hwnd, x, y) {
        return ht;
    }
    let border = win::frame_y(dpi);
    if y < border && !win::is_maximized(m.hwnd) && win::is_resizable(m.hwnd) {
        let corner = win::frame_x(dpi) * 2;
        return if x < corner {
            HTTOPLEFT
        } else if x >= size.width - corner {
            HTTOPRIGHT
        } else {
            HTTOP
        };
    }
    // The chrome's buttons in the caption are the compositor's; the rest
    // of the caption moves the window.
    let on_button = STATE
        .with(|st| {
            st.try_borrow().ok().and_then(|g| {
                g.as_ref()
                    .and_then(|s| s.wins.get(&m.hwnd.0))
                    .map(|w| w.chrome.hit(x, y).is_some())
            })
        })
        .unwrap_or_else(|| {
            let back = config::dip_to_px(chrome::BACK_WIDTH_DIP, dpi);
            if win::caption_mirrored(m.hwnd) {
                x >= size.width - back
            } else {
                x < back
            }
        });
    if on_button { HTCLIENT } else { HTCAPTION }
}

fn handle_message(m: Msg) -> Option<isize> {
    use windows::Win32::UI::WindowsAndMessaging as wm;
    // Caption buttons (hover, click, snap layouts) first.
    if let Some(r) = win::dwm_def_window_proc(m) {
        return Some(r);
    }
    match m.msg {
        wm::WM_GETOBJECT => uia::get_object(m),
        uia::WM_APP_INVOKE => {
            if let Some(b) = uia::button_of_index(m.wparam) {
                press(m.hwnd, b);
            }
            Some(0)
        }
        wm::WM_NCCALCSIZE if m.wparam != 0 => Some(win::nccalcsize(m)),
        wm::WM_NCHITTEST => Some(hit_test(m)),
        wm::WM_GETMINMAXINFO => {
            if let Some(min) = MIN_SIZE.with(|s| s.borrow().get(&m.hwnd.0).copied()) {
                win::set_min_track_size(m, min);
            }
            Some(0)
        }
        wm::WM_DPICHANGED => {
            win::set_window_rect(m.hwnd, win::dpi_changed_rect(m));
            relayout(m.hwnd);
            Some(0)
        }
        wm::WM_WINDOWPOSCHANGED => {
            relayout(m.hwnd);
            track_placement(m.hwnd);
            None
        }
        wm::WM_SIZE | WM_APP_RELAYOUT => {
            relayout(m.hwnd);
            None
        }
        wm::WM_ENTERSIZEMOVE => {
            IN_SIZE_MOVE.with(|c| c.set(true));
            None
        }
        wm::WM_EXITSIZEMOVE => {
            IN_SIZE_MOVE.with(|c| c.set(false));
            track_placement(m.hwnd);
            None
        }
        wm::WM_PAINT => {
            win::validate(m.hwnd);
            Some(0)
        }
        wm::WM_ERASEBKGND => Some(1),
        wm::WM_CLOSE => {
            with_state(|s| {
                if let Some(w) = s.wins.get(&m.hwnd.0) {
                    emit(s, Event::CloseRequested { window: w.id });
                }
            });
            Some(0)
        }
        wm::WM_DESTROY => {
            // Windows' keyboard is let go without the state.
            let keyboard =
                with_state(|s| s.wins.get_mut(&m.hwnd.0).and_then(|w| w.keyboard.take()));
            drop(keyboard);
            with_state(|s| {
                if let Some(w) = s.wins.remove(&m.hwnd.0) {
                    s.ids.remove(&w.id);
                    if w.tip.is_some()
                        && let Some(t) = s.tooltip.as_mut()
                    {
                        t.hide();
                    }
                    if let Some(p) = w.publisher.as_ref() {
                        for v in &w.surfaces {
                            let _ = p.send_surface(SurfaceMessage::Detach { surface: v.id.0 });
                        }
                    }
                    emit(s, Event::Destroyed { window: w.id });
                    // Its visuals are freed with this commit (`Gfx`'s drop).
                    drop(w);
                    let _ = s.gfx.commit();
                }
            });
            MIN_SIZE.with(|s| s.borrow_mut().remove(&m.hwnd.0));
            uia::remove(m.hwnd);
            None
        }
        wm::WM_TIMER
            if matches!(
                m.wparam,
                COMMIT_TIMER | FOCUS_WAIT_TIMER | EDITOR_WAIT_TIMER
            ) =>
        {
            // A committed text the editor did not answer: the key events
            // after it go on. Or no activity took the focus in time, or no
            // editor started: what waited for it is dropped.
            win::kill_timer(m.hwnd, m.wparam);
            with_state(|s| {
                if let Some(mut w) = s.wins.remove(&m.hwnd.0) {
                    pump_typed(s, &mut w);
                    s.wins.insert(m.hwnd.0, w);
                }
            });
            Some(0)
        }
        wm::WM_TIMER if m.wparam == DRAG_TIMER => {
            // The last move of the app's drag, held back until now.
            win::kill_timer(m.hwnd, DRAG_TIMER);
            with_state(|s| {
                if let Some(w) = s.wins.get_mut(&m.hwnd.0)
                    && let Some((d, _)) = w.drag.as_mut()
                    && let Some(motion) = d.late(clock::uptime_ns())
                {
                    let window = w.id;
                    emit(s, Event::Drag { window, motion });
                }
            });
            Some(0)
        }
        WM_APP_TOUCH_KEYBOARD => {
            keyboard_changed(m.hwnd);
            Some(0)
        }
        wm::WM_TIMER if m.wparam == KEYBOARD_PLACE_TIMER => {
            keyboard_changed(m.hwnd);
            Some(0)
        }
        wm::WM_TIMER if m.wparam == KEYBOARD_TIMER => {
            keyboard_timeout(m.hwnd);
            Some(0)
        }
        wm::WM_TIMER if m.wparam == TOOLTIP_TIMER => {
            win::kill_timer(m.hwnd, TOOLTIP_TIMER);
            tooltip_timer(m.hwnd);
            Some(0)
        }
        wm::WM_TIMER if m.wparam == LOCATION_TIMER => {
            win::kill_timer(m.hwnd, LOCATION_TIMER);
            let rest = with_state(|s| {
                s.wins
                    .get(&m.hwnd.0)
                    .and_then(|w| w.location.remaining(Instant::now()))
            })
            .flatten();
            match rest {
                Some(d) => win::set_timer(m.hwnd, LOCATION_TIMER, timer_ms(d)),
                None => {
                    with_state(|s| {
                        if let Some(w) = s.wins.get_mut(&m.hwnd.0) {
                            if w.tip.is_some_and(|(b, _)| b == Button::Location) {
                                w.tip = None;
                                if let Some(t) = s.tooltip.as_mut() {
                                    t.hide();
                                }
                            }
                            if w.hover == Some(Button::Location) {
                                w.hover = None;
                            }
                        }
                    });
                    relayout(m.hwnd);
                }
            }
            Some(0)
        }
        WM_DWMCOLORIZATIONCOLORCHANGED => {
            let hs = with_state(|s| {
                s.accent = win::accent_color();
                s.wins
                    .values_mut()
                    .map(|w| {
                        w.caption = None;
                        w.hwnd
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
            for h in hs {
                relayout(h);
            }
            None
        }
        WM_APP_REVEAL => {
            reveal(m.hwnd);
            Some(0)
        }
        wm::WM_TIMER if m.wparam == STARTING_REVEAL_TIMER => {
            reveal(m.hwnd);
            Some(0)
        }
        wm::WM_TIMER if m.wparam == STARTING_POLL_TIMER => {
            // The user closed the starting window before the app drew:
            // the launch is cancelled, as closing this window would.
            let gone = with_state(|s| {
                let w = s.wins.get_mut(&m.hwnd.0)?;
                let start = w.starting?;
                if win::is_window(start) {
                    return None;
                }
                w.starting = None;
                let window = w.id;
                emit(s, Event::CloseRequested { window });
                Some(())
            })
            .flatten();
            if gone.is_some() {
                win::kill_timer(m.hwnd, STARTING_POLL_TIMER);
                win::kill_timer(m.hwnd, STARTING_REVEAL_TIMER);
            }
            Some(0)
        }
        wm::WM_TIMER if m.wparam == SPLASH_TIMER => {
            win::kill_timer(m.hwnd, SPLASH_TIMER);
            with_state(|s| {
                if let Some(w) = s.wins.get_mut(&m.hwnd.0) {
                    s.gfx.remove_splash(&mut w.tree);
                    let _ = s.gfx.commit();
                }
            });
            Some(0)
        }
        wm::WM_SETTINGCHANGE if win::is_theme_change(m.lparam) => {
            let hs = with_state(|s| {
                s.traits.night = win::apps_use_dark_theme();
                s.accent = win::accent_color();
                s.wins
                    .values_mut()
                    .map(|w| {
                        w.caption = None;
                        (
                            w.hwnd,
                            frame_dark(&s.traits, w.spec.caption_color),
                            w.spec.caption_color,
                            w.spec.chrome_text.rtl,
                        )
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
            for (h, dark, c, rtl) in hs {
                win::style_frame(h, dark, c, rtl);
                relayout(h);
            }
            None
        }
        wm::WM_INPUTLANGCHANGE => {
            with_state(update_keyboard_layout);
            None
        }
        wm::WM_SETFOCUS | wm::WM_KILLFOCUS => {
            let focus = m.msg == wm::WM_SETFOCUS;
            // Focus that moves to a child window of the task window (an
            // app's WebView, ADR 0116) stays within the app's window: its
            // keys go to the child, the window keeps its focus.
            let to_child = !focus && win::is_descendant(m.hwnd, m.wparam as isize);
            with_state(|s| {
                if let Some(mut w) = s.wins.remove(&m.hwnd.0) {
                    if !focus {
                        let now = clock::uptime_ns();
                        // The stick's finger lifts with its keys.
                        if w.stick.release_all() {
                            stick_input(s, &mut w, now);
                        }
                        for k in w.keys.cancel_all(now, win::locks()) {
                            deliver(s, &mut w, InputEvent::Key(k));
                        }
                    }
                    if !to_child {
                        deliver(s, &mut w, InputEvent::Focus { has_focus: focus });
                    }
                    s.wins.insert(m.hwnd.0, w);
                }
            });
            // The user can open the touch keyboard without the app: listen
            // for it, on a PC that has a touch screen.
            if focus && win::has_touch() {
                win::post(m.hwnd, WM_APP_NEED_KEYBOARD);
            }
            None
        }
        WM_APP_NEED_KEYBOARD => {
            need_keyboard(m.hwnd);
            // It may show already.
            keyboard_changed(m.hwnd);
            Some(0)
        }
        wm::WM_POINTERDOWN => {
            win::focus_from_children(m.hwnd);
            pointer_message(m)
        }
        wm::WM_POINTERUP
        | wm::WM_POINTERUPDATE
        | wm::WM_POINTERENTER
        | wm::WM_POINTERLEAVE
        | wm::WM_POINTERCAPTURECHANGED => pointer_message(m),
        wm::WM_POINTERWHEEL | wm::WM_POINTERHWHEEL | wm::WM_MOUSEWHEEL | wm::WM_MOUSEHWHEEL => {
            wheel(m)
        }
        dmanip::DM_POINTERHITTEST => touchpad_contact(m),
        wm::WM_TIMER if m.wparam == TOUCHPAD_TIMER => {
            touchpad_tick(m.hwnd);
            Some(0)
        }
        wm::WM_KEYDOWN | wm::WM_SYSKEYDOWN | wm::WM_KEYUP | wm::WM_SYSKEYUP => key_message(m),
        wm::WM_SYSCOMMAND if m.wparam & 0xFFF0 == STICK_MENU_ID => {
            with_state(|s| {
                if let Some(w) = s.wins.get_mut(&m.hwnd.0) {
                    w.picking = w.joystick.is_some();
                }
            });
            Some(0)
        }
        wm::WM_SYSCOMMAND if m.wparam & 0xFFF0 == REPORT_MENU_ID => {
            // Also when the window is too narrow for the button.
            with_state(|s| {
                if let Some(id) = s.wins.get(&m.hwnd.0).map(|w| w.id) {
                    emit(s, Event::ReportProblem { window: id });
                }
            });
            Some(0)
        }
        wm::WM_SETCURSOR
            if lo(m.lparam as usize) == HTCLIENT
                && with_state(|s| s.wins.get(&m.hwnd.0).is_some_and(|w| w.picking))
                    .unwrap_or(false) =>
        {
            win::set_cross_cursor();
            Some(1)
        }
        wm::WM_CHAR => char_message(m),
        wm::WM_SYSCHAR if m.wparam != ' ' as usize => Some(0),
        wm::WM_DEADCHAR => Some(0),
        wm::WM_IME_SETCONTEXT => {
            // Hide the default composition window: the app shows the
            // composition in its text field.
            const ISC_SHOWUICOMPOSITIONWINDOW: isize = 0x8000_0000u32 as i32 as isize;
            Some(win::def_window_proc(Msg {
                lparam: m.lparam & !ISC_SHOWUICOMPOSITIONWINDOW,
                ..m
            }))
        }
        wm::WM_IME_STARTCOMPOSITION => {
            with_state(|s| {
                if let Some(w) = s.wins.get_mut(&m.hwnd.0) {
                    w.composition_over = false;
                }
            });
            Some(0)
        }
        WM_APP_END_COMPOSITION => {
            ime::complete(m.hwnd);
            Some(0)
        }
        wm::WM_IME_COMPOSITION => {
            let c = ime::composition(m.hwnd, m.lparam as u32);
            with_state(|s| {
                if let Some(mut w) = s.wins.remove(&m.hwnd.0) {
                    if let Some(text) = c.result {
                        input_method(s, &mut w, ImeEvent::Commit { text });
                    }
                    if let Some((text, cursor, target)) = c.composing {
                        input_method(
                            s,
                            &mut w,
                            ImeEvent::Composing {
                                text,
                                cursor,
                                target,
                            },
                        );
                    }
                    s.wins.insert(m.hwnd.0, w);
                }
            });
            Some(0)
        }
        wm::WM_IME_ENDCOMPOSITION => {
            with_state(|s| {
                if let Some(mut w) = s.wins.remove(&m.hwnd.0) {
                    input_method(s, &mut w, ImeEvent::FinishComposing);
                    s.wins.insert(m.hwnd.0, w);
                }
            });
            Some(0)
        }
        _ => None,
    }
}

fn pointer_message(m: Msg) -> Option<isize> {
    use windows::Win32::UI::WindowsAndMessaging as wm;
    let id = lo(m.wparam);
    let kind = pointer::kind(id)?;
    let r = with_state(|s| {
        let mut w = s.wins.remove(&m.hwnd.0)?;
        let (ox, oy) = w.origin;
        let (content, scale) = w
            .layout
            .map_or((Rect::default(), 1.0), |l| (l.content, l.scale));
        let map = move |sx: i32, sy: i32| {
            (
                ((sx - ox - content.left) as f32) / scale,
                ((sy - oy - content.top) as f32) / scale,
            )
        };
        let mut frames: Vec<PointerFrame> = match kind {
            PointerKind::Touch => {
                let fid = pointer::frame_id(id);
                if fid.is_some() && fid == w.last_touch_frame {
                    Vec::new()
                } else {
                    w.last_touch_frame = fid;
                    pointer::read(id, kind, &map)
                }
            }
            _ => pointer::read(id, kind, &map),
        };
        if m.msg == wm::WM_POINTERLEAVE || m.msg == wm::WM_POINTERCAPTURECHANGED {
            if let Some(f) = frames.last_mut() {
                for p in &mut f.pointers {
                    if m.msg == wm::WM_POINTERCAPTURECHANGED {
                        p.canceled = true;
                    } else if kind != PointerKind::Touch {
                        p.in_range = false;
                    }
                }
            } else if kind == PointerKind::Mouse {
                frames.push(PointerFrame {
                    time_ns: clock::uptime_ns(),
                    pointers: vec![PointerSample {
                        id,
                        in_range: false,
                        ..Default::default()
                    }],
                });
            }
        }
        // The chrome: its buttons (title bar and bottom bar) and the bottom
        // bar, which is not the app's.
        let at = |f: &PointerFrame| {
            f.pointers.first().map(|p| {
                (
                    (p.x * scale) as i32 + content.left,
                    (p.y * scale) as i32 + content.top,
                )
            })
        };
        let tracker_down = match kind {
            PointerKind::Mouse => w.mouse.is_down() || w.mix.mouse_down(),
            PointerKind::Touch => w.touch.is_down(),
            PointerKind::Pen => w.pen.is_down(),
        };
        if !tracker_down && let Some(last) = frames.last() {
            let leaving = m.msg == wm::WM_POINTERLEAVE || m.msg == wm::WM_POINTERCAPTURECHANGED;
            let pos = at(last).filter(|_| !leaving);
            let over = pos.and_then(|(x, y)| w.chrome.hit(x, y));
            let in_bar = pos.is_some_and(|(x, y)| w.chrome.in_bar(x, y));
            let pressed = last
                .pointers
                .first()
                .is_some_and(|p| p.in_contact || p.buttons & 1 != 0);
            if over.is_some() || in_bar || w.pressed.is_some() || w.hover.is_some() {
                let before = (w.hover, w.pressed);
                w.hover = over;
                let mut outcome = PointerOutcome::Chrome;
                if m.msg == wm::WM_POINTERDOWN && pressed {
                    w.pressed = over;
                } else if (m.msg == wm::WM_POINTERUP || leaving)
                    && let Some(b) = w.pressed.take()
                    && m.msg == wm::WM_POINTERUP
                    && over == Some(b)
                {
                    outcome = PointerOutcome::Pressed(b);
                }
                track_tip(s, &mut w, over, m.msg == wm::WM_POINTERDOWN);
                if outcome == PointerOutcome::Chrome && before != (w.hover, w.pressed) {
                    outcome = PointerOutcome::Redraw;
                }
                s.wins.insert(m.hwnd.0, w);
                return Some(outcome);
            }
        }
        let meta = w.keys.meta_state(win::locks());
        pointer_input(s, &mut w, kind, frames, meta);
        s.wins.insert(m.hwnd.0, w);
        Some(PointerOutcome::App)
    })
    .flatten();
    match r {
        Some(PointerOutcome::Redraw) => relayout(m.hwnd),
        Some(PointerOutcome::Pressed(b)) => {
            relayout(m.hwnd);
            press(m.hwnd, b);
        }
        _ => {}
    }
    // Handled: no mouse emulation. Leave and capture changes go on to the
    // default handling too.
    match m.msg {
        wm::WM_POINTERLEAVE | wm::WM_POINTERCAPTURECHANGED => None,
        _ => r.map(|_| 0),
    }
}

/// What a pointer message did to the chrome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PointerOutcome {
    /// Went to the app.
    App,
    /// Stayed in the chrome; it looks the same.
    Chrome,
    /// The chrome's look changed.
    Redraw,
    /// A chrome button was clicked.
    Pressed(Button),
}

/// A chrome button was clicked or invoked: back sends Back to the app, the
/// location indicator asks for the manual location choice, the report
/// button for the report page.
fn press(h: Hwnd, b: Button) {
    if matches!(b, Button::CaptionBack | Button::BarBack) {
        let shown = with_state(|s| s.wins.get(&h.0).is_some_and(|w| w.chrome.rect(b).is_some()));
        if shown == Some(true) {
            go_back(h);
        }
        return;
    }
    if b == Button::Fit {
        // The activity takes the window's size now (ADR 0293): it hears of
        // it as of any change of its configuration.
        let shown = with_state(|s| {
            let w = s.wins.get_mut(&h.0)?;
            w.chrome.rect(b)?;
            w.held = w.held.map(|_| Held::Next);
            Some(())
        });
        if shown.flatten().is_some() {
            relayout(h);
        }
        return;
    }
    with_state(|s| {
        let Some(w) = s.wins.remove(&h.0) else {
            return;
        };
        if w.chrome.rect(b).is_some() {
            match b {
                // Handled above.
                Button::CaptionBack | Button::BarBack | Button::Fit => {}
                Button::Location => emit(s, Event::LocationIndicator { window: w.id }),
                Button::Report => emit(s, Event::ReportProblem { window: w.id }),
            }
        }
        s.wins.insert(h.0, w);
    });
}

/// Back, from a back button or the touchpad's swipe: closes the touch
/// keyboard first, as on Android, else goes to the app.
fn go_back(h: Hwnd) {
    if with_keyboard(h, |p| p.keyboard().visible && p.try_hide()) {
        return;
    }
    with_state(|s| {
        let Some(mut w) = s.wins.remove(&h.0) else {
            return;
        };
        for k in system_back(clock::uptime_ns()) {
            deliver(s, &mut w, InputEvent::Key(k));
        }
        s.wins.insert(h.0, w);
    });
}

/// The pointer rests on `b` (or left the buttons, `None`): its tooltip
/// shows after a delay, and goes when the pointer leaves or presses.
fn track_tip(s: &mut State, w: &mut Win, b: Option<Button>, pressed: bool) {
    let same = w.tip.map(|(t, _)| t) == b;
    if same && !pressed {
        return;
    }
    let showing = s.tooltip.as_ref().is_some_and(|t| t.shown.is_some());
    if showing && let Some(t) = s.tooltip.as_mut() {
        t.hide();
    }
    match b {
        Some(b) if !pressed => {
            w.tip = Some((b, Instant::now()));
            win::set_timer(w.hwnd, TOOLTIP_TIMER, timer_ms(chrome::TOOLTIP_DELAY));
        }
        _ => {
            w.tip = None;
            win::kill_timer(w.hwnd, TOOLTIP_TIMER);
        }
    }
}

/// The tooltip timer: shows the tooltip of the button the pointer rests
/// on, or hides it after [`chrome::TOOLTIP_TIMEOUT`].
fn tooltip_timer(h: Hwnd) {
    with_state(|s| {
        let Some(w) = s.wins.get_mut(&h.0) else {
            return;
        };
        let Some((b, _)) = w.tip else { return };
        let Some(r) = w.chrome.rect(b) else {
            w.tip = None;
            return;
        };
        let showing = s.tooltip.as_ref().is_some_and(|t| t.shown.is_some());
        if showing {
            if let Some(t) = s.tooltip.as_mut() {
                t.hide();
            }
            w.tip = None;
            return;
        }
        if s.tooltip.is_none() {
            s.tooltip = Tooltip::new().ok();
        }
        let text = w.spec.chrome_text.tip(b).to_string();
        let rtl = w.spec.chrome_text.rtl;
        let screen = win::client_to_screen(h, r);
        if let Some(t) = s.tooltip.as_mut()
            && t.show(&text, screen, w.dpi, rtl).is_ok()
        {
            win::set_timer(h, TOOLTIP_TIMER, timer_ms(chrome::TOOLTIP_TIMEOUT));
        }
    });
}

/// The DirectManipulation viewport for a new window's touchpad gestures,
/// unless turned off ([`TOUCHPAD_GESTURES_ENV`]) or not available.
fn touchpad_viewport(hwnd: Hwnd) -> Option<dmanip::Touchpad> {
    if std::env::var(TOUCHPAD_GESTURES_ENV).is_ok_and(|v| v == "0") {
        return None;
    }
    match dmanip::Touchpad::new(hwnd) {
        Ok(t) => Some(t),
        Err(e) => {
            eprintln!("andruna-compositor: touchpad gestures: {e}");
            None
        }
    }
}

/// A contact starts on the window (`DM_POINTERHITTEST`): a touchpad's goes
/// to the window's DirectManipulation viewport, whose updates are pulled
/// from then on ([`touchpad_tick`]). Other contacts go on as pointer
/// messages.
fn touchpad_contact(m: Msg) -> Option<isize> {
    let id = lo(m.wparam);
    if !dmanip::is_touchpad(id) {
        return None;
    }
    let (sx, sy) = dmanip::cursor_pos();
    let handed = with_state(|s| {
        let w = s.wins.get(&m.hwnd.0)?;
        let (ox, oy) = w.origin;
        // Over the caption or the bottom bar the gesture stays Windows'
        // (whose wheel messages do not reach the app there).
        if w.chrome.in_bar(sx - ox, sy - oy) {
            return Some(false);
        }
        w.touchpad.as_ref().map(|t| t.set_contact(id).is_ok())
    })
    .flatten()
    .unwrap_or(false);
    if !handed {
        return None;
    }
    with_state(|s| {
        if let Some(w) = s.wins.get_mut(&m.hwnd.0) {
            w.touchpad_seen = Some(Instant::now());
        }
    });
    win::set_timer(m.hwnd, TOUCHPAD_TIMER, TOUCHPAD_UPDATE_MS);
    Some(0)
}

/// Pulls the touchpad gesture's updates and delivers them; stops pulling
/// when the gesture and its inertia ended.
fn touchpad_tick(hwnd: Hwnd) {
    let (sx, sy) = dmanip::cursor_pos();
    let time = clock::uptime_ns();
    let (ended, back) = with_state(|s| {
        let mut w = s.wins.remove(&hwnd.0)?;
        let updates = match w.touchpad.as_ref() {
            Some(t) => {
                t.update();
                let mut u = t.take();
                let now = Instant::now();
                if !u.is_empty() || !t.idle() {
                    w.touchpad_seen = Some(now);
                } else if w
                    .touchpad_seen
                    .is_none_or(|at| now.duration_since(at) >= TOUCHPAD_IDLE)
                {
                    // A contact that started no gesture (a tap), or an end
                    // that was not reported: stop pulling.
                    u.push(TouchpadUpdate::End);
                }
                u
            }
            None => vec![TouchpadUpdate::End],
        };
        let (ox, oy) = w.origin;
        let (content, scale, density) = w.layout.map_or((Rect::default(), 1.0, 160), |l| {
            (l.content, l.scale, l.config.density_dpi)
        });
        let at = (
            (sx - ox - content.left) as f32 / scale,
            (sy - oy - content.top) as f32 / scale,
        );
        // Window pixels of one detent: the content follows the fingers.
        let px_per_detent = SCROLL_DP_PER_DETENT * density as f32 / 160.0 * scale;
        let meta = w.keys.meta_state(win::locks());
        let (mut ended, mut back) = (false, false);
        for u in updates {
            ended = u == TouchpadUpdate::End;
            let mouse = &w.mouse;
            let scroll = |v: f32, h: f32| mouse.scroll(time, at.0, at.1, v, h, meta);
            let events = w.gestures.update(u, time, at, px_per_detent, meta, &scroll);
            for e in events {
                deliver(s, &mut w, e);
            }
            back |= w.gestures.take_back();
        }
        s.wins.insert(hwnd.0, w);
        Some((ended, back))
    })
    .flatten()
    .unwrap_or((true, false));
    if back {
        go_back(hwnd);
    }
    if ended {
        win::kill_timer(hwnd, TOUCHPAD_TIMER);
    }
}

fn wheel(m: Msg) -> Option<isize> {
    use windows::Win32::UI::WindowsAndMessaging as wm;
    let detents = hi_i16(m.wparam) as f32 / 120.0;
    let (sx, sy) = point_lparam(m.lparam);
    let horizontal = matches!(m.msg, wm::WM_POINTERHWHEEL | wm::WM_MOUSEHWHEEL);
    let time = clock::tick_to_uptime_ns(win::message_time());
    with_state(|s| {
        let mut w = s.wins.remove(&m.hwnd.0)?;
        let (ox, oy) = w.origin;
        let (content, scale) = w
            .layout
            .map_or((Rect::default(), 1.0), |l| (l.content, l.scale));
        if w.chrome.in_bar(sx - ox, sy - oy) {
            s.wins.insert(m.hwnd.0, w);
            return Some(0);
        }
        let x = (sx - ox - content.left) as f32 / scale;
        let y = (sy - oy - content.top) as f32 / scale;
        let meta = w.keys.meta_state(win::locks());
        let (v, h) = if horizontal {
            (0.0, detents)
        } else {
            (detents, 0.0)
        };
        let e = w.mouse.scroll(time, x, y, v, h, meta);
        deliver(s, &mut w, InputEvent::Motion(e));
        s.wins.insert(m.hwnd.0, w);
        Some(0)
    })
    .flatten()
}

fn key_message(m: Msg) -> Option<isize> {
    use windows::Win32::UI::WindowsAndMessaging as wm;
    const VK_PROCESSKEY: usize = 0xE5;
    const VK_PACKET: usize = 0xE7;
    const VK_CONTROL: usize = 0x11;
    const VK_F4: usize = 0x73;
    const VK_PAUSE: usize = 0x13;
    const VK_NUMLOCK: usize = 0x90;
    let vk = m.wparam;
    let down = matches!(m.msg, wm::WM_KEYDOWN | wm::WM_SYSKEYDOWN);
    let sys = matches!(m.msg, wm::WM_SYSKEYDOWN | wm::WM_SYSKEYUP);
    if vk == VK_PROCESSKEY || vk == VK_PACKET {
        return None;
    }
    // Alt+F4 closes the window as everywhere in Windows.
    if sys && vk == VK_F4 {
        return None;
    }
    let raw_scan = ((m.lparam >> 16) & 0xFF) as u16;
    let extended = (m.lparam >> 24) & 1 == 1;
    let time_ms = win::message_time();
    if vk == VK_CONTROL && raw_scan == 0x1D && !extended && win::next_is_altgr(time_ms) {
        return Some(0);
    }
    let scan = match vk {
        VK_PAUSE => SCAN_PAUSE,
        VK_NUMLOCK => 0x45,
        _ if extended => 0xE000 | raw_scan,
        _ => raw_scan,
    };
    let time = clock::tick_to_uptime_ns(time_ms);
    with_state(|s| {
        let mut w = s.wins.remove(&m.hwnd.0)?;
        if down {
            let character_key =
                keys::map_scan_code(scan).is_some_and(|(_, c)| keycode::types_character(c));
            if character_key {
                match ime::translated_unit(vk as u32, raw_scan) {
                    // A dead key: the next key's character is composed by
                    // the app's key character map.
                    Some((true, _)) => w.after_dead = true,
                    Some((false, u)) => {
                        if w.expect_chars.len() >= 16 {
                            w.expect_chars.pop_front();
                        }
                        w.expect_chars
                            .push_back(if w.after_dead { None } else { Some(u) });
                        w.after_dead = false;
                    }
                    None => {}
                }
            }
        }
        key_input(s, &mut w, time, scan, down);
        s.wins.insert(m.hwnd.0, w);
        Some(())
    });
    // System keys are the app's too (Alt combinations), except the
    // window's own (Alt+F4 above, Alt+Space through WM_SYSCHAR).
    Some(0)
}

/// A key of the keyboard (Windows' or the driver's): the joystick's
/// when it is a stick key (ADR 0228), else the app's. Escape stops
/// choosing the joystick's center.
fn key_input(s: &State, w: &mut Win, time: i64, scan: u16, down: bool) {
    use crate::android::key as ak;
    const SCAN_ESCAPE: u16 = 0x01;
    let locks = win::locks();
    if let Some(j) = &w.joystick {
        let wasd = j.wasd;
        let shortcut =
            w.keys.meta_state(locks) & (ak::META_CTRL_ON | ak::META_ALT_ON | ak::META_META_ON) != 0;
        if let Some(changed) = w.stick.key(scan, down, wasd, shortcut) {
            if changed {
                stick_input(s, w, time);
            }
            return;
        }
    }
    if down && scan == SCAN_ESCAPE && w.picking {
        w.picking = false;
        return;
    }
    if let Some(e) = w.keys.key(time, scan, down, locks) {
        deliver(s, w, InputEvent::Key(e));
    }
}

/// The app's window size in app pixels, the space of pointer frames.
fn app_window_size(w: &Win) -> Option<(f32, f32)> {
    let b = w.layout?.config.window.bounds.size();
    (b.width > 0 && b.height > 0).then_some((b.width as f32, b.height as f32))
}

/// Moves the stick's finger to where the held stick keys put it (ADR
/// 0228): down at the stick's center first when it was up, then to the
/// direction's point on the stick's circle; lifted when no stick key is
/// held. The finger is a contact of the window's touch screen.
fn stick_input(s: &State, w: &mut Win, time: i64) {
    let Some((width, height)) = app_window_size(w) else {
        return;
    };
    let at = match (&w.joystick, w.stick.offset()) {
        (Some(j), Some(o)) => Some((
            j.finger_at((0.0, 0.0), width, height),
            j.finger_at(o, width, height),
        )),
        _ => None,
    };
    let mut frames = Vec::new();
    match at {
        Some((center, to)) => {
            if !w.mix.stick_down() {
                frames.push(w.mix.stick_frame(time, Some(center)));
            }
            frames.push(w.mix.stick_frame(time, Some(to)));
        }
        None => frames.push(w.mix.stick_frame(time, None)),
    }
    let meta = w.keys.meta_state(win::locks());
    for e in w.touch.process(&frames, meta) {
        deliver(s, w, e);
    }
}

/// Pointer frames of one device into the window's trackers, from
/// Windows' input and from the driver alike: the joystick's center when
/// the user is choosing it, the letterbox, and, while the joystick is on,
/// the touch screen shared by touch, the mouse's left button and the
/// stick's finger (ADR 0228).
fn pointer_input(s: &State, w: &mut Win, kind: PointerKind, frames: Vec<PointerFrame>, meta: i32) {
    if (w.picking || w.pick_swallow) && pick_anchor(s, w, kind, &frames) {
        return;
    }
    let pressed = |p: &PointerSample| match kind {
        PointerKind::Mouse => p.buttons != 0,
        _ => p.in_contact && !p.canceled,
    };
    if frames.iter().flat_map(|f| &f.pointers).any(pressed) {
        w.last_pointer = Some(kind);
    }
    // Around a letterboxed app, downs do not start gestures.
    let app_size = w
        .layout
        .filter(|l| l.letterboxed)
        .map(|l| l.config.window.bounds.size());
    let filter = |t: &PointerTracker, f: &mut Vec<PointerFrame>| {
        if let Some(size) = app_size {
            t.filter_outside(f, size.width as f32, size.height as f32);
        }
    };
    let mut events = Vec::new();
    match kind {
        PointerKind::Touch if w.joystick.is_some() => {
            let mut touch: Vec<PointerFrame> =
                frames.iter().map(|f| w.mix.touch_frame(f)).collect();
            filter(&w.touch, &mut touch);
            events.extend(w.touch.process(&touch, meta));
        }
        PointerKind::Mouse if w.joystick.is_some() => {
            let (mut mouse, mut touch): (Vec<_>, Vec<_>) =
                frames.iter().map(|f| w.mix.mouse_frame(f)).unzip();
            filter(&w.mouse, &mut mouse);
            filter(&w.touch, &mut touch);
            events.extend(w.mouse.process(&mouse, meta));
            events.extend(w.touch.process(&touch, meta));
        }
        _ => {
            let mut frames = frames;
            let tracker = match kind {
                PointerKind::Mouse => &mut w.mouse,
                PointerKind::Touch => &mut w.touch,
                PointerKind::Pen => &mut w.pen,
            };
            filter(tracker, &mut frames);
            events.extend(tracker.process(&frames, meta));
        }
    }
    for e in events {
        deliver(s, w, e);
    }
}

/// While the user chooses the joystick's center: the first contact in the
/// app's window sets it ([`Event::JoystickAnchor`]), and that contact's
/// events up to its end, as well as hovering before it, do not reach the
/// app. True when the frames were taken here.
fn pick_anchor(s: &State, w: &mut Win, kind: PointerKind, frames: &[PointerFrame]) -> bool {
    use crate::android::motion::{BUTTON_PRIMARY, BUTTON_SECONDARY, BUTTON_TERTIARY};
    let contact = |p: &PointerSample| match kind {
        PointerKind::Mouse => {
            p.buttons & (BUTTON_PRIMARY | BUTTON_SECONDARY | BUTTON_TERTIARY) != 0
        }
        _ => p.in_contact && !p.canceled,
    };
    if w.picking {
        let Some(p) = frames.iter().flat_map(|f| &f.pointers).find(|p| contact(p)) else {
            return true;
        };
        let picked = app_window_size(w)
            .and_then(|(width, height)| JoystickConfig::anchor_of(p.x, p.y, width, height));
        // A contact outside the app's window (the letterbox) is dropped
        // too; the next one may choose.
        w.pick_swallow = true;
        if let (Some((x, y)), Some(j)) = (picked, w.joystick.as_mut()) {
            j.anchor = (x, y);
            w.picking = false;
            emit(s, Event::JoystickAnchor { window: w.id, x, y });
        }
        return true;
    }
    if frames
        .last()
        .is_none_or(|f| !f.pointers.iter().any(contact))
    {
        w.pick_swallow = false;
    }
    true
}

fn char_message(m: Msg) -> Option<isize> {
    let unit = m.wparam as u16;
    with_state(|s| {
        let mut w = s.wins.remove(&m.hwnd.0)?;
        if let Some(i) = w
            .expect_chars
            .iter()
            .position(|e| e.is_none_or(|e| e == unit))
        {
            // The key event carries it; the app types it through the key
            // character map.
            w.expect_chars.drain(..=i);
        } else if (0xD800..0xDC00).contains(&unit) {
            w.high_surrogate = Some(unit);
        } else {
            let units: Vec<u16> = w.high_surrogate.take().into_iter().chain([unit]).collect();
            let text = String::from_utf16_lossy(&units);
            if !text.chars().all(char::is_control) {
                deliver(s, &mut w, InputEvent::Ime(ImeEvent::Commit { text }));
            }
        }
        s.wins.insert(m.hwnd.0, w);
        Some(0)
    })
    .flatten()
}
