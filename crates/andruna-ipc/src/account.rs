//! The account requests of the broker channel (ADR 0181).
//!
//! The system server's account manager keeps no accounts of its own: the
//! Google account, its master token, its user data and the scoped tokens
//! issued for apps are kept by sysd, encrypted with DPAPI for the Windows
//! user. The system server forwards each account operation as a
//! [`crate::broker::Call::Account`] whose `request` is a [`Request`] encoded
//! here, with the identity of the app that made the Binder call; sysd
//! answers with a [`crate::broker::Reply::Account`] carrying a [`Response`],
//! or with a broker error ([`crate::broker::ErrorCode::Denied`] when the
//! caller may not do it).
//!
//! ```text
//! u8 op
//! ... fields of the op
//! ```
//!
//! Integers are little-endian; strings are `u32` byte length and UTF-8;
//! secrets are `u32` length and bytes; optional values are a `u8` flag and
//! the value; lists are `u32` count and items.
//!
//! | op | request | fields |
//! | --- | --- | --- |
//! | 1 | List | |
//! | 2 | Add | account, secret password, list of (str key, secret value) |
//! | 3 | Remove | account |
//! | 4 | Get | account, str key (empty: the password) |
//! | 5 | Set | account, str key (empty: the password), optional secret value |
//! | 6 | Token | account, str token type, str package |
//! | 7 | SetToken | account, str token type, str package, optional secret token |
//! | 8 | Invalidate | str account type, secret token |
//! | 9 | Choose | optional list of accounts, optional list of str types |
//! | 10 | Authenticators | |
//! | 11 | Begin | u8 [`Action`], str account type, optional str account name, str token type |
//! | 12 | Visibility | account, str package |
//! | 13 | SetVisibility | account, str package, u32 visibility |
//! | 14 | Packages | account |
//! | 15 | AccountsFor | str package, optional str account type |
//! | 16 | AddVisible | as Add, then a list of (str package, u32 visibility) |
//! | 17 | Rename | account, str new name |
//! | 18 | PreviousName | account |
//! | 19 | Grant | account, str token type |
//! | 20 | TakeRemoved | |
//! | 21 | SyncState | |
//! | 22 | SetSyncState | bytes |
//! | 23 | SyncAdapters | |
//!
//! An account is `str name, str type`. Responses: `0x81` Done, `0x82`
//! Accounts (a list of accounts), `0x83` Value (an optional secret), `0x84`
//! Authenticators, `0x85` Session, `0x86` Number (u32), `0x87` Packages (a
//! list of (str package, u32)), `0x88` Visibilities (a list of (account,
//! u32)), `0x89` Removed (a list of (account, str package)), `0x8a` State
//! (bytes), `0x8b` SyncAdapters.
//!
//! Ops 10 to 23 are ADR 0245's (accounts of apps) and ADR 0246's (sync).
//!
//! Secrets (the master token, user data values, scoped tokens) are
//! [`Secret`]s: their `Debug` never shows them and their memory is zeroed
//! when they are dropped.

use std::fmt;

use crate::broker::DecodeError;

/// The most bytes of one secret (a master token is about 200 bytes, a
/// scoped token about 2 KiB).
pub const MAX_SECRET: usize = 64 * 1024;

/// The most bytes of the sync manager's state ([`Request::SetSyncState`]).
pub const MAX_STATE: usize = 1024 * 1024;

/// `AccountManager.VISIBILITY_*`.
pub mod visibility {
    pub const UNDEFINED: u32 = 0;
    pub const VISIBLE: u32 = 1;
    pub const USER_MANAGED_VISIBLE: u32 = 2;
    pub const NOT_VISIBLE: u32 = 3;
    pub const USER_MANAGED_NOT_VISIBLE: u32 = 4;

    /// Whether an app with it sees the account.
    pub fn sees(v: u32) -> bool {
        matches!(v, VISIBLE | USER_MANAGED_VISIBLE)
    }
}

