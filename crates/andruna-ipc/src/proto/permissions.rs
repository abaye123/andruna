//! Messages of the kinds 0x00B0..=0x00BF: what the user allowed an app, on
//! the management app's page of the app (ADR 0203).
//!
//! ```text
//! GetPermissions  str package                       -> Permissions
//! SetPermission   str package, str name, u8 allowed -> Permissions
//! Permissions     u32 count, count * (str name, u8 state)
//! ```
//!
//! `Permissions` lists what the user decides for the package: the groups of
//! the runtime permissions it requests (`android.permission-group.CAMERA`)
//! and the special app accesses it requests, by their permission
//! (`android.permission.SYSTEM_ALERT_WINDOW`). `SetPermission` changes one
//! of them and is answered with all of them after the change; taking a
//! runtime permission back ends the app's process, as on Android.
//!
//! A sysd without them answers `UnknownRequest`.

use super::{DecodeError, Reader, Writer};

/// What the user decided about a permission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermissionState {
    /// Not allowed, or not asked yet.
    Off,
    /// Allowed.
    On,
    /// Allowed until the app's process ends.
    Once,
    /// Allowed, but Windows' own privacy settings keep it from apps (the
    /// contacts, ADR 0231): the app gets nothing until they change.
    OnButOffInWindows,
    /// A value this version does not know.
    Other(u8),
}

impl PermissionState {
    pub fn to_u8(self) -> u8 {
        match self {
            Self::Off => 0,
            Self::On => 1,
            Self::Once => 2,
            Self::OnButOffInWindows => 3,
            Self::Other(v) => v,
        }
    }

    pub fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Off,
            1 => Self::On,
            2 => Self::Once,
            3 => Self::OnButOffInWindows,
            v => Self::Other(v),
        }
    }
}

/// One permission group or special app access of a package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionSetting {
    pub name: String,
    pub state: PermissionState,
}

pub(super) fn write(w: &mut Writer, settings: &[PermissionSetting]) {
    w.u32(settings.len() as u32);
    for s in settings {
        w.str(&s.name);
        w.u8(s.state.to_u8());
    }
}

pub(super) fn read(r: &mut Reader<'_>) -> Result<Vec<PermissionSetting>, DecodeError> {
    let n = r.count(3)?;
    (0..n)
        .map(|_| {
            Ok(PermissionSetting {
                name: r.str()?,
                state: PermissionState::from_u8(r.u8()?),
            })
        })
        .collect()
}
