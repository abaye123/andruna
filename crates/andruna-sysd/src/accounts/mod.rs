//! The accounts of every type for the system server's account manager (ADR
//! 0245).
//!
//! The Google account is [`crate::gms`]'s and stays as it is there. This
//! module answers for the types that apps define
//! ([`andruna_pkg::accounts`]) and puts both together where a call is not
//! about one type.
//!
//! Who may do what is decided here, from the caller sysd identified (as in
//! [`crate::gms`]) and from the package database:
//!
//! - The package that owns a type ([`Owners`]), and one signed with the same
//!   certificate, manages its accounts: adds, reads, changes and removes
//!   them and says who sees them. Nobody else, whatever they declare.
//! - An account belongs to the install that owned its type when it was
//!   added, by its uid. When that install is not the type's owner any more,
//!   nobody gets at the account; it goes with the uninstall.
//! - Other apps see an account when its authenticator or the user showed it
//!   to them, and get a token of it when the user agreed.
//!
//! Account names, passwords and tokens are never logged.

pub mod store;

use std::path::Path;
use std::sync::{Arc, Mutex};

use andruna_ipc::account::{
    self, Account, Action, AuthenticatorInfo, Request, Response, Secret, SyncAdapterInfo,
    visibility,
};
use andruna_ipc::broker::{Caller, ErrorCode, Reply};
use andruna_pkg::accounts::{GOOGLE, Owner, Owners, SyncAdapter};
use andruna_pkg::db::{PackageRecord, Packages};

use crate::gms::GoogleServices;
use crate::secret_file::SecretFile;
use crate::{info, warn};
use store::{Entries, Entry};

const SYSTEM_UID: u32 = 1000;
const SYSTEM_PACKAGE: &str = "android";

/// The longest account name taken, as on Android.
const MAX_NAME: usize = 200;
/// The longest key, token type or package name.
const MAX_KEY: usize = 1024;
/// The most accounts one app has.
const MAX_ACCOUNTS: usize = 100;
/// The most bytes kept for one account.
const MAX_ENTRY: usize = 1024 * 1024;
/// The most packages an account's visibility is set for, and grants.
const MAX_PACKAGES: usize = 1000;
/// The most removals the system server has not taken yet.
const MAX_REMOVED: usize = 1000;

/// `AccountManager.PACKAGE_NAME_KEY_LEGACY_VISIBLE` and `_NOT_VISIBLE`:
/// what apps get for which nothing was set.
const LEGACY_VISIBLE: &str = "android:accounts:key_legacy_visible";
const LEGACY_NOT_VISIBLE: &str = "android:accounts:key_legacy_not_visible";

type Choose = Box<dyn Fn(&str, &[String], &[String]) -> Option<usize> + Send + Sync>;
type Grant = Box<dyn Fn(&str, &str, &str) -> bool + Send + Sync>;

/// What the service needs from the rest of sysd.
pub struct Hooks {
    pub packages: Box<dyn Fn() -> Arc<Packages> + Send + Sync>,
    /// An app's name for the user.
    pub label: Box<dyn Fn(&str) -> String + Send + Sync>,
    /// Lets the user choose one of the accounts with these names, of the
    /// apps with these labels (empty: Google), for a package: its index.
    pub choose: Choose,
    /// Asks the user whether a package gets tokens of the account with this
    /// name of the app with this label.
    pub grant: Grant,
}

/// An account as the management app lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    pub account: Account,
    /// The app whose account it is.
    pub package: String,
    /// The other apps that see it.
    pub seen_by: Vec<String>,
}

/// The accounts of apps, beside the Google account.
pub struct Accounts {
    google: Arc<GoogleServices>,
    hooks: Hooks,
    entries: SecretFile<Entries>,
    sync: SecretFile<Vec<u8>>,
    /// Removed accounts, each with a package that saw it, for the system
    /// server to tell.
    removed: Mutex<Vec<(Account, String)>>,
}

type Answer = Result<Response, Reply>;

fn refuse<T>(code: ErrorCode, message: &str) -> Result<T, Reply> {
    Err(Reply::error(code, message))
}

fn denied<T>() -> Result<T, Reply> {
    refuse(
        ErrorCode::Denied,
        "only the app of the account's type may do this",
    )
}

fn no_account<T>() -> Result<T, Reply> {
    refuse(ErrorCode::NotFound, "no such account")
}

fn io_error(e: std::io::Error) -> Reply {
    Reply::error(
        ErrorCode::Io,
        format!("the accounts file is not available: {e}"),
    )
}

/// Who asks.
#[derive(Clone, Copy)]
enum Who<'a> {
    System,
    App(&'a PackageRecord),
}

