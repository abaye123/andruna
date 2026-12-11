//! Messages of the kinds 0x00D0..=0x00DF: the saved passwords, on the
//! management app's page (ADR 0208).
//!
//! ```text
//! 0x00D0 List         str locale                         -> List
//! 0x00D1 SetEnabled   u8 enabled                         -> Changed
//! 0x00D2 Reveal       u64 id, u64 window                 -> Revealed | NotVerified
//! 0x00D3 Copy         u64 id, u64 window                 -> Changed | NotVerified
//! 0x00D4 Edit         u64 id, bytes user name,
//!                     u8 flag, bytes password (flag 1)   -> Changed
//! 0x00D5 Delete       u32 count, count * u64 id          -> Changed
//! 0x00D6 AllowSaving  u64 id of a "never" entry          -> Changed
//!
//! 0x80D0 List         u8 enabled, u8 Windows Hello availability,
//!                     u32 count, count * (owner, bytes user name,
//!                     u64 updated), u32 count, count * owner
//! 0x80D1 Changed
//! 0x80D2 Revealed     bytes password
//! 0x80D3 NotVerified  u8 Windows Hello outcome
//! ```
//!
//! An owner is `u64 id, str package, str label, str icon PNG, u8 app`. The
//! list has no password: one leaves sysd only for `Reveal`, after Windows
//! Hello verified the user over the manager's `window`; a copy is made by
//! sysd itself. App processes are refused.
//!
//! A sysd without them answers `UnknownRequest`.

use std::fmt;

use super::{DecodeError, Reader, Writer};
use crate::account::Secret;

const LIST: u16 = 0x00D0;
const SET_ENABLED: u16 = 0x00D1;
const REVEAL: u16 = 0x00D2;
const COPY: u16 = 0x00D3;
const EDIT: u16 = 0x00D4;
const DELETE: u16 = 0x00D5;
const ALLOW_SAVING: u16 = 0x00D6;

const LIST_REPLY: u16 = 0x80D0;
const CHANGED: u16 = 0x80D1;
const REVEALED: u16 = 0x80D2;
const NOT_VERIFIED: u16 = 0x80D3;

/// What the saved passwords page asks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PasswordsRequest {
    List {
        locale: String,
    },
    SetEnabled {
        enabled: bool,
    },
    /// `window` is the manager's window, for Windows Hello's dialog.
    Reveal {
        id: u64,
        window: u64,
    },
    Copy {
        id: u64,
        window: u64,
    },
    /// `password` `None` keeps the one there is.
    Edit {
        id: u64,
        user: Secret,
        password: Option<Secret>,
    },
    Delete {
        ids: Vec<u64>,
    },
    /// Takes an app off the "never" list.
    AllowSaving {
        id: u64,
    },
}

/// What is installed under a sign-in's package name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasswordApp {
    Installed,
    /// Uninstalled; a reinstall finds the sign-in.
    NotInstalled,
    /// An app signed by someone else: it is not offered the sign-in.
    OtherSigner,
    /// A value this version does not know.
    Other(u8),
}

impl PasswordApp {
    fn to_u8(self) -> u8 {
        match self {
            Self::Installed => 0,
            Self::NotInstalled => 1,
            Self::OtherSigner => 2,
            Self::Other(v) => v,
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Installed,
            1 => Self::NotInstalled,
            2 => Self::OtherSigner,
            v => Self::Other(v),
        }
    }
}

/// The app of a saved sign-in, or one on the "never" list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PasswordOwner {
    pub id: u64,
    pub package: String,
    pub label: String,
    /// A PNG; empty when there is none, as for an app not installed.
    pub icon_png: String,
    pub app: PasswordApp,
}

/// A saved sign-in, without its password.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedSignIn {
    pub owner: PasswordOwner,
    /// The user name (UTF-8); `Debug` does not show it.
    pub user: Secret,
    /// Milliseconds since 1970.
    pub updated_ms: u64,
}

/// sysd's answers to a [`PasswordsRequest`].
#[derive(Clone, PartialEq, Eq)]
pub enum PasswordsResponse {
    List {
        enabled: bool,
        /// Windows Hello's availability (`broker::hello`); showing and
        /// copying need `AVAILABLE`.
        hello: u8,
        entries: Vec<SavedSignIn>,
        never: Vec<PasswordOwner>,
    },
    Changed,
    Revealed {
        password: Secret,
    },
    /// Windows Hello did not verify the user: its outcome code.
    NotVerified {
        outcome: u8,
    },
}

impl fmt::Debug for PasswordsResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::List { enabled, hello, .. } => f
                .debug_struct("List")
                .field("enabled", enabled)
                .field("hello", hello)
                .finish_non_exhaustive(),
            Self::Changed => f.write_str("Changed"),
            Self::Revealed { .. } => f.write_str("Revealed(<redacted>)"),
            Self::NotVerified { outcome } => f
                .debug_struct("NotVerified")
                .field("outcome", outcome)
                .finish(),
        }
    }
}

