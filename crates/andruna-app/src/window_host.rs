//! The app's own task window (ADR 0172): with sysd's `window_owner`
//! setting at `app`, the app process runs andruna-compositor's
//! [`Compositor`] for its task window instead of sysd.
//!
//! sysd still decides what the window shows: it resolves the title in the
//! UI language, the size preset or remembered placement, the title bar
//! color (ADR 0166), the splash and the icon, and sends them as
//! [`ToApp::Spec`] on the window channel (`andruna_ipc::window`); the
//! container cannot read the package's icon file, so the icon comes as the
//! `.ico` file's bytes. [`WindowHost::open`] opens the window from it in
//! this process: the same window as sysd's (title bar and caption buttons,
//! Mica, the bottom bar, the size presets, the letterbox of a fixed-size
//! activity), owned by this process and so inside the package's
//! AppContainer.
//!
//! The channel between the compositor and the guest's producer is a pair
//! of rings in this process: the guest's surfaces and child surfaces (ADR
//! 0120) are created on the compositor thread here and handed over as
//! handles of this process; nothing is duplicated into or out of another
//! process. The main surface is added at once over the content and
//! follows the window's configuration.
//!
//! What the window reports goes to a [`WindowEvents`] as
//! [`FromApp`] messages ([`FromApp::Created`] first); sysd's other
//! messages are applied with [`WindowHost::apply`]. [`serve`] runs both
//! over a pair of byte streams (the host's pipes to sysd).

use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use andruna_compositor::app_drag::DragMotion;
use andruna_compositor::channel::{DEFAULT_CAPACITY, InputChannel, InputPublisher};
use andruna_compositor::chrome::{ChromeText, LocationUse};
use andruna_compositor::compositor::{
    Compositor, DragSpec, Event, SharedDevice, Splash, SplashColors, StartingWindow, SurfaceId,
    WindowId, WindowSpec,
};
use andruna_compositor::config::{
    ActivitySpec, Configuration, HeldSize, Hold, Placement, RequestedOrientation, SizePreset,
    WindowConfiguration, WindowLayout,
};
use andruna_compositor::drive::{Contact, Point, Space, Step};
use andruna_compositor::geom::{Rect, Size};
use andruna_compositor::input::pointer::SwipeBack;
use andruna_compositor::input::{ImeEvent, InputEvent};
use andruna_compositor::producer::Connection;
use andruna_compositor::sys::gfx::Image;
use andruna_compositor::sys::shm::Section;
use andruna_compositor::sys::uia_app;
use andruna_ipc::account::Secret;
use andruna_ipc::window::{self as w, FromApp, ToApp};

/// Who owns an app's task window (sysd's `window_owner` setting).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WindowOwner {
    /// sysd's compositor (ADR 0055): the fallback.
    Sysd,
    /// The app process (ADR 0172): the default.
    #[default]
    App,
}

impl WindowOwner {
    /// The setting's value: `sysd` or `app`.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "sysd" => Some(Self::Sysd),
            "app" => Some(Self::App),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Sysd => "sysd",
            Self::App => "app",
        }
    }
}

// ---------------------------------------------------------------------------
// The protocol's types to the compositor's and back.

fn size_preset(p: w::SizePreset) -> SizePreset {
    match p {
        w::SizePreset::PhonePortrait => SizePreset::PhonePortrait,
        w::SizePreset::PhoneLandscape => SizePreset::PhoneLandscape,
        w::SizePreset::TabletPortrait => SizePreset::TabletPortrait,
        w::SizePreset::TabletLandscape => SizePreset::TabletLandscape,
        w::SizePreset::Large => SizePreset::Large,
    }
}

fn activity(a: &w::ActivitySpec) -> ActivitySpec {
    ActivitySpec {
        resizeable: a.resizeable,
        min_width_dp: a.min_width_dp,
        min_height_dp: a.min_height_dp,
        orientation: match a.orientation {
            w::Orientation::Unspecified => RequestedOrientation::Unspecified,
            w::Orientation::Portrait => RequestedOrientation::Portrait,
            w::Orientation::Landscape => RequestedOrientation::Landscape,
        },
        min_aspect_ratio: a.min_aspect_ratio,
        max_aspect_ratio: a.max_aspect_ratio,
        target_sdk: a.target_sdk,
        hold: a.hold.map(|h| Hold {
            id: h.id,
            size: h.size.map(|s| HeldSize {
                size: Size::new(s.width, s.height),
                density_dpi: s.density_dpi,
            }),
        }),
    }
}

fn splash_colors(c: w::SplashColors) -> SplashColors {
    SplashColors {
        background: c.background,
        icon_background: c.icon_background,
    }
}