/// The packages at one moment, and who asks.
struct View<'a> {
    packages: &'a Packages,
    owners: Owners<'a>,
    who: Who<'a>,
}

impl<'a> View<'a> {
    fn new(packages: &'a Packages, caller: Option<&Caller>) -> Option<Self> {
        let who = match caller {
            None => Who::System,
            Some(c) if c.package == SYSTEM_PACKAGE => {
                if c.uid != SYSTEM_UID {
                    return None;
                }
                Who::System
            }
            Some(c) => Who::App(packages.get(&c.package).filter(|r| r.uid == c.uid)?),
        };
        Some(Self {
            packages,
            owners: Owners::new(packages.iter()),
            who,
        })
    }

    /// Whether `r` manages the accounts of the type `owner` owns.
    fn manages_as(owner: &Owner<'_>, r: &PackageRecord) -> bool {
        owner.package.uid == r.uid || owner.package.signing.shares_accounts_with(&r.signing)
    }

    /// The owner of `account_type`, when the caller manages its accounts.
    fn managed(&self, account_type: &str) -> Result<Owner<'a>, Reply> {
        match self.owners.get(account_type) {
            Some(o) if self.is_manager(&o) => Ok(o),
            _ => denied(),
        }
    }

    /// The installed sync adapters. For an account type and authority first
    /// those of Andruna's own packages, then of the apps that manage the
    /// type's accounts, then the others by the time of their install: the
    /// first whose app sees an account syncs it.
    fn sync_adapters(&self) -> Vec<SyncAdapterInfo> {
        let mut all: Vec<_> = self
            .packages
            .iter()
            .flat_map(|r| r.accounts.iter().map(move |o| (r, o)))
            .flat_map(|(r, o)| o.sync_adapters.iter().map(move |a| (r, a)))
            .collect();
        all.sort_by_key(|(r, a)| {
            let owner = self.owners.get(&a.account_type);
            let manages = owner.is_some_and(|o| Self::manages_as(&o, r));
            (!r.system, !manages, r.uid)
        });
        let info = |(r, a): (&PackageRecord, &SyncAdapter)| SyncAdapterInfo {
            package: r.package.clone(),
            uid: r.uid,
            service: a.service.clone(),
            account_type: a.account_type.clone(),
            authority: a.authority.clone(),
            user_visible: a.user_visible,
            supports_uploading: a.supports_uploading,
            allow_parallel: a.allow_parallel,
            always_syncable: a.always_syncable,
            settings_activity: a.settings_activity.clone(),
        };
        all.into_iter().map(info).collect()
    }

    fn is_manager(&self, owner: &Owner<'_>) -> bool {
        match self.who {
            Who::System => true,
            Who::App(r) => Self::manages_as(owner, r),
        }
    }

    /// Whether `e` belongs to the install that owns its type now.
    fn is_live(&self, a: &Account, e: &Entry) -> bool {
        self.owners
            .get(&a.account_type)
            .is_some_and(|o| o.package.uid == e.uid)
    }

    fn entry<'e>(&self, all: &'e Entries, a: &Account) -> Option<&'e Entry> {
        all.get(a).filter(|e| self.is_live(a, e))
    }

    fn entry_mut<'e>(&self, all: &'e mut Entries, a: &Account) -> Option<&'e mut Entry> {
        all.get_mut(a).filter(|e| self.is_live(a, e))
    }

    /// What `r` has for the account (Android's `resolveAccountVisibility`,
    /// without its exceptions for old apps and for `READ_CONTACTS`).
    fn visibility(&self, a: &Account, e: &Entry, r: &PackageRecord) -> u32 {
        if e.uid == r.uid {
            return visibility::VISIBLE;
        }
        if let Some((uid, v)) = e.visibility.get(&r.package)
            && *uid == r.uid
        {
            return *v;
        }
        let same = self
            .owners
            .get(&a.account_type)
            .is_some_and(|o| Self::manages_as(&o, r));
        let (key, default) = if same {
            (LEGACY_VISIBLE, visibility::USER_MANAGED_VISIBLE)
        } else {
            (LEGACY_NOT_VISIBLE, visibility::USER_MANAGED_NOT_VISIBLE)
        };
        e.visibility.get(key).map_or(default, |(_, v)| *v)
    }

    fn sees(&self, a: &Account, e: &Entry) -> bool {
        match self.who {
            Who::System => true,
            Who::App(r) => visibility::sees(self.visibility(a, e, r)),
        }
    }

    /// Whether the caller sees or manages the account.
    fn reaches(&self, a: &Account, e: &Entry) -> bool {
        self.sees(a, e) || self.managed(&a.account_type).is_ok()
    }

    /// Whether the caller gets the account's token without a question.
    fn granted(&self, a: &Account, e: &Entry, token_type: &str) -> bool {
        self.managed(&a.account_type).is_ok()
            || matches!(self.who, Who::App(r)
                if e.grants.contains(&(r.uid, token_type.to_string())) && self.sees(a, e))
    }

    /// The packages that see the account.
    fn seen_by(&self, a: &Account, e: &Entry) -> Vec<&'a PackageRecord> {
        self.packages
            .iter()
            .filter(|r| visibility::sees(self.visibility(a, e, r)))
            .collect()
    }
}

