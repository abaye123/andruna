//! The window channel of an app-owned window (ADR 0172): sysd and one app
//! process whose task window the app process owns.
//!
//! With `window_owner = "app"` the app process creates its own top-level
//! window and runs the compositor for it; sysd stays the broker of what
//! the app's container cannot reach (settings, saved placements, the
//! location broker, the input services, the driver). This module is the
//! contract between the two sides: [`ToApp`] messages from sysd, and
//! [`FromApp`] messages from the app.
//!
//! Frames use the length prefix and header layout of [`crate::proto`]
//! (`u32` length, `u16` version, `u16` kind, `u32` id), with their own
//! version [`WINDOW_PROTOCOL_VERSION`] and kinds; the id is always 0.
//! Bodies are little-endian integers, `u8` booleans (0 or 1), `f32` as its
//! IEEE bits, strings as a `u16` byte length and UTF-8, lists as a `u16`
//! count and items, and optional values as a `u8` tag (0 absent, 1
//! present) followed by the value only when present, so every message
//! has exactly one encoding. Trailing bytes are an error.
//!
//! Versions: both ends are built from the same tree (sysd starts the
//! `andruna-app` of its own installation), so the version changes only
//! when the encoding of an existing kind changes. A new kind does not
//! change it: a side that does not know a kind refuses the message
//! ([`DecodeError::UnknownKind`]) and ends the channel, as for any
//! malformed message. Nothing negotiates kinds at run time.
//!
//! The app is not trusted. sysd reads its messages with
//! [`FromApp::decode_untrusted`], which decodes and then checks every
//! field against [`FromApp::validate`] (ranges, lengths, enums), and keeps
//! a [`Session`] per window that refuses messages out of order (anything
//! before [`FromApp::Created`], a second `Created`, a reply to a request
//! sysd did not make). Any refusal is a protocol violation: sysd logs it
//! and ends the app's window channel.
//!
//! The exchange:
//!
//! 1. sysd: [`ToApp::Spec`], what the window shows and where it opens.
//! 2. app: [`FromApp::Created`] with its window handle, then
//!    [`FromApp::Configuration`] for the first layout and after each
//!    change.
//! 3. app: [`FromApp::FirstFrame`] when the app's first frame is on
//!    screen, and [`FromApp::Shown`] when a window that replaces a
//!    starting window was shown over it.
//! 4. Any time: sysd sends [`ToApp::SetTitle`], [`ToApp::SetIcon`],
//!    [`ToApp::SetCaptionColor`],
//!    [`ToApp::Settings`], [`ToApp::LocationUsed`], [`ToApp::Focus`],
//!    [`ToApp::PassForeground`], [`ToApp::ImeCommitted`], [`ToApp::Activity`],
//!    [`ToApp::Joystick`]; the app reports [`FromApp::Placement`],
//!    [`FromApp::CloseRequested`], [`FromApp::LocationIndicator`],
//!    [`FromApp::ReportProblem`], [`FromApp::JoystickAnchor`], IME events and keyboard layout changes.
//! 5. Requests with an id that the app answers with the same id:
//!    [`ToApp::Drive`] with [`FromApp::Driven`], [`ToApp::InputIdle`] with
//!    [`FromApp::Idle`], [`ToApp::CaptureMinimized`] with
//!    [`FromApp::Captured`], [`ToApp::InputChannel`] with
//!    [`FromApp::InputChannel`], [`ToApp::ChildInput`] with
//!    [`FromApp::ChildInput`], [`ToApp::AddSurface`] with
//!    [`FromApp::SurfaceAdded`], [`ToApp::StartDrag`] with
//!    [`FromApp::DragStarted`].
//! 6. Any time: sysd says which main channel has the focus
//!    ([`ToApp::FocusInputChannel`]) and that an editor of the app started
//!    ([`ToApp::EditorReady`]). After a child's channel exists: sysd sends
//!    [`ToApp::BindChildInput`], [`ToApp::UnplaceChildInput`] and
//!    [`ToApp::RemoveChildInput`] for it. Any time after a further
//!    window's surface exists (a dialog, a popup; ADR 0108): sysd sends
//!    [`ToApp::LayoutSurface`], [`ToApp::DimSurface`] and
//!    [`ToApp::RemoveSurface`] for it. After [`ToApp::StartDrag`] the app
//!    reports [`FromApp::Drag`], until a drop, a cancellation or a refusal;
//!    sysd ends the drag with [`ToApp::EndDrag`]. Any time after
//!    [`FromApp::Created`]: sysd sends [`ToApp::Keyboard`], and the app
//!    reports [`FromApp::Keyboard`], also when the user opened or closed
//!    the touch keyboard (ADR 0271).
//! 7. Any time: the app asks for its windows' accessibility tree
//!    ([`FromApp::Accessibility`]) and sysd passes on what the system
//!    server's service says ([`ToApp::Accessibility`], ADR 0269).
//! 8. sysd: [`ToApp::Close`]; app: [`FromApp::Destroyed`] when the window
//!    is gone. The window also ends with the process.

use std::fmt;
use std::io::{self, Read, Write};

use crate::account::Secret;
use crate::proto::{DecodeError, HEADER_LEN, read_frame, write_frame};

/// The number of the window sysd gives a process itself.
pub const FIRST_WINDOW: u32 = 1;
/// How many further windows all apps have together.
pub const MAX_FURTHER_WINDOWS: usize = 32;
/// How many bits of a surface id are the window's own.
pub const SURFACE_BITS: u32 = 20;

/// The id of the surface `local` of the window `number`; `None` when it has
/// no room for one of them and would name another window's.
pub fn surface_id(number: u32, local: u64) -> Option<u64> {
    let window = u64::from(number.checked_sub(FIRST_WINDOW)?);
    (local >> SURFACE_BITS == 0).then_some((window << SURFACE_BITS) | local)
}

/// The window's number and its own surface in `id`.
pub fn split_surface_id(id: u64) -> (u32, u64) {
    let number = (id >> SURFACE_BITS) + u64::from(FIRST_WINDOW);
    (
        u32::try_from(number).unwrap_or(u32::MAX),
        id & ((1 << SURFACE_BITS) - 1),
    )
}

/// Version of the window channel protocol. 2: the report button's names in
/// [`ChromeText`] (ADR 0261). 3: [`ToApp::SetIcon`] (ADR 0270). 4:
/// [`Settings::swipe_back`] (ADR 0290). 5: [`ActivitySpec::hold`] and the
/// fit button's names (ADR 0293).
pub const WINDOW_PROTOCOL_VERSION: u16 = 5;

/// Largest icon (`.ico` file bytes) in [`Spec::icon`] and [`ToApp::SetIcon`].
pub const MAX_ICON_BYTES: usize = 512 * 1024;
/// Largest text, in bytes, in an IME message from the app.
pub const MAX_IME_TEXT: usize = 4096;
/// Largest error text, in bytes, in [`FromApp::Driven`].
pub const MAX_ERROR_TEXT: usize = 1024;
/// Most touch contacts in one [`Step::Touch`].
pub const MAX_CONTACTS: usize = 16;
/// Largest coordinate, in absolute value, of a screen or client position
/// from the app (physical pixels). Virtual screens span a few tens of
/// thousands of pixels at most.
pub const MAX_COORD: i32 = 1 << 20;
/// Largest width or height, in pixels or dp, from the app.
pub const MAX_EXTENT: i32 = 1 << 16;
/// Largest DPI from the app (Windows' highest scale is 500% of 96).
pub const MAX_DPI: u32 = 4 * 480;
/// Longest location hold in [`LocationUse::Position`], in milliseconds.
pub const MAX_HOLD_MS: u32 = 24 * 60 * 60 * 1000;

/// The main surface's id in an app-owned window: the first surface of the
/// app's compositor, named to the window service by sysd. A further
/// window's surface ([`FromApp::SurfaceAdded`]) is never this id.
pub const MAIN_SURFACE: u64 = 1;
/// The most further windows' surfaces ([`ToApp::AddSurface`]) one window
/// has at a time.
pub const MAX_SURFACES: usize = 64;

/// [`ToApp::BindChildInput`] `flags`: the window is touch-modal.
pub const CHILD_INPUT_TOUCH_MODAL: u32 = 0x1;
/// [`ToApp::BindChildInput`] `flags`: the window can take focus.
pub const CHILD_INPUT_FOCUSABLE: u32 = 0x2;
/// [`ToApp::BindChildInput`] `flags`: the window watches touches outside
/// it.
pub const CHILD_INPUT_WATCH_OUTSIDE: u32 = 0x4;

mod kind {
    pub const SPEC: u16 = 0x0201;
    pub const SET_TITLE: u16 = 0x0202;
    pub const SET_CAPTION_COLOR: u16 = 0x0203;
    pub const SETTINGS: u16 = 0x0204;
    pub const LOCATION_USED: u16 = 0x0205;
    pub const FOCUS: u16 = 0x0206;
    pub const DRIVE: u16 = 0x0207;
    pub const INPUT_IDLE: u16 = 0x0208;
    pub const CAPTURE_MINIMIZED: u16 = 0x0209;
    pub const CLOSE: u16 = 0x020A;
    pub const IME_COMMITTED: u16 = 0x020B;
    pub const ACTIVITY: u16 = 0x020C;
    pub const INPUT_CHANNEL: u16 = 0x020D;
    pub const CHILD_INPUT: u16 = 0x020E;
    pub const BIND_CHILD_INPUT: u16 = 0x020F;
    pub const REMOVE_CHILD_INPUT: u16 = 0x0210;
    pub const UNPLACE_CHILD_INPUT: u16 = 0x0211;
    pub const ADD_SURFACE: u16 = 0x0212;
    pub const LAYOUT_SURFACE: u16 = 0x0213;
    pub const DIM_SURFACE: u16 = 0x0214;
    pub const REMOVE_SURFACE: u16 = 0x0215;
    pub const PASS_FOREGROUND: u16 = 0x0220;
    pub const JOYSTICK: u16 = 0x0221;
    pub const START_DRAG: u16 = 0x0222;
    pub const END_DRAG: u16 = 0x0223;
    pub const KEYBOARD: u16 = 0x0224;
    pub const ACCESSIBILITY: u16 = 0x0225;
    pub const SET_ICON: u16 = 0x0226;
    pub const FOCUS_INPUT_CHANNEL: u16 = 0x0227;
    pub const EDITOR_READY: u16 = 0x0228;
    pub const TOUCH_MODE: u16 = 0x0229;