/// The compositor's window spec for sysd's [`w::Spec`].
pub fn window_spec(s: &w::Spec) -> WindowSpec {
    let icon: Option<Arc<[u8]>> = (!s.icon.is_empty()).then(|| Arc::from(&s.icon[..]));
    WindowSpec {
        title: s.title.clone(),
        activity: activity(&s.activity),
        caption_color: shown_color(s.settings, s.caption_color),
        splash: s.splash.map(|sp| {
            Splash::from_ico(
                icon.as_deref(),
                splash_colors(sp.light),
                splash_colors(sp.dark),
            )
        }),
        client_size: s.client_size.map(|(w, h)| Size::new(w, h)),
        size_preset: size_preset(s.size_preset),
        placement: s.placement.map(|p| Placement {
            left: p.left,
            top: p.top,
            width_dip: p.width_dip,
            height_dip: p.height_dip,
        }),
        no_activate: s.no_activate,
        app_user_model_id: (!s.app_user_model_id.is_empty()).then(|| s.app_user_model_id.clone()),
        icon: None,
        icon_bytes: icon,
        starting_window: s.starting_window.map(|sw| StartingWindow {
            hwnd: sw.hwnd as isize,
            pid: sw.pid,
        }),
        bottom_bar: s.bottom_bar,
        chrome_text: ChromeText {
            back: s.chrome_text.back.clone(),
            back_tip: s.chrome_text.back_tip.clone(),
            location: s.chrome_text.location.clone(),
            location_tip: s.chrome_text.location_tip.clone(),
            report: s.chrome_text.report.clone(),
            report_tip: s.chrome_text.report_tip.clone(),
            fit: s.chrome_text.fit.clone(),
            fit_tip: s.chrome_text.fit_tip.clone(),
            rtl: s.chrome_text.rtl,
        },
        // Comes with `ToApp::Joystick` after the spec (ADR 0228).
        joystick: None,
        swipe_back: swipe_back(s.settings.swipe_back),
    }
}

/// Which way the touchpad's swipe goes back (ADR 0290).
fn swipe_back(s: w::SwipeBack) -> SwipeBack {
    match s {
        w::SwipeBack::Off => SwipeBack::Off,
        w::SwipeBack::Left => SwipeBack::Left,
        w::SwipeBack::Right => SwipeBack::Right,
    }
}

/// The compositor's joystick settings from sysd's (ADR 0228).
pub fn joystick(j: &w::Joystick) -> andruna_compositor::input::joystick::JoystickConfig {
    andruna_compositor::input::joystick::JoystickConfig {
        anchor: (j.anchor_x, j.anchor_y),
        radius: j.radius,
        wasd: j.wasd,
        menu_text: j.menu_text.clone(),
    }
}

/// The title bar color shown: the app's, unless the manager's setting
/// asks for the Windows style (ADR 0166).
fn shown_color(settings: w::Settings, app: Option<u32>) -> Option<u32> {
    app.filter(|_| settings.app_title_bar)
}

fn rect(r: Rect) -> w::Rect {
    w::Rect::new(r.left, r.top, r.right, r.bottom)
}

/// The protocol's form of a layout.
pub fn wire_layout(l: &WindowLayout) -> w::Layout {
    let c: &Configuration = &l.config;
    let wc: &WindowConfiguration = &c.window;
    w::Layout {
        config: w::AndroidConfig {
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
            bounds: rect(wc.bounds),
            app_bounds: rect(wc.app_bounds),
            max_bounds: rect(wc.max_bounds),
            windowing_mode: wc.windowing_mode,
        },
        content: rect(l.content),
        scale: l.scale,
        letterboxed: l.letterboxed,
    }
}

fn point(p: w::Point) -> Point {
    Point {
        x: p.x,
        y: p.y,
        space: match p.space {
            w::Space::Client => Space::Client,
            w::Space::App => Space::App,
            w::Space::Dp => Space::Dp,
        },
    }
}

fn step(s: w::Step) -> Step {
    match s {
        w::Step::Touch(cs) => Step::Touch(
            cs.into_iter()
                .map(|c| Contact {
                    id: c.id,
                    at: point(c.at),
                    down: c.down,
                })
                .collect(),
        ),
        w::Step::Mouse {
            at,
            buttons,
            in_range,
        } => Step::Mouse {
            at: point(at),
            buttons,
            in_range,
        },
        w::Step::Scroll {
            at,
            vertical,
            horizontal,
        } => Step::Scroll {
            at: point(at),
            vertical,
            horizontal,
        },
        w::Step::Key { code, down } => Step::Key { code, down },
        w::Step::Text(t) => Step::Text(t),
        w::Step::Focus(f) => Step::Focus(f),
    }
}

fn location_use(u: w::LocationUse) -> LocationUse {
    match u {
        w::LocationUse::Position { hold_ms } => LocationUse::Position {
            hold: Duration::from_millis(u64::from(hold_ms)),
        },
        w::LocationUse::Status => LocationUse::Status,
        w::LocationUse::Stopped => LocationUse::Stopped,
    }
}

fn ime_event(e: ImeEvent) -> w::ImeEvent {
    match e {
        ImeEvent::Composing {
            text,
            cursor,
            target,
        } => w::ImeEvent::Composing {
            text,
            cursor,
            target,
        },
        ImeEvent::Commit { text } => w::ImeEvent::Commit { text },
        ImeEvent::FinishComposing => w::ImeEvent::FinishComposing,
    }
}

fn drag_motion(m: DragMotion) -> w::DragMotion {
    match m {
        DragMotion::Move { x, y } => w::DragMotion::Move { x, y },
        DragMotion::Leave => w::DragMotion::Leave,
        DragMotion::Drop { x, y } => w::DragMotion::Drop { x, y },
        DragMotion::Cancel => w::DragMotion::Cancel,
    }
}

// ---------------------------------------------------------------------------
// The window.

/// Where the window's reports go (the window channel to sysd).
pub trait WindowEvents: Send + 'static {
    fn report(&self, m: FromApp);
}

impl<F: Fn(FromApp) + Send + 'static> WindowEvents for F {
    fn report(&self, m: FromApp) {
        self(m)
    }
}

