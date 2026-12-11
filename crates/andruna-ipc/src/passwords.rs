//! The saved password requests of the broker channel (ADR 0208).
//!
//! The system server's `autofill` service keeps no passwords: sysd has the
//! store, draws the offer under the field, verifies the user with Windows
//! Hello and asks whether to save. The service forwards what happens in an
//! app's sign-in form as a [`crate::broker::Call::Passwords`] whose
//! `request` is a [`Request`] encoded here, with the identity of the app;
//! sysd answers with a [`crate::broker::Reply::Passwords`] carrying a
//! [`Response`], or with a broker error.
//!
//! ```text
//! u8 op
//! ... fields of the op
//! ```
//!
//! Integers are little-endian; secrets are `u32` byte length and the bytes;
//! booleans a `u8`.
//!
//! | op | request | fields |
//! | --- | --- | --- |
//! | 1 | State | |
//! | 2 | Offer | u32 request, rect, u8 rtl |
//! | 3 | Place | u32 request, rect |
//! | 4 | Withdraw | u32 request |
//! | 5 | Save | secret user name, secret password |
//!
//! A rect is `i32 left, top, right, bottom` in pixels of the app's window.
//! Responses: `0x81` Done, `0x82` State (u8 enabled, u8 may save, u32
//! count), `0x83` Filled (secret user name, secret password), `0x84` Closed
//! (u8 whether the user closed the offer), `0x85` NotShown.

use std::fmt;

use crate::account::{MAX_SECRET, Secret};
use crate::broker::DecodeError;

mod op {
    pub const STATE: u8 = 1;
    pub const OFFER: u8 = 2;
    pub const PLACE: u8 = 3;
    pub const WITHDRAW: u8 = 4;
    pub const SAVE: u8 = 5;

    pub const DONE: u8 = 0x81;
    pub const STATE_REPLY: u8 = 0x82;
    pub const FILLED: u8 = 0x83;
    pub const CLOSED: u8 = 0x84;
    pub const NOT_SHOWN: u8 = 0x85;
}

/// Where the offer goes, in pixels of the app's window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// What the `autofill` service asks for the app that made the Binder call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// Whether saved passwords are on, and what there is for the app:
    /// [`Response::State`].
    State,
    /// Shows the app's sign-ins at `at` and waits for the user's choice:
    /// [`Response::Filled`] or [`Response::Closed`]. `request` names the
    /// offer in [`Request::Place`] and [`Request::Withdraw`]; one offer per
    /// app at a time.
    Offer { request: u32, at: Rect, rtl: bool },
    /// The field moved. [`Response::Done`].
    Place { request: u32, at: Rect },
    /// The field is left, the app was touched beside the list, or the form
    /// ended. [`Response::Done`], or [`Response::NotShown`].
    Withdraw { request: u32 },
    /// A sign-in form ended with these values. sysd asks the user when they
    /// are new; answered before the user does. [`Response::Done`].
    Save { user: Secret, password: Secret },
}

/// sysd's answer to a [`Request`].
#[derive(Clone, PartialEq, Eq)]
pub enum Response {
    Done,
    State {
        /// The user's switch for the whole feature.
        enabled: bool,
        /// Not "never for this app".
        may_save: bool,
        /// How many sign-ins the app has.
        count: u32,
    },
    /// The user chose a sign-in and was verified.
    Filled {
        user: Secret,
        password: Secret,
    },
    /// Nothing to fill: `by_user` when the user closed the offer or was not
    /// verified, else there is nothing to offer or it was withdrawn.
    Closed {
        by_user: bool,
    },
    /// The withdrawn offer stood, but the user did not see it: its app was
    /// not in front.
    NotShown,
}

impl fmt::Debug for Response {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Done => f.write_str("Done"),
            // How many an app has is the user's business.
            Self::State { enabled, .. } => f
                .debug_struct("State")
                .field("enabled", enabled)
                .finish_non_exhaustive(),
            Self::Filled { .. } => f.write_str("Filled(<redacted>)"),
            Self::Closed { by_user } => f.debug_struct("Closed").field("by_user", by_user).finish(),
            Self::NotShown => f.write_str("NotShown"),
        }
    }
}

struct W(Vec<u8>);