mod op {
    pub const LIST: u8 = 1;
    pub const ADD: u8 = 2;
    pub const REMOVE: u8 = 3;
    pub const GET: u8 = 4;
    pub const SET: u8 = 5;
    pub const TOKEN: u8 = 6;
    pub const SET_TOKEN: u8 = 7;
    pub const INVALIDATE: u8 = 8;
    pub const CHOOSE: u8 = 9;
    pub const AUTHENTICATORS: u8 = 10;
    pub const BEGIN: u8 = 11;
    pub const VISIBILITY: u8 = 12;
    pub const SET_VISIBILITY: u8 = 13;
    pub const PACKAGES: u8 = 14;
    pub const ACCOUNTS_FOR: u8 = 15;
    pub const ADD_VISIBLE: u8 = 16;
    pub const RENAME: u8 = 17;
    pub const PREVIOUS_NAME: u8 = 18;
    pub const GRANT: u8 = 19;
    pub const TAKE_REMOVED: u8 = 20;
    pub const SYNC_STATE: u8 = 21;
    pub const SET_SYNC_STATE: u8 = 22;
    pub const SYNC_ADAPTERS: u8 = 23;

    pub const DONE: u8 = 0x81;
    pub const ACCOUNTS: u8 = 0x82;
    pub const VALUE: u8 = 0x83;
    pub const AUTHENTICATOR_LIST: u8 = 0x84;
    pub const SESSION: u8 = 0x85;
    pub const NUMBER: u8 = 0x86;
    pub const PACKAGE_LIST: u8 = 0x87;
    pub const VISIBILITIES: u8 = 0x88;
    pub const REMOVED: u8 = 0x89;
    pub const STATE: u8 = 0x8a;
    pub const SYNC_ADAPTER_LIST: u8 = 0x8b;
}

/// Bytes that must never be printed or logged: a token, a password, a
/// user data value. `Debug` shows only that there is a secret; the bytes
/// are zeroed when the value is dropped.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Secret(Vec<u8>);

impl Secret {
    pub fn new(bytes: impl Into<Vec<u8>>) -> Self {
        Self(bytes.into())
    }

    /// The bytes, for the one place that needs them (encoding, storage,
    /// the comparison of an invalidated token).
    pub fn expose(&self) -> &[u8] {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }
}

impl From<&str> for Secret {
    fn from(s: &str) -> Self {
        Self(s.as_bytes().to_vec())
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.0.fill(0);
        // Keeps the zeroing from being optimized away as a dead store.
        std::hint::black_box(&self.0);
    }
}

/// An account as `android.accounts.Account` names it.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Account {
    pub name: String,
    pub account_type: String,
}

impl Account {
    pub fn new(name: impl Into<String>, account_type: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            account_type: account_type.into(),
        }
    }
}

/// What the authenticator of an account type is asked for
/// ([`Request::Begin`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Action {
    AddAccount = 1,
    GetAuthToken = 2,
    ConfirmCredentials = 3,
    UpdateCredentials = 4,
    EditProperties = 5,
    HasFeatures = 6,
    RemoveAccount = 7,
}

impl Action {
    pub const ALL: [Self; 7] = [
        Self::AddAccount,
        Self::GetAuthToken,
        Self::ConfirmCredentials,
        Self::UpdateCredentials,
        Self::EditProperties,
        Self::HasFeatures,
        Self::RemoveAccount,
    ];
}

/// An installed authenticator, with what `AuthenticatorDescription` says.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AuthenticatorInfo {
    pub account_type: String,
    pub package: String,
    /// Resources of the package; 0 for none.
    pub label: u32,
    pub icon: u32,
    pub small_icon: u32,
    pub preferences: u32,
    pub custom_tokens: bool,
}

/// The answer to [`Request::Begin`]: the service to bind.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Session {
    pub package: String,
    pub uid: u32,
    pub service: String,
    pub custom_tokens: bool,
    /// Whether the caller may get the token asked for without asking the
    /// user ([`Request::Grant`]).
    pub granted: bool,
}

