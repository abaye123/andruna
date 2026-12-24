//! Google services in sysd (ADR 0004, ADR 0180, ADR 0181, ADR 0182): the
//! Google account, its master token and the tier.
//!
//! - The account manager of the system server keeps no accounts: every
//!   operation comes here on the broker channel
//!   ([`andruna_ipc::broker::Call::Account`]) and is answered from the
//!   [`store::AccountStore`], encrypted with DPAPI for the Windows user.
//! - Who may do what is decided here, from the caller sysd identified: the
//!   broker's caller is the app the system server took from the Binder
//!   caller's uid, which sysd assigned from the process's AppContainer; sysd
//!   checks that the uid is the package's and reads the package's signing
//!   certificates from its own package store. Only microG, by its package
//!   name and its signing certificate (the pin's `signer`), is the Google
//!   account's authenticator: it alone adds the account (the master token
//!   is its password), reads and changes it. An app reads only the scoped
//!   tokens kept for its own package, never the master token.
//! - The tier is microG unless the user chose "No Google services"
//!   ([`GoogleServices::set_tier`], [`tier`]). A sign-in shows microG while
//!   it runs and turns tier 1 on when the account is added.
//! - One Google account. Signing out removes the account and its tokens,
//!   stops microG and deletes microG's check-in state; microG stays on
//!   ([`GoogleServices::sign_out`]).
//! - The management app sees the e-mail address, the picture, the tier and
//!   the sign-in state ([`andruna_ipc::proto::GoogleAccountState`]); never
//!   a token.
//!
//! Nothing here connects to a server: the sign-in is Google's page shown
//! by microG's own sign-in screen (ADR 0180), and microG talks to Google.

pub mod signin;
pub mod store;
pub mod tier;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use andruna_ipc::account::{self, Account, Secret, visibility};
use andruna_ipc::broker::{Caller, ErrorCode, Reply};
use andruna_ipc::proto::google::tier as tiers;
use andruna_ipc::proto::{GoogleAccountState, SignInOutcome, SignInState};

use crate::{info, warn};

/// microG's package name (its GmsCore).
pub const MICROG_PACKAGE: &str = "com.google.android.gms";

/// The account type of Google accounts.
pub const GOOGLE_ACCOUNT_TYPE: &str = "com.google";

/// The system server's own uid (`Process.SYSTEM_UID`) and package.
const SYSTEM_UID: u32 = 1000;
const SYSTEM_PACKAGE: &str = "android";

/// The longest account name kept (an e-mail address).
const MAX_NAME: usize = 320;

/// The package that is the authenticator of Google accounts.
#[derive(Clone, Debug)]
pub struct Authenticator {
    pub package: String,
    /// Its signing certificates' SHA-256 digests (lowercase hex); a package
    /// signed by none of them is not the authenticator.
    pub signers: Vec<String>,
}

impl Authenticator {
    /// microG, as shipped: signed by the certificate `microg.json` pins
    /// (ADR 0178).
    pub fn microg() -> Self {
        Self {
            package: MICROG_PACKAGE.into(),
            signers: vec![crate::microg::pin().signer],
        }
    }
}

/// What sysd knows of an installed package.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Identity {
    /// The Android uid sysd gave it.
    pub uid: Option<u32>,
    /// Its signing certificates' SHA-256 digests (lowercase hex).
    pub signers: Vec<String>,
}

/// Looks up an installed package by name ([`Hooks::identity`]).
pub type IdentityLookup = Box<dyn Fn(&str) -> Option<Identity> + Send + Sync>;

/// What the service needs from the rest of sysd.
pub struct Hooks {
    /// The installed package of this name, if any: also one hidden from
    /// the framework (microG while Google services are off), so that a
    /// sign-in can find microG to show it.
    pub identity: IdentityLookup,
    /// A package's data directory (the guest tree mounted as `/`).
    pub data_dir: Box<dyn Fn(&str) -> PathBuf + Send + Sync>,
    /// Keeps a package's data from being saved or restored (ADR 0263): the
    /// user may have installed microG as an app of their own.
    pub hold_data: crate::backup::HoldData,
    /// Stops a package's process and waits for it to end.
    pub stop: Box<dyn Fn(&str) + Send + Sync>,
}

