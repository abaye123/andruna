//! Messages of the kinds 0x0090..=0x009F: links from Windows to apps (ADR
//! 0199), for the management app and the launcher.
//!
//! ```text
//! GetAppLinks   str package                    -> AppLinks
//! SetAppLinks   str package, u8 choice         -> AppLinks
//! OpenLink      str package (or empty), str uri -> LinkOpened
//! AppLinks      u8 choice, u32 count, count * (str scheme, u8 state)
//! GetSiteLinks  str package                    -> SiteLinks
//! SetSiteLinks  str package, u8 on             -> SiteLinks
//! CheckSiteLinks str package                   -> SiteLinks
//! SiteLinks     u8 on, u8 checking, u32 count, count * (str host, u8 state)
//! LinkOpened    str package, u32 count, count * (str package, str label)
//! ```
//!
//! `AppLinks` lists the URI schemes the package's activities take from a
//! browser (never `http` or `https`) with what Windows does with each.
//!
//! `LinkOpened` names the app that got the link. With an empty package
//! nothing was opened: several apps take it and `count` of them are
//! listed, for the user to choose one; `OpenLink` is then sent again with
//! that package.
//!
//! A URI may carry a sign-in code: neither side logs it.
//!
//! A sysd without them answers `UnknownRequest`.

use super::{DecodeError, Reader, Writer};

/// `choice`: the user was not asked yet; nothing is registered.
pub const LINKS_UNDECIDED: u8 = 0;
/// `choice`: links in the browser may open the app.
pub const LINKS_ON: u8 = 1;
/// `choice`: they may not.
pub const LINKS_OFF: u8 = 2;

/// What Windows does with a link of a scheme.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkState {
    /// Not registered.
    Off,
    /// Andruna is registered for it.
    Registered,
    /// Windows or another program has it; Andruna leaves it alone.
    Taken,
    /// A value this version does not know.
    Other(u8),
}

impl LinkState {
    pub fn to_u8(self) -> u8 {
        match self {
            Self::Off => 0,
            Self::Registered => 1,
            Self::Taken => 2,
            Self::Other(v) => v,
        }
    }

    pub fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Off,
            1 => Self::Registered,
            2 => Self::Taken,
            v => Self::Other(v),
        }
    }
}

/// One scheme of an app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppLink {
    pub scheme: String,
    pub state: LinkState,
}

/// What the site of a host said about the app (ADR 0249).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SiteState {
    /// It was not read yet.
    Unchecked,
    /// It names the app: its links open the app.
    Verified,
    /// It does not.
    Refused,
    /// It could not be read; its links open in the browser.
    Unread,
    /// A value this version does not know.
    Other(u8),
}

impl SiteState {
    pub fn to_u8(self) -> u8 {
        match self {
            Self::Unchecked => 0,
            Self::Verified => 1,
            Self::Refused => 2,
            Self::Unread => 3,
            Self::Other(v) => v,
        }
    }

    pub fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Unchecked,
            1 => Self::Verified,
            2 => Self::Refused,
            3 => Self::Unread,
            v => Self::Other(v),
        }
    }
}

/// A host an app wants the links of; `*.` in front: also those below it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SiteLink {
    pub host: String,
    pub state: SiteState,
}

pub(super) fn write_sites(w: &mut Writer, links: &[SiteLink]) {
    w.u32(links.len() as u32);
    for l in links {
        w.str(&l.host);
        w.u8(l.state.to_u8());
    }
}

pub(super) fn read_sites(r: &mut Reader<'_>) -> Result<Vec<SiteLink>, DecodeError> {
    let n = r.count(3)?;
    (0..n)
        .map(|_| {
            Ok(SiteLink {
                host: r.str()?,
                state: SiteState::from_u8(r.u8()?),
            })
        })
        .collect()
}

/// An app that takes a link, for the user to choose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkApp {
    pub package: String,
    /// Its label in the user's language.
    pub label: String,
}

pub(super) fn write_links(w: &mut Writer, links: &[AppLink]) {
    w.u32(links.len() as u32);
    for l in links {
        w.str(&l.scheme);
        w.u8(l.state.to_u8());
    }
}

pub(super) fn read_links(r: &mut Reader<'_>) -> Result<Vec<AppLink>, DecodeError> {
    let n = r.count(3)?;
    (0..n)
        .map(|_| {
            Ok(AppLink {
                scheme: r.str()?,
                state: LinkState::from_u8(r.u8()?),
            })
        })
        .collect()
}

pub(super) fn write_apps(w: &mut Writer, apps: &[LinkApp]) {
    w.u32(apps.len() as u32);
    for a in apps {
        w.str(&a.package);
        w.str(&a.label);
    }
}

pub(super) fn read_apps(r: &mut Reader<'_>) -> Result<Vec<LinkApp>, DecodeError> {
    let n = r.count(3)?;
    (0..n)
        .map(|_| {
            Ok(LinkApp {
                package: r.str()?,
                label: r.str()?,
            })
        })
        .collect()
}
