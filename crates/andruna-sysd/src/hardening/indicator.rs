//! The location indicator of an app-owned window (ADR 0172, Part C
//! section 2.5 of spike S9).
//!
//! With `window_owner = "sysd"` sysd's compositor draws the indicator in
//! the task window's chrome. When the app process owns its window, an
//! indicator drawn by the app could be left out, so sysd keeps its own: a
//! small layered popup of sysd that is never activated and has no taskbar
//! button, placed where the chrome puts the indicator (the bottom bar, or
//! the title bar left of the caption buttons), on top of the app's window.
//!
//! It is driven by sysd's location broker ([`Indicator::location_used`]),
//! never by the app, and follows the app's window with out-of-context
//! window events (moved, resized, minimized, shown, hidden, destroyed,
//! reordered, and the foreground of every process) plus a check every
//! [`REFRESH_INTERVAL`]. Where it goes is decided by [`place`], a pure
//! function over the app window's [`Geometry`].

use std::io;
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use andruna_compositor::chrome::{self, Button, ChromeText, LocationLight, LocationUse};
use andruna_compositor::config::dip_to_px;
use andruna_compositor::geom::{Rect, Size};

use super::win::{self, Signal};

/// How often the indicator looks at the app's window and at its light
/// without an event (the light goes off on time, a missed event is made
/// up for).
pub const REFRESH_INTERVAL: Duration = Duration::from_millis(500);

/// The title bar height, in Windows effective pixels, when Windows reports
/// no caption buttons for the app's window.
pub const DEFAULT_CAPTION_DIP: i32 = 32;

/// What the indicator looks like: the same choices as sysd's chrome.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Look {
    /// The window has the bottom bar (the indicator sits in it); else the
    /// indicator sits in the title bar.
    pub bottom_bar: bool,
    /// The UI language is written right to left (the bottom bar is
    /// mirrored).
    pub rtl: bool,
    /// The indicator's accessible name, in the UI language.
    pub name: String,
}

impl Default for Look {
    fn default() -> Self {
        let t = ChromeText::default();
        Self {
            bottom_bar: true,
            rtl: t.rtl,
            name: t.location,
        }
    }
}

/// Where the app's window is, as sysd reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geometry {
    /// The client area, screen coordinates.
    pub client: Rect,
    pub dpi: u32,
    /// Where Windows' caption buttons start and end, relative to the client
    /// area.
    pub buttons: Option<(i32, i32)>,
    /// The bottom of the caption buttons, relative to the client area
    /// (the title bar's height).
    pub caption_px: Option<i32>,
    /// Visible, not minimized and not cloaked.
    pub shown: bool,
}

/// Where the indicator goes for a window at `g` (screen coordinates);
/// `None` when the window is not shown or too small for it. The same
/// layout as the chrome of sysd's task windows ([`chrome::layout`]).
pub fn place(g: &Geometry, look: &Look) -> Option<Rect> {
    if !g.shown || g.client.is_empty() {
        return None;
    }
    let size = Size::new(g.client.width(), g.client.height());
    let caption = g
        .caption_px
        .filter(|c| *c > 0)
        .unwrap_or_else(|| dip_to_px(DEFAULT_CAPTION_DIP, g.dpi));
    let buttons = g.buttons.unwrap_or(if look.rtl {
        (0, 0)
    } else {
        (size.width, size.width)
    });
    chrome::layout(
        size,
        g.dpi,
        caption,
        buttons,
        look.bottom_bar,
        look.rtl,
        true,
    )
    .rect(Button::Location)
    .map(|r| r.offset(g.client.left, g.client.top))
}

/// What an indicator shows now (tests and diagnostics).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Snapshot {
    /// The location broker's light is on.
    pub on: bool,
    /// Where the indicator window is shown; `None`: hidden.
    pub shown: Option<Rect>,
}

struct State {
    light: LocationLight,
    look: Look,
    /// The name changed since the window last took it.
    renamed: bool,
    shown: Option<Rect>,
}

/// One app window's indicator: a thread with sysd's window, its hooks and
/// its timer. Ends (and the window goes) on drop.
pub struct Indicator {
    state: Arc<Mutex<State>>,
    thread: Option<JoinHandle<()>>,
    thread_id: u32,
}

fn lock(s: &Mutex<State>) -> MutexGuard<'_, State> {
    s.lock().unwrap_or_else(|e| e.into_inner())
}