/// Shows Google's sign-in page (ADR 0180). [`SignInDriver::start`] returns
/// at once; when the page closes, the driver calls
/// [`GoogleServices::sign_in_closed`].
pub trait SignInDriver: Send + Sync {
    fn start(&self) -> Result<(), String>;
    /// Closes the page; the driver still reports the close.
    fn cancel(&self);
    /// Hears the steps of the WebView of the sign-in that is on; `None`
    /// without one.
    fn steps(&self) -> Option<crate::apps::SignInSink> {
        None
    }
}

/// Who a broker caller is to the account store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    /// The system server itself.
    System,
    /// The Google account's authenticator (microG).
    Authenticator,
    /// Any other installed app.
    App,
}

#[derive(Default)]
struct State {
    seq: u32,
    sign_in: SignInState,
    outcome: SignInOutcome,
    message: String,
}

/// Lets the user choose one of the accounts with these names for a
/// package: its index. Without names it says why there is none.
pub type AccountChooser = Box<dyn Fn(&str, &[String]) -> Option<usize> + Send + Sync>;

type Listener = Box<dyn Fn(bool) + Send + Sync>;
type Sink = Box<dyn Fn() + Send + Sync>;

/// The Google account, the tier and the sign-in.
pub struct GoogleServices {
    system_dir: PathBuf,
    store: store::AccountStore,
    authenticator: Authenticator,
    hooks: Hooks,
    state: Mutex<State>,
    changed: Condvar,
    driver: Mutex<Option<Arc<dyn SignInDriver>>>,
    microg_listener: Mutex<Option<Listener>>,
    accounts_changed: Mutex<Option<Sink>>,
    chooser: std::sync::OnceLock<AccountChooser>,
}

/// The time as microG keeps a token's end: seconds since 1970.
fn now_s() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn error(code: ErrorCode, message: impl Into<String>) -> Reply {
    Reply::error(code, message)
}

fn answer(r: account::Response) -> Reply {
    Reply::Account(r.encode())
}

fn io_error(e: std::io::Error) -> Reply {
    error(ErrorCode::Io, format!("cannot keep the account: {e}"))
}

/// microG's check-in state in its data directory: the `checkin` shared
/// preferences of its credential and device protected storage.
pub fn checkin_files(data: &Path) -> Vec<PathBuf> {
    ["user", "user_de"]
        .iter()
        .map(|base| {
            data.join("data")
                .join(base)
                .join("0")
                .join(MICROG_PACKAGE)
                .join("shared_prefs")
                .join("checkin.xml")
        })
        .collect()
}

impl GoogleServices {
    /// The service with its files in `system_dir` (sysd's `system\`).
    pub fn new(system_dir: &Path, authenticator: Authenticator, hooks: Hooks) -> Arc<Self> {
        Arc::new(Self {
            system_dir: system_dir.to_path_buf(),
            store: store::AccountStore::new(system_dir),
            authenticator,
            hooks,
            state: Mutex::new(State::default()),
            changed: Condvar::new(),
            driver: Mutex::new(None),
            microg_listener: Mutex::new(None),
            accounts_changed: Mutex::new(None),
            chooser: std::sync::OnceLock::new(),
        })
    }

    /// Shows the sign-in page through `driver` (ADR 0180).
    pub fn set_driver(&self, driver: Arc<dyn SignInDriver>) {
        *self.driver.lock().unwrap_or_else(|e| e.into_inner()) = Some(driver);
    }

    /// Told whether microG is to be enabled, at every change: while tier 1
    /// is on or a sign-in runs. The supervisor shows or hides the microG
    /// packages from it, before a sign-in's screen starts.
    pub fn set_microg_listener(&self, f: Listener) {
        *self
            .microg_listener
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(f);
    }

    /// Told when the accounts change without a call of the system server
    /// (a sign-out): the broker sends `AccountsChanged`.
    pub fn set_accounts_changed_sink(&self, f: Sink) {
        *self
            .accounts_changed
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(f);
    }

    /// What asks the user which account an app gets; kept from the first
    /// call.
    pub fn set_chooser(&self, f: AccountChooser) {
        let _ = self.chooser.set(f);
    }

