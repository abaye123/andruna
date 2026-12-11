//! Messages of the kinds 0x00B0..=0x00BF: the apps that run (ADR 0187), for
//! the management app.
//!
//! ```text
//! ListRunningApps                 -> RunningApps
//! StopApp           str package   -> RunningApps, after its process ended
//! RunningApps       u32 count, count * (str package, u8 state)
//! ```
//!
//! An app whose window is closed runs on while it does something for the
//! user or for another app; the management app names those and stops them.
//!
//! A sysd without them answers `UnknownRequest`.

use super::{DecodeError, Reader, Writer};

/// How an app's process runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunState {
    /// It has a window.
    Window,
    /// It has none and works on.
    Background,
    /// Nobody needs it; it is kept for a while so that the app opens fast.
    Cached,
    /// A value this version does not know.
    Other(u8),
}

impl RunState {
    pub fn to_u8(self) -> u8 {
        match self {
            Self::Window => 1,
            Self::Background => 2,
            Self::Cached => 3,
            Self::Other(v) => v,
        }
    }

    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Window,
            2 => Self::Background,
            3 => Self::Cached,
            v => Self::Other(v),
        }
    }
}

/// One app that runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningApp {
    pub package: String,
    pub state: RunState,
}

pub(super) fn write_apps(w: &mut Writer, apps: &[RunningApp]) {
    w.u32(apps.len() as u32);
    for a in apps {
        w.str(&a.package);
        w.u8(a.state.to_u8());
    }
}

pub(super) fn read_apps(r: &mut Reader<'_>) -> Result<Vec<RunningApp>, DecodeError> {
    let n = r.count(3)?;
    (0..n)
        .map(|_| {
            Ok(RunningApp {
                package: r.str()?,
                state: RunState::from_u8(r.u8()?),
            })
        })
        .collect()
}
