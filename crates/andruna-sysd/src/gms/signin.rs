//! The sign-in screen (ADR 0180): microG's own sign-in activity, which
//! shows Google's page in Andruna's WebView (WebView2, andruna-webview)
//! with the WebView's honest Android user agent. The user types only into
//! Google's page; sysd never sees the password and never contacts a
//! server. microG receives the master token and adds the account through
//! the account manager ([`super::GoogleServices::call`]).
//!
//! The sign-in's WebView has a profile of its own
//! ([`andruna_ipc::host::SIGN_IN_WEBVIEW_PROFILE`]), which microG's other
//! WebViews do not share, and it is thrown away: the folder is deleted
//! before the screen opens, after it closes (microG is stopped first) and,
//! should sysd have ended in between, at sysd's next start. WebView2's
//! browser process ends a little after microG's and holds its files until
//! then, so the deletion is tried for [`DELETE_TIMEOUT`]. No cookie of the
//! sign-in is kept.
//!
//! The screen is the task window microG's sign-in activity opened: the
//! sign-in ends when the window manager says that window is gone, however
//! short it was open. If microG added the account before, the sign-in
//! already ended as signed in; else it ends as cancelled. An activity that
//! starts without a window ends it as failed.
//!
//! microG itself waits without a limit for Google's servers and shows
//! nothing when its page does not load, so the app process reports how far
//! the sign-in's WebView came ([`SignInStep`]) and [`Watchdog`] ends a
//! sign-in that does not get on, with the reason (ADR 0191). The user has
//! all the time they want before they press "Sign in" and on Google's page.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use andruna_ipc::host::SignInStep;
use andruna_ipc::proto::SignInOutcome;

use super::{GoogleServices, SignInDriver};
use crate::backup::{Held, NotNow};
use crate::{info, warn};

/// microG's sign-in activity.
pub const LOGIN_ACTIVITY: &str = "org.microg.gms.auth.login.LoginActivity";

/// How long a profile's files may stay in use after microG ended.
pub const DELETE_TIMEOUT: Duration = Duration::from_secs(15);

/// How long each part of a sign-in that waits for a program or a server,
/// not for the user, may take.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// WebView2 starts and deletes its cookies.
    pub webview: Duration,
    /// microG's check-in, before it asks for Google's page.
    pub check_in: Duration,
    /// The page arrives.
    pub page: Duration,
    /// The page that arrived shows itself.
    pub show: Duration,
    /// microG gets the account's token once Google's page is done.
    pub token: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            webview: Duration::from_secs(30),
            check_in: Duration::from_secs(60),
            page: Duration::from_secs(60),
            show: Duration::from_secs(30),
            token: Duration::from_secs(60),
        }
    }
}

/// How and why a sign-in failed.
pub type Failure = (SignInOutcome, String);

/// What the sign-in waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Waits {
    /// The user, who reads microG's first screen.
    Start,
    WebView,
    CheckIn,
    Page,
    Show,
    /// The user, on Google's page.
    User,
    Token,
}

/// Follows a sign-in by the steps of its WebView.
#[derive(Debug)]
pub struct Watchdog {
    limits: Limits,
    waits: Waits,
    visible: bool,
    /// The HTTP status of the page that arrived.
    status: i32,
}

impl Watchdog {
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            waits: Waits::Start,
            visible: false,
            status: 0,
        }
    }

    /// One step: true when the wait for something new begins.
    pub fn step(&mut self, step: &SignInStep) -> Result<bool, Failure> {
        let before = self.waits;
        match step {
            SignInStep::NoWebView(why) => {
                return Err((SignInOutcome::NoWebView, why.clone()));
            }
            SignInStep::CookiesClearing => self.waits = Waits::WebView,
            SignInStep::CookiesCleared => self.waits = Waits::CheckIn,
            SignInStep::PageRequested if self.waits != Waits::User => self.waits = Waits::Page,
            SignInStep::PageLoaded(status) if self.waits == Waits::Page => {
                self.status = *status;
                self.waits = if self.visible {
                    Waits::User
                } else {
                    Waits::Show
                };
            }
            SignInStep::PageNotLoaded(error) if matches!(self.waits, Waits::Page | Waits::Show) => {
                return Err((
                    SignInOutcome::PageNotLoaded,
                    format!("WebView2 web error {error}"),
                ));
            }
            SignInStep::Shown => {
                self.visible = true;
                if matches!(self.waits, Waits::Page | Waits::Show) {
                    self.waits = Waits::User;
                }
            }
            SignInStep::Hidden => self.visible = false,
            // microG reads them once, when Google's page is done.
            SignInStep::CookiesRead if self.waits == Waits::User => self.waits = Waits::Token,
            _ => {}
        }
        Ok(self.waits != before)
    }

    /// How long what it waits for may take; `None` for the user.
    pub fn limit(&self) -> Option<Duration> {
        match self.waits {
            Waits::Start | Waits::User => None,
            Waits::WebView => Some(self.limits.webview),
            Waits::CheckIn => Some(self.limits.check_in),
            Waits::Page => Some(self.limits.page),
            Waits::Show => Some(self.limits.show),
            Waits::Token => Some(self.limits.token),
        }
    }

    /// The limit passed. `None`: in a minimized window the page cannot
    /// show itself, so the wait goes on.
    pub fn passed(&self, minimized: bool) -> Option<Failure> {
        let s = self.limit()?.as_secs();
        Some(match self.waits {
            Waits::Show if minimized => return None,
            Waits::Start | Waits::User => return None,
            Waits::WebView => (
                SignInOutcome::NoWebView,
                format!("WebView2 did not start within {s} s"),
            ),
            Waits::CheckIn => (
                SignInOutcome::NoAnswer,
                format!("microG's check-in did not end within {s} s"),
            ),
            Waits::Page => (
                SignInOutcome::PageNotLoaded,
                format!("no page within {s} s"),
            ),
            Waits::Show => (
                SignInOutcome::PageNotShown,
                format!("the page (HTTP {}) showed nothing for {s} s", self.status),
            ),
            Waits::Token => (
                SignInOutcome::NoAnswer,
                format!("microG got no account within {s} s"),
            ),
        })
    }
}

