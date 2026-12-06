//! The sign-in screen (ADR 0180): microG's own sign-in activity, which
//! shows Google's page in Andruna's WebView (WebView2, andruna-webview)
//! with the WebView's honest Android user agent. The user types only into
//! Google's page; sysd never sees the password and never contacts a
//! server. microG receives the master token and adds the account through
//! the account manager ([`super::GoogleServices::call`]).
//!
//! The WebView's profile is thrown away: microG's WebView2 user data
//! folder is deleted before the screen opens and after it closes (microG
//! is stopped first, so WebView2 holds nothing in it). No cookie of the
//! sign-in is kept.
//!
//! The screen is microG's task window: the sign-in ends when it closes. If
//! microG added the account before, the sign-in already ended as signed
//! in; else it ends as cancelled. A screen that does not open within
//! [`OPEN_TIMEOUT`] ends it as failed.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use super::{GoogleServices, SignInDriver};
use crate::{info, warn};

/// microG's sign-in activity.
pub const LOGIN_ACTIVITY: &str = "org.microg.gms.auth.login.LoginActivity";

/// How long the sign-in screen may take to open.
pub const OPEN_TIMEOUT: Duration = Duration::from_secs(60);

const POLL: Duration = Duration::from_millis(200);

/// What the driver needs from sysd.
pub struct Screen {
    /// Starts microG's sign-in activity.
    pub start: Box<dyn Fn() -> Result<(), String> + Send + Sync>,
    /// Whether microG's task window is open.
    pub open: Box<dyn Fn() -> bool + Send + Sync>,
    /// Stops microG and waits for its process to end.
    pub stop: Box<dyn Fn() + Send + Sync>,
    /// microG's WebView2 user data folder.
    pub profile: PathBuf,
}

struct Inner {
    screen: Screen,
    google: Weak<GoogleServices>,
    /// Increases at every start and cancel: a watcher of an older run
    /// stops.
    run: AtomicU64,
    open_timeout: Duration,
}

/// The sign-in driver on microG's screen.
pub struct MicrogSignIn(Arc<Inner>);

/// Deletes the WebView profile; a missing one is fine.
pub fn clear_profile(profile: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(profile) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

impl MicrogSignIn {
    pub fn new(screen: Screen, google: Weak<GoogleServices>) -> Self {
        Self::with_open_timeout(screen, google, OPEN_TIMEOUT)
    }

    pub fn with_open_timeout(
        screen: Screen,
        google: Weak<GoogleServices>,
        open_timeout: Duration,
    ) -> Self {
        Self(Arc::new(Inner {
            screen,
            google,
            run: AtomicU64::new(0),
            open_timeout,
        }))
    }
}

impl Inner {
    fn current(&self, run: u64) -> bool {
        self.run.load(Ordering::SeqCst) == run
    }

    /// Stops microG and deletes the profile.
    fn clean_up(&self) {
        (self.screen.stop)();
        if let Err(e) = clear_profile(&self.screen.profile) {
            warn!("google_sign_in_profile_not_deleted", error = e);
        }
    }

    fn watch(self: Arc<Self>, run: u64) {
        let until = Instant::now() + self.open_timeout;
        while !(self.screen.open)() {
            if !self.current(run) {
                return;
            }
            if Instant::now() >= until {
                self.clean_up();
                if self.current(run)
                    && let Some(g) = self.google.upgrade()
                {
                    g.sign_in_closed(Some("microG's sign-in screen did not open".into()));
                }
                return;
            }
            std::thread::sleep(POLL);
        }
        while (self.screen.open)() {
            if !self.current(run) {
                return;
            }
            std::thread::sleep(POLL);
        }
        if !self.current(run) {
            return;
        }
        info!("google_sign_in_screen_closed");
        self.clean_up();
        if self.current(run)
            && let Some(g) = self.google.upgrade()
        {
            g.sign_in_closed(None);
        }
    }
}

impl SignInDriver for MicrogSignIn {
    fn start(&self) -> Result<(), String> {
        let run = self.0.run.fetch_add(1, Ordering::SeqCst) + 1;
        // A fresh profile: nothing of an earlier sign-in is in it.
        (self.0.screen.stop)();
        clear_profile(&self.0.screen.profile)
            .map_err(|e| format!("the sign-in profile could not be emptied: {e}"))?;
        (self.0.screen.start)()?;
        let inner = self.0.clone();
        std::thread::Builder::new()
            .name("google-sign-in".into())
            .spawn(move || inner.watch(run))
            .map_err(|e| format!("cannot watch the sign-in screen: {e}"))?;
        Ok(())
    }

    fn cancel(&self) {
        self.0.run.fetch_add(1, Ordering::SeqCst);
        let inner = self.0.clone();
        // Stopping microG waits for its process; not on the caller's
        // thread.
        let _ = std::thread::Builder::new()
            .name("google-sign-in-cancel".into())
            .spawn(move || inner.clean_up());
    }
}