    pub const CREATED: u16 = 0x0281;
    pub const CONFIGURATION: u16 = 0x0282;
    pub const PLACEMENT: u16 = 0x0283;
    pub const CLOSE_REQUESTED: u16 = 0x0284;
    pub const LOCATION_INDICATOR: u16 = 0x0285;
    pub const FIRST_FRAME: u16 = 0x0286;
    pub const SHOWN: u16 = 0x0287;
    pub const IME_EVENT: u16 = 0x0288;
    pub const IME_COMMIT: u16 = 0x0289;
    pub const KEYBOARD_LAYOUT: u16 = 0x028A;
    pub const DESTROYED: u16 = 0x028B;
    pub const DRIVEN: u16 = 0x028C;
    pub const IDLE: u16 = 0x028D;
    pub const CAPTURED: u16 = 0x028E;
    pub const INPUT_CHANNEL_CREATED: u16 = 0x028F;
    pub const CHILD_INPUT_CREATED: u16 = 0x0290;
    pub const SURFACE_ADDED: u16 = 0x0291;
    pub const JOYSTICK_ANCHOR: u16 = 0x0292;
    pub const REPORT_PROBLEM: u16 = 0x0293;
    pub const DRAG_STARTED: u16 = 0x0294;
    pub const DRAG: u16 = 0x0295;
    pub const KEYBOARD_COVER: u16 = 0x0296;
    pub const ACCESSIBILITY_REQUEST: u16 = 0x0297;
}

// ---------------------------------------------------------------------------
// Types shared by both directions.

/// A rectangle in physical pixels, `left`/`top` inclusive, `right`/`bottom`
/// exclusive.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }
}

/// The size a new window opens at (ADR 0109). Codes 0 to 4.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SizePreset {
    #[default]
    PhonePortrait,
    PhoneLandscape,
    TabletPortrait,
    TabletLandscape,
    Large,
}

/// The orientation an activity requests. Codes 0 to 2.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Orientation {
    #[default]
    Unspecified,
    Portrait,
    Landscape,
}

/// The size, in its own pixels, and density an activity keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HeldSize {
    pub width: i32,
    pub height: i32,
    pub density_dpi: u32,
}

/// An activity that keeps its size while it is open (ADR 0293): one id per
/// opening, and the size it had before, if it had one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Hold {
    pub id: u64,
    pub size: Option<HeldSize>,
}

/// What the activity declares about its window (from the manifest).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ActivitySpec {
    pub resizeable: bool,
    pub min_width_dp: Option<i32>,
    pub min_height_dp: Option<i32>,
    pub orientation: Orientation,
    /// Long side over short side, at least 1.
    pub min_aspect_ratio: Option<f32>,
    pub max_aspect_ratio: Option<f32>,
    pub target_sdk: u32,
    pub hold: Option<Hold>,
}

/// Where the user left an app's window (ADR 0109): the outer window's top
/// left corner in screen pixels and the client size in DIP.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Placement {
    pub left: i32,
    pub top: i32,
    pub width_dip: i32,
    pub height_dip: i32,
}

/// The splash's colors in one of Windows' app modes, 0xRRGGBB.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct SplashColors {
    pub background: Option<u32>,
    pub icon_background: Option<u32>,
}

/// The splash shown until the app's first frame (ADR 0165). Its icon is
/// [`Spec::icon`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Splash {
    pub light: SplashColors,
    pub dark: SplashColors,
}

/// The chrome's names and tooltips in the UI language.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ChromeText {
    pub back: String,
    pub back_tip: String,
    pub location: String,
    pub location_tip: String,
    /// "Report a problem", in the title bar and the window menu (ADR 0261).
    pub report: String,
    pub report_tip: String,
    /// "Fit to window", in the title bar (ADR 0293).
    pub fit: String,
    pub fit_tip: String,
    /// The UI language is written right to left.
    pub rtl: bool,
}

/// A launcher's starting window the app's window replaces (ADR 0165).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct StartingWindow {
    pub hwnd: u64,
    /// The launcher's process.
    pub pid: u32,
}

/// The settings of sysd that change how the window looks; sent in
/// [`Spec`] and again with [`ToApp::Settings`] when they change.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Settings {
    /// The title bar takes the app's color (ADR 0166, `titlebar=`).
    pub app_title_bar: bool,
    /// The two-finger touchpad swipe that goes back (ADR 0290,
    /// `swipe_back=`).
    pub swipe_back: SwipeBack,
}

/// Which way two fingers on a touchpad move to go back.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum SwipeBack {
    #[default]
    Off = 0,
    Left = 1,
    Right = 2,
}

impl Settings {
    fn write(&self, w: &mut W) {
        w.bool(self.app_title_bar);
        w.u8(self.swipe_back as u8);
    }

    fn read(r: &mut R<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            app_title_bar: r.bool()?,
            swipe_back: match r.u8()? {
                0 => SwipeBack::Off,
                1 => SwipeBack::Left,
                2 => SwipeBack::Right,
                t => return Err(DecodeError::UnknownKind(u16::from(t))),
            },
        })
    }
}

/// The arrow keys as a touch joystick (ADR 0228), when on.
#[derive(Clone, Debug, PartialEq)]
pub struct Joystick {
    /// The stick's center, fractions (0 to 1) of the app window's width
    /// and height.
    pub anchor_x: f32,
    pub anchor_y: f32,
    /// The stick's radius, a fraction of the app window's shorter side.
    pub radius: f32,
    /// W, A, S and D steer too.
    pub wasd: bool,
    /// The window menu's "Set stick position" in the UI language.
    pub menu_text: String,
}

/// What a new task window shows and where it opens.
#[derive(Clone, Debug, PartialEq)]
pub struct Spec {
    /// The window's title (the app's label).
    pub title: String,
    pub activity: ActivitySpec,
    /// The color the app requests for its title bar, 0xRRGGBB.
    pub caption_color: Option<u32>,
    pub splash: Option<Splash>,
    /// Client size in pixels instead of the preset (tests).
    pub client_size: Option<(i32, i32)>,
    pub size_preset: SizePreset,
    /// The remembered placement; sysd already kept it inside the work
    /// areas.
    pub placement: Option<Placement>,
    /// Show without taking focus.
    pub no_activate: bool,
    /// The AppUserModelID (`Andruna.App.<package>`, ADR 0034); empty for
    /// none.
    pub app_user_model_id: String,
    /// The app's `.ico` file bytes (the container cannot read sysd's
    /// copy); empty for none. At most [`MAX_ICON_BYTES`].
    pub icon: Vec<u8>,
    pub starting_window: Option<StartingWindow>,
    /// A bottom bar with a back button (ADR 0145).
    pub bottom_bar: bool,
    pub chrome_text: ChromeText,
    pub settings: Settings,
}

/// What the app did with the location (sysd's location broker reports it).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LocationUse {
    /// A position was given or is awaited; the request covers `hold_ms`.
    /// Tag 1.
    Position { hold_ms: u32 },
    /// A status check. Tag 2.
    Status,
    /// The app stopped: the indicator goes off. Tag 3.
    Stopped,
}

/// The coordinate space of a [`Point`]. Codes 0 to 2.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Space {
    /// The Windows window's client pixels.
    #[default]
    Client,
    /// The app's main window pixels.
    App,
    /// The app's density-independent pixels.
    Dp,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
    pub space: Space,
}

/// One touch contact in a [`Step::Touch`] frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Contact {
    pub id: u32,
    pub at: Point,
    /// False: the contact lifts in this frame.
    pub down: bool,
}

/// What the background driver applies to the window at once (ADR 0164).
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// Tag 1.
    Touch(Vec<Contact>),
    /// Android `BUTTON_*` bits. Tag 2.
    Mouse {
        at: Point,
        buttons: i32,
        in_range: bool,
    },
    /// In detents. Tag 3.
    Scroll {
        at: Point,
        vertical: f32,
        horizontal: f32,
    },
    /// An Android key code. Tag 4.
    Key { code: i32, down: bool },
    /// Committed text. Tag 5.
    Text(String),
    /// Android's window focus. Tag 6.
    Focus(bool),
}

// ---------------------------------------------------------------------------
// Types the app reports.

/// `android.content.res.Configuration` with its `WindowConfiguration`, the
/// fields the window owns.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AndroidConfig {
    pub font_scale: f32,
    pub density_dpi: u32,
    pub screen_width_dp: i32,
    pub screen_height_dp: i32,
    pub smallest_screen_width_dp: i32,
    pub orientation: i32,
    pub screen_layout: i32,
    pub ui_mode: i32,
    pub touchscreen: i32,
    pub keyboard: i32,
    pub keyboard_hidden: i32,
    pub hard_keyboard_hidden: i32,
    pub navigation: i32,
    pub navigation_hidden: i32,
    pub bounds: Rect,
    pub app_bounds: Rect,
    pub max_bounds: Rect,
    pub windowing_mode: i32,
}

/// Everything an Android window gets from one state of its Windows window.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Layout {
    pub config: AndroidConfig,
    /// Where the app's surfaces go, in client coordinates.
    pub content: Rect,
    /// Content pixels per app pixel.
    pub scale: f32,
    pub letterboxed: bool,
}

/// The display the window is on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Display {
    pub dpi: u32,
    /// The monitor's size in pixels.
    pub width: i32,
    pub height: i32,
    pub refresh_period_ns: Option<i64>,
}

/// What a Windows input method does to the focused text field.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ImeEvent {
    /// `setComposingText`; `cursor` and `target` in UTF-16 units of
    /// `text`. Tag 1.
    Composing {
        text: String,
        cursor: i32,
        target: Option<(i32, i32)>,
    },
    /// `commitText(text, 1)`. Tag 2.
    Commit { text: String },
    /// `finishComposingText()`. Tag 3.
    FinishComposing,
}