/// The title bar color sysd asked for and its setting.
#[derive(Clone, Copy, Debug)]
struct Caption {
    app: Option<u32>,
    settings: w::Settings,
}

/// The app's task window, on a compositor thread of this process.
pub struct WindowHost {
    compositor: Option<Arc<Compositor>>,
    window: WindowId,
    hwnd: isize,
    main: SurfaceId,
    caption: Mutex<Caption>,
    /// The window waits hidden to replace its starting window (ADR 0165,
    /// task T7) until the compositor reports it shown.
    replacing: Arc<AtomicBool>,
    events: Option<std::thread::JoinHandle<()>>,
    /// The further windows' surfaces sysd added on the window channel
    /// (`crate::window_surface`).
    surfaces: Mutex<Vec<SurfaceId>>,
    /// The window among those whose displays the vsyncs follow
    /// (`crate::display`).
    display: u64,
}

/// The main surface's id. sysd names it to the window service without
/// asking the app (its `APP_MAIN_SURFACE`), and the guest's `AndrunaView`
/// takes the surface of that id from the window channel; it is the first
/// surface of the window's compositor.
pub const MAIN_SURFACE: SurfaceId = SurfaceId(1);

/// The main surface's rectangle: the app's bounds in the window.
fn content_rect(l: &WindowLayout) -> Rect {
    let b = l.config.window.app_bounds;
    Rect::new(0, 0, b.width().max(1), b.height().max(1))
}

impl WindowHost {
    /// Opens the window from sysd's spec, with its window channel and the
    /// main surface. The channel's app end is returned for the guest
    /// ([`crate::attach_guest_window`]); `events` gets the window's
    /// reports, [`FromApp::Created`] first.
    pub fn open(spec: &w::Spec, events: impl WindowEvents) -> io::Result<(WindowHost, Connection)> {
        // Input posted or sent to the window by another process is
        // dropped (task T10 of the app-owned window plan).
        andruna_compositor::sys::input_guard::set_enabled(true);
        // The compositor draws with the process's device, the one ANGLE
        // draws the app with: one device per app process (ADR 0172).
        let device = andruna_gles::device::get().map(|(d, warp)| SharedDevice::new(d, warp));
        let (compositor, rx) = Compositor::start_on(device)?;
        let compositor = Arc::new(compositor);
        let window = compositor.create_window(window_spec(spec))?;
        let opened = (|| {
            let hwnd = compositor
                .native_window(window)?
                .ok_or_else(|| io::Error::other("the window has no handle"))?;
            let (comp_end, app_end) = InputChannel::pair(DEFAULT_CAPACITY)
                .map_err(|e| io::Error::other(e.to_string()))?;
            compositor.attach_input(window, InputPublisher::new(comp_end))?;
            let connection =
                Connection::from_channel(app_end).map_err(|e| io::Error::other(e.to_string()))?;
            let layout = compositor
                .layout(window)?
                .ok_or_else(|| io::Error::other("the window has no layout"))?;
            let main = compositor.add_own_surface(window, 0, content_rect(&layout), false)?;
            if main != MAIN_SURFACE {
                return Err(io::Error::other(format!(
                    "the main surface is {}, not the {} the window service names",
                    main.0, MAIN_SURFACE.0
                )));
            }
            // The app's WebViews are created as child windows of this
            // window, never adopted (task T9): they are clipped by the
            // surfaces above the main one all the same.
            compositor.clip_child_windows(window)?;
            Ok((hwnd, connection, main))
        })();
        let (hwnd, connection, main) = match opened {
            Ok(v) => v,
            Err(e) => {
                let _ = compositor.close(window);
                return Err(e);
            }
        };
        events.report(FromApp::Created { hwnd: hwnd as u64 });
        let replacing = Arc::new(AtomicBool::new(spec.starting_window.is_some()));
        let weak = Arc::downgrade(&compositor);
        let r = replacing.clone();
        let display = crate::display::new_window();
        let thread = std::thread::Builder::new()
            .name("window-events".into())
            .spawn(move || forward(rx, weak, window, main, r, display, events))?;
        Ok((
            WindowHost {
                compositor: Some(compositor),
                window,
                hwnd,
                main,
                caption: Mutex::new(Caption {
                    app: spec.caption_color,
                    settings: spec.settings,
                }),
                replacing,
                events: Some(thread),
                surfaces: Mutex::new(Vec::new()),
                display,
            },
            connection,
        ))
    }

    fn c(&self) -> &Compositor {
        // Only `drop` takes it.
        self.compositor.as_deref().expect("the compositor runs")
    }

    /// The window's handle.
    pub fn hwnd(&self) -> isize {
        self.hwnd
    }

    /// The compositor's id of the window.
    pub fn window(&self) -> WindowId {
        self.window
    }

    /// The main surface (the app's content).
    pub fn main_surface(&self) -> SurfaceId {
        self.main
    }

    /// The compositor, for what the window's other parts need (input
    /// channels, child windows).
    pub fn compositor(&self) -> &Compositor {
        self.c()
    }

    /// The further windows' surfaces added on the window channel.
    pub(crate) fn surfaces(&self) -> std::sync::MutexGuard<'_, Vec<SurfaceId>> {
        self.surfaces.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set_caption(&self, f: impl FnOnce(&mut Caption)) -> io::Result<()> {
        let c = {
            let mut g = self.caption.lock().unwrap_or_else(|e| e.into_inner());
            f(&mut g);
            *g
        };
        self.c()
            .set_caption_color(self.window, shown_color(c.settings, c.app))
    }