/// What the driver needs from sysd.
pub struct Screen {
    /// Starts microG's sign-in activity, with the sign-in's own WebView
    /// profile. The answer is its task window, or `None` when it has none
    /// (any more).
    pub start: StartScreen,
    /// Returns when the task window is gone.
    pub wait_closed: Box<dyn Fn(u64) + Send + Sync>,
    /// Whether the task window is minimized.
    pub minimized: Box<dyn Fn(u64) -> bool + Send + Sync>,
    /// Stops microG and waits for its process to end.
    pub stop: Box<dyn Fn() + Send + Sync>,
    /// Keeps microG's data, with `profile`, from being saved or restored.
    pub hold_data: HoldMicrog,
    /// The sign-in's WebView2 user data folder.
    pub profile: PathBuf,
    pub limits: Limits,
}

/// [`Screen::start`].
pub type StartScreen = Box<dyn Fn() -> Result<Option<u64>, String> + Send + Sync>;

/// [`Screen::hold_data`].
pub type HoldMicrog = Box<dyn Fn() -> Result<Held, NotNow> + Send + Sync>;

/// What a run's watcher hears.
enum Event {
    /// The task window is gone.
    Closed,
    /// The manager cancelled.
    Cancelled,
    /// The WebView came this far.
    Step(SignInStep),
}

/// How the watcher's wait ended.
enum End {
    Closed,
    Cancelled,
    Failed(Failure),
}

#[derive(Default)]
struct Runs {
    /// Increases at every start.
    last: u64,
    /// To the watcher of the run that is on.
    events: Option<Sender<Event>>,
}

struct Inner {
    screen: Screen,
    google: Weak<GoogleServices>,
    runs: Mutex<Runs>,
    /// Held while microG is stopped and the profile deleted, and while a
    /// screen starts: the end of one sign-in never reaches into the next.
    work: Mutex<()>,
}

/// The sign-in driver on microG's screen.
pub struct MicrogSignIn(Arc<Inner>);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) -> Result<(), String> {
    std::thread::Builder::new()
        .name(name.into())
        .spawn(f)
        .map(|_| ())
        .map_err(|e| format!("cannot watch the sign-in screen: {e}"))
}