/// A picture of a minimized window: a section in the app's process that
/// holds `width * height` BGRA pixels, top row first. sysd duplicates it
/// from the app's process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Capture {
    pub section: u64,
    pub width: u32,
    pub height: u32,
}

// ---------------------------------------------------------------------------
// Messages.

/// sysd to the app.
#[derive(Clone, Debug, PartialEq)]
pub enum ToApp {
    Spec(Box<Spec>),
    SetTitle(String),
    /// The window's icon, as an `.ico` file's bytes; empty: the one of its
    /// [`Spec`].
    SetIcon(Vec<u8>),
    SetCaptionColor(Option<u32>),
    Settings(Settings),
    LocationUsed(LocationUse),
    /// Bring the window forward and focus it; sysd already allowed the
    /// app's process to take the foreground.
    Focus,
    /// Let process `pid` (sysd) take the foreground, which this app's
    /// window has: the app opened a screen of another app (ADR 0187).
    PassForeground {
        pid: u32,
    },
    Drive {
        id: u32,
        step: Step,
    },
    /// Whether the window's input is all handled; answered by
    /// [`FromApp::Idle`].
    InputIdle {
        id: u32,
    },
    /// A picture of the minimized window; answered by
    /// [`FromApp::Captured`].
    CaptureMinimized {
        id: u32,
    },
    /// Close the window (the activity manager decided).
    Close,
    /// The window's joystick (ADR 0228): on with these settings, or off
    /// (`None`). Sent after [`ToApp::Spec`] when on, and on each change.
    Joystick(Option<Joystick>),
    /// An encoded [`crate::accessibility::Update`] (ADR 0269). The app
    /// checks it: it says what the app's own views said.
    Accessibility(Secret),
    /// The focused editor took the text of [`FromApp::ImeCommit`] `id`.
    ImeCommitted {
        id: u32,
    },
    /// The window's activity changed (another activity came to the front
    /// of the task): what it declares replaces [`Spec::activity`], and the
    /// window lays out again.
    Activity(ActivitySpec),
    /// Create the task window's main InputChannel; answered by
    /// [`FromApp::InputChannel`].
    InputChannel {
        id: u32,
    },
    /// The main InputChannel that has the focus and gets the keys: the one
    /// made for [`ToApp::InputChannel`] `id`. `None`: no activity can take
    /// them yet, and keys wait. Before the first of these messages none has
    /// them.
    FocusInputChannel {
        id: Option<u32>,
    },
    /// An editor of the app's uid started its input connection. After the
    /// focus moved, text waits for this.
    EditorReady,
    /// Windows are in touch mode, or not any more: for every InputChannel of
    /// the window.
    TouchMode {
        on: bool,
    },
    /// Create an InputChannel for a further window of the app (ADR 0108);
    /// answered by [`FromApp::ChildInput`].
    ChildInput {
        id: u32,
    },
    /// Place a further window's input: `child` is the id the app gave in
    /// [`FromApp::ChildInput`], `surface` the surface it takes input for
    /// (0 for none), `rect` its frame in the app's window pixels, `flags`
    /// [`CHILD_INPUT_TOUCH_MODAL`], [`CHILD_INPUT_FOCUSABLE`] and
    /// [`CHILD_INPUT_WATCH_OUTSIDE`].
    BindChildInput {
        child: u64,
        surface: u64,
        rect: Rect,
        flags: u32,
    },
    /// Remove a further window's InputChannel.
    RemoveChildInput {
        child: u64,
    },
    /// Take a further window's input out of the window without removing
    /// its InputChannel.
    UnplaceChildInput {
        child: u64,
    },
    /// Add a surface for a further window of the app (a dialog, a popup;
    /// ADR 0108) above the main surface: `z` (above 0) orders the surfaces,
    /// `rect` is its frame in the app's window pixels, `translucent`
    /// whether what is below shows through. Answered by
    /// [`FromApp::SurfaceAdded`].
    AddSurface {
        id: u32,
        z: i32,
        rect: Rect,
        translucent: bool,
    },
    /// A further window's surface has a new frame (app's window pixels).
    LayoutSurface {
        surface: u64,
        rect: Rect,
    },
    /// A further window's surface dims what is below it
    /// (`FLAG_DIM_BEHIND`) by `per_mille` / 1000 (`dimAmount`, at most
    /// 1000); 0: it does not.
    DimSurface {
        surface: u64,
        per_mille: u16,
    },
    /// Remove a further window's surface.
    RemoveSurface {
        surface: u64,
    },
    /// The app starts a drag (`View.startDragAndDrop`, ADR 0274) with the
    /// pointer `pointer` of the Android device `device`, which is down;
    /// answered by [`FromApp::DragStarted`]. `shadow` is the child surface
    /// (ADR 0120) with the picture shown at the pointer (0: none), `hot`
    /// that picture's pixel at the pointer, `per_mille` its opacity.
    StartDrag {
        id: u32,
        device: i32,
        pointer: i32,
        shadow: u64,
        hot: (i32, i32),
        per_mille: u16,
    },
    /// The drag is over: its picture goes.
    EndDrag,
    /// The app asks for Windows' touch keyboard or lets go of it (ADR
    /// 0271); [`FromApp::Keyboard`] with this number says what came of it.
    Keyboard {
        asked: u32,
        show: bool,
    },
}

/// What the pointer of a drag did ([`FromApp::Drag`]). Positions are in
/// the app's pixels from its window's corner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragMotion {
    Move {
        x: i32,
        y: i32,
    },
    /// It left the app's window; a move says that it is back.
    Leave,
    /// It let go over the app's window.
    Drop {
        x: i32,
        y: i32,
    },
    /// It let go elsewhere, or the pointer is gone.
    Cancel,
}

/// The app to sysd. Untrusted: see [`FromApp::decode_untrusted`].
#[derive(Clone, Debug, PartialEq)]
pub enum FromApp {
    /// The app created its top-level window.
    Created {
        hwnd: u64,
    },
    /// The window's configuration (first layout, or a change). `changes`
    /// is the `ActivityInfo.CONFIG_*` mask, 0 for the first one.
    Configuration {
        layout: Layout,
        changes: u32,
        display: Display,
    },
    /// The user moved or resized the window.
    Placement(Placement),
    CloseRequested,
    /// The user clicked the location indicator.
    LocationIndicator,
    /// The user chose "Report a problem" in the title bar or the window
    /// menu (ADR 0261). It carries nothing: sysd knows the app, takes the
    /// picture of its window itself and asks whether the user is there.
    ReportProblem,
    /// An encoded [`crate::accessibility::Request`] (ADR 0269).
    Accessibility(Secret),
    /// The user chose the joystick's center in the window (ADR 0228):
    /// fractions (0 to 1) of the app window's width and height.
    JoystickAnchor {
        x: f32,
        y: f32,
    },
    /// The app's first frame is on screen, at `at_ns` on the uptime clock.
    FirstFrame {
        at_ns: i64,
    },
    /// The window replaced its starting window.
    Shown,
    ImeEvent(ImeEvent),
    /// Committed text for the focused editor; sysd answers
    /// [`ToApp::ImeCommitted`] with the same id.
    ImeCommit {
        id: u32,
        text: String,
    },
    /// The keyboard layout changed. sysd checks the HKL against the
    /// layouts Windows has and builds the key character map itself.
    KeyboardLayout {
        hkl: u64,
    },
    Destroyed,
    /// The answer to [`ToApp::Drive`]: `None` when the step was applied.
    Driven {
        id: u32,
        error: Option<String>,
    },
    /// The answer to [`ToApp::InputIdle`].
    Idle {
        id: u32,
        idle: bool,
    },
    /// The answer to [`ToApp::CaptureMinimized`]; `None` when there is no
    /// picture.
    Captured {
        id: u32,
        capture: Option<Capture>,
    },
    /// The answer to [`ToApp::InputChannel`]; `None` when the app could
    /// not create the channel.
    ///
    /// `handle` is a handle value in the app's process. It names the
    /// app's end of a new seqpacket pair, which the app gives up: sysd
    /// takes it with `DuplicateHandle` and `DUPLICATE_CLOSE_SOURCE`, and
    /// checks that it is a seqpacket before using it.
    InputChannel {
        id: u32,
        handle: Option<u64>,
    },
    /// The answer to [`ToApp::ChildInput`]: the child's id (not 0) and
    /// its handle, or `None` when the app could not create the channel.
    ///
    /// The handle is a handle value in the app's process. It names the
    /// app's end of a new seqpacket pair, which the app gives up: sysd
    /// takes it with `DuplicateHandle` and `DUPLICATE_CLOSE_SOURCE`, and
    /// checks that it is a seqpacket before using it.
    ChildInput {
        id: u32,
        /// `(child id, handle)`.
        channel: Option<(u64, u64)>,
    },
    /// The answer to [`ToApp::AddSurface`]: the surface's id in the app's
    /// compositor (not [`MAIN_SURFACE`], not 0), or `None` when the app
    /// could not add it. The window service gives that id to the further
    /// window, whose drawing takes the surface from the window's channel
    /// in the app's process.
    SurfaceAdded {
        id: u32,
        surface: Option<u64>,
    },
    /// The answer to [`ToApp::StartDrag`]: where the pointer is, or `None`
    /// when there is no drag (the pointer is not down).
    DragStarted {
        id: u32,
        at: Option<(i32, i32)>,
    },
    /// The app's drag, from [`ToApp::StartDrag`] to its drop or
    /// cancellation. It may come before the answer to the start.
    Drag(DragMotion),
    /// Windows' touch keyboard, after the request `asked` (0: none yet):
    /// whether it shows, and how many of the app's pixels it covers from
    /// the bottom of the app's window (0 for a floating one).
    Keyboard {
        asked: u32,
        visible: bool,
        bottom: i32,
    },
}

// ---------------------------------------------------------------------------
// Codec.

struct W(Vec<u8>);