/// Whether `kind` is a request of this family.
pub(super) fn is_request(kind: u16) -> bool {
    (LIST..=ALLOW_SAVING).contains(&kind)
}

/// Whether `kind` is a response of this family.
pub(super) fn is_response(kind: u16) -> bool {
    (LIST_REPLY..=NOT_VERIFIED).contains(&kind)
}

impl PasswordsRequest {
    pub(super) fn write(&self, id: u32) -> Writer {
        let mut w;
        match self {
            Self::List { locale } => {
                w = Writer::new(LIST, id);
                w.str(locale);
            }
            Self::SetEnabled { enabled } => {
                w = Writer::new(SET_ENABLED, id);
                w.u8(u8::from(*enabled));
            }
            Self::Reveal { id: entry, window } => {
                w = Writer::new(REVEAL, id);
                w.u64(*entry);
                w.u64(*window);
            }
            Self::Copy { id: entry, window } => {
                w = Writer::new(COPY, id);
                w.u64(*entry);
                w.u64(*window);
            }
            Self::Edit {
                id: entry,
                user,
                password,
            } => {
                w = Writer::new(EDIT, id);
                w.u64(*entry);
                w.bytes(user.expose());
                w.u8(u8::from(password.is_some()));
                if let Some(p) = password {
                    w.bytes(p.expose());
                }
            }
            Self::Delete { ids } => {
                w = Writer::new(DELETE, id);
                super::dialogs::write_ids(&mut w, ids);
            }
            Self::AllowSaving { id: entry } => {
                w = Writer::new(ALLOW_SAVING, id);
                w.u64(*entry);
            }
        }
        w
    }

    pub(super) fn read(kind: u16, r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(match kind {
            LIST => Self::List { locale: r.str()? },
            SET_ENABLED => Self::SetEnabled { enabled: r.bool()? },
            REVEAL => Self::Reveal {
                id: r.u64()?,
                window: r.u64()?,
            },
            COPY => Self::Copy {
                id: r.u64()?,
                window: r.u64()?,
            },
            EDIT => Self::Edit {
                id: r.u64()?,
                user: Secret::new(r.bytes()?),
                password: if r.bool()? {
                    Some(Secret::new(r.bytes()?))
                } else {
                    None
                },
            },
            DELETE => Self::Delete {
                ids: super::dialogs::read_ids(r)?,
            },
            ALLOW_SAVING => Self::AllowSaving { id: r.u64()? },
            k => return Err(DecodeError::UnknownKind(k)),
        })
    }
}

fn write_owner(w: &mut Writer, o: &PasswordOwner) {
    w.u64(o.id);
    w.str(&o.package);
    w.str(&o.label);
    w.str(&o.icon_png);
    w.u8(o.app.to_u8());
}

fn read_owner(r: &mut Reader<'_>) -> Result<PasswordOwner, DecodeError> {
    Ok(PasswordOwner {
        id: r.u64()?,
        package: r.str()?,
        label: r.str()?,
        icon_png: r.str()?,
        app: PasswordApp::from_u8(r.u8()?),
    })
}

impl PasswordsResponse {
    pub(super) fn write(&self, id: u32) -> Writer {
        let mut w;
        match self {
            Self::List {
                enabled,
                hello,
                entries,
                never,
            } => {
                w = Writer::new(LIST_REPLY, id);
                w.u8(u8::from(*enabled));
                w.u8(*hello);
                w.u32(entries.len() as u32);
                for e in entries {
                    write_owner(&mut w, &e.owner);
                    w.bytes(e.user.expose());
                    w.u64(e.updated_ms);
                }
                w.u32(never.len() as u32);
                for o in never {
                    write_owner(&mut w, o);
                }
            }
            Self::Changed => w = Writer::new(CHANGED, id),
            Self::Revealed { password } => {
                w = Writer::new(REVEALED, id);
                w.bytes(password.expose());
            }
            Self::NotVerified { outcome } => {
                w = Writer::new(NOT_VERIFIED, id);
                w.u8(*outcome);
            }
        }
        w
    }

    pub(super) fn read(kind: u16, r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(match kind {
            LIST_REPLY => {
                let enabled = r.bool()?;
                let hello = r.u8()?;
                let n = r.count(27)?;
                let mut entries = Vec::with_capacity(n);
                for _ in 0..n {
                    entries.push(SavedSignIn {
                        owner: read_owner(r)?,
                        user: Secret::new(r.bytes()?),
                        updated_ms: r.u64()?,
                    });
                }
                let n = r.count(15)?;
                let mut never = Vec::with_capacity(n);
                for _ in 0..n {
                    never.push(read_owner(r)?);
                }
                Self::List {
                    enabled,
                    hello,
                    entries,
                    never,
                }
            }
            CHANGED => Self::Changed,
            REVEALED => Self::Revealed {
                password: Secret::new(r.bytes()?),
            },
            NOT_VERIFIED => Self::NotVerified { outcome: r.u8()? },
            k => return Err(DecodeError::UnknownKind(k)),
        })
    }
}