    /// Fails while the account's file cannot be read.
    pub fn accounts_ready(&self) -> std::io::Result<()> {
        self.store.ready()
    }

    /// [`store::AccountStore::forget_package`].
    pub fn forget_package(&self, package: &str) -> std::io::Result<()> {
        self.store.forget_package(package)
    }

    /// The user chooses an account for `package` among those `fits`
    /// allows; with none signed in, after Google's sign-in.
    fn choose_account(
        &self,
        package: &str,
        wants_google: bool,
        fits: impl Fn(&Account) -> bool,
    ) -> Result<Option<Account>, Reply> {
        let Some(chooser) = self.chooser.get().filter(|_| wants_google) else {
            return Ok(None);
        };
        if self.tier() != tiers::MICROG {
            // The user has no Google services: no app gets their account.
            info!("account_not_offered", package = package, reason = "tier");
            return Ok(None);
        }
        let asker = (self.hooks.identity)(package);
        let mut waited = false;
        let chosen = loop {
            let mut offered = self.store.accounts();
            offered.retain(|a| a.account_type == GOOGLE_ACCOUNT_TYPE && fits(a));
            if !offered.is_empty() {
                let names: Vec<String> = offered.iter().map(|a| a.name.clone()).collect();
                break chooser(package, &names).and_then(|i| offered.into_iter().nth(i));
            }
            if self.has_account() {
                // One account at a time, and the app wants another one.
                chooser(package, &[]);
                break None;
            }
            if waited || !self.can_sign_in() {
                break None;
            }
            let (outcome, own) = self.sign_in_until_ended();
            if outcome != SignInOutcome::SignedIn {
                break None;
            }
            if own {
                break self.google_account().filter(&fits);
            }
            // The user signed in for something else: they are asked
            // whether this app gets the account.
            waited = true;
        };
        info!(
            "account_choice",
            package = package,
            chosen = chosen.is_some()
        );
        let Some(account) = chosen else {
            return Ok(None);
        };
        Ok(self.show_to(&account, package, asker)?.then_some(account))
    }

    /// `package`, which was `asker` when the user was asked, sees `account`
    /// from now on. False when one of them is gone meanwhile.
    fn show_to(
        &self,
        account: &Account,
        package: &str,
        asker: Option<Identity>,
    ) -> Result<bool, Reply> {
        // The user may have signed out meanwhile, or uninstalled the app: the
        // package is gone before what is kept for it is forgotten, so one
        // still there is forgotten later.
        self.store
            .with(|a| match a.get_mut(account) {
                Some(e) if asker.is_some() && (self.hooks.identity)(package) == asker => {
                    let new = !e.visible_to(package);
                    if new {
                        e.show_to(package);
                    }
                    (true, new)
                }
                _ => (false, false),
            })
            .map_err(io_error)
    }

    /// The user chose `account` for the app of `package` and `uid` among
    /// the accounts of apps too ([`crate::accounts`]).
    pub(crate) fn chosen(&self, account: &Account, package: &str, uid: u32) -> Result<bool, Reply> {
        let asker = (self.hooks.identity)(package).filter(|i| i.uid == Some(uid));
        self.show_to(account, package, asker)
    }

    /// The account the user may give apps: none without Google services.
    pub(crate) fn offered(&self) -> Option<Account> {
        self.google_account()
            .filter(|_| self.tier() == tiers::MICROG)
    }

    /// The Google account, with the packages the user chose it for.
    pub fn seen_by(&self) -> Option<(Account, Vec<String>)> {
        let account = self.google_account()?;
        let packages = self.store.read(|a| {
            let tokens = a.get(&account).map(|e| e.tokens.keys());
            tokens
                .into_iter()
                .flatten()
                .filter(|(_, t)| t == store::VISIBLE)
                .map(|(p, _)| p.clone())
                .collect()
        });
        Some((account, packages))
    }

    /// Tells the system server that the accounts changed.
    pub(crate) fn tell_accounts_changed(&self) {
        if let Some(f) = &*self
            .accounts_changed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
        {
            f();
        }
    }

    /// The tier kept on disk: the user's choice, else microG.
    pub fn tier(&self) -> u8 {
        tier::get(&self.system_dir)
    }