/// A name an app chose, for a question to the user: no character of it
/// changes how the rest of the text is laid out.
fn shown(name: &str) -> String {
    crate::passwords::clean_label(name, "?")
}

fn is_name(s: &str) -> bool {
    !s.is_empty() && s.chars().count() <= MAX_NAME
}

fn is_key(s: &str) -> bool {
    !s.is_empty() && s.len() <= MAX_KEY
}

impl Accounts {
    pub fn new(system_dir: &Path, google: Arc<GoogleServices>, hooks: Hooks) -> Arc<Self> {
        Arc::new(Self {
            google,
            hooks,
            entries: store::open(system_dir),
            sync: store::open_sync(system_dir),
            removed: Mutex::new(Vec::new()),
        })
    }

    /// Told when the accounts change without a call of the system server:
    /// the broker sends `AccountsChanged`.
    pub fn set_accounts_changed_sink(&self, f: Box<dyn Fn() + Send + Sync>) {
        self.google.set_accounts_changed_sink(f);
    }

    /// Runs `f` for `caller` (`None`: sysd itself) on the packages and the
    /// accounts as they are now, and keeps what it changed when it says so.
    fn change<T>(
        &self,
        caller: Option<&Caller>,
        f: impl FnOnce(&View<'_>, &mut Entries) -> Result<(T, bool), Reply>,
    ) -> Result<T, Reply> {
        self.entries
            .with(|all| {
                // Read inside: an uninstall that ended before is seen.
                let packages = (self.hooks.packages)();
                let r = match View::new(&packages, caller) {
                    Some(v) => f(&v, all),
                    None => denied(),
                };
                match r {
                    Ok((out, changed)) => (Ok(out), changed),
                    Err(e) => (Err(e), false),
                }
            })
            .map_err(io_error)?
    }

    /// Remembers who is to hear that `account` is gone.
    fn tell_removed(&self, gone: Vec<(Account, String)>) {
        let mut r = self.removed.lock().unwrap_or_else(|e| e.into_inner());
        r.extend(gone);
        let over = r.len().saturating_sub(MAX_REMOVED);
        r.drain(..over);
    }

    /// Answers an account manager call of the broker channel for `caller`.
    pub fn call(&self, caller: &Caller, request: &Secret) -> Reply {
        let req = match Request::decode(request.expose()) {
            Ok(r) => r,
            Err(e) => {
                return Reply::error(
                    ErrorCode::Invalid,
                    format!("malformed account request: {e}"),
                );
            }
        };
        let google = |a: &Account| a.account_type == GOOGLE;
        let of_google = match &req {
            Request::Add { account, .. }
            | Request::AddVisible { account, .. }
            | Request::Remove { account }
            | Request::Get { account, .. }
            | Request::Set { account, .. }
            | Request::Token { account, .. }
            | Request::SetToken { account, .. }
            | Request::Visibility { account, .. }
            | Request::SetVisibility { account, .. }
            | Request::Packages { account }
            | Request::Rename { account, .. }
            | Request::PreviousName { account }
            | Request::Grant { account, .. } => google(account),
            Request::Invalidate { account_type, .. } | Request::Begin { account_type, .. } => {
                account_type == GOOGLE
            }
            Request::AccountsFor { account_type, .. } => account_type.as_deref() == Some(GOOGLE),
            _ => false,
        };
        if of_google {
            return self.google.call(caller, request);
        }
        match self.answer(caller, request, req) {
            Ok(r) => Reply::Account(r.encode()),
            Err(r) => r,
        }
    }

    /// The Google account's answer, for a call about every type.
    fn of_google(&self, caller: &Caller, request: &Request) -> Answer {
        match self.google.call(caller, &request.encode()) {
            Reply::Account(b) => Response::decode(b.expose()).map_err(|e| {
                Reply::error(ErrorCode::Io, format!("the Google account's answer: {e}"))
            }),
            other => Err(other),
        }
    }

    fn answer(&self, caller: &Caller, raw: &Secret, req: Request) -> Answer {
        let packages = (self.hooks.packages)();
        let view = View::new(&packages, Some(caller));
        // A package of no database (a hand-made record) has no accounts of
        // apps; the Google account decides about it by itself.
        let Some(view) = view else {
            return match req {
                Request::List | Request::Choose { .. } => self.of_google(caller, &req),
                _ => denied(),
            };
        };
        let system = matches!(view.who, Who::System);
        match req {
            Request::List => {
                if system {
                    // It forgets what belongs to an account that is gone:
                    // "not known" must not look like it.
                    self.google.accounts_ready().map_err(io_error)?;
                    self.entries.ready().map_err(io_error)?;
                }
                let Response::Accounts(mut out) = self.of_google(caller, &req)? else {
                    return denied();
                };
                self.entries.read(|all| {
                    let seen = all
                        .iter()
                        .filter(|(a, e)| view.is_live(a, e) && view.sees(a, e));
                    out.extend(seen.map(|(a, _)| a.clone()));
                });
                Ok(Response::Accounts(out))
            }
            Request::Choose { accounts, types } => self.choose(caller, raw, accounts, types),
            Request::Authenticators => {
                let google = self.google.microg_enabled();
                let all = view.owners.iter();
                let all = all.filter(|o| google || o.authenticator.account_type != GOOGLE);
                let info = |o: &Owner<'_>| AuthenticatorInfo {
                    account_type: o.authenticator.account_type.clone(),
                    package: o.package.package.clone(),
                    label: o.authenticator.label,
                    icon: o.authenticator.icon,
                    small_icon: o.authenticator.small_icon,
                    preferences: o.authenticator.preferences,
                    custom_tokens: o.authenticator.custom_tokens,
                };
                Ok(Response::Authenticators(all.map(info).collect()))
            }
            Request::Begin {
                action,
                account_type,
                account_name,
                token_type,
            } => self.begin(&view, action, account_type, account_name, &token_type),
            Request::Add {
                account,
                password,
                user_data,
            } => self.add(caller, account, password, user_data, Vec::new()),
            Request::AddVisible {
                account,
                password,
                user_data,
                visibility,
            } => self.add(caller, account, password, user_data, visibility),
            Request::Remove { account } => {
                let gone = self.change(Some(caller), |v, all| {
                    v.managed(&account.account_type)?;
                    let Some(e) = v.entry(all, &account) else {
                        return no_account();
                    };
                    let gone = Self::who_saw(v, &account, e);
                    all.remove(&account);
                    Ok((gone, true))
                })?;
                self.tell_removed(gone);
                info!("app_account_removed", package = caller.package);
                Ok(Response::Done)
            }
            // The system server has no use for them.
            Request::Get { .. } if system => denied(),
            Request::Get { account, key } => {
                view.managed(&account.account_type)?;
                self.entries.read(|all| {
                    let Some(e) = view.entry(all, &account) else {
                        return no_account();
                    };
                    Ok(Response::Value(if key.is_empty() {
                        Some(e.password.clone()).filter(|p| !p.is_empty())
                    } else {
                        e.user_data.get(&key).cloned()
                    }))
                })
            }
            Request::Set {
                account,
                key,
                value,
            } => self.edit(caller, &account, |_, e| {
                if key.len() > MAX_KEY {
                    return refuse(ErrorCode::Invalid, "the key is too long");
                }
                match value {
                    // As on Android, a new password ends the old tokens.
                    v if key.is_empty() => {
                        e.password = v.unwrap_or_default();
                        e.tokens.clear();
                    }
                    Some(v) => {
                        e.user_data.insert(key, v);
                    }
                    None => {
                        e.user_data.remove(&key);
                    }
                }
                Ok(Response::Done)
            }),
            Request::Token {
                account,
                token_type,
                package,
            } => {
                if package != caller.package {
                    return denied();
                }
                self.entries.read(|all| {
                    match view.entry(all, &account) {
                        Some(e) if view.granted(&account, e, &token_type) => {
                            Ok(Response::Value(e.tokens.get(&token_type).cloned()))
                        }
                        Some(e) if view.reaches(&account, e) => denied(),
                        _ if view.managed(&account.account_type).is_ok() => no_account(),
                        // Not even whether it exists.
                        _ => denied(),
                    }
                })
            }
            // By who manages the account, or by the system server with what
            // the authenticator `package` answered.
            Request::SetToken {
                account,
                token_type,
                package,
                token,
            } => self.edit(caller, &account, |v, e| {
                let by_owner = matches!(v.who, Who::System) && package == e.owner;
                if !by_owner && (matches!(v.who, Who::System) || package != caller.package) {
                    return denied();
                }
                if !is_key(&token_type) {
                    return refuse(ErrorCode::Invalid, "not a token type");
                }
                match token {
                    Some(t) => e.tokens.insert(token_type, t),
                    None => e.tokens.remove(&token_type),
                };
                Ok(Response::Done)
            }),
            Request::Invalidate {
                account_type,
                token,
            } => self.change(Some(caller), |v, all| {
                let mut n = 0;
                for (a, e) in all.iter_mut() {
                    if a.account_type == account_type && v.is_live(a, e) && v.reaches(a, e) {
                        let before = e.tokens.len();
                        e.tokens.retain(|_, t| *t != token);
                        n += before - e.tokens.len();
                    }
                }
                Ok((Response::Done, n > 0))
            }),
            Request::Visibility { account, package } => {
                view.managed(&account.account_type)?;
                self.entries.read(|all| {
                    let Some(e) = view.entry(all, &account) else {
                        return no_account();
                    };
                    let v = match package.as_str() {
                        LEGACY_VISIBLE | LEGACY_NOT_VISIBLE => {
                            let kept = e.visibility.get(&package).map(|(_, v)| *v);
                            kept.unwrap_or(if package == LEGACY_VISIBLE {
                                visibility::USER_MANAGED_VISIBLE
                            } else {
                                visibility::USER_MANAGED_NOT_VISIBLE
                            })
                        }
                        p => view
                            .packages
                            .get(p)
                            .map_or(visibility::NOT_VISIBLE, |r| view.visibility(&account, e, r)),
                    };
                    Ok(Response::Number(v))
                })
            }
            Request::SetVisibility {
                account,
                package,
                visibility,
            } => self.edit(caller, &account, |v, e| {
                let kept = Self::set_visibility(v, e, &package, visibility)?;
                Ok(Response::Number(u32::from(kept)))
            }),
            Request::Packages { account } => {
                view.managed(&account.account_type)?;
                self.entries.read(|all| {
                    let Some(e) = view.entry(all, &account) else {
                        return no_account();
                    };
                    let set = e.visibility.iter().map(|(p, (_, v))| (p.clone(), *v));
                    Ok(Response::Packages(set.collect()))
                })
            }
            Request::AccountsFor {
                ref package,
                ref account_type,
            } => {
                let mut out = Vec::new();
                match account_type {
                    Some(t) => {
                        view.managed(t)?;
                    }
                    None if system => {
                        if let Response::Visibilities(v) = self.of_google(caller, &req)? {
                            out = v;
                        }
                    }
                    None => return denied(),
                }
                if let Some(r) = view.packages.get(package) {
                    self.entries.read(|all| {
                        let of = all.iter().filter(|(a, e)| {
                            account_type.as_ref().is_none_or(|t| *t == a.account_type)
                                && view.is_live(a, e)
                        });
                        out.extend(of.map(|(a, e)| (a.clone(), view.visibility(a, e, r))));
                    });
                }
                Ok(Response::Visibilities(out))
            }
            Request::Rename { account, name } => {
                if !is_name(&name) {
                    return refuse(ErrorCode::Invalid, "not an account name");
                }
                let gone = self.change(Some(caller), |v, all| {
                    v.managed(&account.account_type)?;
                    let Some(e) = v.entry(all, &account) else {
                        return no_account();
                    };
                    if name == account.name {
                        return Ok((Vec::new(), false));
                    }
                    let new = Account::new(name, &account.account_type);
                    if v.entry(all, &new).is_some() {
                        return refuse(ErrorCode::Invalid, "the account exists");
                    }
                    let gone = Self::who_saw(v, &account, e);
                    if let Some(mut e) = all.remove(&account) {
                        e.previous_name = Some(account.name.clone());
                        e.tokens.clear();
                        all.insert(new, e);
                    }
                    Ok((gone, true))
                })?;
                self.tell_removed(gone);
                Ok(Response::Done)
            }
            Request::PreviousName { account } => {
                self.entries.read(|all| match view.entry(all, &account) {
                    Some(e) if view.reaches(&account, e) => Ok(Response::Value(
                        e.previous_name.as_deref().map(Secret::from),
                    )),
                    _ => no_account(),
                })
            }
            Request::Grant {
                account,
                token_type,
            } => self.grant(caller, &view, &account, &token_type),
            Request::TakeRemoved if system => {
                let mut r = self.removed.lock().unwrap_or_else(|e| e.into_inner());
                Ok(Response::Removed(std::mem::take(&mut *r)))
            }
            Request::SyncState if system => {
                self.sync.ready().map_err(io_error)?;
                Ok(Response::State(self.sync.read(|b| Secret::new(b.clone()))))
            }
            Request::SetSyncState { state } if system => {
                let state = state.expose().to_vec();
                let kept = self.sync.with(|b| {
                    let new = *b != state;
                    *b = state;
                    ((), new)
                });
                kept.map(|()| Response::Done).map_err(io_error)
            }
            Request::SyncAdapters if system => Ok(Response::SyncAdapters(view.sync_adapters())),
            Request::TakeRemoved
            | Request::SyncState
            | Request::SetSyncState { .. }
            | Request::SyncAdapters => denied(),
        }
    }

