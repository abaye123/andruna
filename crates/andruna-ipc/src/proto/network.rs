//! Messages of the kinds 0x00F0..=0x00FF: an app's proxy and network
//! adapter (ADR 0250), for the app's page in the management app.
//!
//! ```text
//! GetAppNetwork  str package                         -> AppNetwork
//! SetAppProxy    str package, u8 mode, str host, u16 port, str user,
//!                u8 flag, str password (flag 1), u8 kind, u8 all
//!                                                    -> AppNetwork
//! SetAppAdapter  str package, str id (or empty), u8 fall back -> AppNetwork
//! AppNetwork     u8 mode, str host, u16 port, str user, u8 has password,
//!                str id, str name, u8 fall back, u8 connected,
//!                u32 count, count * (str id, str name), u8 kind, u8 all
//! ```
//!
//! `kind` and `all` (all connections go through the proxy) came later
//! (ADR 0289); without them it is an HTTP proxy, and not all do.
//!
//! Without the flag, `SetAppProxy` keeps the password there is, as long as
//! the proxy and the user stay the same. The password is never sent back.
//! An empty adapter id is the one Windows chooses. App processes are refused.
//!
//! A sysd without them answers `UnknownRequest`.

use super::{DecodeError, Reader, Writer};

/// Which proxy an app uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProxyMode {
    /// The one in Windows' settings.
    Windows,
    None,
    /// One the user entered for the app.
    Own,
    /// The user's choice cannot be read any more; the app has no way out
    /// through a proxy until the user chooses again. Only in answers.
    Unreadable,
    /// A value this version does not know.
    Other(u8),
}

impl ProxyMode {
    pub fn to_u8(self) -> u8 {
        match self {
            Self::Windows => 0,
            Self::None => 1,
            Self::Own => 2,
            Self::Unreadable => 3,
            Self::Other(v) => v,
        }
    }

    pub fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Windows,
            1 => Self::None,
            2 => Self::Own,
            3 => Self::Unreadable,
            v => Self::Other(v),
        }
    }
}

/// What an app's own proxy speaks (ADR 0289).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProxyKind {
    #[default]
    Http,
    Socks5,
    /// A value this version does not know.
    Other(u8),
}

impl ProxyKind {
    pub fn to_u8(self) -> u8 {
        match self {
            Self::Http => 0,
            Self::Socks5 => 1,
            Self::Other(v) => v,
        }
    }

    pub fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Http,
            1 => Self::Socks5,
            v => Self::Other(v),
        }
    }

    /// The kind and whether all connections go through the proxy; `None`
    /// from one that does not know of them.
    pub(super) fn read_last(r: &mut Reader<'_>) -> Result<Option<(Self, bool)>, DecodeError> {
        Ok(match r.end() {
            Ok(()) => None,
            Err(_) => Some((Self::from_u8(r.u8()?), r.bool()?)),
        })
    }
}

/// A network adapter of the PC that is connected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdapterInfo {
    pub id: String,
    /// Windows' name of the connection.
    pub name: String,
}

/// What the user chose for an app's network.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppNetworkState {
    pub mode: ProxyMode,
    pub kind: ProxyKind,
    /// All connections of the app go through its own proxy.
    pub all: bool,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub has_password: bool,
    /// The chosen adapter; empty: the one Windows chooses.
    pub adapter: String,
    /// Its name when it was chosen.
    pub adapter_name: String,
    /// Whether the app uses Windows' choice while the adapter is gone.
    pub fall_back: bool,
    /// Whether the chosen adapter is connected.
    pub connected: bool,
    /// The adapters to choose from.
    pub adapters: Vec<AdapterInfo>,
}

pub(super) fn write(w: &mut Writer, s: &AppNetworkState) {
    w.u8(s.mode.to_u8());
    w.str(&s.host);
    w.u16(s.port);
    w.str(&s.user);
    w.u8(u8::from(s.has_password));
    w.str(&s.adapter);
    w.str(&s.adapter_name);
    w.u8(u8::from(s.fall_back));
    w.u8(u8::from(s.connected));
    w.u32(s.adapters.len() as u32);
    for a in &s.adapters {
        w.str(&a.id);
        w.str(&a.name);
    }
    w.u8(s.kind.to_u8());
    w.u8(u8::from(s.all));
}

pub(super) fn read(r: &mut Reader<'_>) -> Result<AppNetworkState, DecodeError> {
    let mut s = AppNetworkState {
        kind: ProxyKind::Http,
        all: false,
        mode: ProxyMode::from_u8(r.u8()?),
        host: r.str()?,
        port: r.u16()?,
        user: r.str()?,
        has_password: r.bool()?,
        adapter: r.str()?,
        adapter_name: r.str()?,
        fall_back: r.bool()?,
        connected: r.bool()?,
        adapters: {
            let n = r.count(4)?;
            (0..n)
                .map(|_| {
                    Ok(AdapterInfo {
                        id: r.str()?,
                        name: r.str()?,
                    })
                })
                .collect::<Result<_, DecodeError>>()?
        },
    };
    (s.kind, s.all) = ProxyKind::read_last(r)?.unwrap_or_default();
    Ok(s)
}