/// An installed sync adapter, with what `SyncAdapterType` says.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncAdapterInfo {
    pub package: String,
    pub uid: u32,
    pub service: String,
    pub account_type: String,
    pub authority: String,
    pub user_visible: bool,
    pub supports_uploading: bool,
    pub allow_parallel: bool,
    pub always_syncable: bool,
    pub settings_activity: Option<String>,
}

/// An account operation of the system server's account manager.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// The accounts the caller sees: [`Response::Accounts`].
    List,
    /// `addAccountExplicitly` by the account's authenticator: the account,
    /// its password (for a Google account, the master token) and its user
    /// data. [`Response::Done`].
    Add {
        account: Account,
        password: Secret,
        user_data: Vec<(String, Secret)>,
    },
    /// `removeAccountExplicitly` by the authenticator: the account, its
    /// password, user data and tokens go. [`Response::Done`].
    Remove { account: Account },
    /// `getPassword` (empty `key`) or `getUserData`, by the authenticator:
    /// [`Response::Value`].
    Get { account: Account, key: String },
    /// `setPassword` or `clearPassword` (empty `key`), `setUserData`, by
    /// the authenticator: [`Response::Done`].
    Set {
        account: Account,
        key: String,
        value: Option<Secret>,
    },
    /// The scoped token of `token_type` issued for `package`, if one is
    /// kept: [`Response::Value`]. An app may ask only for its own package.
    Token {
        account: Account,
        token_type: String,
        package: String,
    },
    /// Keeps (or with `None` forgets) the scoped token of `token_type`
    /// issued for `package`; by the authenticator or the system server.
    /// [`Response::Done`].
    SetToken {
        account: Account,
        token_type: String,
        package: String,
        token: Option<Secret>,
    },
    /// `invalidateAuthToken`: forgets `token` where the caller may (its
    /// own package's tokens; every package's for the authenticator).
    /// [`Response::Done`].
    Invalidate { account_type: String, token: Secret },
    /// The user chooses an account for the caller (ADR 0238), among
    /// `accounts` and of `types` (`None`: any). Answered when they did:
    /// [`Response::Accounts`] with the one chosen, which the caller sees
    /// from then on, or with none.
    Choose {
        accounts: Option<Vec<Account>>,
        types: Option<Vec<String>>,
    },
    /// `getAuthenticatorTypes`: [`Response::Authenticators`].
    Authenticators,
    /// Before a call of the authenticator of `account_type` for the caller:
    /// whether the caller may ask it that, and which service it is.
    /// [`Response::Session`]; [`crate::broker::ErrorCode::NotFound`] without
    /// an authenticator, or for an account the caller does not see.
    Begin {
        action: Action,
        account_type: String,
        account_name: Option<String>,
        /// For [`Action::GetAuthToken`].
        token_type: String,
    },
    /// `getAccountVisibility`, by who manages the account:
    /// [`Response::Number`], one of [`visibility`]. `package` may be one of
    /// `AccountManager.PACKAGE_NAME_KEY_LEGACY_*`.
    Visibility { account: Account, package: String },
    /// `setAccountVisibility`, by who manages the account:
    /// [`Response::Number`], 1 when it is kept, 0 for a package that is not
    /// installed.
    SetVisibility {
        account: Account,
        package: String,
        visibility: u32,
    },
    /// `getPackagesAndVisibilityForAccount`, by who manages the account:
    /// [`Response::Packages`].
    Packages { account: Account },
    /// `getAccountsAndVisibilityForPackage`, by who manages the type; every
    /// type (`None`) for the system server only.
    /// [`Response::Visibilities`].
    AccountsFor {
        package: String,
        account_type: Option<String>,
    },
    /// `addAccountExplicitlyWithVisibility`: [`Request::Add`] with the
    /// visibility of some packages. [`Response::Done`].
    AddVisible {
        account: Account,
        password: Secret,
        user_data: Vec<(String, Secret)>,
        visibility: Vec<(String, u32)>,
    },
    /// `renameAccount`, by who manages the account; its tokens go.
    /// [`Response::Done`].
    Rename { account: Account, name: String },
    /// `getPreviousName`, by who sees the account: [`Response::Value`].
    PreviousName { account: Account },
    /// The user is asked whether the caller gets the account's tokens of
    /// `token_type`. Answered when they did: [`Response::Number`], 1 when
    /// it does.
    Grant {
        account: Account,
        token_type: String,
    },
    /// The accounts removed since the last call, each with a package that
    /// saw it; for the system server only. [`Response::Removed`].
    TakeRemoved,
    /// What the sync manager kept ([`Request::SetSyncState`]), empty for
    /// nothing; for the system server only. [`Response::State`].
    SyncState,
    /// Keeps the sync manager's state; for the system server only.
    /// [`Response::Done`].
    SetSyncState { state: Secret },
    /// The installed sync adapters; for the system server only.
    /// [`Response::SyncAdapters`].
    SyncAdapters,
}

