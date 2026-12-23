//! Messages of the kinds 0x00E0..=0x00EF: the accounts of the user's apps
//! and the Google account, on the management app's page (ADR 0245).
//!
//! ```text
//! 0x00E0 List    str locale                            -> List
//! 0x00E1 Remove  str name, str type                    -> Changed
//! 0x00E2 Hide    str name, str type, str package       -> Changed
//!
//! 0x80E0 List    u32 count, count * (str name, str type, app,
//!                u32 count, count * app)
//! 0x80E1 Changed
//! ```
//!
//! An app is `str package, str label, str icon PNG`: first the one whose
//! account it is, then the others that see it. Nothing here has a password
//! or a token. App processes are refused.
//!
//! A sysd without them answers `UnknownRequest`.

use std::fmt;

use super::{DecodeError, Reader, Writer};
use crate::account::Account;

const LIST: u16 = 0x00E0;
const REMOVE: u16 = 0x00E1;
const HIDE: u16 = 0x00E2;

const LIST_REPLY: u16 = 0x80E0;
const CHANGED: u16 = 0x80E1;

/// What the accounts page asks.
#[derive(Clone, PartialEq, Eq)]
pub enum AccountsRequest {
    List {
        locale: String,
    },
    /// Removes an account with everything kept for it; the Google account
    /// is signed out.
    Remove {
        account: Account,
    },
    /// `package` does not see the account any more.
    Hide {
        account: Account,
        package: String,
    },
}

/// Without the account's name.
impl fmt::Debug for AccountsRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::List { .. } => "List",
            Self::Remove { .. } => "Remove",
            Self::Hide { .. } => "Hide",
        })
    }
}

/// An app for the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountApp {
    pub package: String,
    pub label: String,
    /// A PNG; empty when there is none.
    pub icon_png: String,
}

/// An account and the apps that have to do with it.
#[derive(Clone, PartialEq, Eq)]
pub struct AccountEntry {
    pub account: Account,
    /// The app whose account it is; for the Google account microG.
    pub app: AccountApp,
    /// The other apps that see it.
    pub seen_by: Vec<AccountApp>,
}

/// sysd's answers to an [`AccountsRequest`].
#[derive(Clone, PartialEq, Eq)]
pub enum AccountsResponse {
    List(Vec<AccountEntry>),
    Changed,
}

/// Without the accounts' names.
impl fmt::Debug for AccountsResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::List(v) => f.debug_tuple("List").field(&v.len()).finish(),
            Self::Changed => f.write_str("Changed"),
        }
    }
}

/// Whether `kind` is a request of this family.
pub(super) fn is_request(kind: u16) -> bool {
    (LIST..=HIDE).contains(&kind)
}

/// Whether `kind` is a response of this family.
pub(super) fn is_response(kind: u16) -> bool {
    (LIST_REPLY..=CHANGED).contains(&kind)
}

fn write_account(w: &mut Writer, a: &Account) {
    w.str(&a.name);
    w.str(&a.account_type);
}

fn read_account(r: &mut Reader<'_>) -> Result<Account, DecodeError> {
    Ok(Account::new(r.str()?, r.str()?))
}

fn write_app(w: &mut Writer, a: &AccountApp) {
    w.str(&a.package);
    w.str(&a.label);
    w.str(&a.icon_png);
}

fn read_app(r: &mut Reader<'_>) -> Result<AccountApp, DecodeError> {
    Ok(AccountApp {
        package: r.str()?,
        label: r.str()?,
        icon_png: r.str()?,
    })
}

impl AccountsRequest {
    pub(super) fn write(&self, id: u32) -> Writer {
        let mut w;
        match self {
            Self::List { locale } => {
                w = Writer::new(LIST, id);
                w.str(locale);
            }
            Self::Remove { account } => {
                w = Writer::new(REMOVE, id);
                write_account(&mut w, account);
            }
            Self::Hide { account, package } => {
                w = Writer::new(HIDE, id);
                write_account(&mut w, account);
                w.str(package);
            }
        }
        w
    }

    pub(super) fn read(kind: u16, r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(match kind {
            LIST => Self::List { locale: r.str()? },
            REMOVE => Self::Remove {
                account: read_account(r)?,
            },
            HIDE => Self::Hide {
                account: read_account(r)?,
                package: r.str()?,
            },
            k => return Err(DecodeError::UnknownKind(k)),
        })
    }
}

impl AccountsResponse {
    pub(super) fn write(&self, id: u32) -> Writer {
        match self {
            Self::List(v) => {
                let mut w = Writer::new(LIST_REPLY, id);
                w.u32(v.len() as u32);
                for e in v {
                    write_account(&mut w, &e.account);
                    write_app(&mut w, &e.app);
                    w.u32(e.seen_by.len() as u32);
                    e.seen_by.iter().for_each(|a| write_app(&mut w, a));
                }
                w
            }
            Self::Changed => Writer::new(CHANGED, id),
        }
    }

    pub(super) fn read(kind: u16, r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(match kind {
            LIST_REPLY => {
                // Strings are at least their length field.
                let n = r.count(14)?;
                let mut v = Vec::with_capacity(n);
                for _ in 0..n {
                    let account = read_account(r)?;
                    let app = read_app(r)?;
                    let n = r.count(6)?;
                    v.push(AccountEntry {
                        account,
                        app,
                        seen_by: (0..n).map(|_| read_app(r)).collect::<Result<_, _>>()?,
                    });
                }
                Self::List(v)
            }
            CHANGED => Self::Changed,
            k => return Err(DecodeError::UnknownKind(k)),
        })
    }
}
