//! The Android Keystore service in sysd (ADR 0091): the keystore of
//! `andruna-keystore` in `system\keystore\`, answering the system
//! server's keystore calls on the broker channel ([`crate::broker`]).
//!
//! The keystore is opened in a background thread at start (creating the
//! TPM wrapping key the first time takes seconds); calls that arrive
//! earlier wait for it. When a keystore cannot be unlocked any more (the
//! TPM was cleared, the profile was moved to another PC), its directory is
//! moved aside to `system\keystore-unreadable-<ms>` and a new, empty
//! keystore is made: the apps' keys are lost, as on an Android device
//! whose secure hardware was reset, and the apps get `KEY_NOT_FOUND`.
//! What protects the keys is recorded for Diagnostics ([`crate::protection`]).

use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use andruna_keystore::cng::{Hash, Hasher};
use andruna_keystore::params::error;
use andruna_keystore::wire::{self, Request, Response};
use andruna_keystore::{BackendInfo, Choice, KeyRef, Keystore, OpenError};

use crate::{Layout, info, protection, warn};

/// How long a call waits for the keystore to open.
pub const OPEN_WAIT: Duration = Duration::from_secs(60);

enum State {
    NotStarted,
    Opening,
    Open(Arc<Keystore>),
    Failed(String),
}

/// The keystore service of this sysd.
pub struct KeystoreService {
    layout: Layout,
    choice: Choice,
    state: Mutex<State>,
    changed: Condvar,
}

/// `system\keystore`.
pub fn keystore_dir(layout: &Layout) -> PathBuf {
    layout.root.join("system").join("keystore")
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

impl KeystoreService {
    /// The TPM when it works, otherwise the software provider; tests may
    /// set `ANDRUNA_KEYSTORE=software`.
    pub fn new(layout: Layout) -> Arc<Self> {
        let choice = match std::env::var("ANDRUNA_KEYSTORE").as_deref() {
            Ok("software") => Choice::Software,
            _ => Choice::Auto,
        };
        Self::with_choice(layout, choice)
    }

    pub fn with_choice(layout: Layout, choice: Choice) -> Arc<Self> {
        Arc::new(Self {
            layout,
            choice,
            state: Mutex::new(State::NotStarted),
            changed: Condvar::new(),
        })
    }

    /// Opens the keystore in a background thread.
    pub fn start(self: &Arc<Self>) {
        {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !matches!(*s, State::NotStarted) {
                return;
            }
            *s = State::Opening;
        }
        let me = self.clone();
        let spawned = std::thread::Builder::new()
            .name("keystore-open".into())
            .spawn(move || me.open());
        if let Err(e) = spawned {
            self.set(State::Failed(e.to_string()));
        }
    }

    fn set(&self, st: State) {
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = st;
        self.changed.notify_all();
    }

    fn open(&self) {
        let dir = keystore_dir(&self.layout);
        let started = std::time::Instant::now();
        let result = match Keystore::open(&dir, self.choice) {
            Err(OpenError::Unreadable(why)) => {
                let aside = dir.with_file_name(format!("keystore-unreadable-{}", now_ms()));
                warn!(
                    "keystore_unreadable",
                    reason = why,
                    moved_to = aside.display()
                );
                match std::fs::rename(&dir, &aside) {
                    Ok(()) => Keystore::open(&dir, self.choice),
                    Err(e) => Err(OpenError::Io(e)),
                }
            }
            r => r,
        };
        match result {
            Ok(mut ks) => {
                ks.set_device_locked(crate::sys::session_locked);
                let (kind, detail) = match ks.info() {
                    BackendInfo::Tpm { platform } => ("tpm", platform.clone()),
                    BackendInfo::Software { reason } => ("software", reason.clone()),
                };
                info!(
                    "keystore_open",
                    backend = kind,
                    detail = detail,
                    ms = started.elapsed().as_millis()
                );
                protection::record(&self.layout, "keystore", kind, &detail);
                self.set(State::Open(Arc::new(ks)));
            }
            Err(e) => {
                warn!("keystore_unavailable", error = e);
                protection::record(&self.layout, "keystore", "unavailable", &e.to_string());
                self.set(State::Failed(e.to_string()));
            }
        }
    }

    /// The open keystore, waiting up to `wait` while it opens.
    pub fn get(self: &Arc<Self>, wait: Duration) -> Result<Arc<Keystore>, String> {
        self.start();
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let (s, _) = self
            .changed
            .wait_timeout_while(s, wait, |s| matches!(s, State::Opening))
            .unwrap_or_else(|e| e.into_inner());
        match &*s {
            State::Open(k) => Ok(k.clone()),
            State::Failed(m) => Err(m.clone()),
            _ => Err("the keystore is still opening".into()),
        }
    }

    /// Answers one encoded keystore request of `package`.
    pub fn handle(self: &Arc<Self>, package: &str, request: &[u8]) -> Vec<u8> {
        let response = match Request::decode(request) {
            Err(_) => wire::malformed(),
            Ok(req) => match self.get(OPEN_WAIT) {
                Ok(ks) => wire::handle(&ks, package, req),
                Err(m) => Response::Error {
                    code: error::SYSTEM_ERROR,
                    message: format!("the keystore is not available: {m}"),
                },
            },
        };
        response.encode()
    }

    /// A digest for each of the package's keys, over what tells it from a key
    /// made in its place: an app's backup lists them, so that a restore can
    /// say which are not on this PC (ADR 0263). Nothing of the key itself is
    /// in it.
    pub fn fingerprints(
        self: &Arc<Self>,
        package: &str,
        wait: Duration,
    ) -> Result<Vec<String>, String> {
        if self.was_never_made() {
            return Ok(Vec::new());
        }
        let ks = self.get(wait)?;
        let mut out = Vec::new();
        let mut last: Option<String> = None;
        loop {
            let batch = ks
                .list(package, last.as_deref())
                .map_err(|e| e.to_string())?;
            let Some(end) = batch.last().cloned() else {
                return Ok(out);
            };
            for alias in batch {
                let m = ks
                    .get(package, &KeyRef::Alias(alias))
                    .map_err(|e| e.to_string())?;
                let mut h = Hasher::new(Hash::Sha256).map_err(|e| e.to_string())?;
                for part in [
                    &m.id.to_le_bytes()[..],
                    &m.modified_ms.to_le_bytes()[..],
                    m.alias.as_bytes(),
                ] {
                    h.update(part).map_err(|e| e.to_string())?;
                }
                let digest = h.finish().map_err(|e| e.to_string())?;
                out.push(digest.iter().map(|b| format!("{b:02x}")).collect());
            }
            last = Some(end);
        }
    }

    /// Whether this root has no keystore, and none is being opened: asking
    /// for keys must not make one.
    fn was_never_made(&self) -> bool {
        let never_made = !keystore_dir(&self.layout).join("keystore.meta").exists();
        let not_open = matches!(
            *self.state.lock().unwrap_or_else(|e| e.into_inner()),
            State::NotStarted
        );
        never_made && not_open
    }

    /// Removes the package's keys (it was uninstalled without keeping its
    /// data).
    pub fn forget_package(self: &Arc<Self>, package: &str) {
        if self.was_never_made() {
            // No keystore, so no keys; do not make one to clear nothing.
            return;
        }
        match self.get(OPEN_WAIT) {
            Ok(ks) => match ks.clear_namespace(package) {
                Ok(()) => info!("keystore_cleared", package = package),
                Err(e) => warn!("keystore_clear_failed", package = package, error = e),
            },
            Err(e) => warn!("keystore_clear_failed", package = package, error = e),
        }
    }
}