impl W {
    fn new(kind: u16) -> Self {
        let mut v = Vec::with_capacity(64);
        v.extend_from_slice(&WINDOW_PROTOCOL_VERSION.to_le_bytes());
        v.extend_from_slice(&kind.to_le_bytes());
        v.extend_from_slice(&0u32.to_le_bytes());
        Self(v)
    }
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn bool(&mut self, v: bool) {
        self.0.push(u8::from(v));
    }
    fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn i32(&mut self, v: i32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn i64(&mut self, v: i64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn f32(&mut self, v: f32) {
        self.u32(v.to_bits());
    }
    fn str(&mut self, s: &str) {
        let mut end = s.len().min(u16::MAX as usize);
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        self.u16(end as u16);
        self.0.extend_from_slice(&s.as_bytes()[..end]);
    }
    fn opt<T: Copy>(&mut self, v: Option<T>, f: impl FnOnce(&mut Self, T)) {
        match v {
            None => self.u8(0),
            Some(x) => {
                self.u8(1);
                f(self, x);
            }
        }
    }
    fn rect(&mut self, r: Rect) {
        self.i32(r.left);
        self.i32(r.top);
        self.i32(r.right);
        self.i32(r.bottom);
    }
    fn point(&mut self, p: Point) {
        self.f32(p.x);
        self.f32(p.y);
        self.u8(p.space as u8);
    }
}

struct R<'a>(&'a [u8]);

impl<'a> R<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        if self.0.len() < n {
            return Err(DecodeError::Truncated);
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, DecodeError> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }
    fn u32(&mut self) -> Result<u32, DecodeError> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn i32(&mut self) -> Result<i32, DecodeError> {
        Ok(self.u32()? as i32)
    }
    fn u64(&mut self) -> Result<u64, DecodeError> {
        let mut a = [0u8; 8];
        a.copy_from_slice(self.take(8)?);
        Ok(u64::from_le_bytes(a))
    }
    fn i64(&mut self) -> Result<i64, DecodeError> {
        Ok(self.u64()? as i64)
    }
    fn f32(&mut self) -> Result<f32, DecodeError> {
        Ok(f32::from_bits(self.u32()?))
    }
    fn bool(&mut self) -> Result<bool, DecodeError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            b => Err(DecodeError::InvalidBool(b)),
        }
    }
    fn str(&mut self) -> Result<String, DecodeError> {
        let n = self.u16()? as usize;
        let b = self.take(n)?;
        String::from_utf8(b.to_vec()).map_err(|_| DecodeError::InvalidUtf8)
    }
    fn opt<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<T, DecodeError>,
    ) -> Result<Option<T>, DecodeError> {
        if self.bool()? {
            Ok(Some(f(self)?))
        } else {
            Ok(None)
        }
    }
    fn rect(&mut self) -> Result<Rect, DecodeError> {
        Ok(Rect {
            left: self.i32()?,
            top: self.i32()?,
            right: self.i32()?,
            bottom: self.i32()?,
        })
    }
    fn space(&mut self) -> Result<Space, DecodeError> {
        Ok(match self.u8()? {
            0 => Space::Client,
            1 => Space::App,
            2 => Space::Dp,
            t => return Err(DecodeError::UnknownKind(u16::from(t))),
        })
    }
    fn point(&mut self) -> Result<Point, DecodeError> {
        Ok(Point {
            x: self.f32()?,
            y: self.f32()?,
            space: self.space()?,
        })
    }
    fn end(&self) -> Result<(), DecodeError> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(DecodeError::TrailingBytes)
        }
    }
}

fn header(payload: &[u8]) -> Result<(u16, R<'_>), DecodeError> {
    if payload.len() < HEADER_LEN {
        return Err(DecodeError::Truncated);
    }
    let mut r = R(payload);
    let version = r.u16()?;
    if version != WINDOW_PROTOCOL_VERSION {
        return Err(DecodeError::UnsupportedVersion(version));
    }
    let kind = r.u16()?;
    // The id is always 0; another value is not this protocol.
    if r.u32()? != 0 {
        return Err(DecodeError::UnknownKind(kind));
    }
    Ok((kind, r))
}

impl SizePreset {
    fn code(self) -> u8 {
        match self {
            Self::PhonePortrait => 0,
            Self::PhoneLandscape => 1,
            Self::TabletPortrait => 2,
            Self::TabletLandscape => 3,
            Self::Large => 4,
        }
    }
    fn from_code(v: u8) -> Result<Self, DecodeError> {
        Ok(match v {
            0 => Self::PhonePortrait,
            1 => Self::PhoneLandscape,
            2 => Self::TabletPortrait,
            3 => Self::TabletLandscape,
            4 => Self::Large,
            t => return Err(DecodeError::UnknownKind(u16::from(t))),
        })
    }
}

impl Orientation {
    fn code(self) -> u8 {
        match self {
            Self::Unspecified => 0,
            Self::Portrait => 1,
            Self::Landscape => 2,
        }
    }
    fn from_code(v: u8) -> Result<Self, DecodeError> {
        Ok(match v {
            0 => Self::Unspecified,
            1 => Self::Portrait,
            2 => Self::Landscape,
            t => return Err(DecodeError::UnknownKind(u16::from(t))),
        })
    }
}

fn write_colors(w: &mut W, c: SplashColors) {
    w.opt(c.background, W::u32);
    w.opt(c.icon_background, W::u32);
}

fn read_colors(r: &mut R<'_>) -> Result<SplashColors, DecodeError> {
    Ok(SplashColors {
        background: r.opt(R::u32)?,
        icon_background: r.opt(R::u32)?,
    })
}

fn write_step(w: &mut W, s: &Step) {
    match s {
        Step::Touch(contacts) => {
            w.u8(1);
            let n = contacts.len().min(MAX_CONTACTS);
            w.u16(n as u16);
            for c in &contacts[..n] {
                w.u32(c.id);
                w.point(c.at);
                w.bool(c.down);
            }
        }
        Step::Mouse {
            at,
            buttons,
            in_range,
        } => {
            w.u8(2);
            w.point(*at);
            w.i32(*buttons);
            w.bool(*in_range);
        }
        Step::Scroll {
            at,
            vertical,
            horizontal,
        } => {
            w.u8(3);
            w.point(*at);
            w.f32(*vertical);
            w.f32(*horizontal);
        }
        Step::Key { code, down } => {
            w.u8(4);
            w.i32(*code);
            w.bool(*down);
        }
        Step::Text(t) => {
            w.u8(5);
            w.str(t);
        }
        Step::Focus(f) => {
            w.u8(6);
            w.bool(*f);
        }
    }
}

fn read_step(r: &mut R<'_>) -> Result<Step, DecodeError> {
    Ok(match r.u8()? {
        1 => {
            let n = r.u16()? as usize;
            if n > MAX_CONTACTS {
                return Err(DecodeError::BadLength(n));
            }
            let mut v = Vec::with_capacity(n);
            for _ in 0..n {
                v.push(Contact {
                    id: r.u32()?,
                    at: r.point()?,
                    down: r.bool()?,
                });
            }
            Step::Touch(v)
        }
        2 => Step::Mouse {
            at: r.point()?,
            buttons: r.i32()?,
            in_range: r.bool()?,
        },
        3 => Step::Scroll {
            at: r.point()?,
            vertical: r.f32()?,
            horizontal: r.f32()?,
        },
        4 => Step::Key {
            code: r.i32()?,
            down: r.bool()?,
        },
        5 => Step::Text(r.str()?),
        6 => Step::Focus(r.bool()?),
        t => return Err(DecodeError::UnknownKind(u16::from(t))),
    })
}

fn write_activity(w: &mut W, a: &ActivitySpec) {
    w.bool(a.resizeable);
    w.opt(a.min_width_dp, W::i32);
    w.opt(a.min_height_dp, W::i32);
    w.u8(a.orientation.code());
    w.opt(a.min_aspect_ratio, W::f32);
    w.opt(a.max_aspect_ratio, W::f32);
    w.u32(a.target_sdk);
    w.opt(a.hold, |w, h| {
        w.u64(h.id);
        w.opt(h.size, |w, s| {
            w.i32(s.width);
            w.i32(s.height);
            w.u32(s.density_dpi);
        });
    });
}

fn read_activity(r: &mut R<'_>) -> Result<ActivitySpec, DecodeError> {
    Ok(ActivitySpec {
        resizeable: r.bool()?,
        min_width_dp: r.opt(R::i32)?,
        min_height_dp: r.opt(R::i32)?,
        orientation: Orientation::from_code(r.u8()?)?,
        min_aspect_ratio: r.opt(R::f32)?,
        max_aspect_ratio: r.opt(R::f32)?,
        target_sdk: r.u32()?,
        hold: r.opt(|r| {
            Ok(Hold {
                id: r.u64()?,
                size: r.opt(|r| {
                    Ok(HeldSize {
                        width: r.i32()?,
                        height: r.i32()?,
                        density_dpi: r.u32()?,
                    })
                })?,
            })
        })?,
    })
}

