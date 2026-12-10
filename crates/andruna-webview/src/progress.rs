//! How far the process's WebViews came, for a program outside the process
//! that waits for a page of it: sysd, while microG shows Google's sign-in
//! (ADR 0180). The app itself hears the same through its `WebViewClient`;
//! microG shows nothing when a page does not load.
//!
//! No address, page content, cookie or script value is in a report. Without
//! an observer nothing is kept.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

/// What happened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Progress {
    /// No WebView can be shown: WebView2 is missing or did not start.
    Unavailable(String),
    /// The app asked to delete every cookie.
    CookiesClearing,
    /// The app deleted every cookie.
    CookiesCleared,
    /// The app read the cookies of an address.
    CookiesRead,
    /// The app asked for a page.
    Requested,
    /// The main page's document arrived, with this HTTP status (0: none).
    Loaded(i32),
    /// The main page did not load: WebView2's web error status.
    NotLoaded(i32),
    /// A WebView is on the screen.
    Shown,
    /// The WebView that was on the screen is not any more.
    Hidden,
}

type Observer = Box<dyn Fn(Progress) + Send + Sync>;

static OBSERVER: OnceLock<Observer> = OnceLock::new();
static VISIBLE: AtomicBool = AtomicBool::new(false);

/// Sets the observer (once; later calls are ignored). It is called on the
/// WebView threads and must not block.
pub fn observe(f: Observer) -> bool {
    OBSERVER.set(f).is_ok()
}

pub(crate) fn report(p: Progress) {
    if let Some(f) = OBSERVER.get() {
        f(p);
    }
}

/// A view's place was set: reports the changes between shown and hidden.
pub(crate) fn visible(v: bool) {
    if VISIBLE.swap(v, Ordering::SeqCst) != v {
        report(if v { Progress::Shown } else { Progress::Hidden });
    }
}