    /// Applies one of sysd's messages; the answer to send back, for the
    /// requests that have one. A second [`ToApp::Spec`] is ignored (one
    /// window per channel).
    pub fn apply(&self, m: ToApp) -> io::Result<Option<FromApp>> {
        let c = self.c();
        let w = self.window;
        match m {
            ToApp::Spec(_) => {}
            // The resumed activity as its manifest declares it: the window
            // is laid out again (size compatibility, the letterbox).
            ToApp::Activity(a) => c.set_activity(w, activity(&a))?,
            ToApp::SetTitle(t) => c.set_title(w, &t)?,
            ToApp::SetIcon(ico) => c.set_icon(w, &ico)?,
            ToApp::SetCaptionColor(rgb) => self.set_caption(|g| g.app = rgb)?,
            ToApp::Settings(s) => {
                self.set_caption(|g| g.settings = s)?;
                c.set_swipe_back(w, swipe_back(s.swipe_back))?;
            }
            ToApp::LocationUsed(u) => c.location_used(w, location_use(u))?,
            ToApp::Joystick(j) => c.set_joystick(w, j.as_ref().map(joystick))?,
            ToApp::Focus => {
                // sysd allowed this process the foreground; Windows may
                // still refuse, which only flashes the taskbar button. A
                // window still hidden behind its starting window is not
                // activated: it shows active when it replaces it, and sysd
                // brought the starting window forward.
                if !self.replacing.load(Ordering::SeqCst) {
                    c.focus(w)?;
                }
            }
            ToApp::PassForeground { pid } => {
                andruna_compositor::sys::shell::allow_foreground(pid);
            }
            ToApp::Drive { id, step: s } => {
                let error = c.drive(w, step(s)).err().map(|e| e.to_string());
                return Ok(Some(FromApp::Driven { id, error }));
            }
            ToApp::InputIdle { id } => {
                let idle = c.input_idle(w)?;
                return Ok(Some(FromApp::Idle { id, idle }));
            }
            ToApp::CaptureMinimized { id } => {
                // The compositor shows a minimized window's content for a
                // moment in its cloaked capture host (ADR 0164).
                let capture = match c.screenshot(w).and_then(|img| give_picture(&img)) {
                    Ok(cap) => Some(cap),
                    Err(e) => {
                        eprintln!("andruna-app: no picture of the minimized window: {e}");
                        None
                    }
                };
                return Ok(Some(FromApp::Captured { id, capture }));
            }
            ToApp::Close => {
                // The app's WebViews may outlive the window.
                crate::task_windows::withdraw_webviews(self.hwnd);
                c.close(w)?
            }
            ToApp::ImeCommitted { id } => c.ime_committed(id)?,
            ToApp::EditorReady => c.editor_ready(w)?,
            ToApp::TouchMode { on } => c.set_touch_mode(w, on)?,
            // What the app's views are, for UI Automation (ADR 0269).
            ToApp::Accessibility(b) => {
                match andruna_ipc::accessibility::Update::decode(b.expose()) {
                    Ok(u) => uia_app::update(self.hwnd, u),
                    Err(e) => eprintln!("andruna-app: accessibility update dropped: {e}"),
                }
            }
            // What the app drags itself (ADR 0274).
            ToApp::StartDrag {
                id,
                device,
                pointer,
                shadow,
                hot,
                per_mille,
            } => {
                let at = c.start_drag(
                    w,
                    DragSpec {
                        device,
                        pointer,
                        shadow: (shadow != 0).then_some(SurfaceId(shadow)),
                        hot,
                        opacity: f32::from(per_mille) / 1000.0,
                    },
                )?;
                return Ok(Some(FromApp::DragStarted { id, at }));
            }
            ToApp::EndDrag => c.end_drag(w)?,
            // Windows' touch keyboard (ADR 0271).
            ToApp::Keyboard { asked, show } => c.show_touch_keyboard(w, asked, show)?,
            // The window's InputChannels, created here (task T5,
            // `crate::window_input`).
            ToApp::InputChannel { .. }
            | ToApp::FocusInputChannel { .. }
            | ToApp::ChildInput { .. }
            | ToApp::BindChildInput { .. }
            | ToApp::RemoveChildInput { .. }
            | ToApp::UnplaceChildInput { .. } => return self.apply_input(m),
            // The surfaces of the app's further windows (dialogs, popups),
            // added by this process's compositor (`crate::window_surface`).
            ToApp::AddSurface { .. }
            | ToApp::LayoutSurface { .. }
            | ToApp::DimSurface { .. }
            | ToApp::RemoveSurface { .. } => return self.apply_surface(m),
        }
        Ok(None)
    }
}

impl Drop for WindowHost {
    fn drop(&mut self) {
        // sysd may be gone without a Close.
        crate::task_windows::withdraw_webviews(self.hwnd);
        // The last strong reference: the compositor thread ends, its
        // windows with it, and the event thread sees its channel close.
        drop(self.compositor.take());
        if let Some(t) = self.events.take() {
            let _ = t.join();
        }
        // After the last event of the window, which may name its display.
        crate::display::window_gone(self.display);
    }
}