impl ToApp {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Self::Spec(s) => {
                let mut w = W::new(kind::SPEC);
                w.str(&s.title);
                write_activity(&mut w, &s.activity);
                w.opt(s.caption_color, W::u32);
                w.opt(s.splash, |w, sp| {
                    write_colors(w, sp.light);
                    write_colors(w, sp.dark);
                });
                w.opt(s.client_size, |w, (cw, ch)| {
                    w.i32(cw);
                    w.i32(ch);
                });
                w.u8(s.size_preset.code());
                w.opt(s.placement, |w, p| {
                    w.i32(p.left);
                    w.i32(p.top);
                    w.i32(p.width_dip);
                    w.i32(p.height_dip);
                });
                w.bool(s.no_activate);
                w.str(&s.app_user_model_id);
                let icon = if s.icon.len() <= MAX_ICON_BYTES {
                    &s.icon[..]
                } else {
                    &[][..]
                };
                w.u32(icon.len() as u32);
                w.0.extend_from_slice(icon);
                w.opt(s.starting_window, |w, sw| {
                    w.u64(sw.hwnd);
                    w.u32(sw.pid);
                });
                w.bool(s.bottom_bar);
                let t = &s.chrome_text;
                w.str(&t.back);
                w.str(&t.back_tip);
                w.str(&t.location);
                w.str(&t.location_tip);
                w.str(&t.report);
                w.str(&t.report_tip);
                w.str(&t.fit);
                w.str(&t.fit_tip);
                w.bool(t.rtl);
                s.settings.write(&mut w);
                w.0
            }
            Self::SetTitle(t) => {
                let mut w = W::new(kind::SET_TITLE);
                w.str(t);
                w.0
            }
            Self::SetIcon(icon) => {
                let mut w = W::new(kind::SET_ICON);
                let icon = if icon.len() <= MAX_ICON_BYTES {
                    &icon[..]
                } else {
                    &[]
                };
                w.u32(icon.len() as u32);
                w.0.extend_from_slice(icon);
                w.0
            }
            Self::SetCaptionColor(c) => {
                let mut w = W::new(kind::SET_CAPTION_COLOR);
                w.opt(*c, W::u32);
                w.0
            }
            Self::Settings(s) => {
                let mut w = W::new(kind::SETTINGS);
                s.write(&mut w);
                w.0
            }
            Self::LocationUsed(u) => {
                let mut w = W::new(kind::LOCATION_USED);
                match u {
                    LocationUse::Position { hold_ms } => {
                        w.u8(1);
                        w.u32(*hold_ms);
                    }
                    LocationUse::Status => w.u8(2),
                    LocationUse::Stopped => w.u8(3),
                }
                w.0
            }
            Self::Focus => W::new(kind::FOCUS).0,
            Self::Accessibility(b) => {
                let mut w = W::new(kind::ACCESSIBILITY);
                w.0.extend_from_slice(b.expose());
                w.0
            }
            Self::Joystick(j) => {
                let mut w = W::new(kind::JOYSTICK);
                match j {
                    None => w.u8(0),
                    Some(j) => {
                        w.u8(1);
                        w.f32(j.anchor_x);
                        w.f32(j.anchor_y);
                        w.f32(j.radius);
                        w.bool(j.wasd);
                        w.str(&j.menu_text);
                    }
                }
                w.0
            }
            Self::PassForeground { pid } => {
                let mut w = W::new(kind::PASS_FOREGROUND);
                w.u32(*pid);
                w.0
            }
            Self::Drive { id, step } => {
                let mut w = W::new(kind::DRIVE);
                w.u32(*id);
                write_step(&mut w, step);
                w.0
            }
            Self::InputIdle { id } => {
                let mut w = W::new(kind::INPUT_IDLE);
                w.u32(*id);
                w.0
            }
            Self::CaptureMinimized { id } => {
                let mut w = W::new(kind::CAPTURE_MINIMIZED);
                w.u32(*id);
                w.0
            }
            Self::Close => W::new(kind::CLOSE).0,
            Self::EditorReady => W::new(kind::EDITOR_READY).0,
            Self::TouchMode { on } => {
                let mut w = W::new(kind::TOUCH_MODE);
                w.bool(*on);
                w.0
            }
            Self::ImeCommitted { id } => {
                let mut w = W::new(kind::IME_COMMITTED);
                w.u32(*id);
                w.0
            }
            Self::Activity(a) => {
                let mut w = W::new(kind::ACTIVITY);
                write_activity(&mut w, a);
                w.0
            }
            Self::InputChannel { id } => {
                let mut w = W::new(kind::INPUT_CHANNEL);
                w.u32(*id);
                w.0
            }
            Self::FocusInputChannel { id } => {
                let mut w = W::new(kind::FOCUS_INPUT_CHANNEL);
                w.opt(*id, W::u32);
                w.0
            }
            Self::ChildInput { id } => {
                let mut w = W::new(kind::CHILD_INPUT);
                w.u32(*id);
                w.0
            }
            Self::BindChildInput {
                child,
                surface,
                rect,
                flags,
            } => {
                let mut w = W::new(kind::BIND_CHILD_INPUT);
                w.u64(*child);
                w.u64(*surface);
                w.rect(*rect);
                w.u32(*flags);
                w.0
            }
            Self::RemoveChildInput { child } => {
                let mut w = W::new(kind::REMOVE_CHILD_INPUT);
                w.u64(*child);
                w.0
            }
            Self::UnplaceChildInput { child } => {
                let mut w = W::new(kind::UNPLACE_CHILD_INPUT);
                w.u64(*child);
                w.0
            }
            Self::AddSurface {
                id,
                z,
                rect,
                translucent,
            } => {
                let mut w = W::new(kind::ADD_SURFACE);
                w.u32(*id);
                w.i32(*z);
                w.rect(*rect);
                w.bool(*translucent);
                w.0
            }
            Self::LayoutSurface { surface, rect } => {
                let mut w = W::new(kind::LAYOUT_SURFACE);
                w.u64(*surface);
                w.rect(*rect);
                w.0
            }
            Self::DimSurface { surface, per_mille } => {
                let mut w = W::new(kind::DIM_SURFACE);
                w.u64(*surface);
                w.u16(*per_mille);
                w.0
            }
            Self::RemoveSurface { surface } => {
                let mut w = W::new(kind::REMOVE_SURFACE);
                w.u64(*surface);
                w.0
            }
            Self::StartDrag {
                id,
                device,
                pointer,
                shadow,
                hot,
                per_mille,
            } => {
                let mut w = W::new(kind::START_DRAG);
                w.u32(*id);
                w.i32(*device);
                w.i32(*pointer);
                w.u64(*shadow);
                w.i32(hot.0);
                w.i32(hot.1);
                w.u16(*per_mille);
                w.0
            }
            Self::EndDrag => W::new(kind::END_DRAG).0,
            Self::Keyboard { asked, show } => {
                let mut w = W::new(kind::KEYBOARD);
                w.u32(*asked);
                w.bool(*show);
                w.0
            }
        }
    }

    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        let (k, mut r) = header(payload)?;
        let m = match k {
            kind::SPEC => {
                let title = r.str()?;
                let activity = read_activity(&mut r)?;
                let caption_color = r.opt(R::u32)?;
                let splash = r.opt(|r| {
                    Ok(Splash {
                        light: read_colors(r)?,
                        dark: read_colors(r)?,
                    })
                })?;
                let client_size = r.opt(|r| Ok((r.i32()?, r.i32()?)))?;
                let size_preset = SizePreset::from_code(r.u8()?)?;
                let placement = r.opt(|r| {
                    Ok(Placement {
                        left: r.i32()?,
                        top: r.i32()?,
                        width_dip: r.i32()?,
                        height_dip: r.i32()?,
                    })
                })?;
                let no_activate = r.bool()?;
                let app_user_model_id = r.str()?;
                let n = r.u32()? as usize;
                if n > MAX_ICON_BYTES {
                    return Err(DecodeError::BadLength(n));
                }
                let icon = r.take(n)?.to_vec();
                let starting_window = r.opt(|r| {
                    Ok(StartingWindow {
                        hwnd: r.u64()?,
                        pid: r.u32()?,
                    })
                })?;
                let bottom_bar = r.bool()?;
                let chrome_text = ChromeText {
                    back: r.str()?,
                    back_tip: r.str()?,
                    location: r.str()?,
                    location_tip: r.str()?,
                    report: r.str()?,
                    report_tip: r.str()?,
                    fit: r.str()?,
                    fit_tip: r.str()?,
                    rtl: r.bool()?,
                };
                let settings = Settings::read(&mut r)?;
                Self::Spec(Box::new(Spec {
                    title,
                    activity,
                    caption_color,
                    splash,
                    client_size,
                    size_preset,
                    placement,
                    no_activate,
                    app_user_model_id,
                    icon,
                    starting_window,
                    bottom_bar,
                    chrome_text,
                    settings,
                }))
            }
            kind::SET_TITLE => Self::SetTitle(r.str()?),
            kind::SET_ICON => Self::SetIcon({
                let n = r.u32()? as usize;
                if n > MAX_ICON_BYTES {
                    return Err(DecodeError::BadLength(n));
                }
                r.take(n)?.to_vec()
            }),
            kind::SET_CAPTION_COLOR => Self::SetCaptionColor(r.opt(R::u32)?),
            kind::SETTINGS => Self::Settings(Settings::read(&mut r)?),
            kind::LOCATION_USED => Self::LocationUsed(match r.u8()? {
                1 => LocationUse::Position { hold_ms: r.u32()? },
                2 => LocationUse::Status,
                3 => LocationUse::Stopped,
                t => return Err(DecodeError::UnknownKind(u16::from(t))),
            }),
            kind::FOCUS => Self::Focus,
            kind::PASS_FOREGROUND => Self::PassForeground { pid: r.u32()? },
            kind::ACCESSIBILITY => Self::Accessibility(Secret::new(r.take(r.0.len())?.to_vec())),
            kind::JOYSTICK => Self::Joystick(r.opt(|r| {
                Ok(Joystick {
                    anchor_x: r.f32()?,
                    anchor_y: r.f32()?,
                    radius: r.f32()?,
                    wasd: r.bool()?,
                    menu_text: r.str()?,
                })
            })?),
            kind::DRIVE => Self::Drive {
                id: r.u32()?,
                step: read_step(&mut r)?,
            },
            kind::INPUT_IDLE => Self::InputIdle { id: r.u32()? },
            kind::CAPTURE_MINIMIZED => Self::CaptureMinimized { id: r.u32()? },
            kind::CLOSE => Self::Close,
            kind::EDITOR_READY => Self::EditorReady,
            kind::TOUCH_MODE => Self::TouchMode { on: r.bool()? },
            kind::IME_COMMITTED => Self::ImeCommitted { id: r.u32()? },
            kind::ACTIVITY => Self::Activity(read_activity(&mut r)?),
            kind::INPUT_CHANNEL => Self::InputChannel { id: r.u32()? },
            kind::FOCUS_INPUT_CHANNEL => Self::FocusInputChannel { id: r.opt(R::u32)? },
            kind::CHILD_INPUT => Self::ChildInput { id: r.u32()? },
            kind::BIND_CHILD_INPUT => Self::BindChildInput {
                child: r.u64()?,
                surface: r.u64()?,
                rect: r.rect()?,
                flags: r.u32()?,
            },
            kind::REMOVE_CHILD_INPUT => Self::RemoveChildInput { child: r.u64()? },
            kind::UNPLACE_CHILD_INPUT => Self::UnplaceChildInput { child: r.u64()? },
            kind::ADD_SURFACE => Self::AddSurface {
                id: r.u32()?,
                z: r.i32()?,
                rect: r.rect()?,
                translucent: r.bool()?,
            },
            kind::LAYOUT_SURFACE => Self::LayoutSurface {
                surface: r.u64()?,
                rect: r.rect()?,
            },
            kind::DIM_SURFACE => Self::DimSurface {
                surface: r.u64()?,
                per_mille: r.u16()?,
            },
            kind::REMOVE_SURFACE => Self::RemoveSurface { surface: r.u64()? },
            kind::START_DRAG => Self::StartDrag {
                id: r.u32()?,
                device: r.i32()?,
                pointer: r.i32()?,
                shadow: r.u64()?,
                hot: (r.i32()?, r.i32()?),
                per_mille: r.u16()?,
            },
            kind::END_DRAG => Self::EndDrag,
            kind::KEYBOARD => Self::Keyboard {
                asked: r.u32()?,
                show: r.bool()?,
            },
            k => return Err(DecodeError::UnknownKind(k)),
        };
        r.end()?;
        Ok(m)
    }
}