    /// The user's choice on the management app's Google page: microG
    /// ([`tiers::MICROG`]) or no Google services ([`tiers::NONE`]). Kept,
    /// then applied at once through the microG listener. Turning microG
    /// off cancels a running sign-in; a signed-in account is kept (it is
    /// unused while microG is off).
    pub fn set_tier(&self, t: u8) -> Result<GoogleAccountState, String> {
        if t != tiers::NONE && t != tiers::MICROG {
            return Err(format!("not a tier: {t}"));
        }
        let running =
            self.state.lock().unwrap_or_else(|e| e.into_inner()).sign_in == SignInState::Running;
        if t == tiers::NONE && running {
            if let Some(d) = &*self.driver.lock().unwrap_or_else(|e| e.into_inner()) {
                d.cancel();
            }
            info!("google_sign_in_cancelled");
        }
        tier::set(&self.system_dir, t).map_err(|e| format!("the tier: {e}"))?;
        info!("google_tier_set", tier = t);
        self.update(|s| {
            if t == tiers::NONE && running {
                s.sign_in = SignInState::Idle;
                s.outcome = SignInOutcome::Cancelled;
                s.message.clear();
            }
        });
        Ok(self.state())
    }

    /// Whether microG is to be enabled: tier 1, or a sign-in runs.
    pub fn microg_enabled(&self) -> bool {
        self.tier() == tiers::MICROG
            || self.state.lock().unwrap_or_else(|e| e.into_inner()).sign_in == SignInState::Running
    }

    /// For a microG process that starts now: hears how far its sign-in
    /// page came when the process is a sign-in's, else `None`.
    pub fn sign_in_steps(&self) -> Option<crate::apps::SignInSink> {
        let driver = self
            .driver
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        driver?.steps()
    }

    fn google_account(&self) -> Option<Account> {
        self.store
            .accounts()
            .into_iter()
            .find(|a| a.account_type == GOOGLE_ACCOUNT_TYPE)
    }

    /// The state for the management app.
    pub fn state(&self) -> GoogleAccountState {
        let email = self.google_account().map(|a| a.name).unwrap_or_default();
        let tier = self.tier();
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        GoogleAccountState {
            seq: s.seq,
            tier,
            sign_in: s.sign_in,
            outcome: s.outcome,
            email,
            avatar_png: Vec::new(),
            message: s.message.clone(),
        }
    }

