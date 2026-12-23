//! Saved passwords (ADR 0208): the sign-ins the user saved, offered under
//! the sign-in fields of the app they belong to.
//!
//! The system server's `autofill` service finds the fields and tells sysd
//! where the list goes ([`Request::Offer`]), what the user typed when the
//! form ended ([`Request::Save`]) and fills what it gets back. Everything
//! about the passwords is here: the store ([`store`]), whose sign-in is
//! whose, the list on the screen, Windows Hello and the question to save.
//!
//! A sign-in belongs to a package and the certificates it is signed with,
//! both from sysd's own record of the installed package. An app learns
//! nothing about the sign-ins of another: it is answered as if there were
//! none.
//!
//! Passwords and user names are [`Secret`]s here and never logged.

mod place;
pub mod store;

use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use andruna_compositor::geom::Rect;
use andruna_ipc::account::Secret;
use andruna_ipc::broker::{Caller, ErrorCode as BrokerError, Reply, hello};
use andruna_ipc::passwords::{self, Request, Response};
use andruna_ipc::{
    DialogBody, ErrorCode, PasswordApp, PasswordOwner, PasswordsRequest, PasswordsResponse,
    SavePasswordDialog, SavedSignIn, SignInOfferDialog, choice,
};

use crate::dialogs::{Dialogs, RequestError};
use crate::hello::HelloService;
use crate::{info, warn};

pub use place::on_screen;
use store::{App, PasswordStore, Passwords, SignIn};

/// How long a verification holds for the sign-ins of the same app.
pub const VERIFIED_FOR: Duration = Duration::from_secs(5 * 60);

/// How long a copied password stays on the clipboard.
pub const COPIED_FOR: Duration = Duration::from_secs(60);

/// How often the place of a list on the screen is looked at again.
const TICK: Duration = Duration::from_millis(100);

/// How long one list may stand before it is taken away.
const OFFER_LIMIT: Duration = Duration::from_secs(30 * 60);

/// How long the question to save waits for the user.
const SAVE_LIMIT: Duration = Duration::from_secs(10 * 60);

/// The most sign-ins of one app that are offered.
const MAX_OFFERED: usize = 100;

/// Longer values are no user name and no password a person signs in with.
const MAX_USER: usize = 1024;
const MAX_PASSWORD: usize = 4096;

/// The most characters of an app's name that are kept and shown: the app
/// writes its name, in any length.
const MAX_LABEL: usize = 200;

/// What the service needs of the rest of sysd.
#[allow(clippy::type_complexity)] // Each is one function, said here.
pub struct Hooks {
    /// The uid and the signing certificates of an installed package.
    pub identity: Box<dyn Fn(&str) -> Option<Identity> + Send + Sync>,
    /// Whether the installed package took over from one signed with these
    /// certificates (a rotated signing key, proved by its lineage).
    pub rotated_from: Box<dyn Fn(&str, &[String]) -> bool + Send + Sync>,
    /// The label of a package.
    pub label: Box<dyn Fn(&str) -> String + Send + Sync>,
    /// Where a list at this place in the app's window goes on the screen;
    /// `None` while the app's window is not in front or the place is not in
    /// it.
    pub place: Box<dyn Fn(&str, &passwords::Rect, bool) -> Option<Rect> + Send + Sync>,
    /// Puts a password on the clipboard, out of its history; the sequence
    /// number to take it away with.
    pub copy: Box<dyn Fn(&Secret) -> io::Result<u32> + Send + Sync>,
    /// Empties the clipboard if that is still the last thing on it.
    pub clear_copy: Box<dyn Fn(u32) + Send + Sync>,
    /// Shows a text of sysd's (its key) over the window of a package.
    pub notice: Box<dyn Fn(&str, &str) + Send + Sync>,
}

/// An installed package, from sysd's record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub uid: u32,
    pub signers: Vec<String>,
}

type Changed = Box<dyn Fn() + Send + Sync>;

/// The label and the icon (a PNG) of an installed package in a locale.
pub type Describe<'a> = &'a dyn Fn(&str, &str) -> (String, String);