impl FromApp {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Self::Created { hwnd } => {
                let mut w = W::new(kind::CREATED);
                w.u64(*hwnd);
                w.0
            }
            Self::Configuration {
                layout,
                changes,
                display,
            } => {
                let mut w = W::new(kind::CONFIGURATION);
                let c = &layout.config;
                w.f32(c.font_scale);
                w.u32(c.density_dpi);
                for v in [
                    c.screen_width_dp,
                    c.screen_height_dp,
                    c.smallest_screen_width_dp,
                    c.orientation,
                    c.screen_layout,
                    c.ui_mode,
                    c.touchscreen,
                    c.keyboard,
                    c.keyboard_hidden,
                    c.hard_keyboard_hidden,
                    c.navigation,
                    c.navigation_hidden,
                ] {
                    w.i32(v);
                }
                w.rect(c.bounds);
                w.rect(c.app_bounds);
                w.rect(c.max_bounds);
                w.i32(c.windowing_mode);
                w.rect(layout.content);
                w.f32(layout.scale);
                w.bool(layout.letterboxed);
                w.u32(*changes);
                w.u32(display.dpi);
                w.i32(display.width);
                w.i32(display.height);
                w.opt(display.refresh_period_ns, W::i64);
                w.0
            }
            Self::Placement(p) => {
                let mut w = W::new(kind::PLACEMENT);
                w.i32(p.left);
                w.i32(p.top);
                w.i32(p.width_dip);
                w.i32(p.height_dip);
                w.0
            }
            Self::CloseRequested => W::new(kind::CLOSE_REQUESTED).0,
            Self::LocationIndicator => W::new(kind::LOCATION_INDICATOR).0,
            Self::ReportProblem => W::new(kind::REPORT_PROBLEM).0,
            Self::Accessibility(b) => {
                let mut w = W::new(kind::ACCESSIBILITY_REQUEST);
                w.0.extend_from_slice(b.expose());
                w.0
            }
            Self::JoystickAnchor { x, y } => {
                let mut w = W::new(kind::JOYSTICK_ANCHOR);
                w.f32(*x);
                w.f32(*y);
                w.0
            }
            Self::FirstFrame { at_ns } => {
                let mut w = W::new(kind::FIRST_FRAME);
                w.i64(*at_ns);
                w.0
            }
            Self::Shown => W::new(kind::SHOWN).0,
            Self::ImeEvent(e) => {
                let mut w = W::new(kind::IME_EVENT);
                match e {
                    ImeEvent::Composing {
                        text,
                        cursor,
                        target,
                    } => {
                        w.u8(1);
                        w.str(text);
                        w.i32(*cursor);
                        w.opt(*target, |w, (s, e)| {
                            w.i32(s);
                            w.i32(e);
                        });
                    }
                    ImeEvent::Commit { text } => {
                        w.u8(2);
                        w.str(text);
                    }
                    ImeEvent::FinishComposing => w.u8(3),
                }
                w.0
            }
            Self::ImeCommit { id, text } => {
                let mut w = W::new(kind::IME_COMMIT);
                w.u32(*id);
                w.str(text);
                w.0
            }
            Self::KeyboardLayout { hkl } => {
                let mut w = W::new(kind::KEYBOARD_LAYOUT);
                w.u64(*hkl);
                w.0
            }
            Self::Destroyed => W::new(kind::DESTROYED).0,
            Self::Driven { id, error } => {
                let mut w = W::new(kind::DRIVEN);
                w.u32(*id);
                match error {
                    None => w.u8(0),
                    Some(e) => {
                        w.u8(1);
                        w.str(e);
                    }
                }
                w.0
            }
            Self::Idle { id, idle } => {
                let mut w = W::new(kind::IDLE);
                w.u32(*id);
                w.bool(*idle);
                w.0
            }
            Self::Captured { id, capture } => {
                let mut w = W::new(kind::CAPTURED);
                w.u32(*id);
                w.opt(*capture, |w, c| {
                    w.u64(c.section);
                    w.u32(c.width);
                    w.u32(c.height);
                });
                w.0
            }
            Self::InputChannel { id, handle } => {
                let mut w = W::new(kind::INPUT_CHANNEL_CREATED);
                w.u32(*id);
                w.opt(*handle, W::u64);
                w.0
            }
            Self::ChildInput { id, channel } => {
                let mut w = W::new(kind::CHILD_INPUT_CREATED);
                w.u32(*id);
                w.opt(*channel, |w, (child, handle)| {
                    w.u64(child);
                    w.u64(handle);
                });
                w.0
            }
            Self::SurfaceAdded { id, surface } => {
                let mut w = W::new(kind::SURFACE_ADDED);
                w.u32(*id);
                w.opt(*surface, W::u64);
                w.0
            }
            Self::DragStarted { id, at } => {
                let mut w = W::new(kind::DRAG_STARTED);
                w.u32(*id);
                w.opt(*at, |w, (x, y)| {
                    w.i32(x);
                    w.i32(y);
                });
                w.0
            }
            Self::Drag(d) => {
                let mut w = W::new(kind::DRAG);
                let (what, at) = match d {
                    DragMotion::Move { x, y } => (1, Some((x, y))),
                    DragMotion::Leave => (2, None),
                    DragMotion::Drop { x, y } => (3, Some((x, y))),
                    DragMotion::Cancel => (4, None),
                };
                w.u8(what);
                if let Some((x, y)) = at {
                    w.i32(*x);
                    w.i32(*y);
                }
                w.0
            }
            Self::Keyboard {
                asked,
                visible,
                bottom,
            } => {
                let mut w = W::new(kind::KEYBOARD_COVER);
                w.u32(*asked);
                w.bool(*visible);
                w.i32(*bottom);
                w.0
            }
        }
    }

    /// Decodes a message without checking its values; sysd uses
    /// [`FromApp::decode_untrusted`].
    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        let (k, mut r) = header(payload)?;
        let m = match k {
            kind::CREATED => Self::Created { hwnd: r.u64()? },
            kind::CONFIGURATION => {
                let font_scale = r.f32()?;
                let density_dpi = r.u32()?;
                let mut v = [0i32; 12];
                for x in &mut v {
                    *x = r.i32()?;
                }
                let config = AndroidConfig {
                    font_scale,
                    density_dpi,
                    screen_width_dp: v[0],
                    screen_height_dp: v[1],
                    smallest_screen_width_dp: v[2],
                    orientation: v[3],
                    screen_layout: v[4],
                    ui_mode: v[5],
                    touchscreen: v[6],
                    keyboard: v[7],
                    keyboard_hidden: v[8],
                    hard_keyboard_hidden: v[9],
                    navigation: v[10],
                    navigation_hidden: v[11],
                    bounds: r.rect()?,
                    app_bounds: r.rect()?,
                    max_bounds: r.rect()?,
                    windowing_mode: r.i32()?,
                };
                let layout = Layout {
                    config,
                    content: r.rect()?,
                    scale: r.f32()?,
                    letterboxed: r.bool()?,
                };
                let changes = r.u32()?;
                let display = Display {
                    dpi: r.u32()?,
                    width: r.i32()?,
                    height: r.i32()?,
                    refresh_period_ns: r.opt(R::i64)?,
                };
                Self::Configuration {
                    layout,
                    changes,
                    display,
                }
            }
            kind::PLACEMENT => Self::Placement(Placement {
                left: r.i32()?,
                top: r.i32()?,
                width_dip: r.i32()?,
                height_dip: r.i32()?,
            }),
            kind::CLOSE_REQUESTED => Self::CloseRequested,
            kind::LOCATION_INDICATOR => Self::LocationIndicator,
            kind::REPORT_PROBLEM => Self::ReportProblem,
            // The rest of the frame, checked by `validate`.
            kind::ACCESSIBILITY_REQUEST => {
                Self::Accessibility(Secret::new(r.take(r.0.len())?.to_vec()))
            }
            kind::JOYSTICK_ANCHOR => Self::JoystickAnchor {
                x: r.f32()?,
                y: r.f32()?,
            },
            kind::FIRST_FRAME => Self::FirstFrame { at_ns: r.i64()? },
            kind::SHOWN => Self::Shown,
            kind::IME_EVENT => Self::ImeEvent(match r.u8()? {
                1 => ImeEvent::Composing {
                    text: r.str()?,
                    cursor: r.i32()?,
                    target: r.opt(|r| Ok((r.i32()?, r.i32()?)))?,
                },
                2 => ImeEvent::Commit { text: r.str()? },
                3 => ImeEvent::FinishComposing,
                t => return Err(DecodeError::UnknownKind(u16::from(t))),
            }),
            kind::IME_COMMIT => Self::ImeCommit {
                id: r.u32()?,
                text: r.str()?,
            },
            kind::KEYBOARD_LAYOUT => Self::KeyboardLayout { hkl: r.u64()? },
            kind::DESTROYED => Self::Destroyed,
            kind::DRIVEN => Self::Driven {
                id: r.u32()?,
                error: r.opt(R::str)?,
            },
            kind::IDLE => Self::Idle {
                id: r.u32()?,
                idle: r.bool()?,
            },
            kind::CAPTURED => Self::Captured {
                id: r.u32()?,
                capture: r.opt(|r| {
                    Ok(Capture {
                        section: r.u64()?,
                        width: r.u32()?,
                        height: r.u32()?,
                    })
                })?,
            },
            kind::INPUT_CHANNEL_CREATED => Self::InputChannel {
                id: r.u32()?,
                handle: r.opt(R::u64)?,
            },
            kind::CHILD_INPUT_CREATED => Self::ChildInput {
                id: r.u32()?,
                channel: r.opt(|r| Ok((r.u64()?, r.u64()?)))?,
            },
            kind::SURFACE_ADDED => Self::SurfaceAdded {
                id: r.u32()?,
                surface: r.opt(R::u64)?,
            },
            kind::DRAG_STARTED => Self::DragStarted {
                id: r.u32()?,
                at: r.opt(|r| Ok((r.i32()?, r.i32()?)))?,
            },
            kind::DRAG => Self::Drag(match r.u8()? {
                1 => DragMotion::Move {
                    x: r.i32()?,
                    y: r.i32()?,
                },
                2 => DragMotion::Leave,
                3 => DragMotion::Drop {
                    x: r.i32()?,
                    y: r.i32()?,
                },
                4 => DragMotion::Cancel,
                t => return Err(DecodeError::UnknownKind(u16::from(t))),
            }),
            kind::KEYBOARD_COVER => Self::Keyboard {
                asked: r.u32()?,
                visible: r.bool()?,
                bottom: r.i32()?,
            },
            k => return Err(DecodeError::UnknownKind(k)),
        };
        r.end()?;
        Ok(m)
    }

    /// Decodes a message from the app and checks every value
    /// ([`FromApp::validate`]).
    pub fn decode_untrusted(payload: &[u8]) -> Result<Self, Invalid> {
        let m = Self::decode(payload).map_err(Invalid::Decode)?;
        m.validate()?;
        Ok(m)
    }

    /// Checks the values of a message from the app: coordinates and sizes
    /// in range, finite numbers, known enumeration values, text lengths,
    /// handle values of the right form.
    pub fn validate(&self) -> Result<(), Invalid> {
        match self {
            Self::Created { hwnd } => check_hwnd("hwnd", *hwnd),
            Self::Configuration {
                layout,
                changes: _,
                display,
            } => {
                check_config(&layout.config)?;
                check_rect("content", layout.content)?;
                if !(layout.scale.is_finite() && layout.scale > 0.0 && layout.scale <= 16.0) {
                    return Err(Invalid::Field("scale"));
                }
                check_dpi("display.dpi", display.dpi)?;
                check_extent("display.width", display.width, 1)?;
                check_extent("display.height", display.height, 1)?;
                if let Some(p) = display.refresh_period_ns
                    && !(1_000_000..=1_000_000_000).contains(&p)
                {
                    return Err(Invalid::Field("display.refresh_period_ns"));
                }
                // Every `CONFIG_*` bit is meaningful, so `changes` has no
                // invalid value.
                Ok(())
            }
            Self::Placement(p) => check_placement(p),
            Self::CloseRequested
            | Self::LocationIndicator
            | Self::ReportProblem
            | Self::Shown
            | Self::Destroyed => Ok(()),
            Self::JoystickAnchor { x, y } => {
                let unit = |v: f32| v.is_finite() && (0.0..=1.0).contains(&v);
                if !unit(*x) {
                    return Err(Invalid::Field("x"));
                }
                if !unit(*y) {
                    return Err(Invalid::Field("y"));
                }
                Ok(())
            }
            Self::FirstFrame { at_ns } => {
                if *at_ns < 0 {
                    return Err(Invalid::Field("at_ns"));
                }
                Ok(())
            }
            Self::ImeEvent(e) => match e {
                ImeEvent::Composing {
                    text,
                    cursor,
                    target,
                } => {
                    check_text("text", text, MAX_IME_TEXT, true)?;
                    let len = text.encode_utf16().count() as i32;
                    if !(0..=len).contains(cursor) {
                        return Err(Invalid::Field("cursor"));
                    }
                    if let Some((s, e)) = target
                        && !(0 <= *s && s <= e && *e <= len)
                    {
                        return Err(Invalid::Field("target"));
                    }
                    Ok(())
                }
                ImeEvent::Commit { text } => check_text("text", text, MAX_IME_TEXT, false),
                ImeEvent::FinishComposing => Ok(()),
            },
            Self::ImeCommit { id: _, text } => check_text("text", text, MAX_IME_TEXT, false),
            Self::KeyboardLayout { hkl } => {
                // An HKL is a handle-sized value whose low word is a
                // language identifier; sysd still checks it against the
                // layouts Windows has.
                if *hkl == 0 || *hkl & 0xFFFF == 0 || !fits_handle(*hkl) {
                    return Err(Invalid::Field("hkl"));
                }
                Ok(())
            }
            Self::Driven { id: _, error } => match error {
                Some(e) => check_text("error", e, MAX_ERROR_TEXT, false),
                None => Ok(()),
            },
            Self::Idle { .. } => Ok(()),
            Self::Captured { id: _, capture } => match capture {
                None => Ok(()),
                Some(c) => {
                    check_kernel_handle("section", c.section)?;
                    if c.width == 0 || c.width > MAX_EXTENT as u32 {
                        return Err(Invalid::Field("width"));
                    }
                    if c.height == 0 || c.height > MAX_EXTENT as u32 {
                        return Err(Invalid::Field("height"));
                    }
                    Ok(())
                }
            },
            Self::InputChannel { id: _, handle } => match handle {
                Some(h) => check_kernel_handle("handle", *h),
                None => Ok(()),
            },
            Self::ChildInput { id: _, channel } => match channel {
                Some((child, handle)) => {
                    if *child == 0 {
                        return Err(Invalid::Field("child"));
                    }
                    check_kernel_handle("handle", *handle)
                }
                None => Ok(()),
            },
            // The app's compositor counts surface ids from 1, the main
            // surface; sysd also refuses an id the window already has
            // ([`Session::accept`]).
            Self::SurfaceAdded { id: _, surface } => match surface {
                Some(s) if *s == 0 || *s == MAIN_SURFACE || *s > u64::from(u32::MAX) => {
                    Err(Invalid::Field("surface"))
                }
                _ => Ok(()),
            },
            Self::DragStarted { id: _, at: None }
            | Self::Drag(DragMotion::Leave | DragMotion::Cancel) => Ok(()),
            Self::DragStarted {
                id: _,
                at: Some((x, y)),
            }
            | Self::Drag(DragMotion::Move { x, y } | DragMotion::Drop { x, y }) => {
                check_coord("x", *x)?;
                check_coord("y", *y)
            }
            // A hidden keyboard covers nothing.
            Self::Keyboard {
                asked: _,
                visible,
                bottom,
            } => {
                if *bottom < 0 || *bottom > MAX_EXTENT || (!visible && *bottom != 0) {
                    return Err(Invalid::Field("bottom"));
                }
                Ok(())
            }
            Self::Accessibility(b) => crate::accessibility::Request::decode(b.expose())
                .map(|_| ())
                .map_err(|_| Invalid::Field("accessibility")),
        }
    }
}

