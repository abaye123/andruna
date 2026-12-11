//! Messages of the kinds 0x0040..=0x004F: location settings the manager
//! reads and changes (ADR 0136).
//!
//! sysd serves apps the position Windows reports, or a location the user
//! chose by hand when Windows has none. The manager shows the state on an
//! app's page and in the location permission dialog, and saves the user's
//! choice:
//!
//! ```text
//! GetLocationSettings  str package
//! LocationSettings     u8 windows (WindowsLocation), u8 gnss,
//!                      opt ManualLocation app, opt ManualLocation all
//! SetManualLocation    str package (empty: all apps), opt ManualLocation
//! ManualLocationSet    (empty)
//!
//! ManualLocation       i32 latitude (1e-7 degrees), i32 longitude
//!                      (1e-7 degrees), u32 accuracy (meters), str label
//! opt                  u8 0 (absent) or 1 and the value
//! ```

use super::{DecodeError, Reader, Writer};

/// What Windows can tell about the PC's position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowsLocation {
    /// Not known (not a location dialog, or not checked).
    Unknown,
    /// Windows reported a position.
    Available,
    /// Location is on, but Windows found no position: no sensor, no
    /// Wi-Fi positioning, or no answer in time.
    NoPosition,
    /// Location is off in Windows' settings, or desktop apps may not use
    /// it.
    Off,
    /// Windows has only a rough position (worse than
    /// [`ROUGH_ACCURACY_M`]), typically from the internet address.
    Rough,
    /// A value this version does not know.
    Other(u8),
}

impl WindowsLocation {
    pub fn to_u8(self) -> u8 {
        match self {
            Self::Unknown => 0,
            Self::Available => 1,
            Self::NoPosition => 2,
            Self::Off => 3,
            Self::Rough => 4,
            Self::Other(v) => v,
        }
    }

    pub fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Unknown,
            1 => Self::Available,
            2 => Self::NoPosition,
            3 => Self::Off,
            4 => Self::Rough,
            v => Self::Other(v),
        }
    }

    /// Whether the user should be offered to choose a location by hand.
    pub fn offers_manual(self) -> bool {
        matches!(self, Self::NoPosition | Self::Off | Self::Rough)
    }
}

/// A position less accurate than this (meters) is [`WindowsLocation::Rough`].
pub const ROUGH_ACCURACY_M: f64 = 5_000.0;

/// A location the user chose by hand (a city, or a point on the map).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManualLocation {
    /// Latitude in units of 1e-7 degrees (-900000000..=900000000).
    pub latitude_e7: i32,
    /// Longitude in units of 1e-7 degrees (-1800000000..=1800000000).
    pub longitude_e7: i32,
    /// How far the real position may be from the point, in meters: the
    /// city's extent, or what one point of the map covered.
    pub accuracy_m: u32,
    /// What the user chose, for display ("Haifa, Israel").
    pub label: String,
}

/// The ways an app was seen to ask for its location (a place chosen for the
/// app alone reaches only what it asks for itself). Nothing seen: it did not
/// ask since it was installed, or its data was cleared.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct LocationUses(pub u8);

impl LocationUses {
    /// It asked Andruna's location service itself.
    pub const DIRECT: Self = Self(1);
    /// microG got the location for it.
    pub const MICROG: Self = Self(2);

    pub fn contains(self, o: Self) -> bool {
        self.0 & o.0 == o.0
    }

    pub fn with(self, o: Self) -> Self {
        Self(self.0 | o.0)
    }
}

/// Largest accepted accuracy: half the Earth's circumference.
pub const MAX_ACCURACY_M: u32 = 20_037_509;

impl ManualLocation {
    /// From degrees; `None` outside the valid range.
    pub fn from_degrees(lat: f64, lon: f64, accuracy_m: u32, label: &str) -> Option<Self> {
        let l = Self {
            latitude_e7: (lat * 1e7).round() as i32,
            longitude_e7: (lon * 1e7).round() as i32,
            accuracy_m,
            label: label.to_string(),
        };
        (lat.is_finite() && lon.is_finite() && l.is_valid()).then_some(l)
    }

    pub fn latitude(&self) -> f64 {
        f64::from(self.latitude_e7) / 1e7
    }

    pub fn longitude(&self) -> f64 {
        f64::from(self.longitude_e7) / 1e7
    }

    /// Coordinates on the Earth, an accuracy between 1 m and
    /// [`MAX_ACCURACY_M`], a label of at most 200 bytes.
    pub fn is_valid(&self) -> bool {
        (-900_000_000..=900_000_000).contains(&self.latitude_e7)
            && (-1_800_000_000..=1_800_000_000).contains(&self.longitude_e7)
            && (1..=MAX_ACCURACY_M).contains(&self.accuracy_m)
            && self.label.len() <= 200
    }
}

pub(super) fn write_manual(w: &mut Writer, l: Option<&ManualLocation>) {
    match l {
        None => w.u8(0),
        Some(l) => {
            w.u8(1);
            w.i32(l.latitude_e7);
            w.i32(l.longitude_e7);
            w.u32(l.accuracy_m);
            w.str(&l.label);
        }
    }
}

pub(super) fn read_manual(r: &mut Reader<'_>) -> Result<Option<ManualLocation>, DecodeError> {
    if !r.bool()? {
        return Ok(None);
    }
    Ok(Some(ManualLocation {
        latitude_e7: r.i32()?,
        longitude_e7: r.i32()?,
        accuracy_m: r.u32()?,
        label: r.str()?,
    }))
}

#[cfg(test)]
mod tests {
    use super::super::{Request, Response};
    use super::*;

    fn haifa() -> ManualLocation {
        ManualLocation::from_degrees(32.8191, 34.9983, 9000, "\u{5d7}\u{5d9}\u{5e4}\u{5d4}")
            .unwrap()
    }

    #[test]
    fn round_trips() {
        let reqs = [
            Request::GetLocationSettings {
                package: "com.example.maps".into(),
            },
            Request::SetManualLocation {
                package: String::new(),
                location: Some(haifa()),
            },
            Request::SetManualLocation {
                package: "com.example.maps".into(),
                location: None,
            },
        ];
        for r in reqs {
            assert_eq!(Request::decode(&r.encode(4)).unwrap(), (4, r));
        }
        let resps = [
            Response::LocationSettings {
                windows: WindowsLocation::NoPosition,
                gnss: false,
                app: Some(haifa()),
                all: None,
                uses: LocationUses::MICROG,
            },
            Response::ManualLocationSet,
        ];
        for r in resps {
            assert_eq!(Response::decode(&r.encode(5)).unwrap(), (5, r));
        }
    }

    #[test]
    fn degrees_and_validity() {
        let h = haifa();
        assert_eq!(h.latitude_e7, 328_191_000);
        assert!((h.longitude() - 34.9983).abs() < 1e-9);
        assert!(ManualLocation::from_degrees(91.0, 0.0, 10, "").is_none());
        assert!(ManualLocation::from_degrees(0.0, 0.0, 0, "").is_none());
        assert!(ManualLocation::from_degrees(f64::NAN, 0.0, 10, "").is_none());
        assert_eq!(WindowsLocation::from_u8(9), WindowsLocation::Other(9));
        assert!(WindowsLocation::Off.offers_manual());
        assert!(!WindowsLocation::Available.offers_manual());
    }
}