impl W {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn secret(&mut self, s: &Secret) {
        self.u32(s.len() as u32);
        self.0.extend_from_slice(s.expose());
    }
    fn rect(&mut self, r: &Rect) {
        for v in [r.left, r.top, r.right, r.bottom] {
            self.0.extend_from_slice(&v.to_le_bytes());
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
    fn bool(&mut self) -> Result<bool, DecodeError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(DecodeError::Truncated),
        }
    }
    fn u32(&mut self) -> Result<u32, DecodeError> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn secret(&mut self) -> Result<Secret, DecodeError> {
        let n = self.u32()? as usize;
        if n > MAX_SECRET {
            return Err(DecodeError::Truncated);
        }
        Ok(Secret::new(self.take(n)?))
    }
    fn rect(&mut self) -> Result<Rect, DecodeError> {
        Ok(Rect {
            left: self.u32()? as i32,
            top: self.u32()? as i32,
            right: self.u32()? as i32,
            bottom: self.u32()? as i32,
        })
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
        // Room for the longest, so that no copy of a secret stays behind in
        // a buffer the vector outgrew.
        let mut w = W(Vec::with_capacity(match self {
            Self::Save { user, password } => 16 + user.len() + password.len(),
            _ => 32,
        }));
        match self {
            Self::State => w.u8(op::STATE),
            Self::Offer { request, at, rtl } => {
                w.u8(op::OFFER);
                w.u32(*request);
                w.rect(at);
                w.u8(u8::from(*rtl));
            }
            Self::Place { request, at } => {
                w.u8(op::PLACE);
                w.u32(*request);
                w.rect(at);
            }
            Self::Withdraw { request } => {
                w.u8(op::WITHDRAW);
                w.u32(*request);
            }
            Self::Save { user, password } => {
                w.u8(op::SAVE);
                w.secret(user);
                w.secret(password);
            }
        }
        Secret::new(w.0)
    }

    pub fn decode(b: &[u8]) -> Result<Self, DecodeError> {
        let mut r = R(b);
        let req = match r.u8()? {
            op::STATE => Self::State,
            op::OFFER => Self::Offer {
                request: r.u32()?,
                at: r.rect()?,
                rtl: r.bool()?,
            },
            op::PLACE => Self::Place {
                request: r.u32()?,
                at: r.rect()?,
            },
            op::WITHDRAW => Self::Withdraw { request: r.u32()? },
            op::SAVE => Self::Save {
                user: r.secret()?,
                password: r.secret()?,
            },
            k => return Err(DecodeError::UnknownKind(u16::from(k))),
        };
        r.end()?;
        Ok(req)
    }
}

impl Response {
    pub fn encode(&self) -> Secret {
        let mut w = W(Vec::with_capacity(match self {
            Self::Filled { user, password } => 16 + user.len() + password.len(),
            _ => 16,
        }));
        match self {
            Self::Done => w.u8(op::DONE),
            Self::State {
                enabled,
                may_save,
                count,
            } => {
                w.u8(op::STATE_REPLY);
                w.u8(u8::from(*enabled));
                w.u8(u8::from(*may_save));
                w.u32(*count);
            }
            Self::Filled { user, password } => {
                w.u8(op::FILLED);
                w.secret(user);
                w.secret(password);
            }
            Self::Closed { by_user } => {
                w.u8(op::CLOSED);
                w.u8(u8::from(*by_user));
            }
            Self::NotShown => w.u8(op::NOT_SHOWN),
        }
        Secret::new(w.0)
    }

    pub fn decode(b: &[u8]) -> Result<Self, DecodeError> {
        let mut r = R(b);
        let resp = match r.u8()? {
            op::DONE => Self::Done,
            op::STATE_REPLY => Self::State {
                enabled: r.bool()?,
                may_save: r.bool()?,
                count: r.u32()?,
            },
            op::FILLED => Self::Filled {
                user: r.secret()?,
                password: r.secret()?,
            },
            op::CLOSED => Self::Closed { by_user: r.bool()? },
            op::NOT_SHOWN => Self::NotShown,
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
    fn values_never_show_in_debug() {
        let user = Secret::from("made-up-user");
        let password = Secret::from("made-up-password");
        let save = Request::Save {
            user: user.clone(),
            password: password.clone(),
        };
        let filled = Response::Filled { user, password };
        let state = Response::State {
            enabled: true,
            may_save: true,
            count: 7,
        };
        for shown in [
            format!("{save:?}"),
            format!("{:?}", save.encode()),
            format!("{filled:?}"),
            format!("{:?}", filled.encode()),
        ] {
            assert!(!shown.contains("made-up"), "{shown}");
        }
        assert!(!format!("{state:?}").contains('7'));
    }

    #[test]
    fn damaged_messages_are_refused() {
        assert_eq!(Request::decode(&[]), Err(DecodeError::Truncated));
        assert_eq!(
            Request::decode(&[op::STATE, 0]),
            Err(DecodeError::TrailingBytes)
        );
        assert_eq!(Request::decode(&[99]), Err(DecodeError::UnknownKind(99)));
        // A length beyond the limit, and one beyond the bytes left.
        let mut b = vec![op::SAVE];
        b.extend_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(Request::decode(&b), Err(DecodeError::Truncated));
        assert_eq!(
            Request::decode(&[op::SAVE, 9, 0, 0, 0, 1]),
            Err(DecodeError::Truncated)
        );
        assert_eq!(
            Response::decode(&[op::CLOSED, 2]),
            Err(DecodeError::Truncated)
        );
    }
}