/// A picture for sysd: a new section of this process with the image's
/// BGRA pixels, top row first, and its handle given up. sysd takes the
/// handle with `DUPLICATE_CLOSE_SOURCE`, so this process keeps no copy
/// (ADR 0172).
pub fn give_picture(img: &Image) -> io::Result<w::Capture> {
    let extent = 1..=w::MAX_EXTENT as u32;
    if !extent.contains(&img.width) || !extent.contains(&img.height) {
        return Err(io::Error::other(format!(
            "a picture of {}x{} pixels",
            img.width, img.height
        )));
    }
    let len = img.width as usize * img.height as usize * 4;
    if img.bgra.len() != len {
        return Err(io::Error::other("the picture's pixels do not fit its size"));
    }
    let section = Section::create(len)?;
    for (d, b) in section.bytes().iter().zip(&img.bgra) {
        d.store(*b, Ordering::Relaxed);
    }
    // A second handle of the section, which nothing here owns; the view
    // and the first handle go with `section`.
    let value = section.handle().duplicate_into(None)?;
    Ok(w::Capture {
        section: value as u64,
        width: img.width,
        height: img.height,
    })
}

/// What of a compositor event goes to sysd. `display` is the window's
/// display as last reported.
fn report_of(e: Event, display: &mut w::Display, first_frame: &mut bool) -> Option<FromApp> {
    Some(match e {
        Event::Configuration {
            layout, changes, ..
        } => FromApp::Configuration {
            layout: wire_layout(&layout),
            changes,
            display: *display,
        },
        Event::Display {
            dpi,
            size,
            refresh_period_ns,
            ..
        } => {
            *display = w::Display {
                dpi,
                width: size.width,
                height: size.height,
                refresh_period_ns,
            };
            return None;
        }
        Event::Placement { placement: p, .. } => FromApp::Placement(w::Placement {
            left: p.left,
            top: p.top,
            width_dip: p.width_dip,
            height_dip: p.height_dip,
        }),
        Event::CloseRequested { .. } => FromApp::CloseRequested,
        Event::LocationIndicator { .. } => FromApp::LocationIndicator,
        Event::ReportProblem { .. } => FromApp::ReportProblem,
        Event::JoystickAnchor { x, y, .. } => FromApp::JoystickAnchor { x, y },
        Event::Drag { motion, .. } => FromApp::Drag(drag_motion(motion)),
        Event::TouchKeyboard { asked, cover, .. } => FromApp::Keyboard {
            asked,
            visible: cover.visible,
            bottom: cover.bottom,
        },
        Event::Shown { .. } => FromApp::Shown,
        Event::Destroyed { .. } => FromApp::Destroyed,
        Event::SurfacePresented { at_ns, .. } if !*first_frame => {
            *first_frame = true;
            FromApp::FirstFrame { at_ns }
        }
        Event::ImeCommit { id, text, .. } => FromApp::ImeCommit { id, text },
        Event::Input {
            event: InputEvent::Ime(e),
            ..
        } => FromApp::ImeEvent(ime_event(e)),
        Event::KeyboardLayout { layout, .. } => FromApp::KeyboardLayout { hkl: layout as u64 },
        _ => return None,
    })
}

/// The event thread: keeps the main surface at the window's content size
/// and reports what sysd needs.
fn forward(
    rx: Receiver<Event>,
    compositor: Weak<Compositor>,
    window: WindowId,
    main: SurfaceId,
    replacing: Arc<AtomicBool>,
    followed: u64,
    events: impl WindowEvents,
) {
    let mut display = w::Display::default();
    let mut first_frame = false;
    while let Ok(e) = rx.recv() {
        if matches!(e, Event::Shown { window: win } if win == window) {
            replacing.store(false, Ordering::SeqCst);
        }
        if let Event::Configuration {
            window: win,
            layout,
            changes,
        } = &e
            && *win == window
            && *changes != 0
            && let Some(c) = compositor.upgrade()
        {
            let r = content_rect(layout);
            let _ = c.resize_surface(window, main, r.width() as u32, r.height() as u32);
        }
        // The guest's Choreographers run at the window's display's rate.
        if let Event::Display {
            target,
            refresh_period_ns,
            ..
        } = &e
        {
            crate::display::follow_window(followed, *target, *refresh_period_ns);
        }
        let Some(m) = report_of(e, &mut display, &mut first_frame) else {
            continue;
        };
        // sysd refuses anything out of range and ends the channel; what
        // would be refused is dropped here instead.
        match m.validate() {
            Ok(()) => events.report(m),
            Err(err) => eprintln!(
                "andruna-app: window report dropped ({err}): {}",
                andruna_ipc::variant(&m)
            ),
        }
    }
}