/// The list of one app.
struct Offer {
    request: u32,
    at: passwords::Rect,
    since: Instant,
    /// The app process that asked, if it is known.
    asker: Option<u32>,
    /// The manager has it now; not while the app is behind another window.
    shown: bool,
}

#[derive(Default)]
struct State {
    /// One list per package at a time.
    offers: HashMap<String, Offer>,
    /// The list each package withdrew last: the withdrawal may come before
    /// the offer, which is another call.
    withdrawn: HashMap<String, u32>,
    /// The question to save that stands, per package: a newer one replaces
    /// it.
    asking: HashMap<String, u64>,
    next_question: u64,
    /// When the user was last verified for an app, and with which signers.
    verified: HashMap<String, (Vec<String>, Instant)>,
    /// The clipboard's sequence number after a copy not cleared yet.
    copied: Option<u32>,
}

pub struct PasswordService {
    store: PasswordStore,
    dialogs: Arc<Dialogs>,
    hello: Arc<HelloService>,
    hooks: Hooks,
    state: Mutex<State>,
    /// An offer was placed, moved or withdrawn.
    moved: Condvar,
    /// Told when the switch changes.
    changed: Mutex<Option<Changed>>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// A user name as it is kept: text, without the spaces around it.
fn clean_user(user: &Secret) -> Option<Secret> {
    let s = std::str::from_utf8(user.expose()).ok()?.trim();
    (s.len() <= MAX_USER && !s.contains(['\n', '\r', '\0'])).then(|| Secret::from(s))
}

fn valid_password(p: &Secret) -> bool {
    !p.is_empty() && p.len() <= MAX_PASSWORD && std::str::from_utf8(p.expose()).is_ok()
}

/// An app's name as it is kept and shown beside a sign-in: short, and
/// without characters that break the line or turn the text around it.
pub fn clean_label(label: &str, package: &str) -> String {
    let turns = |c: char| {
        matches!(c, '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{2028}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}' | '\u{FEFF}')
    };
    let clean = |s: &str| -> String {
        let s: String = s
            .chars()
            .filter(|c| !turns(*c))
            .map(|c| if c.is_control() { ' ' } else { c })
            .take(MAX_LABEL)
            .collect();
        s.trim().to_string()
    };
    let l = clean(label);
    if l.is_empty() { clean(package) } else { l }
}

fn text_of(s: &Secret) -> String {
    String::from_utf8_lossy(s.expose()).into_owned()
}

impl PasswordService {
    /// The service with its store in `system_dir`.
    pub fn new(
        system_dir: &Path,
        dialogs: Arc<Dialogs>,
        hello: Arc<HelloService>,
        hooks: Hooks,
    ) -> Arc<Self> {
        Arc::new(Self {
            store: PasswordStore::new(system_dir),
            dialogs,
            hello,
            hooks,
            state: Mutex::new(State::default()),
            moved: Condvar::new(),
            changed: Mutex::new(None),
        })
    }