/// sysd's answer to a [`Request`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Response {
    Done,
    Accounts(Vec<Account>),
    Value(Option<Secret>),
    Authenticators(Vec<AuthenticatorInfo>),
    Session(Session),
    Number(u32),
    Packages(Vec<(String, u32)>),
    Visibilities(Vec<(Account, u32)>),
    Removed(Vec<(Account, String)>),
    State(Secret),
    SyncAdapters(Vec<SyncAdapterInfo>),
}

struct W(Vec<u8>);

impl W {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn bytes(&mut self, b: &[u8]) {
        self.u32(b.len() as u32);
        self.0.extend_from_slice(b);
    }
    fn str(&mut self, s: &str) {
        self.bytes(s.as_bytes());
    }
    fn account(&mut self, a: &Account) {
        self.str(&a.name);
        self.str(&a.account_type);
    }
    fn secret(&mut self, s: &Secret) {
        self.bytes(s.expose());
    }
    fn bool(&mut self, v: bool) {
        self.u8(u8::from(v));
    }
    fn opt_str(&mut self, s: &Option<String>) {
        self.bool(s.is_some());
        if let Some(s) = s {
            self.str(s);
        }
    }
    fn list<T>(&mut self, v: &[T], mut f: impl FnMut(&mut Self, &T)) {
        self.u32(v.len() as u32);
        v.iter().for_each(|i| f(self, i));
    }
    /// The fields of [`Request::Add`].
    fn add(&mut self, account: &Account, password: &Secret, data: &[(String, Secret)]) {
        self.account(account);
        self.secret(password);
        self.list(data, |w, (k, v)| {
            w.str(k);
            w.secret(v);
        });
    }
    fn opt_secret(&mut self, s: &Option<Secret>) {
        match s {
            Some(s) => {
                self.u8(1);
                self.secret(s);
            }
            None => self.u8(0),
        }
    }
}

struct R<'a>(&'a [u8]);