/// Runs the window channel: waits for sysd's [`ToApp::Spec`], opens the
/// window, hands the guest's end of its surface channel and the window's
/// handle (the parent of the app's WebViews) to `opened`, then applies
/// sysd's messages and sends the window's reports until sysd closes the
/// channel (the window closes with it).
pub fn serve<R: Read, W: Write + Send + 'static>(
    mut from_sysd: R,
    to_sysd: W,
    opened: impl FnOnce(Connection, isize),
) -> io::Result<()> {
    let spec = match w::recv_to_app(&mut from_sysd)? {
        Some(ToApp::Spec(s)) => s,
        Some(m) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("the window channel did not start with the spec: {m:?}"),
            ));
        }
        None => return Ok(()),
    };
    let out = Arc::new(Mutex::new(to_sysd));
    let send = {
        let out = out.clone();
        move |m: FromApp| {
            let mut g = out.lock().unwrap_or_else(|e| e.into_inner());
            let _ = w::send(&mut *g, &m.encode());
        }
    };
    let (host, connection) = WindowHost::open(&spec, send.clone())?;
    let ask = send.clone();
    uia_app::attach(host.hwnd(), move |r| {
        ask(FromApp::Accessibility(Secret::new(r.encode())));
    });
    opened(connection, host.hwnd());
    while let Some(m) = w::recv_to_app(&mut from_sysd)? {
        match host.apply(m) {
            Ok(Some(reply)) => send(reply),
            Ok(None) => {}
            Err(e) => eprintln!("andruna-app: window message failed: {e}"),
        }
    }
    drop(host);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> w::Spec {
        w::Spec {
            title: "Notes".into(),
            activity: w::ActivitySpec {
                resizeable: false,
                min_width_dp: Some(300),
                min_height_dp: None,
                orientation: w::Orientation::Landscape,
                min_aspect_ratio: None,
                max_aspect_ratio: Some(2.0),
                target_sdk: 34,
                hold: None,
            },
            caption_color: Some(0x33_66CC),
            splash: Some(w::Splash {
                light: w::SplashColors {
                    background: Some(0x11_2233),
                    icon_background: None,
                },
                dark: w::SplashColors::default(),
            }),
            client_size: None,
            size_preset: w::SizePreset::TabletLandscape,
            placement: Some(w::Placement {
                left: 10,
                top: 20,
                width_dip: 400,
                height_dip: 700,
            }),
            no_activate: true,
            app_user_model_id: "Andruna.App.com.example.notes".into(),
            icon: b"not an icon".to_vec(),
            starting_window: Some(w::StartingWindow {
                hwnd: 0x1234,
                pid: 7,
            }),
            bottom_bar: true,
            chrome_text: w::ChromeText {
                back: "Back".into(),
                rtl: true,
                ..Default::default()
            },
            settings: w::Settings {
                app_title_bar: true,
                swipe_back: w::SwipeBack::Left,
            },
        }
    }

    #[test]
    fn the_owner_setting_defaults_to_the_app() {
        assert_eq!(WindowOwner::default(), WindowOwner::App);
        assert_eq!(WindowOwner::parse("app"), Some(WindowOwner::App));
        assert_eq!(WindowOwner::parse(" sysd "), Some(WindowOwner::Sysd));
        assert_eq!(WindowOwner::parse("launcher"), None);
        for o in [WindowOwner::App, WindowOwner::Sysd] {
            assert_eq!(WindowOwner::parse(o.name()), Some(o));
        }
    }

    #[test]
    fn sysds_spec_becomes_the_compositors_window_spec() {
        let s = spec();
        let ws = window_spec(&s);
        assert_eq!(ws.title, "Notes");
        assert!(!ws.activity.resizeable);
        assert_eq!(ws.activity.orientation, RequestedOrientation::Landscape);
        assert_eq!(ws.activity.min_width_dp, Some(300));
        assert_eq!(ws.caption_color, Some(0x33_66CC));
        assert_eq!(ws.size_preset, SizePreset::TabletLandscape);
        assert_eq!(
            ws.placement.map(|p| (p.left, p.height_dip)),
            Some((10, 700))
        );
        assert_eq!(
            ws.app_user_model_id.as_deref(),
            Some("Andruna.App.com.example.notes")
        );
        // The icon is bytes; no file of the package is named.
        assert_eq!(ws.icon, None);
        assert_eq!(ws.icon_bytes.as_deref(), Some(&b"not an icon"[..]));
        assert_eq!(
            ws.starting_window,
            Some(StartingWindow {
                hwnd: 0x1234,
                pid: 7
            })
        );
        assert!(ws.no_activate && ws.bottom_bar && ws.chrome_text.rtl);
        let splash = ws.splash.unwrap();
        // Bytes that are not an icon give a splash without one.
        assert_eq!(splash.icon, None);
        assert_eq!(splash.colors(false).0, 0x11_2233);
    }

    #[test]
    fn empty_fields_are_absent_and_the_setting_hides_the_app_color() {
        let s = w::Spec {
            icon: Vec::new(),
            app_user_model_id: String::new(),
            splash: None,
            client_size: Some((640, 480)),
            settings: w::Settings {
                app_title_bar: false,
                swipe_back: w::SwipeBack::Off,
            },
            ..spec()
        };
        let ws = window_spec(&s);
        assert_eq!(ws.icon_bytes, None);
        assert_eq!(ws.swipe_back, SwipeBack::Off);
        assert_eq!(window_spec(&spec()).swipe_back, SwipeBack::Left);
        assert_eq!(ws.app_user_model_id, None);
        assert!(ws.splash.is_none());
        assert_eq!(ws.client_size, Some(Size::new(640, 480)));
        assert_eq!(ws.caption_color, None);
    }

    #[test]
    fn compositor_events_become_reports() {
        let mut display = w::Display::default();
        let mut first = false;
        let win = WindowId(1);
        let d = Event::Display {
            window: win,
            target: None,
            dpi: 144,
            size: Size::new(2560, 1440),
            refresh_period_ns: Some(16_666_667),
        };
        assert_eq!(report_of(d, &mut display, &mut first), None);
        assert_eq!(display.dpi, 144);
        let presented = || Event::SurfacePresented {
            window: win,
            surface: SurfaceId(1),
            width: 10,
            height: 10,
            bottom_up: false,
            at_ns: 5,
        };
        assert_eq!(
            report_of(presented(), &mut display, &mut first),
            Some(FromApp::FirstFrame { at_ns: 5 })
        );
        // Only the first.
        assert_eq!(report_of(presented(), &mut display, &mut first), None);
        assert_eq!(
            report_of(
                Event::CloseRequested { window: win },
                &mut display,
                &mut first
            ),
            Some(FromApp::CloseRequested)
        );
        assert_eq!(
            report_of(
                Event::KeyboardLayout {
                    layout: 0x040D_040D,
                    kcm: String::new()
                },
                &mut display,
                &mut first
            ),
            Some(FromApp::KeyboardLayout { hkl: 0x040D_040D })
        );
        assert_eq!(
            report_of(
                Event::Input {
                    window: win,
                    event: InputEvent::Ime(ImeEvent::FinishComposing),
                    delivered_ns: 0
                },
                &mut display,
                &mut first
            ),
            Some(FromApp::ImeEvent(w::ImeEvent::FinishComposing))
        );
        assert_eq!(
            report_of(
                Event::JoystickAnchor {
                    window: win,
                    x: 0.25,
                    y: 0.5
                },
                &mut display,
                &mut first
            ),
            Some(FromApp::JoystickAnchor { x: 0.25, y: 0.5 })
        );
        for (motion, want) in [
            (
                DragMotion::Move { x: 1, y: 2 },
                w::DragMotion::Move { x: 1, y: 2 },
            ),
            (DragMotion::Leave, w::DragMotion::Leave),
            (
                DragMotion::Drop { x: 3, y: 4 },
                w::DragMotion::Drop { x: 3, y: 4 },
            ),
            (DragMotion::Cancel, w::DragMotion::Cancel),
        ] {
            assert_eq!(
                report_of(
                    Event::Drag {
                        window: win,
                        motion
                    },
                    &mut display,
                    &mut first
                ),
                Some(FromApp::Drag(want))
            );
        }
    }

    /// Nobody touched the window: the keyboard does not open, and sysd
    /// hears that, with the number of its request.
    #[test]
    fn a_keyboard_nobody_tapped_for_is_refused() {
        let s = w::Spec {
            starting_window: None,
            icon: Vec::new(),
            placement: None,
            client_size: Some((400, 600)),
            no_activate: true,
            ..spec()
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let (host, connection) = WindowHost::open(&s, move |m: FromApp| {
            let _ = tx.send(m);
        })
        .unwrap();
        let ask = ToApp::Keyboard {
            asked: 9,
            show: true,
        };
        assert!(matches!(host.apply(ask), Ok(None)));
        let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let answer = loop {
            let left = end.saturating_duration_since(std::time::Instant::now());
            let m = rx.recv_timeout(left).expect("an answer");
            if matches!(m, FromApp::Keyboard { .. }) {
                break m;
            }
        };
        assert_eq!(
            answer,
            FromApp::Keyboard {
                asked: 9,
                visible: false,
                bottom: 0
            }
        );
        host.apply(ToApp::Close).unwrap();
        drop(connection);
        drop(host);
    }

    /// Without a pointer down there is nothing to drag with: the answer
    /// says so, and ending what never started does nothing.
    #[test]
    fn a_drag_without_a_pointer_does_not_start() {
        let s = w::Spec {
            starting_window: None,
            icon: Vec::new(),
            placement: None,
            client_size: Some((400, 600)),
            ..spec()
        };
        let (host, connection) = WindowHost::open(&s, |_: FromApp| {}).unwrap();
        let answer = host.apply(ToApp::StartDrag {
            id: 5,
            device: 2,
            pointer: 0,
            shadow: 0,
            hot: (0, 0),
            per_mille: 1000,
        });
        assert!(
            matches!(answer, Ok(Some(FromApp::DragStarted { id: 5, at: None }))),
            "{answer:?}"
        );
        assert!(matches!(host.apply(ToApp::EndDrag), Ok(None)));
        host.apply(ToApp::Close).unwrap();
        drop(connection);
        drop(host);
    }

    #[test]
    fn joystick_settings_reach_the_compositor_as_sent() {
        let j = joystick(&w::Joystick {
            anchor_x: 0.1,
            anchor_y: 0.9,
            radius: 0.2,
            wasd: true,
            menu_text: "Stick".into(),
        });
        assert_eq!(j.anchor, (0.1, 0.9));
        assert_eq!(j.radius, 0.2);
        assert!(j.wasd);
        assert_eq!(j.menu_text, "Stick");
    }

    #[test]
    fn a_picture_is_given_as_a_section_sysd_takes() {
        use std::os::windows::io::AsHandle;
        let img = Image {
            width: 3,
            height: 2,
            bgra: (0..24).collect(),
        };
        let cap = give_picture(&img).unwrap();
        assert_eq!((cap.width, cap.height), (3, 2));
        // What sysd accepts from the app.
        FromApp::Captured {
            id: 1,
            capture: Some(cap),
        }
        .validate()
        .unwrap();
        // sysd's side, taking it out of this process.
        let me = andruna_sysd::documents::open_process_for_handles(std::process::id()).unwrap();
        let back =
            andruna_sysd::wm::app_drive::picture::take_picture(me.as_handle(), &cap).unwrap();
        assert_eq!(back.bgra, img.bgra);
        // Pictures that cannot be described are not given.
        let empty = Image {
            width: 0,
            height: 0,
            bgra: Vec::new(),
        };
        assert!(give_picture(&empty).is_err());
        let short = Image {
            width: 2,
            height: 2,
            bgra: vec![0; 4],
        };
        assert!(give_picture(&short).is_err());
    }

    /// The window's main surface reaches the guest's end of the window
    /// channel under the id the window service names to the guest (sysd's
    /// `APP_MAIN_SURFACE`), as `andruna_window_surface(1)` asks for it.
    /// A further window's surface (a dialog; ADR 0108) on sysd's request:
    /// added above the main surface and offered on the window's channel
    /// in this process under the id the answer names; moved, resized and
    /// dimmed; removed. Requests for the main surface, unknown surfaces
    /// and out of range values are refused.
    #[test]
    fn further_windows_surfaces_are_added_on_sysds_request() {
        let s = w::Spec {
            starting_window: None,
            icon: Vec::new(),
            placement: None,
            client_size: Some((400, 600)),
            ..spec()
        };
        let (host, connection) = WindowHost::open(&s, |_: FromApp| {}).unwrap();
        let add = |id, z, rect| ToApp::AddSurface {
            id,
            z,
            rect,
            translucent: true,
        };
        let id = match host.apply(add(7, 2, w::Rect::new(40, 100, 360, 300))) {
            Ok(Some(FromApp::SurfaceAdded {
                id: 7,
                surface: Some(id),
            })) => id,
            other => panic!("{other:?}"),
        };
        assert_ne!(id, MAIN_SURFACE.0);
        let dialog = connection
            .surface(id, Duration::from_secs(10))
            .expect("the dialog's surface is not offered");
        assert_eq!(dialog.z(), 2);
        assert_eq!(dialog.size(), (320, 200));
        // A new frame resizes the producer's buffers.
        host.apply(ToApp::LayoutSurface {
            surface: id,
            rect: w::Rect::new(20, 80, 380, 330),
        })
        .unwrap();
        let end = std::time::Instant::now() + Duration::from_secs(10);
        while dialog.size() != (360, 250) && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(dialog.size(), (360, 250));
        host.apply(ToApp::DimSurface {
            surface: id,
            per_mille: 600,
        })
        .unwrap();
        // Refused: not above the main surface, an empty frame, the main
        // surface, a surface this channel did not add, too much dim.
        for bad in [
            add(8, 0, w::Rect::new(0, 0, 10, 10)),
            add(9, 1, w::Rect::default()),
        ] {
            assert!(matches!(
                host.apply(bad),
                Ok(Some(FromApp::SurfaceAdded { surface: None, .. }))
            ));
        }
        for bad in [
            ToApp::RemoveSurface {
                surface: MAIN_SURFACE.0,
            },
            ToApp::RemoveSurface { surface: id + 100 },
            ToApp::DimSurface {
                surface: id,
                per_mille: 1001,
            },
        ] {
            assert!(host.apply(bad).is_err());
        }
        // Removed: detached, and gone from what may be changed.
        host.apply(ToApp::RemoveSurface { surface: id }).unwrap();
        let end = std::time::Instant::now() + Duration::from_secs(10);
        while dialog.is_open() && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!dialog.is_open(), "the removed surface stays attached");
        assert!(host.apply(ToApp::RemoveSurface { surface: id }).is_err());
        host.apply(ToApp::Close).unwrap();
        drop(connection);
        drop(host);
    }

    #[test]
    fn the_main_surface_is_attached_as_the_surface_sysd_names() {
        assert_eq!(MAIN_SURFACE, andruna_sysd::wm::broker::APP_MAIN_SURFACE);
        let s = w::Spec {
            starting_window: None,
            icon: Vec::new(),
            placement: None,
            client_size: Some((400, 600)),
            ..spec()
        };
        let (host, connection) = WindowHost::open(&s, |_: FromApp| {}).unwrap();
        assert_eq!(host.main_surface(), MAIN_SURFACE);
        let main = connection
            .surface(MAIN_SURFACE.0, Duration::from_secs(10))
            .expect("the compositor attached no surface 1");
        assert_eq!(main.id(), MAIN_SURFACE.0);
        assert!(main.is_open());
        assert_eq!(main.z(), 0);
        let (width, height) = main.size();
        assert!(width > 1 && height > 1, "{width}x{height}");
        // Closing the window detaches it.
        host.apply(ToApp::Close).unwrap();
        let end = std::time::Instant::now() + Duration::from_secs(10);
        while main.is_open() && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !main.is_open(),
            "the closed window's surface stays attached"
        );
        drop(connection);
        drop(host);
    }

    #[test]
    fn driver_steps_and_location_uses_convert() {
        let s = step(w::Step::Touch(vec![w::Contact {
            id: 3,
            at: w::Point {
                x: 1.0,
                y: 2.0,
                space: w::Space::Dp,
            },
            down: true,
        }]));
        assert_eq!(
            s,
            Step::Touch(vec![Contact {
                id: 3,
                at: Point::dp(1.0, 2.0),
                down: true
            }])
        );
        assert_eq!(
            location_use(w::LocationUse::Position { hold_ms: 1500 }),
            LocationUse::Position {
                hold: Duration::from_millis(1500)
            }
        );
    }
}
