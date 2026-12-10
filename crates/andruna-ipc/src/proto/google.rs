//! Messages of the kinds 0x0080..=0x008F: the Google account and the
//! Google services tier, for the management app (ADR 0180, ADR 0181).
//!
//! ```text
//! GetGoogleAccount      (empty)
//! BeginGoogleSignIn     (empty)
//! CancelGoogleSignIn    (empty)
//! GoogleSignOut         (empty)
//! WaitGoogleAccount     u32 after (seq), u32 timeout_ms
//! SetGoogleTier         u8 tier
//!   each answered with GoogleAccount, or Error
//! GoogleAccount         u32 seq, u8 tier, u8 sign_in (SignInState),
//!                       u8 outcome (SignInOutcome), str email,
//!                       bytes avatar_png, str message
//! ```
//!
//! The answer never carries a token or a password: only the account's
//! e-mail address and picture. `seq` increases with every change; a
//! `WaitGoogleAccount` with the last `seq` returns at the next change or
//! after `timeout_ms` (at most [`super::MAX_WAIT_MS`]) with the state as
//! it is. Only the management app (a client that is not an app process)
//! may send these.
//!
//! A sysd without them answers `UnknownRequest`.

use super::{DecodeError, Reader, Writer};

/// The Google services tier (docs/spec/07-google-services.md).
pub mod tier {
    /// No Google services: apps see them missing. Only by the user's
    /// choice (ADR 0182).
    pub const NONE: u8 = 0;
    /// microG, the default, with or without a Google account.
    pub const MICROG: u8 = 1;
}

/// Where a sign-in is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SignInState {
    /// No sign-in runs.
    #[default]
    Idle,
    /// Google's sign-in page is open; the user types into it.
    Running,
    /// A value this version does not know.
    Other(u8),
}

impl SignInState {
    pub fn to_u8(self) -> u8 {
        match self {
            Self::Idle => 0,
            Self::Running => 1,
            Self::Other(v) => v,
        }
    }

    pub fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Idle,
            1 => Self::Running,
            v => Self::Other(v),
        }
    }
}

/// How the last sign-in ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SignInOutcome {
    /// No sign-in ended since sysd started.
    #[default]
    None,
    /// The account was added; tier 1 is on.
    SignedIn,
    /// The user closed the page or cancelled; the tier is unchanged.
    Cancelled,
    /// The sign-in failed (`message` says why); the tier is unchanged.
    Failed,
    /// Sign-in is not available: microG is not installed, or this sysd
    /// cannot show Google's page (`message` says which).
    Unavailable,
    /// WebView2 could not show a page (`message`: its error).
    NoWebView,
    /// Google's servers did not answer microG in time, at its check-in
    /// before the page or at the end of the sign-in.
    NoAnswer,
    /// Google's page did not load (`message`: the error).
    PageNotLoaded,
    /// A page loaded, but not Google's sign-in: what a filter or a
    /// network's own login page puts in its place.
    PageNotShown,
    /// A value this version does not know.
    Other(u8),
}

impl SignInOutcome {
    pub fn to_u8(self) -> u8 {
        match self {
            Self::None => 0,
            Self::SignedIn => 1,
            Self::Cancelled => 2,
            Self::Failed => 3,
            Self::Unavailable => 4,
            Self::NoWebView => 5,
            Self::NoAnswer => 6,
            Self::PageNotLoaded => 7,
            Self::PageNotShown => 8,
            Self::Other(v) => v,
        }
    }

    pub fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::None,
            1 => Self::SignedIn,
            2 => Self::Cancelled,
            3 => Self::Failed,
            4 => Self::Unavailable,
            5 => Self::NoWebView,
            6 => Self::NoAnswer,
            7 => Self::PageNotLoaded,
            8 => Self::PageNotShown,
            v => Self::Other(v),
        }
    }
}

/// The Google account as the management app shows it
/// ([`super::Response::GoogleAccount`]).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct GoogleAccountState {
    /// Increases with every change.
    pub seq: u32,
    /// [`tier::NONE`] or [`tier::MICROG`].
    pub tier: u8,
    pub sign_in: SignInState,
    /// How the last sign-in ended.
    pub outcome: SignInOutcome,
    /// The signed-in account's e-mail address; empty when signed out.
    pub email: String,
    /// The account's picture (PNG); empty when sysd has none.
    pub avatar_png: Vec<u8>,
    /// Why the last sign-in failed or is unavailable, in English, for the
    /// log and the details line; empty otherwise.
    pub message: String,
}

pub(super) fn write_state(w: &mut Writer, s: &GoogleAccountState) {
    w.u32(s.seq);
    w.u8(s.tier);
    w.u8(s.sign_in.to_u8());
    w.u8(s.outcome.to_u8());
    w.str(&s.email);
    w.bytes(&s.avatar_png);
    w.str(&s.message);
}

pub(super) fn read_state(r: &mut Reader<'_>) -> Result<GoogleAccountState, DecodeError> {
    Ok(GoogleAccountState {
        seq: r.u32()?,
        tier: r.u8()?,
        sign_in: SignInState::from_u8(r.u8()?),
        outcome: SignInOutcome::from_u8(r.u8()?),
        email: r.str()?,
        avatar_png: r.bytes()?,
        message: r.str()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_outcome_keeps_its_value() {
        for v in 0..=u8::MAX {
            let o = SignInOutcome::from_u8(v);
            assert_eq!(o.to_u8(), v);
            assert_eq!(matches!(o, SignInOutcome::Other(_)), v > 8, "{v}");
        }
    }
}