impl<'a> R<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        if self.0.len() < n {
            return Err(DecodeError::Truncated);
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> Result<u32, DecodeError> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn bool(&mut self) -> Result<bool, DecodeError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(DecodeError::Truncated),
        }
    }
    fn str(&mut self) -> Result<String, DecodeError> {
        let n = self.u32()? as usize;
        let b = self.take(n)?;
        String::from_utf8(b.to_vec()).map_err(|_| DecodeError::InvalidUtf8)
    }
    fn secret(&mut self) -> Result<Secret, DecodeError> {
        self.secret_up_to(MAX_SECRET)
    }
    fn opt_str(&mut self) -> Result<Option<String>, DecodeError> {
        self.bool()?.then(|| self.str()).transpose()
    }
    /// A list of items of at least `min` bytes each.
    fn list<T>(
        &mut self,
        min: usize,
        mut f: impl FnMut(&mut Self) -> Result<T, DecodeError>,
    ) -> Result<Vec<T>, DecodeError> {
        let n = self.count(min)?;
        (0..n).map(|_| f(self)).collect()
    }
    fn secret_up_to(&mut self, max: usize) -> Result<Secret, DecodeError> {
        let n = self.u32()? as usize;
        if n > max {
            return Err(DecodeError::Truncated);
        }
        Ok(Secret(self.take(n)?.to_vec()))
    }
    fn opt_secret(&mut self) -> Result<Option<Secret>, DecodeError> {
        Ok(if self.bool()? {
            Some(self.secret()?)
        } else {
            None
        })
    }
    fn account(&mut self) -> Result<Account, DecodeError> {
        Ok(Account {
            name: self.str()?,
            account_type: self.str()?,
        })
    }
    /// A count of items of at least `min` bytes each, checked against
    /// what is left before anything is allocated.
    fn count(&mut self, min: usize) -> Result<usize, DecodeError> {
        let n = self.u32()? as usize;
        if n > self.0.len() / min.max(1) {
            return Err(DecodeError::Truncated);
        }
        Ok(n)
    }
    fn end(&self) -> Result<(), DecodeError> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(DecodeError::TrailingBytes)
        }
    }
}

impl Request {
    pub fn encode(&self) -> Secret {
        let mut w = W(Vec::new());
        match self {
            Self::List => w.u8(op::LIST),
            Self::Add {
                account,
                password,
                user_data,
            } => {
                w.u8(op::ADD);
                w.add(account, password, user_data);
            }
            Self::Remove { account } => {
                w.u8(op::REMOVE);
                w.account(account);
            }
            Self::Get { account, key } => {
                w.u8(op::GET);
                w.account(account);
                w.str(key);
            }
            Self::Set {
                account,
                key,
                value,
            } => {
                w.u8(op::SET);
                w.account(account);
                w.str(key);
                w.opt_secret(value);
            }
            Self::Token {
                account,
                token_type,
                package,
            } => {
                w.u8(op::TOKEN);
                w.account(account);
                w.str(token_type);
                w.str(package);
            }
            Self::SetToken {
                account,
                token_type,
                package,
                token,
            } => {
                w.u8(op::SET_TOKEN);
                w.account(account);
                w.str(token_type);
                w.str(package);
                w.opt_secret(token);
            }
            Self::Invalidate {
                account_type,
                token,
            } => {
                w.u8(op::INVALIDATE);
                w.str(account_type);
                w.secret(token);
            }
            Self::Choose { accounts, types } => {
                w.u8(op::CHOOSE);
                w.u8(u8::from(accounts.is_some()));
                if let Some(v) = accounts {
                    w.u32(v.len() as u32);
                    v.iter().for_each(|a| w.account(a));
                }
                w.u8(u8::from(types.is_some()));
                if let Some(v) = types {
                    w.u32(v.len() as u32);
                    v.iter().for_each(|t| w.str(t));
                }
            }
            Self::Authenticators => w.u8(op::AUTHENTICATORS),
            Self::Begin {
                action,
                account_type,
                account_name,
                token_type,
            } => {
                w.u8(op::BEGIN);
                w.u8(*action as u8);
                w.str(account_type);
                w.opt_str(account_name);
                w.str(token_type);
            }
            Self::Visibility { account, package } => {
                w.u8(op::VISIBILITY);
                w.account(account);
                w.str(package);
            }
            Self::SetVisibility {
                account,
                package,
                visibility,
            } => {
                w.u8(op::SET_VISIBILITY);
                w.account(account);
                w.str(package);
                w.u32(*visibility);
            }
            Self::Packages { account } => {
                w.u8(op::PACKAGES);
                w.account(account);
            }
            Self::AccountsFor {
                package,
                account_type,
            } => {
                w.u8(op::ACCOUNTS_FOR);
                w.str(package);
                w.opt_str(account_type);
            }
            Self::AddVisible {
                account,
                password,
                user_data,
                visibility,
            } => {
                w.u8(op::ADD_VISIBLE);
                w.add(account, password, user_data);
                w.list(visibility, |w, (p, v)| {
                    w.str(p);
                    w.u32(*v);
                });
            }
            Self::Rename { account, name } => {
                w.u8(op::RENAME);
                w.account(account);
                w.str(name);
            }
            Self::PreviousName { account } => {
                w.u8(op::PREVIOUS_NAME);
                w.account(account);
            }
            Self::Grant {
                account,
                token_type,
            } => {
                w.u8(op::GRANT);
                w.account(account);
                w.str(token_type);
            }
            Self::TakeRemoved => w.u8(op::TAKE_REMOVED),
            Self::SyncState => w.u8(op::SYNC_STATE),
            Self::SetSyncState { state } => {
                w.u8(op::SET_SYNC_STATE);
                w.secret(state);
            }
            Self::SyncAdapters => w.u8(op::SYNC_ADAPTERS),
        }
        Secret(std::mem::take(&mut w.0))
    }