impl ToApp {
    /// Checks the values of a request to add or change a further
    /// window's surface before it is sent, and before the app applies it:
    /// `z` above the main surface, a frame inside the coordinate range
    /// with a size of at least one pixel, a dim of at most 1000 per mille,
    /// and never the main surface. Other messages pass.
    pub fn check_surface(&self) -> Result<(), Invalid> {
        let frame = |r: Rect| {
            check_rect("rect", r)?;
            if r.right <= r.left || r.bottom <= r.top {
                return Err(Invalid::Field("rect"));
            }
            Ok(())
        };
        let surface = |s: u64| {
            if s == 0 || s == MAIN_SURFACE || s > u64::from(u32::MAX) {
                return Err(Invalid::Field("surface"));
            }
            Ok(())
        };
        match self {
            Self::AddSurface { z, rect, .. } => {
                if *z <= 0 {
                    return Err(Invalid::Field("z"));
                }
                frame(*rect)
            }
            Self::LayoutSurface { surface: s, rect } => {
                surface(*s)?;
                frame(*rect)
            }
            Self::DimSurface {
                surface: s,
                per_mille,
            } => {
                surface(*s)?;
                if *per_mille > 1000 {
                    return Err(Invalid::Field("per_mille"));
                }
                Ok(())
            }
            Self::RemoveSurface { surface: s } => surface(*s),
            _ => Ok(()),
        }
    }
}

// ---------------------------------------------------------------------------
// Validation.

/// Why sysd refused a message from the app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Invalid {
    /// The bytes are not a message of this protocol.
    Decode(DecodeError),
    /// A field is out of range; its name.
    Field(&'static str),
    /// The message is valid but not allowed now (see [`Session`]).
    OutOfOrder(&'static str),
}

impl fmt::Display for Invalid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Decode(e) => write!(f, "{e}"),
            Self::Field(n) => write!(f, "field `{n}` is out of range"),
            Self::OutOfOrder(what) => write!(f, "message out of order: {what}"),
        }
    }
}

impl std::error::Error for Invalid {}

/// Windows handles of 64-bit processes keep their value in 32 bits
/// (sign-extended), so 32-bit and 64-bit processes can share them.
fn fits_handle(v: u64) -> bool {
    let s = v as i64;
    s == i64::from(s as i32)
}

fn check_hwnd(name: &'static str, v: u64) -> Result<(), Invalid> {
    if v == 0 || !fits_handle(v) {
        return Err(Invalid::Field(name));
    }
    Ok(())
}

/// A kernel handle value: not 0, a multiple of 4, below 2^32 (and not a
/// pseudo-handle such as the current process, -1).
fn check_kernel_handle(name: &'static str, v: u64) -> Result<(), Invalid> {
    if v == 0 || !v.is_multiple_of(4) || v > u64::from(u32::MAX) {
        return Err(Invalid::Field(name));
    }
    Ok(())
}