    /// The state once its `seq` is past `after`, or after `timeout`.
    pub fn wait(&self, after: u32, timeout: Duration) -> GoogleAccountState {
        let until = Instant::now() + timeout;
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while s.seq == after {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            s = self
                .changed
                .wait_timeout(s, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        drop(s);
        self.state()
    }

    /// Changes the state, wakes the waiters and tells the microG listener.
    fn update(&self, f: impl FnOnce(&mut State)) {
        {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            f(&mut s);
            s.seq = s.seq.wrapping_add(1);
        }
        self.changed.notify_all();
        let on = self.microg_enabled();
        if let Some(l) = &*self
            .microg_listener
            .lock()
            .unwrap_or_else(|e| e.into_inner())
        {
            l(on);
        }
    }

    fn end_sign_in(&self, outcome: SignInOutcome, message: String) {
        self.update(|s| {
            s.sign_in = SignInState::Idle;
            s.outcome = outcome;
            s.message = message;
        });
    }

    /// Opens Google's sign-in page. Answers at once: running, or why it
    /// cannot (signed in already, no microG, no sign-in page).
    pub fn begin_sign_in(&self) -> GoogleAccountState {
        self.open_sign_in().0
    }

    /// [`Self::begin_sign_in`], and whether this call opened the page.
    fn open_sign_in(&self) -> (GoogleAccountState, bool) {
        if self.google_account().is_some() {
            self.update(|s| {
                s.outcome = SignInOutcome::Failed;
                s.message = "a Google account is signed in; sign out first".into();
            });
            return (self.state(), false);
        }
        let running = |s: &SignInState| *s == SignInState::Running;
        if running(&self.state.lock().unwrap_or_else(|e| e.into_inner()).sign_in) {
            return (self.state(), false);
        }
        if (self.hooks.identity)(&self.authenticator.package).is_none() {
            self.end_sign_in(SignInOutcome::Unavailable, "microG is not installed".into());
            return (self.state(), false);
        }
        let driver = self
            .driver
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(driver) = driver else {
            self.end_sign_in(
                SignInOutcome::Unavailable,
                "this sysd cannot show the sign-in page".into(),
            );
            return (self.state(), false);
        };
        // microG is enabled for the sign-in (the listener hears it) before
        // its sign-in screen starts.
        let mut own = false;
        self.update(|s| {
            // Two callers at once: one of them opens the page.
            own = !running(&s.sign_in);
            if own {
                s.sign_in = SignInState::Running;
                s.message.clear();
            }
        });
        if !own {
            return (self.state(), false);
        }
        info!("google_sign_in_started");
        if let Err(e) = driver.start() {
            warn!("google_sign_in_failed", reason = e);
            self.end_sign_in(SignInOutcome::Failed, e);
        }
        (self.state(), true)
    }

    /// Whether [`Self::begin_sign_in`] has a page to open.
    pub fn can_sign_in(&self) -> bool {
        self.driver
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
            && (self.hooks.identity)(&self.authenticator.package).is_some()
    }

    /// Whether a Google account is signed in.
    pub fn has_account(&self) -> bool {
        self.google_account().is_some()
    }

    /// [`Self::begin_sign_in`], or the sign-in that runs already, until it
    /// ended (for an app that opened Android's "add an account" page).
    pub fn sign_in_and_wait(&self) -> SignInOutcome {
        self.sign_in_until_ended().0
    }

    /// [`Self::sign_in_and_wait`], and whether this call opened the page.
    fn sign_in_until_ended(&self) -> (SignInOutcome, bool) {
        let (mut s, own) = self.open_sign_in();
        while s.sign_in == SignInState::Running {
            s = self.wait(s.seq, Duration::from_secs(60));
        }
        (s.outcome, own)
    }

    /// Closes a running sign-in: it ends as cancelled.
    pub fn cancel_sign_in(&self) -> GoogleAccountState {
        let running =
            self.state.lock().unwrap_or_else(|e| e.into_inner()).sign_in == SignInState::Running;
        if running {
            if let Some(d) = &*self.driver.lock().unwrap_or_else(|e| e.into_inner()) {
                d.cancel();
            }
            self.end_sign_in(SignInOutcome::Cancelled, String::new());
            info!("google_sign_in_cancelled");
        }
        self.state()
    }

    /// The driver's report that the sign-in page closed: with `error` (how
    /// and why) it failed; without, and without an account, the user cancelled. An
    /// account added meanwhile already ended it as signed in.
    pub fn sign_in_closed(&self, error: Option<(SignInOutcome, String)>) {
        let running =
            self.state.lock().unwrap_or_else(|e| e.into_inner()).sign_in == SignInState::Running;
        if !running {
            return;
        }
        match error {
            Some((outcome, e)) => {
                warn!("google_sign_in_failed", reason = e);
                self.end_sign_in(outcome, e);
            }
            None => {
                info!("google_sign_in_cancelled");
                self.end_sign_in(SignInOutcome::Cancelled, String::new());
            }
        }
    }

    /// Signs out: the Google account, its master token and every token
    /// issued for it go, microG stops and its check-in state is deleted.
    /// The tier stays as it is (ADR 0182): microG starts again, without an
    /// account, when an app uses it. Every step is tried; the first
    /// failure is returned after the others ran.
    ///
    /// While microG's data is being saved or restored nothing is done: the
    /// check-in state could not be deleted.
    pub fn sign_out(&self) -> Result<GoogleAccountState, String> {
        let _data = (self.hooks.hold_data)(&self.authenticator.package).map_err(|n| {
            warn!("google_sign_out_refused", why = n.why);
            n.why
        })?;
        let mut first: Option<String> = None;
        let mut fail = |what: &str, e: &dyn std::fmt::Display| {
            warn!("google_sign_out_step_failed", step = what, error = e);
            first.get_or_insert_with(|| format!("{what}: {e}"));
        };
        if self.state.lock().unwrap_or_else(|e| e.into_inner()).sign_in == SignInState::Running
            && let Some(d) = &*self.driver.lock().unwrap_or_else(|e| e.into_inner())
        {
            d.cancel();
        }
        (self.hooks.stop)(&self.authenticator.package);
        let removed = self.store.with(|a| {
            let before = a.len();
            a.retain(|k, _| k.account_type != GOOGLE_ACCOUNT_TYPE);
            let n = before - a.len();
            (n, n > 0)
        });
        let removed = match removed {
            Ok(n) => n,
            Err(e) => {
                fail("the account", &e);
                // The file is the account: delete it rather than keep it.
                if let Err(e) = self.store.clear() {
                    fail("the account file", &e);
                }
                0
            }
        };
        let data = (self.hooks.data_dir)(&self.authenticator.package);
        for f in checkin_files(&data) {
            match std::fs::remove_file(&f) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => fail("microG's check-in state", &e),
            }
        }
        self.update(|s| {
            s.sign_in = SignInState::Idle;
            s.outcome = SignInOutcome::None;
            s.message.clear();
        });
        self.tell_accounts_changed();
        info!("google_signed_out", accounts_removed = removed);
        match first {
            None => Ok(self.state()),
            Some(e) => Err(e),
        }
    }

    fn role(&self, caller: &Caller) -> Option<Role> {
        if caller.package == SYSTEM_PACKAGE {
            return (caller.uid == SYSTEM_UID).then_some(Role::System);
        }
        let id = (self.hooks.identity)(&caller.package)?;
        if id.uid.is_some_and(|u| u != caller.uid) {
            return None;
        }
        let signed = id.signers.iter().any(|s| {
            self.authenticator
                .signers
                .iter()
                .any(|a| a.eq_ignore_ascii_case(s))
        });
        Some(if caller.package == self.authenticator.package && signed {
            Role::Authenticator
        } else {
            Role::App
        })
    }

    /// Answers an account manager call of the broker channel for `caller`.
    pub fn call(&self, caller: &Caller, request: &Secret) -> Reply {
        let req = match account::Request::decode(request.expose()) {
            Ok(r) => r,
            Err(e) => {
                return error(
                    ErrorCode::Invalid,
                    format!("malformed account request: {e}"),
                );
            }
        };
        let Some(role) = self.role(caller) else {
            return error(
                ErrorCode::Denied,
                format!(
                    "{} is not an installed package with that uid",
                    caller.package
                ),
            );
        };
        let auth = role == Role::Authenticator;
        let google = |a: &Account| a.account_type == GOOGLE_ACCOUNT_TYPE;
        let not_google = || {
            error(
                ErrorCode::Unsupported,
                "only Google accounts are kept (ADR 0181)",
            )
        };
        let denied = || {
            error(
                ErrorCode::Denied,
                "only the account's authenticator may do this",
            )
        };
        match req {
            account::Request::List => {
                // Without granted visibility an app sees no account
                // (Android 8 and later): the user chose it for the app.
                // Without Google services the device has none.
                let off = role == Role::App && self.tier() != tiers::MICROG;
                let v = self.store.read(|a| {
                    a.iter()
                        .filter(|(k, e)| {
                            google(k)
                                && !off
                                && (role != Role::App || e.visible_to(&caller.package))
                        })
                        .map(|(k, _)| k.clone())
                        .collect()
                });
                answer(account::Response::Accounts(v))
            }
            account::Request::Choose { accounts, types } => {
                if role == Role::System {
                    return error(ErrorCode::Denied, "an account is chosen for an app");
                }
                let wants_google = types
                    .as_ref()
                    .is_none_or(|t| t.iter().any(|t| t == GOOGLE_ACCOUNT_TYPE))
                    && accounts.as_ref().is_none_or(|a| a.iter().any(google));
                let fits = |a: &Account| accounts.as_ref().is_none_or(|v| v.contains(a));
                match self.choose_account(&caller.package, wants_google, fits) {
                    Ok(a) => answer(account::Response::Accounts(a.into_iter().collect())),
                    Err(r) => r,
                }
            }
            account::Request::Add {
                account,
                password,
                user_data,
            } => {
                if !google(&account) {
                    return not_google();
                }
                if !auth {
                    return denied();
                }
                if account.name.is_empty() || account.name.len() > MAX_NAME {
                    return error(ErrorCode::Invalid, "not an account name");
                }
                let added = self.store.with(|a| {
                    if a.contains_key(&account) {
                        return (Err("the account exists"), false);
                    }
                    if a.keys().any(google) {
                        return (
                            Err("one Google account is kept; the user signs out first"),
                            false,
                        );
                    }
                    let e = store::Entry {
                        password,
                        user_data: user_data.into_iter().collect(),
                        tokens: Default::default(),
                    };
                    a.insert(account, e);
                    (Ok(()), true)
                });
                match added {
                    Ok(Ok(())) => {
                        self.signed_in();
                        answer(account::Response::Done)
                    }
                    Ok(Err(why)) => error(ErrorCode::Invalid, why),
                    Err(e) => io_error(e),
                }
            }
            account::Request::Remove { account } => {
                if !google(&account) {
                    return not_google();
                }
                if !auth {
                    return denied();
                }
                match self.store.with(|a| {
                    let had = a.remove(&account).is_some();
                    (had, had)
                }) {
                    Ok(true) => {
                        info!("google_account_removed_by_authenticator");
                        answer(account::Response::Done)
                    }
                    Ok(false) => error(ErrorCode::NotFound, "no such account"),
                    Err(e) => io_error(e),
                }
            }
            account::Request::Get { account, key } => {
                if !google(&account) {
                    return not_google();
                }
                if !auth {
                    return denied();
                }
                let v = self.store.read(|a| {
                    a.get(&account).map(|e| {
                        if key.is_empty() {
                            Some(e.password.clone()).filter(|p| !p.is_empty())
                        } else {
                            e.user_data.get(&key).cloned()
                        }
                    })
                });
                match v {
                    Some(v) => answer(account::Response::Value(v)),
                    None => error(ErrorCode::NotFound, "no such account"),
                }
            }
            account::Request::Set {
                account,
                key,
                value,
            } => {
                if !google(&account) {
                    return not_google();
                }
                if !auth {
                    return denied();
                }
                match self.store.with(|a| match a.get_mut(&account) {
                    None => (false, false),
                    Some(e) => {
                        if key.is_empty() {
                            e.password = value.unwrap_or_default();
                        } else {
                            match value {
                                Some(v) => {
                                    e.user_data.insert(key, v);
                                }
                                None => {
                                    e.user_data.remove(&key);
                                }
                            }
                        }
                        (true, true)
                    }
                }) {
                    Ok(true) => answer(account::Response::Done),
                    Ok(false) => error(ErrorCode::NotFound, "no such account"),
                    Err(e) => io_error(e),
                }
            }
            account::Request::Token {
                account,
                token_type,
                package,
            } => {
                if !google(&account) {
                    return not_google();
                }
                if !(auth || (role == Role::App && caller.package == package)) {
                    return error(
                        ErrorCode::Denied,
                        "an app reads only the tokens issued for it",
                    );
                }
                if token_type == store::VISIBLE {
                    return answer(account::Response::Value(None));
                }
                let now = now_s();
                let key = (package, token_type);
                let kept = self.store.read(|a| {
                    a.get(&account)
                        .map(|e| (e.any_expired(now), e.tokens.get(&key).cloned()))
                });
                match kept {
                    None => return error(ErrorCode::NotFound, "no such account"),
                    Some((false, v)) => return answer(account::Response::Value(v)),
                    Some((true, _)) => {}
                }
                // A token ended: it goes from the file too.
                match self.store.with(|a| match a.get_mut(&account) {
                    None => (None, false),
                    Some(e) => {
                        let dropped = e.drop_expired(now);
                        (Some(e.tokens.get(&key).cloned()), dropped)
                    }
                }) {
                    Ok(Some(v)) => answer(account::Response::Value(v)),
                    Ok(None) => error(ErrorCode::NotFound, "no such account"),
                    Err(e) => io_error(e),
                }
            }
            account::Request::SetToken {
                account,
                token_type,
                package,
                token,
            } => {
                if !google(&account) {
                    return not_google();
                }
                if !(auth || (role == Role::App && caller.package == package)) {
                    return error(
                        ErrorCode::Denied,
                        "an app keeps only the tokens issued for it",
                    );
                }
                if !andruna_ipc::is_valid_package_name(&package) {
                    return error(ErrorCode::Invalid, "not a package name");
                }
                if token_type == store::VISIBLE {
                    return error(ErrorCode::Invalid, "not a token type");
                }
                match self.store.with(|a| match a.get_mut(&account) {
                    None => (false, false),
                    Some(e) => {
                        e.drop_expired(now_s());
                        match token {
                            Some(t) => e.set_token(package, token_type, t),
                            None => {
                                e.tokens.remove(&(package, token_type));
                            }
                        }
                        (true, true)
                    }
                }) {
                    Ok(true) => answer(account::Response::Done),
                    Ok(false) => error(ErrorCode::NotFound, "no such account"),
                    Err(e) => io_error(e),
                }
            }
            account::Request::Invalidate {
                account_type,
                token,
            } => {
                if account_type != GOOGLE_ACCOUNT_TYPE {
                    return not_google();
                }
                if role == Role::System {
                    return denied();
                }
                let own = caller.package.clone();
                match self.store.with(|a| {
                    let mut n = 0;
                    for (acc, e) in a.iter_mut() {
                        if acc.account_type != GOOGLE_ACCOUNT_TYPE {
                            continue;
                        }
                        let before = e.tokens.len();
                        e.tokens.retain(|(pkg, ty), t| {
                            t != &token || (!auth && pkg != &own) || ty == store::VISIBLE
                        });
                        n += before - e.tokens.len();
                    }
                    ((), n > 0)
                }) {
                    Ok(()) => answer(account::Response::Done),
                    Err(e) => io_error(e),
                }
            }
            account::Request::Visibility { account, package } => {
                if role == Role::App {
                    return denied();
                }
                answer(account::Response::Number(
                    self.visibility(&account, &package),
                ))
            }
            // The user alone says which app sees the account (ADR 0238).
            account::Request::SetVisibility { .. } => match role {
                Role::App => denied(),
                _ => answer(account::Response::Number(0)),
            },
            account::Request::Packages { account } => {
                if role == Role::App {
                    return denied();
                }
                let seen = self.seen_by().filter(|(a, _)| *a == account);
                let v = seen.map(|(_, p)| p).unwrap_or_default();
                let v = v.into_iter().map(|p| (p, visibility::USER_MANAGED_VISIBLE));
                answer(account::Response::Packages(v.collect()))
            }
            account::Request::AccountsFor { package, .. } => {
                if role == Role::App {
                    return denied();
                }
                let v = self.google_account().map(|a| {
                    let v = self.visibility(&a, &package);
                    (a, v)
                });
                answer(account::Response::Visibilities(v.into_iter().collect()))
            }
            account::Request::AddVisible {
                account,
                password,
                user_data,
                ..
            } => self.call(
                caller,
                &account::Request::Add {
                    account,
                    password,
                    user_data,
                }
                .encode(),
            ),
            // Its name is Google's; it had no other.
            account::Request::PreviousName { account } => {
                if role == Role::App && !self.sees(&account, &caller.package) {
                    return error(ErrorCode::NotFound, "no such account");
                }
                answer(account::Response::Value(None))
            }
            _ => error(ErrorCode::Unsupported, "not for a Google account"),
        }
    }

    /// Whether the user chose `account` for `package`.
    fn sees(&self, account: &Account, package: &str) -> bool {
        self.store
            .read(|a| a.get(account).is_some_and(|e| e.visible_to(package)))
    }

    fn visibility(&self, account: &Account, package: &str) -> u32 {
        if package == self.authenticator.package {
            visibility::VISIBLE
        } else if self.sees(account, package) {
            visibility::USER_MANAGED_VISIBLE
        } else {
            visibility::USER_MANAGED_NOT_VISIBLE
        }
    }

    /// The authenticator added the Google account: the sign-in (if one
    /// ran) ended well and tier 1 is on (signing in turns microG on when
    /// the user had turned it off).
    fn signed_in(&self) {
        if tier::chosen(&self.system_dir) == Some(tiers::NONE)
            && let Err(e) = tier::set(&self.system_dir, tiers::MICROG)
        {
            warn!("google_tier_not_kept", error = e);
        }
        info!("google_signed_in");
        self.end_sign_in(SignInOutcome::SignedIn, String::new());
    }
}

#[cfg(test)]
mod tests;