    /// Runs `f` whenever the user switches the feature on or off.
    pub fn set_changed_sink(&self, f: Changed) {
        *self.changed.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether what is kept for `app` is the installed package's, signed
    /// with `signers`.
    fn belongs(&self, app: &App, package: &str, signers: &[String]) -> bool {
        app.package == package
            && !signers.is_empty()
            && !app.signers.is_empty()
            && (app.signers == signers || (self.hooks.rotated_from)(package, &app.signers))
    }

    fn sign_ins(&self, p: &Passwords, package: &str, signers: &[String]) -> Vec<SignIn> {
        let mut v: Vec<SignIn> = p
            .sign_ins
            .iter()
            .filter(|s| self.belongs(&s.app, package, signers))
            .cloned()
            .collect();
        v.sort_by_key(|s| std::cmp::Reverse(s.updated_ms));
        v
    }

    fn may_save(&self, p: &Passwords, package: &str, signers: &[String]) -> bool {
        !p.never
            .iter()
            .any(|(_, a)| self.belongs(a, package, signers))
    }

    // ------------------------------------------------------------------
    // The system server's calls.

    /// Answers the `autofill` service for the app `caller`. Waits for the
    /// user for an offer.
    pub fn call(self: &Arc<Self>, caller: &Caller, request: &Secret) -> Reply {
        // The package is the caller's as sysd's record has it, whatever the
        // call says.
        let id = match (self.hooks.identity)(&caller.package) {
            Some(i) if i.uid == caller.uid => i,
            _ => {
                return Reply::error(
                    BrokerError::Denied,
                    format!("uid {} is not {}", caller.uid, caller.package),
                );
            }
        };
        let request = match Request::decode(request.expose()) {
            Ok(r) => r,
            Err(e) => return Reply::error(BrokerError::Invalid, e.to_string()),
        };
        // What kind of call, never what is in it. A moved list is no news.
        let what = match &request {
            Request::State => Some("state"),
            Request::Offer { .. } => Some("offer"),
            Request::Place { .. } => None,
            Request::Withdraw { .. } => Some("withdraw"),
            Request::Save { .. } => Some("save"),
        };
        if let Some(what) = what {
            info!("password_request", package = caller.package, what = what);
        }
        let response = match request {
            Request::State => self.store.read(|p| Response::State {
                enabled: p.enabled,
                may_save: self.may_save(p, &caller.package, &id.signers),
                count: self.sign_ins(p, &caller.package, &id.signers).len() as u32,
            }),
            Request::Offer { request, at, rtl } => {
                self.offer(&caller.package, &id.signers, request, at, rtl)
            }
            Request::Place { request, at } => {
                if let Some(o) = self.state().offers.get_mut(&caller.package)
                    && o.request == request
                {
                    o.at = at;
                }
                self.moved.notify_all();
                Response::Done
            }
            Request::Withdraw { request } => {
                let unseen = {
                    let mut s = self.state();
                    s.withdrawn.insert(caller.package.clone(), request);
                    s.offers
                        .get(&caller.package)
                        .is_some_and(|o| o.request == request && !o.shown)
                };
                self.end_offer(&caller.package, request);
                if unseen {
                    Response::NotShown
                } else {
                    Response::Done
                }
            }
            Request::Save { user, password } => {
                self.form_ended(&caller.package, &id.signers, &user, password);
                Response::Done
            }
        };
        Reply::Passwords(response.encode())
    }

    fn set_shown(&self, package: &str, request: u32, shown: bool) {
        if let Some(o) = self.state().offers.get_mut(package)
            && o.request == request
        {
            o.shown = shown;
        }
    }

    fn label(&self, package: &str) -> String {
        clean_label(&(self.hooks.label)(package), package)
    }

    fn end_offer(&self, package: &str, request: u32) {
        {
            let mut s = self.state();
            if s.offers.get(package).is_some_and(|o| o.request == request) {
                s.offers.remove(package);
            }
        }
        self.moved.notify_all();
    }

    /// A process of `package` ended: so does the list it asked for.
    pub fn process_ended(&self, package: &str, ended: crate::dialogs::AskerEnded) {
        {
            let mut s = self.state();
            if s.offers
                .get(package)
                .is_some_and(|o| ended.ends(o.asker, o.since))
            {
                s.offers.remove(package);
            }
        }
        self.moved.notify_all();
    }

    /// Where the list `request` of `package` goes now: `None` when it was
    /// withdrawn, `Some(None)` while it cannot be shown.
    fn placed(&self, package: &str, request: u32, rtl: bool) -> Option<Option<Rect>> {
        let at = {
            let s = self.state();
            let o = s.offers.get(package).filter(|o| o.request == request)?;
            o.at
        };
        Some((self.hooks.place)(package, &at, rtl))
    }

    /// Waits until the list has a place and keeps it for a moment (the
    /// window is not being moved, the form does not scroll); `None` when it
    /// was withdrawn.
    fn steady_place(&self, package: &str, request: u32, rtl: bool) -> Option<Rect> {
        let mut last = self.placed(package, request, rtl)?;
        let mut since = Instant::now();
        loop {
            let s = self.state();
            drop(
                self.moved
                    .wait_timeout(s, TICK)
                    .unwrap_or_else(|e| e.into_inner()),
            );
            let now = self.placed(package, request, rtl)?;
            if now != last {
                last = now;
                since = Instant::now();
            } else if since.elapsed() >= TICK
                && let Some(p) = now
            {
                return Some(p);
            }
        }
    }

    fn offer(
        &self,
        package: &str,
        signers: &[String],
        request: u32,
        at: passwords::Rect,
        rtl: bool,
    ) -> Response {
        let sign_ins = self.store.read(|p| {
            if p.enabled {
                self.sign_ins(p, package, signers)
            } else {
                Vec::new()
            }
        });
        if sign_ins.is_empty() {
            return Response::Closed { by_user: false };
        }
        let ids: Vec<u64> = sign_ins.iter().take(MAX_OFFERED).map(|s| s.id).collect();
        let users: Vec<String> = sign_ins
            .iter()
            .take(MAX_OFFERED)
            .map(|s| text_of(&s.user))
            .collect();
        drop(sign_ins);
        {
            let mut s = self.state();
            if s.withdrawn.get(package) == Some(&request) {
                return Response::Closed { by_user: false };
            }
            s.offers.insert(
                package.to_string(),
                Offer {
                    request,
                    at,
                    since: Instant::now(),
                    asker: crate::dialogs::asker(package),
                    shown: false,
                },
            );
        }
        // An older list of the app goes.
        self.moved.notify_all();
        let chosen = self.ask(package, request, rtl, users);
        self.end_offer(package, request);
        let id = match chosen {
            Ok(Some(i)) => match ids.get(i) {
                Some(id) => *id,
                // Not possible: the dialog takes no such answer.
                None => return Response::Closed { by_user: false },
            },
            Ok(None) => return Response::Closed { by_user: true },
            Err(()) => return Response::Closed { by_user: false },
        };
        if !self.verify_for_fill(package, signers) {
            return Response::Closed { by_user: true };
        }
        // As it is now: it may have been deleted or changed meanwhile.
        let found = self.store.read(|p| {
            p.sign_ins
                .iter()
                .find(|s| p.enabled && s.id == id && self.belongs(&s.app, package, signers))
                .map(|s| (s.user.clone(), s.password.clone()))
        });
        match found {
            Some((user, password)) => {
                info!("password_filled", package = package);
                Response::Filled { user, password }
            }
            None => Response::Closed { by_user: false },
        }
    }

    /// Shows the list wherever the field is, until the user chose one
    /// (`Some`) or closed it (`None`); an error when it was withdrawn or
    /// cannot be shown.
    fn ask(
        &self,
        package: &str,
        request: u32,
        rtl: bool,
        users: Vec<String>,
    ) -> Result<Option<usize>, ()> {
        loop {
            let place = self.steady_place(package, request, rtl).ok_or(())?;
            let body = DialogBody::SignInOffer(SignInOfferDialog {
                left: place.left,
                top: place.top,
                width: place.width().max(0) as u32,
                height: place.height().max(0) as u32,
                rtl,
                users: users.clone(),
            });
            let there = || self.placed(package, request, rtl) == Some(Some(place));
            self.set_shown(package, request, true);
            let answer = self
                .dialogs
                .request_while(package, body, OFFER_LIMIT, TICK, there);
            self.set_shown(package, request, false);
            match answer {
                Ok(o) => return Ok(usize::from(o.choice).checked_sub(1)),
                // Moved, or behind another window: shown again in its new
                // place. A withdrawn one has none.
                Err(RequestError::Withdrawn) => {}
                Err(e) => {
                    if e == RequestError::NoHost {
                        warn!("password_offer_no_host", package = package);
                    }
                    return Err(());
                }
            }
        }
    }

    /// Verifies the user before `package` gets a password: not again within
    /// [`VERIFIED_FOR`], and not at all while Windows Hello is not set up
    /// (the user's choice is the consent then).
    fn verify_for_fill(&self, package: &str, signers: &[String]) -> bool {
        if self
            .state()
            .verified
            .get(package)
            .is_some_and(|(s, at)| s == signers && at.elapsed() < VERIFIED_FOR)
        {
            return true;
        }
        if self.hello.not_set_up() {
            return true;
        }
        let label = self.label(package);
        let message = crate::l10n::text(
            crate::l10n::Lang::current(),
            "password_verify_fill",
            &[("app", &label)],
        );
        if self.hello.verify_for_app(package, &message) != hello::VERIFIED {
            return false;
        }
        self.state()
            .verified
            .insert(package.to_string(), (signers.to_vec(), Instant::now()));
        true
    }

    /// A sign-in form of `package` ended: asks whether to save what is new.
    /// Nothing is kept before the answer.
    fn form_ended(
        self: &Arc<Self>,
        package: &str,
        signers: &[String],
        user: &Secret,
        password: Secret,
    ) {
        let Some(user) = clean_user(user) else {
            return;
        };
        if !valid_password(&password) || signers.is_empty() {
            return;
        }
        // Nothing new: the sign-in as it is, or a password without a user
        // name that a sign-in has.
        let (ask, update) = self.store.read(|p| {
            let known = self.sign_ins(p, package, signers);
            let same = known
                .iter()
                .any(|s| s.password == password && (s.user == user || user.is_empty()));
            let update = known.iter().any(|s| s.user == user);
            (
                p.enabled && !same && self.may_save(p, package, signers),
                update,
            )
        });
        if !ask {
            return;
        }
        let question = {
            let mut s = self.state();
            s.next_question += 1;
            let n = s.next_question;
            s.asking.insert(package.to_string(), n);
            n
        };
        let me = self.clone();
        let app = App {
            package: package.to_string(),
            label: self.label(package),
            signers: signers.to_vec(),
        };
        let spawned = std::thread::Builder::new()
            .name("password-save".into())
            .spawn(move || me.ask_to_save(app, user, password, update, question));
        if let Err(e) = spawned {
            warn!("password_question_failed", error = e);
        }
    }

    fn ask_to_save(&self, app: App, user: Secret, password: Secret, update: bool, question: u64) {
        let body = DialogBody::SavePassword(SavePasswordDialog {
            user: text_of(&user),
            update,
        });
        let package = app.package.clone();
        let r = self
            .dialogs
            .request_while(&package, body, SAVE_LIMIT, TICK * 5, || {
                self.state().asking.get(&package) == Some(&question)
            });
        {
            let mut s = self.state();
            if s.asking.get(&package) == Some(&question) {
                s.asking.remove(&package);
            }
        }
        let done = match r.map(|o| o.choice) {
            Ok(choice::PASSWORD_SAVE) => self.keep(app, user, password).map(|()| "password_saved"),
            Ok(choice::PASSWORD_NEVER) => self.never(app).map(|()| "password_never"),
            Ok(_) => return,
            Err(e) => {
                if e == RequestError::NoHost {
                    warn!("password_question_no_host", package = package);
                }
                return;
            }
        };
        match done {
            Ok(event) => info!("password_question_answered", package = package, did = event),
            Err(e) => {
                warn!("password_not_saved", package = package, error = e);
                (self.hooks.notice)(&package, "password_not_saved");
            }
        }
    }

    /// Keeps a sign-in the user agreed to, in place of the app's one with
    /// the same user name.
    fn keep(&self, app: App, user: Secret, password: Secret) -> io::Result<()> {
        self.store.with(|p| {
            let same = p
                .sign_ins
                .iter()
                .position(|s| s.user == user && self.belongs(&s.app, &app.package, &app.signers));
            let id = match same {
                Some(i) => p.sign_ins.remove(i).id,
                None => p.new_id(),
            };
            p.sign_ins.push(SignIn {
                id,
                app,
                user,
                password,
                updated_ms: now_ms(),
            });
            ((), true)
        })
    }

    fn never(&self, app: App) -> io::Result<()> {
        self.store.with(|p| {
            if !self.may_save(p, &app.package, &app.signers) {
                return ((), false);
            }
            let id = p.new_id();
            p.never.push((id, app));
            ((), true)
        })
    }

    // ------------------------------------------------------------------
    // The manager's page.

    /// Answers the page in the process `peer`, which is not an app's.
    pub fn manage(
        self: &Arc<Self>,
        peer: Option<u32>,
        request: PasswordsRequest,
        describe: Describe<'_>,
    ) -> Result<PasswordsResponse, (ErrorCode, String)> {
        let failed = |e: io::Error| (ErrorCode::Internal, format!("cannot change it: {e}"));
        let gone = || (ErrorCode::Malformed, "there is no such entry".to_string());
        let changed = |found: bool| {
            if found {
                Ok(PasswordsResponse::Changed)
            } else {
                Err(gone())
            }
        };
        match request {
            PasswordsRequest::List { locale } => Ok(self.list(&locale, describe)),
            PasswordsRequest::SetEnabled { enabled } => {
                let did = self
                    .store
                    .with(|p| {
                        let did = p.enabled != enabled;
                        p.enabled = enabled;
                        (did, did)
                    })
                    .map_err(failed)?;
                if did {
                    info!("passwords_switched", on = enabled);
                    if !enabled {
                        let mut s = self.state();
                        s.offers.clear();
                        s.asking.clear();
                        s.verified.clear();
                    }
                    self.moved.notify_all();
                    if let Some(f) = &*self.changed.lock().unwrap_or_else(|e| e.into_inner()) {
                        f();
                    }
                }
                Ok(PasswordsResponse::Changed)
            }
            PasswordsRequest::Reveal { id, window } => {
                match self.verified_password(peer, id, window, "password_verify_show")? {
                    Ok(password) => Ok(PasswordsResponse::Revealed { password }),
                    Err(outcome) => Ok(PasswordsResponse::NotVerified { outcome }),
                }
            }
            PasswordsRequest::Copy { id, window } => {
                match self.verified_password(peer, id, window, "password_verify_copy")? {
                    Ok(password) => {
                        self.copy(&password).map_err(|e| {
                            (
                                ErrorCode::Internal,
                                format!("cannot copy the password: {e}"),
                            )
                        })?;
                        Ok(PasswordsResponse::Changed)
                    }
                    Err(outcome) => Ok(PasswordsResponse::NotVerified { outcome }),
                }
            }
            PasswordsRequest::Edit { id, user, password } => {
                let Some(user) = clean_user(&user) else {
                    return Err((ErrorCode::Malformed, "not a user name".into()));
                };
                if password.as_ref().is_some_and(|p| !valid_password(p)) {
                    return Err((ErrorCode::Malformed, "not a password".into()));
                }
                self.store
                    .with(|p| {
                        let Some(i) = p.sign_ins.iter().position(|s| s.id == id) else {
                            return (Err(gone()), false);
                        };
                        let app = &p.sign_ins[i].app;
                        if p.sign_ins.iter().any(|s| {
                            s.id != id
                                && s.user == user
                                && s.app.package == app.package
                                && s.app.signers == app.signers
                        }) {
                            return (
                                Err((
                                    ErrorCode::InvalidChoice,
                                    "the app has a sign-in with this user name".to_string(),
                                )),
                                false,
                            );
                        }
                        let s = &mut p.sign_ins[i];
                        s.user = user;
                        if let Some(password) = password {
                            s.password = password;
                        }
                        s.updated_ms = now_ms();
                        (Ok(PasswordsResponse::Changed), true)
                    })
                    .map_err(failed)?
            }
            PasswordsRequest::Delete { ids } => {
                let n = self
                    .store
                    .with(|p| {
                        let before = p.sign_ins.len();
                        p.sign_ins.retain(|s| !ids.contains(&s.id));
                        let n = before - p.sign_ins.len();
                        (n, n > 0)
                    })
                    .map_err(failed)?;
                info!("passwords_deleted", count = n);
                changed(n > 0 || ids.is_empty())
            }
            PasswordsRequest::AllowSaving { id } => {
                let found = self
                    .store
                    .with(|p| {
                        let before = p.never.len();
                        p.never.retain(|(i, _)| *i != id);
                        let found = p.never.len() < before;
                        (found, found)
                    })
                    .map_err(failed)?;
                changed(found)
            }
        }
    }

    fn list(&self, locale: &str, describe: Describe<'_>) -> PasswordsResponse {
        let p = self.store.read(Passwords::clone);
        let owner = |id: u64, a: &App| {
            let app = match (self.hooks.identity)(&a.package) {
                None => PasswordApp::NotInstalled,
                Some(i) if self.belongs(a, &a.package, &i.signers) => PasswordApp::Installed,
                Some(_) => PasswordApp::OtherSigner,
            };
            let (label, icon_png) = if app == PasswordApp::Installed {
                let (label, icon) = describe(&a.package, locale);
                (clean_label(&label, &a.package), icon)
            } else {
                (a.label.clone(), String::new())
            };
            PasswordOwner {
                id,
                package: a.package.clone(),
                label,
                icon_png,
                app,
            }
        };
        PasswordsResponse::List {
            enabled: p.enabled,
            hello: self.hello.status().availability,
            entries: p
                .sign_ins
                .iter()
                .map(|s| SavedSignIn {
                    owner: owner(s.id, &s.app),
                    user: s.user.clone(),
                    updated_ms: s.updated_ms,
                })
                .collect(),
            never: p.never.iter().map(|(id, a)| owner(*id, a)).collect(),
        }
    }

    /// The password of `id` once Windows Hello verified the user over the
    /// window of the process that asks: each time, and not without Windows
    /// Hello. The inner error is Windows Hello's outcome.
    fn verified_password(
        &self,
        peer: Option<u32>,
        id: u64,
        window: u64,
        message: &str,
    ) -> Result<Result<Secret, u8>, (ErrorCode, String)> {
        let window = window as isize;
        let owner = crate::hardening::win::window_pid(window);
        if window == 0 || owner == 0 || Some(owner) != peer {
            return Err((
                ErrorCode::NotPermitted,
                "the window is not the caller's".into(),
            ));
        }
        let availability = self.hello.status().availability;
        if availability != hello::AVAILABLE {
            return Ok(Err(availability));
        }
        let message = crate::l10n::text(crate::l10n::Lang::current(), message, &[]);
        let outcome = self.hello.verify_over(window, &message);
        if outcome != hello::VERIFIED {
            return Ok(Err(outcome));
        }
        self.store
            .read(|p| {
                p.sign_ins
                    .iter()
                    .find(|s| s.id == id)
                    .map(|s| s.password.clone())
            })
            .map(Ok)
            .ok_or_else(|| (ErrorCode::Malformed, "there is no such entry".into()))
    }

    fn copy(self: &Arc<Self>, password: &Secret) -> io::Result<()> {
        let seq = (self.hooks.copy)(password)?;
        self.state().copied = Some(seq);
        let me = self.clone();
        std::thread::Builder::new()
            .name("password-copied".into())
            .spawn(move || {
                std::thread::sleep(COPIED_FOR);
                me.clear_copied(Some(seq));
            })
            .inspect_err(|_| self.clear_copied(Some(seq)))?;
        Ok(())
    }

    /// Takes a copied password off the clipboard: `only` that copy, or
    /// (`None`) whichever is left.
    fn clear_copied(&self, only: Option<u32>) {
        let seq = {
            let mut s = self.state();
            match s.copied {
                Some(c) if only.is_none_or(|o| o == c) => s.copied.take(),
                _ => None,
            }
        };
        if let Some(seq) = seq {
            (self.hooks.clear_copy)(seq);
        }
    }

    /// sysd ends: nothing of a password stays behind on the clipboard.
    pub fn shutdown(&self) {
        {
            let mut s = self.state();
            s.offers.clear();
            s.asking.clear();
        }
        self.moved.notify_all();
        self.clear_copied(None);
    }
}

#[cfg(test)]
mod tests;