    pub fn decode(b: &[u8]) -> Result<Self, DecodeError> {
        let mut r = R(b);
        let req = match r.u8()? {
            op::LIST => Self::List,
            op::ADD => {
                let account = r.account()?;
                let password = r.secret()?;
                let n = r.count(8)?;
                let mut user_data = Vec::with_capacity(n);
                for _ in 0..n {
                    user_data.push((r.str()?, r.secret()?));
                }
                Self::Add {
                    account,
                    password,
                    user_data,
                }
            }
            op::REMOVE => Self::Remove {
                account: r.account()?,
            },
            op::GET => Self::Get {
                account: r.account()?,
                key: r.str()?,
            },
            op::SET => Self::Set {
                account: r.account()?,
                key: r.str()?,
                value: r.opt_secret()?,
            },
            op::TOKEN => Self::Token {
                account: r.account()?,
                token_type: r.str()?,
                package: r.str()?,
            },
            op::SET_TOKEN => Self::SetToken {
                account: r.account()?,
                token_type: r.str()?,
                package: r.str()?,
                token: r.opt_secret()?,
            },
            op::INVALIDATE => Self::Invalidate {
                account_type: r.str()?,
                token: r.secret()?,
            },
            op::CHOOSE => Self::Choose {
                accounts: if r.bool()? {
                    let n = r.count(8)?;
                    Some((0..n).map(|_| r.account()).collect::<Result<_, _>>()?)
                } else {
                    None
                },
                types: if r.bool()? {
                    let n = r.count(4)?;
                    Some((0..n).map(|_| r.str()).collect::<Result<_, _>>()?)
                } else {
                    None
                },
            },
            op::AUTHENTICATORS => Self::Authenticators,
            op::BEGIN => {
                let a = r.u8()?;
                Self::Begin {
                    action: Action::ALL
                        .into_iter()
                        .find(|x| *x as u8 == a)
                        .ok_or(DecodeError::UnknownKind(u16::from(a)))?,
                    account_type: r.str()?,
                    account_name: r.opt_str()?,
                    token_type: r.str()?,
                }
            }
            op::VISIBILITY => Self::Visibility {
                account: r.account()?,
                package: r.str()?,
            },
            op::SET_VISIBILITY => Self::SetVisibility {
                account: r.account()?,
                package: r.str()?,
                visibility: r.u32()?,
            },
            op::PACKAGES => Self::Packages {
                account: r.account()?,
            },
            op::ACCOUNTS_FOR => Self::AccountsFor {
                package: r.str()?,
                account_type: r.opt_str()?,
            },
            op::ADD_VISIBLE => Self::AddVisible {
                account: r.account()?,
                password: r.secret()?,
                user_data: r.list(8, |r| Ok((r.str()?, r.secret()?)))?,
                visibility: r.list(8, |r| Ok((r.str()?, r.u32()?)))?,
            },
            op::RENAME => Self::Rename {
                account: r.account()?,
                name: r.str()?,
            },
            op::PREVIOUS_NAME => Self::PreviousName {
                account: r.account()?,
            },
            op::GRANT => Self::Grant {
                account: r.account()?,
                token_type: r.str()?,
            },
            op::TAKE_REMOVED => Self::TakeRemoved,
            op::SYNC_STATE => Self::SyncState,
            op::SET_SYNC_STATE => Self::SetSyncState {
                state: r.secret_up_to(MAX_STATE)?,
            },
            op::SYNC_ADAPTERS => Self::SyncAdapters,
            k => return Err(DecodeError::UnknownKind(u16::from(k))),
        };
        r.end()?;
        Ok(req)
    }
}