fn check_coord(name: &'static str, v: i32) -> Result<(), Invalid> {
    if !(-MAX_COORD..=MAX_COORD).contains(&v) {
        return Err(Invalid::Field(name));
    }
    Ok(())
}

fn check_extent(name: &'static str, v: i32, min: i32) -> Result<(), Invalid> {
    if !(min..=MAX_EXTENT).contains(&v) {
        return Err(Invalid::Field(name));
    }
    Ok(())
}

fn check_rect(name: &'static str, r: Rect) -> Result<(), Invalid> {
    for v in [r.left, r.top, r.right, r.bottom] {
        check_coord(name, v)?;
    }
    if r.left > r.right
        || r.top > r.bottom
        || r.right - r.left > MAX_EXTENT
        || r.bottom - r.top > MAX_EXTENT
    {
        return Err(Invalid::Field(name));
    }
    Ok(())
}

fn check_dpi(name: &'static str, v: u32) -> Result<(), Invalid> {
    if !(1..=MAX_DPI).contains(&v) {
        return Err(Invalid::Field(name));
    }
    Ok(())
}

fn check_in(name: &'static str, v: i32, max: i32) -> Result<(), Invalid> {
    if !(0..=max).contains(&v) {
        return Err(Invalid::Field(name));
    }
    Ok(())
}

fn check_placement(p: &Placement) -> Result<(), Invalid> {
    check_coord("left", p.left)?;
    check_coord("top", p.top)?;
    check_extent("width_dip", p.width_dip, 1)?;
    check_extent("height_dip", p.height_dip, 1)
}

/// Text of at most `max` bytes, without NUL or other C0 controls except
/// tab and line breaks; empty only when `empty_ok`.
fn check_text(name: &'static str, t: &str, max: usize, empty_ok: bool) -> Result<(), Invalid> {
    if t.len() > max || (t.is_empty() && !empty_ok) {
        return Err(Invalid::Field(name));
    }
    if t.chars()
        .any(|c| (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r'))
    {
        return Err(Invalid::Field(name));
    }
    Ok(())
}

fn check_config(c: &AndroidConfig) -> Result<(), Invalid> {
    if !(c.font_scale.is_finite() && c.font_scale > 0.0 && c.font_scale <= 10.0) {
        return Err(Invalid::Field("font_scale"));
    }
    check_dpi("density_dpi", c.density_dpi)?;
    check_extent("screen_width_dp", c.screen_width_dp, 0)?;
    check_extent("screen_height_dp", c.screen_height_dp, 0)?;
    check_extent("smallest_screen_width_dp", c.smallest_screen_width_dp, 0)?;
    if c.smallest_screen_width_dp > c.screen_width_dp.max(c.screen_height_dp) {
        return Err(Invalid::Field("smallest_screen_width_dp"));
    }
    // `Configuration.ORIENTATION_*`: undefined, portrait, landscape.
    check_in("orientation", c.orientation, 2)?;
    // `SCREENLAYOUT_*`: size, long, layout direction and round bits.
    if c.screen_layout & !0x3FF != 0 {
        return Err(Invalid::Field("screen_layout"));
    }
    // `UI_MODE_TYPE_*` (low four bits) and `UI_MODE_NIGHT_*` (two bits).
    if c.ui_mode & !0x3F != 0 {
        return Err(Invalid::Field("ui_mode"));
    }
    check_in("touchscreen", c.touchscreen, 3)?;
    check_in("keyboard", c.keyboard, 3)?;
    check_in("keyboard_hidden", c.keyboard_hidden, 3)?;
    check_in("hard_keyboard_hidden", c.hard_keyboard_hidden, 2)?;
    check_in("navigation", c.navigation, 4)?;
    check_in("navigation_hidden", c.navigation_hidden, 2)?;
    check_rect("bounds", c.bounds)?;
    check_rect("app_bounds", c.app_bounds)?;
    check_rect("max_bounds", c.max_bounds)?;
    // `WindowConfiguration.WINDOWING_MODE_*`: undefined to multi-window.
    check_in("windowing_mode", c.windowing_mode, 6)
}

/// The order of one window's messages, as sysd sees them. sysd records
/// each request it sends ([`Session::sent`]) and passes each message from
/// the app through [`Session::accept`], which refuses what the app may
/// not send now.
#[derive(Clone, Debug, Default)]
pub struct Session {
    created: bool,
    destroyed: bool,
    drives: Vec<u32>,
    idles: Vec<u32>,
    captures: Vec<u32>,
    inputs: Vec<u32>,
    child_inputs: Vec<u32>,
    surface_requests: Vec<u32>,
    /// The further windows' surfaces the app added and sysd did not
    /// remove.
    surfaces: Vec<u64>,
    drag_starts: Vec<u32>,
    /// A drag was asked for, and neither refused nor let go since.
    dragging: bool,
    commits: u32,
}

/// The most requests of one kind sysd keeps waiting on one window.
pub const MAX_PENDING: usize = 64;
/// The most IME commits the app may have waiting for
/// [`ToApp::ImeCommitted`].
pub const MAX_PENDING_COMMITS: u32 = 256;

impl Session {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the app reported its window.
    pub fn created(&self) -> bool {
        self.created
    }

    /// Whether `surface` is a further window's surface the app added on
    /// this window and sysd did not remove.
    pub fn has_surface(&self, surface: u64) -> bool {
        self.surfaces.contains(&surface)
    }

    /// Records a message sysd sends. Returns false when too many requests
    /// of its kind wait for an answer; sysd then does not send it.
    pub fn sent(&mut self, m: &ToApp) -> bool {
        let (list, id) = match m {
            ToApp::Drive { id, .. } => (&mut self.drives, *id),
            ToApp::InputIdle { id } => (&mut self.idles, *id),
            ToApp::CaptureMinimized { id } => (&mut self.captures, *id),
            ToApp::InputChannel { id } => (&mut self.inputs, *id),
            ToApp::ChildInput { id } => (&mut self.child_inputs, *id),
            ToApp::AddSurface { id, .. } => {
                // Each request may add one surface: no more are asked for
                // than the window may have.
                if self.surfaces.len() + self.surface_requests.len() >= MAX_SURFACES {
                    return false;
                }
                (&mut self.surface_requests, *id)
            }
            ToApp::RemoveSurface { surface } => {
                self.surfaces.retain(|s| s != surface);
                return true;
            }
            ToApp::ImeCommitted { .. } => {
                self.commits = self.commits.saturating_sub(1);
                return true;
            }
            ToApp::StartDrag { id, .. } => {
                // The app may report the drag before it answers.
                self.dragging = true;
                (&mut self.drag_starts, *id)
            }
            _ => return true,
        };
        if list.len() >= MAX_PENDING {
            return false;
        }
        list.push(id);
        true
    }

    /// Checks a message from the app, already validated, against the
    /// window's state, and updates the state.
    pub fn accept(&mut self, m: &FromApp) -> Result<(), Invalid> {
        if self.destroyed {
            return Err(Invalid::OutOfOrder("message after Destroyed"));
        }
        match m {
            FromApp::Created { .. } => {
                if self.created {
                    return Err(Invalid::OutOfOrder("second Created"));
                }
                self.created = true;
                return Ok(());
            }
            _ if !self.created => return Err(Invalid::OutOfOrder("message before Created")),
            FromApp::Destroyed => self.destroyed = true,
            FromApp::Driven { id, .. } => take(&mut self.drives, *id, "Driven")?,
            FromApp::Idle { id, .. } => take(&mut self.idles, *id, "Idle")?,
            FromApp::Captured { id, .. } => take(&mut self.captures, *id, "Captured")?,
            FromApp::InputChannel { id, .. } => take(&mut self.inputs, *id, "InputChannel")?,
            FromApp::ChildInput { id, .. } => take(&mut self.child_inputs, *id, "ChildInput")?,
            FromApp::SurfaceAdded { id, surface } => {
                take(&mut self.surface_requests, *id, "SurfaceAdded")?;
                if let Some(s) = surface {
                    if self.surfaces.contains(s) {
                        return Err(Invalid::OutOfOrder("a surface id the window already has"));
                    }
                    self.surfaces.push(*s);
                }
            }
            FromApp::DragStarted { id, at } => {
                take(&mut self.drag_starts, *id, "DragStarted")?;
                self.dragging &= at.is_some();
            }
            FromApp::Drag(d) => {
                if !self.dragging {
                    return Err(Invalid::OutOfOrder("a drag that was not started"));
                }
                self.dragging = !matches!(d, DragMotion::Drop { .. } | DragMotion::Cancel);
            }
            FromApp::ImeCommit { .. } => {
                if self.commits >= MAX_PENDING_COMMITS {
                    return Err(Invalid::OutOfOrder("too many IME commits waiting"));
                }
                self.commits += 1;
            }
            _ => {}
        }
        Ok(())
    }
}

fn take(list: &mut Vec<u32>, id: u32, what: &'static str) -> Result<(), Invalid> {
    match list.iter().position(|x| *x == id) {
        Some(i) => {
            list.remove(i);
            Ok(())
        }
        None => Err(Invalid::OutOfOrder(what)),
    }
}

// ---------------------------------------------------------------------------
// Transport helpers.

/// Sends one message.
pub fn send<W2: Write>(w: &mut W2, payload: &[u8]) -> io::Result<()> {
    write_frame(w, payload)
}

/// Receives one [`ToApp`] message; `Ok(None)` at the end of the stream.
pub fn recv_to_app<R2: Read>(r: &mut R2) -> io::Result<Option<ToApp>> {
    match read_frame(r)? {
        None => Ok(None),
        Some(p) => ToApp::decode(&p)
            .map(Some)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e)),
    }
}

/// Receives one [`FromApp`] message and validates it; `Ok(None)` at the
/// end of the stream.
pub fn recv_from_app<R2: Read>(r: &mut R2) -> io::Result<Option<FromApp>> {
    match read_frame(r)? {
        None => Ok(None),
        Some(p) => FromApp::decode_untrusted(&p)
            .map(Some)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e)),
    }
}