/// Deletes the WebView profile; a missing one is fine. Files in use are
/// tried again for `timeout`.
pub fn clear_profile(profile: &Path, timeout: Duration) -> std::io::Result<()> {
    let until = Instant::now() + timeout;
    loop {
        match std::fs::remove_dir_all(profile) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !profile.exists() => {
                return Ok(());
            }
            Err(e) if Instant::now() >= until => return Err(e),
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

impl MicrogSignIn {
    pub fn new(screen: Screen, google: Weak<GoogleServices>) -> Self {
        Self(Arc::new(Inner {
            screen,
            google,
            runs: Mutex::new(Runs::default()),
            work: Mutex::new(()),
        }))
    }

    /// Deletes what a sign-in left when sysd ended before it did. Called
    /// at sysd's start; off the caller's thread, and a sign-in that starts
    /// meanwhile waits for it.
    ///
    /// Up to 0.1.0-alpha.3 the sign-in used microG's common profile,
    /// `shared`: what it may have left there goes too, once (`done` is the
    /// file that says it did).
    pub fn clear_left_over(&self, shared: &Path, done: &Path) {
        let shared = (!done.exists()).then(|| shared.to_path_buf());
        if shared.is_none() && !self.0.screen.profile.exists() {
            return;
        }
        let done = done.to_path_buf();
        let inner = self.0.clone();
        let _ = spawn("google-sign-in-left-over", move || {
            let _work = lock(&inner.work);
            let _data = match (inner.screen.hold_data)() {
                Ok(held) => held,
                Err(n) => {
                    // Tried again at sysd's next start.
                    warn!("google_sign_in_profile_not_deleted", error = n.why);
                    return;
                }
            };
            // A sign-in that started first emptied the profile itself.
            if lock(&inner.runs).last == 0 {
                inner.delete_profile();
            }
            if let Some(shared) = shared {
                let r = clear_profile(&shared, DELETE_TIMEOUT).and_then(|()| {
                    std::fs::create_dir_all(done.parent().unwrap_or(&done))?;
                    std::fs::write(&done, "")
                });
                if let Err(e) = r {
                    warn!("google_sign_in_profile_not_deleted", error = e);
                }
            }
        });
    }
}

impl Inner {
    fn delete_profile(&self) {
        if let Err(e) = clear_profile(&self.screen.profile, DELETE_TIMEOUT) {
            // Tried again at the next sign-in and at sysd's next start.
            warn!("google_sign_in_profile_not_deleted", error = e);
        }
    }

    /// Opens the screen on an empty profile: nothing of an earlier sign-in
    /// is in it. The answer is its task window.
    fn open(&self) -> Result<u64, String> {
        (self.screen.stop)();
        clear_profile(&self.screen.profile, DELETE_TIMEOUT)
            .map_err(|e| format!("the sign-in profile could not be emptied: {e}"))?;
        (self.screen.start)()?.ok_or_else(|| "microG's sign-in screen did not open".into())
    }

    /// Ends run `run`: stops microG and deletes the profile. False when a
    /// newer run started meanwhile (it did both).
    fn end(&self, run: u64) -> bool {
        let _work = lock(&self.work);
        {
            let mut r = lock(&self.runs);
            if r.last != run {
                return false;
            }
            r.events = None;
        }
        (self.screen.stop)();
        self.delete_profile();
        true
    }

    /// Waits for the end of a run whose task window is `window`.
    fn wait_end(&self, window: u64, events: &Receiver<Event>) -> End {
        let mut dog = Watchdog::new(self.screen.limits);
        let mut until: Option<Instant> = None;
        loop {
            let event = match until {
                None => events.recv().map_err(|_| RecvTimeoutError::Disconnected),
                Some(t) => events.recv_timeout(t.saturating_duration_since(Instant::now())),
            };
            let failed = match event {
                Ok(Event::Closed) => return End::Closed,
                Ok(Event::Cancelled) | Err(RecvTimeoutError::Disconnected) => {
                    return End::Cancelled;
                }
                Ok(Event::Step(step)) => {
                    info!("google_sign_in_step", step = format!("{step:?}"));
                    match dog.step(&step) {
                        Ok(false) => continue,
                        Ok(true) => None,
                        Err(f) => Some(f),
                    }
                }
                Err(RecvTimeoutError::Timeout) => dog.passed((self.screen.minimized)(window)),
            };
            if let Some(f) = failed {
                return End::Failed(f);
            }
            until = dog.limit().map(|l| Instant::now() + l);
        }
    }

    /// Waits for the end of run `run`, cleans up and reports it.
    fn watch(&self, run: u64, window: u64, events: &Receiver<Event>) {
        let end = self.wait_end(window, events);
        if matches!(end, End::Closed) {
            info!("google_sign_in_screen_closed");
        }
        if !self.end(run) {
            return;
        }
        let Some(g) = self.google.upgrade() else {
            return;
        };
        match end {
            End::Closed => g.sign_in_closed(None),
            End::Failed(f) => g.sign_in_closed(Some(f)),
            // The manager's cancel ended it already.
            End::Cancelled => {}
        }
    }
}

impl SignInDriver for MicrogSignIn {
    fn start(&self) -> Result<(), String> {
        let _work = lock(&self.0.work);
        // Until the profile is deleted again.
        let data = (self.0.screen.hold_data)().map_err(|n| n.why)?;
        let (tx, rx) = channel();
        let run = {
            let mut r = lock(&self.0.runs);
            r.last += 1;
            r.events = Some(tx.clone());
            r.last
        };
        let started = self.0.open().and_then(|window| {
            let inner = self.0.clone();
            spawn("google-sign-in", move || {
                let _data = data;
                inner.watch(run, window, &rx);
            })?;
            let inner = self.0.clone();
            spawn("google-sign-in-window", move || {
                (inner.screen.wait_closed)(window);
                let _ = tx.send(Event::Closed);
            })
        });
        if started.is_err() {
            lock(&self.0.runs).events = None;
            (self.0.screen.stop)();
            self.0.delete_profile();
        }
        started
    }

    fn cancel(&self) {
        if let Some(tx) = lock(&self.0.runs).events.take() {
            // The watcher stops microG, which waits for its process: not
            // on the caller's thread.
            let _ = tx.send(Event::Cancelled);
        }
    }

    fn steps(&self) -> Option<crate::apps::SignInSink> {
        let tx = lock(&self.0.runs).events.clone()?;
        Some(Arc::new(move |step| {
            let _ = tx.send(Event::Step(step));
        }))
    }
}