    /// Runs `f` on an account the caller manages.
    fn edit(
        &self,
        caller: &Caller,
        account: &Account,
        f: impl FnOnce(&View<'_>, &mut Entry) -> Answer,
    ) -> Answer {
        self.change(Some(caller), |v, all| {
            v.managed(&account.account_type)?;
            let Some(e) = v.entry_mut(all, account) else {
                return no_account();
            };
            let before = e.clone();
            let out = f(v, e)?;
            if e.size() > MAX_ENTRY {
                *e = before;
                return refuse(ErrorCode::Invalid, "too much is kept for the account");
            }
            let changed = *e != before;
            Ok((out, changed))
        })
    }

    /// Who hears that the account is gone.
    fn who_saw(v: &View<'_>, a: &Account, e: &Entry) -> Vec<(Account, String)> {
        let saw = v.seen_by(a, e).into_iter();
        saw.map(|r| (a.clone(), r.package.clone())).collect()
    }

    /// Sets what `package` has for an account; false for one that is not
    /// installed.
    fn set_visibility(
        v: &View<'_>,
        e: &mut Entry,
        package: &str,
        value: u32,
    ) -> Result<bool, Reply> {
        if value > visibility::USER_MANAGED_NOT_VISIBLE {
            return refuse(ErrorCode::Invalid, "not a visibility");
        }
        let uid = if package == LEGACY_VISIBLE || package == LEGACY_NOT_VISIBLE {
            0
        } else {
            match v.packages.get(package) {
                Some(r) => r.uid,
                None => return Ok(false),
            }
        };
        if value == visibility::UNDEFINED {
            e.visibility.remove(package);
        } else {
            if !e.visibility.contains_key(package) && e.visibility.len() >= MAX_PACKAGES {
                return refuse(ErrorCode::Invalid, "set for too many packages");
            }
            e.visibility.insert(package.to_string(), (uid, value));
        }
        if !visibility::sees(value) {
            e.grants.retain(|(u, _)| *u != uid);
        }
        Ok(true)
    }

    fn add(
        &self,
        caller: &Caller,
        account: Account,
        password: Secret,
        user_data: Vec<(String, Secret)>,
        visible: Vec<(String, u32)>,
    ) -> Answer {
        if !is_name(&account.name) {
            return refuse(ErrorCode::Invalid, "not an account name");
        }
        if user_data.iter().any(|(k, _)| !is_key(k)) {
            return refuse(ErrorCode::Invalid, "not a key");
        }
        self.change(Some(caller), |v, all| {
            // The system server adds none by itself.
            if matches!(v.who, Who::System) {
                return denied();
            }
            let owner = v.managed(&account.account_type)?;
            if v.entry(all, &account).is_some() {
                return refuse(ErrorCode::Invalid, "the account exists");
            }
            let uid = owner.package.uid;
            if all.values().filter(|e| e.uid == uid).count() >= MAX_ACCOUNTS {
                return refuse(ErrorCode::Invalid, "the app has too many accounts");
            }
            let mut e = Entry {
                owner: owner.package.package.clone(),
                uid,
                password,
                user_data: user_data.into_iter().collect(),
                ..Default::default()
            };
            if e.size() > MAX_ENTRY {
                return refuse(ErrorCode::Invalid, "too much is kept for the account");
            }
            for (p, value) in &visible {
                Self::set_visibility(v, &mut e, p, *value)?;
            }
            // In place of one an earlier owner of the type left.
            all.insert(account, e);
            Ok(((), true))
        })?;
        info!("app_account_added", package = caller.package);
        Ok(Response::Done)
    }

    fn begin(
        &self,
        view: &View<'_>,
        action: Action,
        account_type: String,
        account_name: Option<String>,
        token_type: &str,
    ) -> Answer {
        let Some(owner) = view.owners.get(&account_type) else {
            return refuse(ErrorCode::NotFound, "no app has accounts of this type");
        };
        let manages = view.is_manager(&owner);
        if matches!(action, Action::EditProperties | Action::RemoveAccount) && !manages {
            return denied();
        }
        let mut granted = manages;
        match (action, account_name) {
            (Action::AddAccount | Action::EditProperties, _) => {}
            (_, None) => return no_account(),
            (_, Some(name)) => {
                let a = Account::new(name, account_type);
                let (reaches, has) = self.entries.read(|all| match view.entry(all, &a) {
                    Some(e) => (view.reaches(&a, e), view.granted(&a, e, token_type)),
                    None => (false, false),
                });
                if !reaches {
                    return no_account();
                }
                // Its authenticator decides by itself who gets a token.
                granted = has || owner.authenticator.custom_tokens;
            }
        }
        Ok(Response::Session(account::Session {
            package: owner.package.package.clone(),
            uid: owner.package.uid,
            service: owner.authenticator.service.clone(),
            custom_tokens: owner.authenticator.custom_tokens,
            granted,
        }))
    }

    /// Asks the user whether the caller gets tokens of the account.
    fn grant(
        &self,
        caller: &Caller,
        view: &View<'_>,
        account: &Account,
        token_type: &str,
    ) -> Answer {
        let Who::App(asker) = view.who else {
            return denied();
        };
        if !is_key(token_type) {
            return refuse(ErrorCode::Invalid, "not a token type");
        }
        let state = self.entries.read(|all| {
            let e = view.entry(all, account)?;
            view.sees(account, e)
                .then(|| (view.granted(account, e, token_type), e.owner.clone()))
        });
        let Some((granted, owner)) = state else {
            return no_account();
        };
        if granted {
            return Ok(Response::Number(1));
        }
        let owner = shown(&(self.hooks.label)(&owner));
        let yes = (self.hooks.grant)(&caller.package, &shown(&account.name), &owner);
        info!(
            "account_token_choice",
            package = caller.package,
            allowed = yes
        );
        if !yes {
            return Ok(Response::Number(0));
        }
        let uid = asker.uid;
        self.change(Some(caller), |v, all| {
            // Either app may have gone, or lost the account, meanwhile.
            let Some(a) = v.entry(all, account).filter(|e| v.sees(account, e)) else {
                return no_account();
            };
            if a.grants.len() >= MAX_PACKAGES {
                return refuse(ErrorCode::Invalid, "granted too often");
            }
            let e = v.entry_mut(all, account);
            let new = e.is_some_and(|e| e.grants.insert((uid, token_type.to_string())));
            Ok((Response::Number(1), new))
        })
    }

    /// The user chooses an account for the caller among those of apps and
    /// the Google account; with none of an app, as [`crate::gms`] does it.
    fn choose(
        &self,
        caller: &Caller,
        raw: &Secret,
        accounts: Option<Vec<Account>>,
        types: Option<Vec<String>>,
    ) -> Answer {
        let fits = |a: &Account| {
            accounts.as_ref().is_none_or(|v| v.contains(a))
                && types.as_ref().is_none_or(|t| t.contains(&a.account_type))
        };
        let packages = (self.hooks.packages)();
        let of_apps: Vec<(Account, String)> = View::new(&packages, Some(caller))
            .filter(|v| matches!(v.who, Who::App(_)))
            .map(|v| {
                let Who::App(r) = v.who else {
                    return Vec::new();
                };
                self.entries.read(|all| {
                    all.iter()
                        .filter(|(a, e)| {
                            fits(a)
                                && v.is_live(a, e)
                                // Its app hides it from this one for good.
                                && v.visibility(a, e, r) != visibility::NOT_VISIBLE
                        })
                        .map(|(a, e)| (a.clone(), e.owner.clone()))
                        .collect()
                })
            })
            .unwrap_or_default();
        if of_apps.is_empty() {
            return match self.google.call(caller, raw) {
                Reply::Account(b) => Response::decode(b.expose()).map_err(|e| {
                    Reply::error(ErrorCode::Io, format!("the Google account's answer: {e}"))
                }),
                other => Err(other),
            };
        }
        let mut offered: Vec<Account> = self.google.offered().into_iter().filter(fits).collect();
        let mut names: Vec<String> = offered.iter().map(|a| a.name.clone()).collect();
        let mut apps = vec![String::new(); names.len()];
        for (a, owner) in of_apps {
            names.push(shown(&a.name));
            apps.push(shown(&(self.hooks.label)(&owner)));
            offered.push(a);
        }
        let chosen = (self.hooks.choose)(&caller.package, &names, &apps)
            .and_then(|i| offered.into_iter().nth(i));
        info!(
            "account_choice",
            package = caller.package,
            chosen = chosen.is_some()
        );
        let Some(account) = chosen else {
            return Ok(Response::Accounts(Vec::new()));
        };
        let kept = if account.account_type == GOOGLE {
            self.google.chosen(&account, &caller.package, caller.uid)?
        } else {
            self.change(Some(caller), |v, all| {
                let Some(e) = v.entry_mut(all, &account) else {
                    return Ok((false, false));
                };
                if v.sees(&account, e) {
                    return Ok((true, false));
                }
                let user = visibility::USER_MANAGED_VISIBLE;
                let set = Self::set_visibility(v, e, &caller.package, user)?;
                Ok((set, set))
            })?
        };
        let out = kept.then_some(account).into_iter().collect();
        Ok(Response::Accounts(out))
    }

    // --- without a caller: sysd and the management app ----------------------

    /// Forgets what is kept for packages that are not installed any more:
    /// the accounts of their types with their tokens, and what was set for
    /// them. After an uninstall, and at the start for one that was cut off.
    pub fn forget_uninstalled(&self) {
        let gone = self.change(None, |v, all| {
            let uids: std::collections::BTreeSet<u32> =
                v.packages.iter().map(|r| r.uid).chain([0]).collect();
            if uids.len() == 1 {
                // No package at all: rather a database that is not there.
                return Ok((None, false));
            }
            let before = all.clone();
            all.retain(|_, e| uids.contains(&e.uid));
            for e in all.values_mut() {
                e.visibility.retain(|_, (uid, _)| uids.contains(uid));
                e.grants.retain(|(uid, _)| uids.contains(uid));
            }
            let mut gone = Vec::new();
            for (a, e) in &before {
                if !all.contains_key(a) {
                    gone.extend(Self::who_saw(v, a, e));
                }
            }
            let fewer = before.len() != all.len();
            Ok((fewer.then_some(gone), before != *all))
        });
        match gone {
            Ok(Some(gone)) => {
                info!("app_accounts_forgotten");
                self.tell_removed(gone);
                self.google.tell_accounts_changed();
            }
            Ok(None) => {}
            // Out of reach all the same: no install has their uid.
            Err(e) => warn!("app_accounts_not_forgotten", error = format!("{e:?}")),
        }
    }

    /// Every account, for the management app.
    pub fn listed(&self) -> Vec<Listed> {
        let packages = (self.hooks.packages)();
        let google = self.google.seen_by().map(|(account, seen_by)| Listed {
            account,
            package: crate::gms::MICROG_PACKAGE.into(),
            seen_by,
        });
        let mut out: Vec<Listed> = google.into_iter().collect();
        let Some(v) = View::new(&packages, None) else {
            return out;
        };
        self.entries.read(|all| {
            out.extend(all.iter().map(|(a, e)| {
                let live = v.is_live(a, e);
                let owner = v.owners.get(&a.account_type);
                let others = v
                    .seen_by(a, e)
                    .into_iter()
                    .filter(|r| live && !owner.is_some_and(|o| View::manages_as(&o, r)));
                Listed {
                    account: a.clone(),
                    package: e.owner.clone(),
                    seen_by: others.map(|r| r.package.clone()).collect(),
                }
            }));
        });
        out
    }

    /// The user removes an account.
    pub fn remove(&self, account: &Account) -> Result<(), String> {
        if account.account_type == GOOGLE {
            return match self.google.seen_by() {
                Some((a, _)) if a == *account => self.google.sign_out().map(|_| ()),
                _ => Err("no such account".into()),
            };
        }
        let gone = self
            .change(None, |v, all| {
                let Some(e) = all.get(account) else {
                    return no_account();
                };
                let gone = if v.is_live(account, e) {
                    Self::who_saw(v, account, e)
                } else {
                    Vec::new()
                };
                all.remove(account);
                Ok((gone, true))
            })
            .map_err(|e| message(&e))?;
        self.tell_removed(gone);
        info!("app_account_removed_by_user");
        self.google.tell_accounts_changed();
        Ok(())
    }

    /// The user takes an account back from `package`, with its tokens.
    pub fn hide(&self, account: &Account, package: &str) -> Result<(), String> {
        if account.account_type == GOOGLE {
            self.google
                .forget_package(package)
                .map_err(|e| e.to_string())?;
        } else {
            self.change(None, |v, all| {
                let Some(e) = v.entry_mut(all, account) else {
                    return no_account();
                };
                let user = visibility::USER_MANAGED_NOT_VISIBLE;
                let set = Self::set_visibility(v, e, package, user)?;
                Ok(((), set))
            })
            .map_err(|e| message(&e))?;
        }
        info!("account_taken_back", package = package);
        self.google.tell_accounts_changed();
        Ok(())
    }
}

fn message(r: &Reply) -> String {
    match r {
        Reply::Error { message, .. } => message.clone(),
        _ => "unexpected answer".into(),
    }
}

#[cfg(test)]
mod tests;