impl Response {
    pub fn encode(&self) -> Secret {
        let mut w = W(Vec::new());
        match self {
            Self::Done => w.u8(op::DONE),
            Self::Accounts(v) => {
                w.u8(op::ACCOUNTS);
                w.u32(v.len() as u32);
                for a in v {
                    w.account(a);
                }
            }
            Self::Value(v) => {
                w.u8(op::VALUE);
                w.opt_secret(v);
            }
            Self::Authenticators(v) => {
                w.u8(op::AUTHENTICATOR_LIST);
                w.list(v, |w, a| {
                    w.str(&a.account_type);
                    w.str(&a.package);
                    w.u32(a.label);
                    w.u32(a.icon);
                    w.u32(a.small_icon);
                    w.u32(a.preferences);
                    w.bool(a.custom_tokens);
                });
            }
            Self::Session(s) => {
                w.u8(op::SESSION);
                w.str(&s.package);
                w.u32(s.uid);
                w.str(&s.service);
                w.bool(s.custom_tokens);
                w.bool(s.granted);
            }
            Self::Number(n) => {
                w.u8(op::NUMBER);
                w.u32(*n);
            }
            Self::Packages(v) => {
                w.u8(op::PACKAGE_LIST);
                w.list(v, |w, (p, n)| {
                    w.str(p);
                    w.u32(*n);
                });
            }
            Self::Visibilities(v) => {
                w.u8(op::VISIBILITIES);
                w.list(v, |w, (a, n)| {
                    w.account(a);
                    w.u32(*n);
                });
            }
            Self::Removed(v) => {
                w.u8(op::REMOVED);
                w.list(v, |w, (a, p)| {
                    w.account(a);
                    w.str(p);
                });
            }
            Self::State(s) => {
                w.u8(op::STATE);
                w.secret(s);
            }
            Self::SyncAdapters(v) => {
                w.u8(op::SYNC_ADAPTER_LIST);
                w.list(v, |w, a| {
                    w.str(&a.package);
                    w.u32(a.uid);
                    w.str(&a.service);
                    w.str(&a.account_type);
                    w.str(&a.authority);
                    w.bool(a.user_visible);
                    w.bool(a.supports_uploading);
                    w.bool(a.allow_parallel);
                    w.bool(a.always_syncable);
                    w.opt_str(&a.settings_activity);
                });
            }
        }
        Secret(std::mem::take(&mut w.0))
    }

