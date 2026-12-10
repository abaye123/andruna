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

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use super::{GoogleServices, SignInDriver};
use crate::{info, warn};

/// microG's sign-in activity.
pub const LOGIN_ACTIVITY: &str = "org.microg.gms.auth.login.LoginActivity";

/// How long a profile's files may stay in use after microG ended.
pub const DELETE_TIMEOUT: Duration = Duration::from_secs(15);

/// What the driver needs from sysd.
pub struct Screen {
    /// Starts microG's sign-in activity, with the sign-in's own WebView
    /// profile. The answer is its task window, or `None` when it has none
    /// (any more).
    pub start: StartScreen,
    /// Returns when the task window is gone.
    pub wait_closed: Box<dyn Fn(u64) + Send + Sync>,
    /// Stops microG and waits for its process to end.
    pub stop: Box<dyn Fn() + Send + Sync>,
    /// The sign-in's WebView2 user data folder.
    pub profile: PathBuf,
}

/// [`Screen::start`].
pub type StartScreen = Box<dyn Fn() -> Result<Option<u64>, String> + Send + Sync>;

/// What a run's watcher hears.
enum Event {
    /// The task window is gone.
    Closed,
    /// The manager cancelled.
    Cancelled,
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

    /// Waits for the end of run `run`.
    fn watch(&self, run: u64, events: &Receiver<Event>) {
        let closed = matches!(events.recv(), Ok(Event::Closed));
        if closed {
            info!("google_sign_in_screen_closed");
        }
        if self.end(run)
            && closed
            && let Some(g) = self.google.upgrade()
        {
            g.sign_in_closed(None);
        }
    }
}

impl SignInDriver for MicrogSignIn {
    fn start(&self) -> Result<(), String> {
        let _work = lock(&self.0.work);
        let (tx, rx) = channel();
        let run = {
            let mut r = lock(&self.0.runs);
            r.last += 1;
            r.events = Some(tx.clone());
            r.last
        };
        let started = self.0.open().and_then(|window| {
            let inner = self.0.clone();
            spawn("google-sign-in", move || inner.watch(run, &rx))?;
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
}