impl Indicator {
    /// Starts the indicator of the window `app` of process `pid`, hidden
    /// until the location broker reports a use. `on_click` runs on the
    /// indicator's thread when the user clicks it: it must not block.
    pub fn start(
        package: &str,
        pid: u32,
        app: isize,
        look: Look,
        on_click: Arc<dyn Fn() + Send + Sync>,
    ) -> io::Result<Self> {
        let state = Arc::new(Mutex::new(State {
            light: LocationLight::default(),
            look,
            renamed: false,
            shown: None,
        }));
        let (tx, rx) = mpsc::channel::<io::Result<u32>>();
        let for_thread = state.clone();
        let thread = std::thread::Builder::new()
            .name(format!("location-indicator-{package}"))
            .spawn(move || run(for_thread, pid, app, on_click, tx))?;
        match rx.recv() {
            Ok(Ok(thread_id)) => Ok(Self {
                state,
                thread: Some(thread),
                thread_id,
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = thread.join();
                Err(io::Error::other("the location indicator did not start"))
            }
        }
    }

    /// The location broker's report of a use by the app.
    pub fn location_used(&self, u: LocationUse) {
        lock(&self.state).light.record(Instant::now(), u);
        win::post_wake(self.thread_id);
    }

    /// The bottom bar setting, the language or the name changed.
    pub fn set_look(&self, look: Look) {
        {
            let mut s = lock(&self.state);
            s.renamed |= s.look.name != look.name;
            s.look = look;
        }
        win::post_wake(self.thread_id);
    }

    pub fn snapshot(&self) -> Snapshot {
        let s = lock(&self.state);
        Snapshot {
            on: s.light.is_on(Instant::now()),
            shown: s.shown,
        }
    }
}

impl Drop for Indicator {
    fn drop(&mut self) {
        win::post_quit(self.thread_id);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn run(
    state: Arc<Mutex<State>>,
    pid: u32,
    app: isize,
    on_click: Arc<dyn Fn() + Send + Sync>,
    ready: mpsc::Sender<io::Result<u32>>,
) {
    win::init_ui_thread();
    win::use_accent_color();
    let name = lock(&state).look.name.clone();
    let window = match win::create_indicator(&name) {
        Ok(w) => w,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let hooks = (|| {
        Ok::<_, io::Error>([
            win::hook(win::EVENT_FOREGROUND, win::EVENT_FOREGROUND, 0)?,
            win::hook(win::EVENT_MINIMIZE_FIRST, win::EVENT_MINIMIZE_LAST, pid)?,
            win::hook(win::EVENT_OBJECT_FIRST, win::EVENT_OBJECT_LAST, pid)?,
        ])
    })();
    let hooks = match hooks {
        Ok(h) => h,
        Err(e) => {
            win::destroy_indicator(window);
            let _ = ready.send(Err(e));
            return;
        }
    };
    let timer = win::start_timer(REFRESH_INTERVAL.as_millis() as u32);
    let sink_state = state.clone();
    let update = move || {
        let (on, look, renamed) = {
            let mut s = lock(&sink_state);
            let renamed = std::mem::take(&mut s.renamed);
            (s.light.is_on(Instant::now()), s.look.clone(), renamed)
        };
        if renamed {
            win::set_indicator_title(window, &look.name);
        }
        let rect = if on {
            win::app_geometry(app).and_then(|g| place(&g, &look))
        } else {
            None
        };
        match rect {
            Some(r) => win::place_indicator(window, app, r),
            None => win::hide_indicator(window),
        }
        lock(&sink_state).shown = rect;
    };
    win::set_sink(Box::new(move |s| match s {
        Signal::WinEvent { event, hwnd } => {
            if event == win::EVENT_DESTROY && hwnd == app {
                win::hide_indicator(window);
            }
            if event == win::EVENT_FOREGROUND || hwnd == app {
                update();
            }
        }
        Signal::Timer(id) if id == timer => update(),
        Signal::Timer(_) => {}
        Signal::Wake => update(),
        Signal::Click => on_click(),
    }));
    let _ = ready.send(Ok(win::thread_id()));
    win::run_loop();
    win::stop_timer(timer);
    win::clear_sink();
    drop(hooks);
    win::destroy_indicator(window);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(client: Rect) -> Geometry {
        Geometry {
            client,
            dpi: 96,
            buttons: Some((client.width() - 138, client.width())),
            caption_px: Some(32),
            shown: true,
        }
    }

    const CLIENT: Rect = Rect::new(100, 200, 500, 900);

    #[test]
    fn in_the_bottom_bar_at_its_end() {
        let look = Look::default();
        let r = place(&window(CLIENT), &look).unwrap();
        let w = chrome::INDICATOR_WIDTH_DIP;
        assert_eq!(r.right, CLIENT.right);
        assert_eq!(r.left, CLIENT.right - w);
        assert_eq!(r.bottom, CLIENT.bottom);
        assert!(r.top > CLIENT.top + 32);
    }

    #[test]
    fn mirrored_in_a_right_to_left_language() {
        let look = Look {
            rtl: true,
            ..Look::default()
        };
        let r = place(&window(CLIENT), &look).unwrap();
        assert_eq!(r.left, CLIENT.left);
        assert_eq!(r.bottom, CLIENT.bottom);
    }

    #[test]
    fn without_the_bottom_bar_left_of_the_caption_buttons() {
        let look = Look {
            bottom_bar: false,
            ..Look::default()
        };
        let g = window(CLIENT);
        let r = place(&g, &look).unwrap();
        assert_eq!(r.top, CLIENT.top);
        assert_eq!(r.bottom, CLIENT.top + 32);
        assert_eq!(r.right, CLIENT.left + g.buttons.unwrap().0);
    }

    #[test]
    fn follows_the_dpi() {
        let mut g = window(CLIENT);
        g.dpi = 192;
        let r = place(&g, &Look::default()).unwrap();
        assert_eq!(r.width(), chrome::INDICATOR_WIDTH_DIP * 2);
    }

    #[test]
    fn hidden_with_the_window() {
        let mut g = window(CLIENT);
        g.shown = false;
        assert_eq!(place(&g, &Look::default()), None);
        let g = window(Rect::new(10, 10, 10, 10));
        assert_eq!(place(&g, &Look::default()), None);
    }

    #[test]
    fn a_default_title_bar_when_windows_reports_none() {
        let mut g = window(CLIENT);
        g.caption_px = None;
        g.buttons = None;
        let look = Look {
            bottom_bar: false,
            ..Look::default()
        };
        let r = place(&g, &look).unwrap();
        assert_eq!(r.height(), DEFAULT_CAPTION_DIP);
        assert_eq!(r.right, CLIENT.right);
    }
}