    pub fn decode(b: &[u8]) -> Result<Self, DecodeError> {
        let mut r = R(b);
        let resp = match r.u8()? {
            op::DONE => Self::Done,
            op::ACCOUNTS => {
                let n = r.count(8)?;
                let mut v = Vec::with_capacity(n);
                for _ in 0..n {
                    v.push(r.account()?);
                }
                Self::Accounts(v)
            }
            op::VALUE => Self::Value(r.opt_secret()?),
            op::AUTHENTICATOR_LIST => Self::Authenticators(r.list(25, |r| {
                Ok(AuthenticatorInfo {
                    account_type: r.str()?,
                    package: r.str()?,
                    label: r.u32()?,
                    icon: r.u32()?,
                    small_icon: r.u32()?,
                    preferences: r.u32()?,
                    custom_tokens: r.bool()?,
                })
            })?),
            op::SESSION => Self::Session(Session {
                package: r.str()?,
                uid: r.u32()?,
                service: r.str()?,
                custom_tokens: r.bool()?,
                granted: r.bool()?,
            }),
            op::NUMBER => Self::Number(r.u32()?),
            op::PACKAGE_LIST => Self::Packages(r.list(8, |r| Ok((r.str()?, r.u32()?)))?),
            op::VISIBILITIES => Self::Visibilities(r.list(12, |r| Ok((r.account()?, r.u32()?)))?),
            op::REMOVED => Self::Removed(r.list(12, |r| Ok((r.account()?, r.str()?)))?),
            op::STATE => Self::State(r.secret_up_to(MAX_STATE)?),
            op::SYNC_ADAPTER_LIST => Self::SyncAdapters(r.list(25, |r| {
                Ok(SyncAdapterInfo {
                    package: r.str()?,
                    uid: r.u32()?,
                    service: r.str()?,
                    account_type: r.str()?,
                    authority: r.str()?,
                    user_visible: r.bool()?,
                    supports_uploading: r.bool()?,
                    allow_parallel: r.bool()?,
                    always_syncable: r.bool()?,
                    settings_activity: r.opt_str()?,
                })
            })?),
            k => return Err(DecodeError::UnknownKind(u16::from(k))),
        };
        r.end()?;
        Ok(resp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_never_shows_in_debug() {
        let token = "aas_et/MADE-UP-TOKEN-0123456789";
        let r = Request::Add {
            account: Account::new("user@example.org", "com.google"),
            password: Secret::from(token),
            user_data: vec![("services".into(), Secret::from("made-up-value"))],
        };
        let shown = format!("{r:?}");
        assert!(!shown.contains("MADE-UP"), "{shown}");
        assert!(!shown.contains("made-up-value"), "{shown}");
        assert!(shown.contains("user@example.org"));
        let bytes = r.encode();
        assert!(!format!("{bytes:?}").contains("MADE-UP"));
    }

    #[test]
    fn requests_and_responses_round_trip() {
        let a = Account::new("user@example.org", "com.google");
        for r in [
            Request::List,
            Request::Remove { account: a.clone() },
            Request::Get {
                account: a.clone(),
                key: String::new(),
            },
            Request::Set {
                account: a.clone(),
                key: "k".into(),
                value: None,
            },
            Request::Token {
                account: a.clone(),
                token_type: "oauth2:email".into(),
                package: "com.example.a".into(),
            },
            Request::SetToken {
                account: a.clone(),
                token_type: "oauth2:email".into(),
                package: "com.example.a".into(),
                token: Some(Secret::from("ya29.made-up")),
            },
            Request::Invalidate {
                account_type: "com.google".into(),
                token: Secret::from("ya29.made-up"),
            },
        ] {
            assert_eq!(Request::decode(r.encode().expose()), Ok(r));
        }
        for r in [
            Response::Done,
            Response::Accounts(vec![a]),
            Response::Value(None),
            Response::Value(Some(Secret::from("x"))),
        ] {
            assert_eq!(Response::decode(r.encode().expose()), Ok(r));
        }
        assert_eq!(Request::decode(&[]), Err(DecodeError::Truncated));
        assert_eq!(
            Request::decode(&[op::LIST, 0]),
            Err(DecodeError::TrailingBytes)
        );
        assert_eq!(Request::decode(&[99]), Err(DecodeError::UnknownKind(99)));
        // A count larger than the bytes left is refused before allocating.
        let mut b = vec![op::ADD];
        b.extend_from_slice(&[0; 4]);
        b.extend_from_slice(&[0; 4]);
        b.extend_from_slice(&[0; 4]);
        b.extend_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(Request::decode(&b), Err(DecodeError::Truncated));
    }
}
