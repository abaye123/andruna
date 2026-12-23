//! The PC's location for the system server's `location` service (ADR 0136).
//!
//! sysd asks Windows (`Windows.Devices.Geolocation.Geolocator`) on behalf
//! of the apps: app processes and the system server run in AppContainers
//! and never call Windows' location themselves, as with the microphone
//! (ADR 0134). The system server forwards each request with the calling
//! app (`Call::Location`); [`LocationService::answer`] gives it what the
//! app may see:
//!
//! - nothing without `ACCESS_FINE_LOCATION` or `ACCESS_COARSE_LOCATION`
//!   (the caller checks; [`Access::None`]);
//! - with approximate location only, a position coarsened as Android's
//!   location fudger does: a random offset that drifts slowly, then a snap
//!   to a grid of [`COARSE_ACCURACY_M`] (about 2 km), and at least that
//!   accuracy;
//! - when the user chose a location by hand for the app, or for all apps
//!   (the permission dialog's "choose a location", or the manager's app
//!   page), that location, with the accuracy the user's choice had, marked
//!   as such ([`fix_source::MANUAL`]) instead of Windows' position.
//!
//! Windows' location setting decides whether the providers are enabled; a
//! manual location enables them for the app it is for. The `gps` provider
//! exists on every PC (ADR 0210): the system server asks for satellite
//! fixes only (`satellite`) for it when Windows reports a GNSS device, and
//! as for the other providers without one. A location chosen by hand
//! reaches it either way. sysd keeps the last Windows position it got, which answers
//! `getLastKnownLocation`; it never asks Windows for a position for that.
//!
//! The manual locations are kept in `system\locations.tsv` under sysd's
//! root, and beside them, in `location-uses.tsv`, whether each app was seen
//! to ask itself or through microG: the picker says which places reach it
//! (ADR 0145).

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use andruna_ipc::broker::{Fix, LocationAnswer, LocationMode, fix_source};
use andruna_ipc::{LocationUses, ManualLocation, WindowsLocation};

use crate::file_writer::writer;
use crate::{info, warn};

/// Android's default accuracy of approximate location
/// (`Settings.Secure.LOCATION_COARSE_ACCURACY_M`), meters.
pub const COARSE_ACCURACY_M: f64 = 2000.0;

/// How long a dialog's look at Windows' position waits for one.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(4);

/// The longest a request for a current position waits.
pub const MAX_TIMEOUT: Duration = Duration::from_secs(60);

/// How long Windows' on/off state and GNSS presence are reused.
const STATUS_TTL: Duration = Duration::from_secs(5);

/// How long a dialog's look at Windows' position is reused.
const PROBE_TTL: Duration = Duration::from_secs(30);

/// A position from Windows, before an app's view of it.
#[derive(Clone, Debug, PartialEq)]
pub struct Position {
    pub latitude: f64,
    pub longitude: f64,
    pub accuracy_m: f64,
    pub altitude_m: Option<f64>,
    pub vertical_accuracy_m: Option<f64>,
    pub speed_m_s: Option<f64>,
    pub bearing_deg: Option<f64>,
    /// ms since the Unix epoch.
    pub time_ms: i64,
    /// See [`fix_source`].
    pub source: u8,
}

/// Why Windows gave no position.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoPosition {
    /// Location is off, or desktop apps may not use it.
    Off,
    /// No position before the timeout, or no source of one.
    Unavailable(String),
}

/// Where positions come from: Windows in the product, a fake in tests.
pub trait Source: Send + Sync {
    /// Whether Windows lets sysd (a desktop app) use location.
    fn enabled(&self) -> bool;
    /// Whether Windows reports a satellite positioning (GNSS) device.
    fn gnss(&self) -> bool;
    /// A position no older than `max_age`, waiting up to `timeout`.
    fn position(&self, max_age: Duration, timeout: Duration) -> Result<Position, NoPosition>;
}

/// What the calling app may see.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    None,
    /// `ACCESS_COARSE_LOCATION` only.
    Coarse,
    /// `ACCESS_FINE_LOCATION`.
    Fine,
}

/// Android's location fudger: a random offset per coordinate, with a
/// standard deviation of a quarter of the accuracy, that drifts once an
/// hour (3% new), added before snapping to a grid of the accuracy.
struct Fudger {
    lat_offset_m: f64,
    lon_offset_m: f64,
    next_update: Instant,
}

const FUDGE_INTERVAL: Duration = Duration::from_secs(3600);
const FUDGE_NEW_WEIGHT: f64 = 0.03;
const METERS_PER_DEGREE: f64 = 111_000.0;

/// A standard normal sample (Box-Muller over the system RNG).
fn gaussian() -> f64 {
    let b = crate::appcontainer::random_bytes(16).unwrap_or_else(|_| vec![0x5a; 16]);
    let u = |o: usize| {
        let v = u64::from_le_bytes(b[o..o + 8].try_into().expect("8 bytes"));
        // (0, 1]: never 0, so the logarithm is finite.
        ((v >> 11) as f64 + 1.0) / (1u64 << 53) as f64
    };
    (-2.0 * u(0).ln()).sqrt() * (2.0 * std::f64::consts::PI * u(8)).cos()
}

impl Fudger {
    fn new(now: Instant) -> Self {
        Self {
            lat_offset_m: gaussian() * COARSE_ACCURACY_M / 4.0,
            lon_offset_m: gaussian() * COARSE_ACCURACY_M / 4.0,
            next_update: now + FUDGE_INTERVAL,
        }
    }

    fn update(&mut self, now: Instant) {
        if now < self.next_update {
            return;
        }
        let old = (1.0 - FUDGE_NEW_WEIGHT * FUDGE_NEW_WEIGHT).sqrt();
        self.lat_offset_m =
            old * self.lat_offset_m + FUDGE_NEW_WEIGHT * gaussian() * COARSE_ACCURACY_M / 4.0;
        self.lon_offset_m =
            old * self.lon_offset_m + FUDGE_NEW_WEIGHT * gaussian() * COARSE_ACCURACY_M / 4.0;
        self.next_update = now + FUDGE_INTERVAL;
    }

    /// `(latitude, longitude)` coarsened.
    fn coarsen(&mut self, lat: f64, lon: f64, now: Instant) -> (f64, f64) {
        self.update(now);
        coarsen_with(lat, lon, self.lat_offset_m, self.lon_offset_m)
    }
}

fn wrap_latitude(lat: f64) -> f64 {
    let max = 90.0 - 1.0 / METERS_PER_DEGREE;
    lat.clamp(-max, max)
}

fn wrap_longitude(lon: f64) -> f64 {
    let l = (lon + 180.0).rem_euclid(360.0) - 180.0;
    if l == -180.0 { 180.0 } else { l }
}

fn meters_to_lon_degrees(m: f64, lat: f64) -> f64 {
    m / METERS_PER_DEGREE / lat.to_radians().cos()
}

/// The offset, then the grid (Android's `LocationFudger.createCoarse`).
fn coarsen_with(lat: f64, lon: f64, lat_off_m: f64, lon_off_m: f64) -> (f64, f64) {
    let lat0 = wrap_latitude(lat);
    let lon = wrap_longitude(lon) + wrap_longitude(meters_to_lon_degrees(lon_off_m, lat0));
    let lat = lat0 + wrap_latitude(lat_off_m / METERS_PER_DEGREE);
    let lat_step = COARSE_ACCURACY_M / METERS_PER_DEGREE;
    let snapped_lat = wrap_latitude((lat / lat_step).round() * lat_step);
    let lon_step = meters_to_lon_degrees(COARSE_ACCURACY_M, lat);
    let snapped_lon = wrap_longitude((lon / lon_step).round() * lon_step);
    (snapped_lat, snapped_lon)
}

/// The locations the user chose by hand, by package (`*`: all apps).
struct ManualStore {
    file: PathBuf,
    entries: HashMap<String, ManualLocation>,
}

const ALL_APPS: &str = "*";

impl ManualStore {
    fn open(file: PathBuf) -> Self {
        let mut entries = HashMap::new();
        if let Ok(text) = writer().load(&file) {
            for line in text.lines() {
                let f: Vec<&str> = line.split('\t').collect();
                if f.len() != 5 {
                    continue;
                }
                let (Ok(lat), Ok(lon), Ok(acc)) = (f[1].parse(), f[2].parse(), f[3].parse()) else {
                    continue;
                };
                let l = ManualLocation {
                    latitude_e7: lat,
                    longitude_e7: lon,
                    accuracy_m: acc,
                    label: f[4].to_string(),
                };
                if l.is_valid() {
                    entries.insert(f[0].to_string(), l);
                }
            }
        }
        Self { file, entries }
    }

    /// Writes the locations with sysd's file writer (ADR 0206): the apps'
    /// questions for a location do not wait for the disk.
    fn save(&self) {
        let mut keys: Vec<&String> = self.entries.keys().collect();
        keys.sort();
        let mut text = String::new();
        for k in keys {
            let l = &self.entries[k];
            text.push_str(&format!(
                "{k}\t{}\t{}\t{}\t{}\n",
                l.latitude_e7, l.longitude_e7, l.accuracy_m, l.label
            ));
        }
        writer().keep(&self.file, text);
    }

    fn for_package(&self, package: &str) -> Option<&ManualLocation> {
        self.entries
            .get(package)
            .or_else(|| self.entries.get(ALL_APPS))
    }
}

/// How each package was seen to ask for its location.
struct UseStore {
    file: PathBuf,
    entries: HashMap<String, LocationUses>,
}

/// The first line of `location-uses.tsv` since Andruna answers the fused
/// location requests apps send to microG as their own (ADR 0209). A file
/// without it was written before: what microG was seen to get for an app
/// then is now mostly asked by the app itself, so that way is forgotten and
/// noted again only when microG still gets the location for it.
const USES_HEADER: &str = "# location-uses 2";

impl UseStore {
    fn open(file: PathBuf) -> Self {
        let text = writer().load(&file).unwrap_or_default();
        let current = text.lines().next() == Some(USES_HEADER);
        let entries = text
            .lines()
            .filter(|l| !l.starts_with('#'))
            .filter_map(|l| {
                let (package, uses) = l.split_once('\t')?;
                let mut u = LocationUses(uses.parse().ok()?);
                if !current {
                    u = LocationUses(u.0 & !LocationUses::MICROG.0);
                }
                (u != LocationUses::default()).then(|| (package.to_string(), u))
            })
            .collect();
        Self { file, entries }
    }

    fn save(&self) {
        let mut lines: Vec<String> = self
            .entries
            .iter()
            .map(|(p, u)| format!("{p}\t{}\n", u.0))
            .collect();
        lines.sort();
        writer().keep(&self.file, format!("{USES_HEADER}\n{}", lines.concat()));
    }
}

struct Cached<T> {
    value: T,
    at: Instant,
}

/// The `location` service's state in sysd.
pub struct LocationService {
    source: Box<dyn Source>,
    manual: Mutex<ManualStore>,
    uses: Mutex<UseStore>,
    last: Mutex<Option<Position>>,
    fudger: Mutex<Option<Fudger>>,
    status: Mutex<Option<Cached<(bool, bool)>>>,
    probe: Mutex<Option<Cached<WindowsLocation>>>,
    probing: std::sync::atomic::AtomicBool,
    /// Told when a manual location changes (ADR 0153).
    changed: Mutex<Option<ChangeSink>>,
}

/// Where manual location changes go: the package (empty for every app).
/// The broker channel's `LocationChanged` notice (ADR 0153).
pub type ChangeSink = Box<dyn Fn(&str) + Send + Sync>;

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// A label without the store's separators.
fn clean_label(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .chars()
        .take(100)
        .collect()
}

impl LocationService {
    /// Windows' location, manual locations in `<root>\system\locations.tsv`.
    pub fn windows(root: &std::path::Path) -> Self {
        Self::with_source(Box::new(windows::WindowsSource), root)
    }

    pub fn with_source(source: Box<dyn Source>, root: &std::path::Path) -> Self {
        Self {
            source,
            manual: Mutex::new(ManualStore::open(root.join("system").join("locations.tsv"))),
            uses: Mutex::new(UseStore::open(
                root.join("system").join("location-uses.tsv"),
            )),
            last: Mutex::new(None),
            fudger: Mutex::new(None),
            status: Mutex::new(None),
            probe: Mutex::new(None),
            probing: std::sync::atomic::AtomicBool::new(false),
            changed: Mutex::new(None),
        }
    }

    /// Sets where manual location changes are told (the system server's
    /// broker channel; a new channel replaces the old one).
    pub fn set_change_sink(&self, f: ChangeSink) {
        *self.changed.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
    }

    /// Looks at Windows' position in the background when the last look is
    /// stale, so that a permission dialog that follows does not wait for
    /// it (an app that will ask checks the providers first).
    pub fn warm_probe(self: &std::sync::Arc<Self>) {
        use std::sync::atomic::Ordering;
        let fresh = self
            .probe
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|c| c.at.elapsed() < PROBE_TTL);
        if fresh || self.probing.swap(true, Ordering::SeqCst) {
            return;
        }
        let me = self.clone();
        let spawned = std::thread::Builder::new()
            .name("location-probe".into())
            .spawn(move || {
                me.windows_location(PROBE_TIMEOUT);
                me.probing.store(false, Ordering::SeqCst);
            });
        if spawned.is_err() {
            self.probing.store(false, Ordering::SeqCst);
        }
    }

    /// Whether location is on in Windows, and whether there is a GNSS
    /// device (cached for a few seconds).
    pub fn status(&self) -> (bool, bool) {
        let mut s = self.status.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = &*s
            && c.at.elapsed() < STATUS_TTL
        {
            return c.value;
        }
        let v = (self.source.enabled(), self.source.gnss());
        // Logged when it changes: a report then tells "Windows says off"
        // (the location setting, or desktop apps not allowed) from "no
        // position".
        if s.as_ref().is_none_or(|c| c.value != v) {
            info!("windows_location_status", enabled = v.0, gnss = v.1);
        }
        *s = Some(Cached {
            value: v,
            at: Instant::now(),
        });
        v
    }

    /// What Windows can tell about the PC's position now: for the
    /// permission dialog and the manager. Waits up to `timeout` for a
    /// position; the answer is reused for a while. A position less
    /// accurate than `ROUGH_ACCURACY_M` (Windows' answer from the internet
    /// address) is rough: the dialog offers a manual choice then too.
    pub fn windows_location(&self, timeout: Duration) -> WindowsLocation {
        {
            let p = self.probe.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(c) = &*p
                && c.at.elapsed() < PROBE_TTL
            {
                return c.value;
            }
        }
        let t = Instant::now();
        let v = if !self.status().0 {
            WindowsLocation::Off
        } else {
            match self.windows_position(Duration::from_secs(600), timeout) {
                Ok(p) if p.accuracy_m > andruna_ipc::proto::ROUGH_ACCURACY_M => {
                    WindowsLocation::Rough
                }
                Ok(_) => WindowsLocation::Available,
                Err(NoPosition::Off) => WindowsLocation::Off,
                Err(NoPosition::Unavailable(_)) => WindowsLocation::NoPosition,
            }
        };
        info!(
            "windows_location",
            state = format!("{v:?}"),
            ms = t.elapsed().as_millis() as u64
        );
        *self.probe.lock().unwrap_or_else(|e| e.into_inner()) = Some(Cached {
            value: v,
            at: Instant::now(),
        });
        v
    }

    /// A position from Windows, kept as the last one.
    fn windows_position(
        &self,
        max_age: Duration,
        timeout: Duration,
    ) -> Result<Position, NoPosition> {
        if let Some(p) = &*self.last.lock().unwrap_or_else(|e| e.into_inner())
            && now_ms() - p.time_ms <= max_age.as_millis() as i64
        {
            return Ok(p.clone());
        }
        let r = self.source.position(max_age, timeout.min(MAX_TIMEOUT));
        match &r {
            Ok(p) => *self.last.lock().unwrap_or_else(|e| e.into_inner()) = Some(p.clone()),
            Err(e) => info!("windows_position_none", reason = format!("{e:?}")),
        }
        r
    }

    /// The location chosen by hand for `package` (or for all apps).
    pub fn manual_for(&self, package: &str) -> Option<ManualLocation> {
        self.manual
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .for_package(package)
            .cloned()
    }

    /// `package` asked for its location this way. Written only when it is
    /// the first time.
    pub fn note_use(&self, package: &str, how: LocationUses) {
        let mut u = self.uses.lock().unwrap_or_else(|e| e.into_inner());
        let was = u.entries.get(package).copied().unwrap_or_default();
        if was.contains(how) {
            return;
        }
        u.entries.insert(package.to_string(), was.with(how));
        u.save();
    }

    /// The ways `package` was seen to ask for its location.
    pub fn uses(&self, package: &str) -> LocationUses {
        let u = self.uses.lock().unwrap_or_else(|e| e.into_inner());
        u.entries.get(package).copied().unwrap_or_default()
    }

    /// The package's data was cleared, or it was uninstalled.
    pub fn forget_uses(&self, package: &str) {
        let mut u = self.uses.lock().unwrap_or_else(|e| e.into_inner());
        if u.entries.remove(package).is_some() {
            u.save();
        }
    }

    /// The locations chosen for `package` itself and for all apps.
    pub fn manual_settings(
        &self,
        package: &str,
    ) -> (Option<ManualLocation>, Option<ManualLocation>) {
        let m = self.manual.lock().unwrap_or_else(|e| e.into_inner());
        (
            (!package.is_empty())
                .then(|| m.entries.get(package).cloned())
                .flatten(),
            m.entries.get(ALL_APPS).cloned(),
        )
    }

    /// Sets (or with `None` removes) the location chosen for `package`,
    /// or for all apps when `package` is empty. It counts at once, and the
    /// file follows; fails only for a location out of range.
    pub fn set_manual(&self, package: &str, location: Option<ManualLocation>) -> io::Result<()> {
        let key = if package.is_empty() {
            ALL_APPS
        } else {
            package
        };
        let mut m = self.manual.lock().unwrap_or_else(|e| e.into_inner());
        match location {
            Some(mut l) => {
                if !l.is_valid() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "the location is out of range",
                    ));
                }
                l.label = clean_label(&l.label);
                m.entries.insert(key.to_string(), l);
            }
            None => {
                m.entries.remove(key);
            }
        }
        m.save();
        drop(m);
        info!("manual_location_set", package = key);
        // The app's registrations get the new location now, not at their
        // next interval (ADR 0153).
        if let Some(f) = self
            .changed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            f(package);
        }
        Ok(())
    }

    /// The answer to a `Call::Location` for `package` (see the module
    /// documentation). `access` is what the app holds; with
    /// [`Access::None`] only the status is answered. A position can take a
    /// minute: `still` says what the app holds once it is there, and no more
    /// than both is answered.
    #[allow(clippy::too_many_arguments)]
    pub fn answer(
        &self,
        package: &str,
        access: Access,
        mode: LocationMode,
        satellite: bool,
        max_age: Duration,
        timeout: Duration,
        still: &dyn Fn() -> Access,
    ) -> LocationAnswer {
        let (windows_on, gnss) = self.status();
        // A chosen location reaches every provider, `gps` on a PC with a
        // GNSS device included (ADR 0210, amended 2026-12-13).
        let manual = self.manual_for(package);
        let mut a = LocationAnswer {
            enabled: windows_on || manual.is_some(),
            gnss,
            manual: manual.is_some(),
            fix: None,
        };
        if access == Access::None || mode == LocationMode::Status {
            return a;
        }
        let position = if let Some(m) = manual {
            Some(Position {
                latitude: m.latitude(),
                longitude: m.longitude(),
                accuracy_m: f64::from(m.accuracy_m),
                altitude_m: None,
                vertical_accuracy_m: None,
                speed_m_s: None,
                bearing_deg: None,
                time_ms: now_ms(),
                source: fix_source::MANUAL,
            })
        } else if !windows_on || (satellite && !gnss) {
            None
        } else {
            let p = match mode {
                LocationMode::Last => self.last.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                _ => self.windows_position(max_age, timeout).ok(),
            };
            p.filter(|p| !satellite || p.source == fix_source::SATELLITE)
        };
        a.fix = position.and_then(|p| match (access, still()) {
            (Access::None, _) | (_, Access::None) => None,
            (Access::Fine, Access::Fine) => Some(self.view(&p, Access::Fine)),
            _ => Some(self.view(&p, Access::Coarse)),
        });
        a
    }

    /// An app's view of `p`.
    fn view(&self, p: &Position, access: Access) -> Fix {
        let mut f = Fix {
            latitude_e9: (p.latitude * 1e9).round() as i64,
            longitude_e9: (p.longitude * 1e9).round() as i64,
            accuracy_mm: (p.accuracy_m * 1000.0).round().clamp(1.0, u32::MAX as f64) as u32,
            altitude_mm: p.altitude_m.map(|a| (a * 1000.0).round() as i64),
            vertical_accuracy_mm: p.vertical_accuracy_m.map(|a| (a * 1000.0).round() as u32),
            speed_mm_s: p.speed_m_s.map(|s| (s * 1000.0).round() as u32),
            bearing_mdeg: p
                .bearing_deg
                .map(|b| (b.rem_euclid(360.0) * 1000.0).round() as u32),
            time_ms: p.time_ms,
            source: p.source,
            coarse: false,
        };
        if access == Access::Coarse {
            let now = Instant::now();
            let mut g = self.fudger.lock().unwrap_or_else(|e| e.into_inner());
            let fudger = g.get_or_insert_with(|| Fudger::new(now));
            let (lat, lon) = fudger.coarsen(p.latitude, p.longitude, now);
            f.latitude_e9 = (lat * 1e9).round() as i64;
            f.longitude_e9 = (lon * 1e9).round() as i64;
            f.accuracy_mm = f.accuracy_mm.max((COARSE_ACCURACY_M * 1000.0) as u32);
            f.altitude_mm = None;
            f.vertical_accuracy_mm = None;
            f.speed_mm_s = None;
            f.bearing_mdeg = None;
            f.coarse = true;
        }
        f
    }
}

/// Windows' Geolocator and the device list (the only Windows calls of
/// this module).
/// Whether Windows reports a satellite positioning (GNSS) device (the
/// `android.hardware.location.gps` feature, ADR 0138).
pub fn gnss_present() -> bool {
    Source::gnss(&windows::WindowsSource)
}

mod windows {
    use std::time::Duration;

    use windows::Devices::Geolocation::{
        GeolocationAccessStatus, Geolocator, PositionAccuracy, PositionSource,
    };
    use windows::Foundation::TimeSpan;

    use super::{NoPosition, Position, Source};
    use crate::winrt::{apartment, join_within};
    use andruna_ipc::broker::fix_source;

    /// `GUID_DEVINTERFACE_GNSS`: the device interface of GNSS drivers.
    const GNSS_INTERFACE: windows::core::GUID =
        windows::core::GUID::from_u128(0x3336e5e4_018a_4669_84c5_bd05f3bd368b);

    /// `E_ACCESSDENIED`: location is off or not allowed for desktop apps.
    const E_ACCESSDENIED: i32 = 0x8007_0005_u32 as i32;

    pub struct WindowsSource;

    /// How long a Windows location call may take before it is given up.
    /// Windows can leave an operation pending forever (no location
    /// service, a consent prompt nobody sees), and sysd must not hang.
    const CALL_LIMIT: Duration = Duration::from_secs(10);

    fn span(d: Duration) -> TimeSpan {
        TimeSpan {
            Duration: (d.as_nanos() / 100).min(i64::MAX as u128) as i64,
        }
    }

    fn source_of(s: PositionSource) -> u8 {
        match s {
            PositionSource::Satellite => fix_source::SATELLITE,
            PositionSource::WiFi => fix_source::WIFI,
            PositionSource::Cellular => fix_source::CELLULAR,
            PositionSource::IPAddress => fix_source::IP_ADDRESS,
            PositionSource::Default => fix_source::DEFAULT,
            _ => fix_source::UNKNOWN,
        }
    }

    impl Source for WindowsSource {
        fn enabled(&self) -> bool {
            apartment();
            Geolocator::RequestAccessAsync()
                .and_then(|op| join_within(op, CALL_LIMIT))
                .is_ok_and(|s| s == GeolocationAccessStatus::Allowed)
        }

        fn gnss(&self) -> bool {
            use windows::Win32::Devices::DeviceAndDriverInstallation::{
                CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CM_Get_Device_Interface_List_SizeW,
                CR_SUCCESS,
            };
            let mut len = 0u32;
            // SAFETY: `len` and the GUID are valid for the call; no
            // device instance filter.
            let r = unsafe {
                CM_Get_Device_Interface_List_SizeW(
                    &mut len,
                    &GNSS_INTERFACE,
                    windows::core::PCWSTR::null(),
                    CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
                )
            };
            // An empty list is one terminating NUL.
            r == CR_SUCCESS && len > 1
        }

        fn position(&self, max_age: Duration, timeout: Duration) -> Result<Position, NoPosition> {
            apartment();
            let unavailable = |e: windows::core::Error| {
                if e.code().0 == E_ACCESSDENIED {
                    NoPosition::Off
                } else {
                    NoPosition::Unavailable(e.message().to_string())
                }
            };
            let g = Geolocator::new().map_err(unavailable)?;
            let _ = g.SetDesiredAccuracy(PositionAccuracy::High);
            let pos = g
                .GetGeopositionAsyncWithAgeAndTimeout(span(max_age), span(timeout))
                .and_then(|op| join_within(op, timeout + CALL_LIMIT))
                .map_err(unavailable)?;
            let c = pos.Coordinate().map_err(unavailable)?;
            let p = c.Point().and_then(|p| p.Position()).map_err(unavailable)?;
            let opt = |r: windows::core::Result<windows::Foundation::IReference<f64>>| {
                r.ok()
                    .and_then(|v| v.Value().ok())
                    .filter(|v| v.is_finite())
            };
            // 100 ns ticks since 1601-01-01 to ms since 1970-01-01.
            let ticks = c.Timestamp().map(|t| t.UniversalTime).unwrap_or(0);
            let time_ms = if ticks > 116_444_736_000_000_000 {
                (ticks - 116_444_736_000_000_000) / 10_000
            } else {
                super::now_ms()
            };
            Ok(Position {
                latitude: p.Latitude,
                longitude: p.Longitude,
                accuracy_m: c.Accuracy().unwrap_or(f64::NAN).max(1.0),
                altitude_m: (p.Altitude != 0.0).then_some(p.Altitude),
                vertical_accuracy_m: opt(c.AltitudeAccuracy()),
                speed_m_s: opt(c.Speed()).filter(|s| *s >= 0.0),
                bearing_deg: opt(c.Heading()).filter(|h| *h >= 0.0),
                time_ms,
                source: c.PositionSource().map_or(fix_source::UNKNOWN, source_of),
            })
        }
    }
}

/// Logs a failed store of a manual location.
pub fn log_store_error(package: &str, e: &io::Error) {
    warn!("manual_location_not_stored", package = package, error = e);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    use andruna_pkg::testkit::disk::HeldFile;

    /// A fake Windows: on or off, with or without GNSS and a position.
    struct Fake {
        on: AtomicBool,
        gnss: bool,
        pos: Option<Position>,
        calls: Arc<AtomicU32>,
    }

    impl Source for Fake {
        fn enabled(&self) -> bool {
            self.on.load(Ordering::SeqCst)
        }
        fn gnss(&self) -> bool {
            self.gnss
        }
        fn position(&self, _: Duration, _: Duration) -> Result<Position, NoPosition> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if !self.enabled() {
                return Err(NoPosition::Off);
            }
            self.pos
                .clone()
                .ok_or_else(|| NoPosition::Unavailable("none".into()))
        }
    }

    fn haifa(source: u8) -> Position {
        Position {
            latitude: 32.794_046,
            longitude: 34.989_571,
            accuracy_m: 30.0,
            altitude_m: Some(60.0),
            vertical_accuracy_m: Some(10.0),
            speed_m_s: Some(1.5),
            bearing_deg: Some(90.0),
            time_ms: now_ms(),
            source,
        }
    }

    fn service(pos: Option<Position>, on: bool, gnss: bool) -> (LocationService, Arc<AtomicU32>) {
        let calls = Arc::new(AtomicU32::new(0));
        let dir = std::env::temp_dir().join(format!(
            "andruna-location-{}-{}",
            std::process::id(),
            calls.as_ref() as *const _ as usize
        ));
        let _ = std::fs::remove_dir_all(&dir);
        (
            LocationService::with_source(
                Box::new(Fake {
                    on: AtomicBool::new(on),
                    gnss,
                    pos,
                    calls: calls.clone(),
                }),
                &dir,
            ),
            calls,
        )
    }

    fn degrees(f: &Fix) -> (f64, f64) {
        (f.latitude_e9 as f64 / 1e9, f.longitude_e9 as f64 / 1e9)
    }

    /// Distance in meters (equirectangular; fine at these scales).
    fn meters(a: (f64, f64), b: (f64, f64)) -> f64 {
        let x = (b.1 - a.1).to_radians() * ((a.0 + b.0) / 2.0).to_radians().cos();
        let y = (b.0 - a.0).to_radians();
        (x * x + y * y).sqrt() * 6_371_000.0
    }

    const FOREVER: Duration = Duration::from_secs(3600);

    #[test]
    fn fine_access_gets_windows_position_and_last_is_kept() {
        let (s, calls) = service(Some(haifa(fix_source::WIFI)), true, false);
        let a = s.answer(
            "a.b",
            Access::Fine,
            LocationMode::Last,
            false,
            FOREVER,
            FOREVER,
            &|| Access::Fine,
        );
        assert!(a.enabled && !a.gnss && !a.manual);
        assert!(a.fix.is_none(), "no position was taken yet");
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        let a = s.answer(
            "a.b",
            Access::Fine,
            LocationMode::Current,
            false,
            FOREVER,
            FOREVER,
            &|| Access::Fine,
        );
        let f = a.fix.unwrap();
        assert_eq!(f.latitude_e9, 32_794_046_000);
        assert_eq!(f.accuracy_mm, 30_000);
        assert_eq!(f.altitude_mm, Some(60_000));
        assert_eq!(f.source, fix_source::WIFI);
        assert!(!f.coarse);
        // The last position answers getLastKnownLocation, with no new
        // request to Windows; a recent one also answers the next request.
        let a = s.answer(
            "a.b",
            Access::Fine,
            LocationMode::Last,
            false,
            FOREVER,
            FOREVER,
            &|| Access::Fine,
        );
        assert!(a.fix.is_some());
        let _ = s.answer(
            "a.b",
            Access::Fine,
            LocationMode::Current,
            false,
            FOREVER,
            FOREVER,
            &|| Access::Fine,
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        // No access: the status only.
        let a = s.answer(
            "a.b",
            Access::None,
            LocationMode::Current,
            false,
            FOREVER,
            FOREVER,
            &|| Access::None,
        );
        assert!(a.enabled && a.fix.is_none());
    }

    #[test]
    fn coarse_access_is_fudged_to_about_two_kilometers() {
        let (s, _) = service(Some(haifa(fix_source::WIFI)), true, false);
        let real = (32.794_046, 34.989_571);
        let mut seen = Vec::new();
        for _ in 0..3 {
            let a = s.answer(
                "a.b",
                Access::Coarse,
                LocationMode::Current,
                false,
                FOREVER,
                FOREVER,
                &|| Access::Coarse,
            );
            let f = a.fix.unwrap();
            assert!(f.coarse);
            assert_eq!(f.accuracy_mm, 2_000_000);
            assert_eq!(
                (f.altitude_mm, f.speed_mm_s, f.bearing_mdeg),
                (None, None, None)
            );
            let d = meters(real, degrees(&f));
            // Grid (at most ~1.4 km to a cell center) plus a 500 m sigma
            // offset: far beyond 8 km is out of the question.
            assert!(d < 8_000.0, "{d} m");
            seen.push(degrees(&f));
        }
        // The same offset within the hour: the same coarse point.
        assert!(seen.windows(2).all(|w| w[0] == w[1]));
    }

    #[test]
    fn grid_snapping_without_offset() {
        let (lat, lon) = coarsen_with(32.794_046, 34.989_571, 0.0, 0.0);
        let step = COARSE_ACCURACY_M / METERS_PER_DEGREE;
        assert!(((lat / step) - (lat / step).round()).abs() < 1e-6);
        assert!(meters((32.794_046, 34.989_571), (lat, lon)) < 1_500.0);
        assert_eq!(wrap_longitude(190.0), -170.0);
        assert_eq!(wrap_longitude(-180.0), 180.0);
        assert!(wrap_latitude(95.0) < 90.0);
    }

    #[test]
    fn windows_off_disables_unless_a_manual_location_is_chosen() {
        let (s, _) = service(None, false, false);
        let a = s.answer(
            "a.b",
            Access::Fine,
            LocationMode::Current,
            false,
            FOREVER,
            FOREVER,
            &|| Access::Fine,
        );
        assert!(!a.enabled && a.fix.is_none());
        assert_eq!(s.windows_location(PROBE_TIMEOUT), WindowsLocation::Off);
        let tlv = ManualLocation::from_degrees(32.0853, 34.7818, 6_000, "Tel Aviv\tYafo").unwrap();
        s.set_manual("", Some(tlv.clone())).unwrap();
        let a = s.answer(
            "a.b",
            Access::Fine,
            LocationMode::Current,
            false,
            FOREVER,
            FOREVER,
            &|| Access::Fine,
        );
        assert!(a.enabled && a.manual);
        let f = a.fix.unwrap();
        assert_eq!(f.source, fix_source::MANUAL);
        assert_eq!(f.accuracy_mm, 6_000_000);
        assert_eq!(f.latitude_e9, 32_085_300_000);
        // Coarse: the manual location is coarsened too, its accuracy kept
        // when larger than 2 km.
        let f = s
            .answer(
                "a.b",
                Access::Coarse,
                LocationMode::Last,
                false,
                FOREVER,
                FOREVER,
                &|| Access::Coarse,
            )
            .fix
            .unwrap();
        assert!(f.coarse && f.accuracy_mm == 6_000_000);
        // The gps provider serves it too (ADR 0210, amended 2026-12-13),
        // also with Windows' location off.
        let a = s.answer(
            "a.b",
            Access::Fine,
            LocationMode::Current,
            true,
            FOREVER,
            FOREVER,
            &|| Access::Fine,
        );
        assert!(a.enabled && a.manual);
        assert_eq!(a.fix.unwrap().source, fix_source::MANUAL);
        // One app's own choice wins over all apps'; both are listed.
        let hfa = ManualLocation::from_degrees(32.8, 35.0, 9_000, "Haifa").unwrap();
        s.set_manual("a.b", Some(hfa.clone())).unwrap();
        assert_eq!(s.manual_for("a.b"), Some(hfa.clone()));
        assert_eq!(s.manual_for("c.d").unwrap().label, "Tel Aviv Yafo");
        assert_eq!(s.manual_settings("a.b").0, Some(hfa.clone()));
        // Kept on disk.
        let file = s.manual.lock().unwrap().file.clone();
        assert!(writer().flush_files(FOREVER).is_empty());
        let again = ManualStore::open(file.clone());
        assert_eq!(again.entries.len(), 2);

        // While the disk does not answer, apps get the newest choice.
        let held = HeldFile::hold(&file).unwrap();
        s.set_manual("a.b", Some(tlv.clone())).unwrap();
        assert!(held.wait_asked(FOREVER));
        let t = Instant::now();
        s.set_manual("a.b", None).unwrap();
        s.set_manual("c.d", Some(hfa.clone())).unwrap();
        assert_eq!(s.manual_for("a.b").unwrap().label, "Tel Aviv Yafo");
        assert_eq!(s.manual_for("c.d"), Some(hfa));
        assert!(t.elapsed() < Duration::from_secs(5));
        // The newest choice outlives an end of sysd before the disk answers.
        assert!(writer().flush(FOREVER).is_empty());
        assert_eq!(
            ManualStore::open(file.clone()).entries,
            s.manual.lock().unwrap().entries
        );
        drop(held);
        assert!(writer().flush_files(FOREVER).is_empty());
        let again = ManualStore::open(file);
        assert_eq!(again.entries, s.manual.lock().unwrap().entries);
        assert!(!again.entries.contains_key("a.b"));

        s.set_manual("c.d", None).unwrap();
        s.set_manual("a.b", None).unwrap();
        s.set_manual("", None).unwrap();
        assert!(s.manual_for("a.b").is_none());
        let bad = ManualLocation {
            latitude_e7: 950_000_000,
            longitude_e7: 0,
            accuracy_m: 10,
            label: String::new(),
        };
        assert!(s.set_manual("a.b", Some(bad)).is_err());
    }

    #[test]
    fn the_ways_an_app_asks_are_remembered() {
        let (s, _) = service(None, false, false);
        assert_eq!(s.uses("a.b"), LocationUses::default());
        s.note_use("a.b", LocationUses::MICROG);
        s.note_use("a.b", LocationUses::MICROG);
        assert_eq!(s.uses("a.b"), LocationUses::MICROG);
        s.note_use("a.b", LocationUses::DIRECT);
        s.note_use("c.d", LocationUses::DIRECT);
        let both = LocationUses::DIRECT.with(LocationUses::MICROG);
        assert_eq!(s.uses("a.b"), both);
        assert!(writer().flush_files(FOREVER).is_empty());
        let file = s.uses.lock().unwrap().file.clone();
        assert_eq!(UseStore::open(file.clone()).entries["a.b"], both);
        s.forget_uses("a.b");
        assert_eq!(s.uses("a.b"), LocationUses::default());
        assert!(writer().flush_files(FOREVER).is_empty());
        let again = UseStore::open(file).entries;
        assert_eq!(again.len(), 1);
        assert_eq!(again["c.d"], LocationUses::DIRECT);
    }

    #[test]
    fn uses_through_microg_from_before_fused_answers_are_forgotten() {
        let dir =
            std::env::temp_dir().join(format!("andruna-location-uses-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("location-uses.tsv");
        // Written before ADR 0209: no header.
        std::fs::write(&file, "a.b\t2\nc.d\t3\ne.f\t1\n").unwrap();
        let old = UseStore::open(file.clone()).entries;
        assert_eq!(old.len(), 2, "{old:?}");
        assert_eq!(old["c.d"], LocationUses::DIRECT);
        assert_eq!(old["e.f"], LocationUses::DIRECT);
        std::fs::write(&file, format!("{USES_HEADER}\na.b\t2\nc.d\t3\n")).unwrap();
        let now = UseStore::open(file).entries;
        assert_eq!(now["a.b"], LocationUses::MICROG);
        assert_eq!(now["c.d"], LocationUses::DIRECT.with(LocationUses::MICROG));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn gps_serves_satellite_fixes_only() {
        let (s, _) = service(Some(haifa(fix_source::WIFI)), true, true);
        let a = s.answer(
            "a.b",
            Access::Fine,
            LocationMode::Current,
            true,
            FOREVER,
            FOREVER,
            &|| Access::Fine,
        );
        assert!(a.gnss && a.fix.is_none());
        let (s, _) = service(Some(haifa(fix_source::SATELLITE)), true, true);
        let a = s.answer(
            "a.b",
            Access::Fine,
            LocationMode::Current,
            true,
            FOREVER,
            FOREVER,
            &|| Access::Fine,
        );
        assert_eq!(a.fix.unwrap().source, fix_source::SATELLITE);
        let (s, calls) = service(Some(haifa(fix_source::SATELLITE)), true, false);
        let a = s.answer(
            "a.b",
            Access::Fine,
            LocationMode::Current,
            true,
            FOREVER,
            FOREVER,
            &|| Access::Fine,
        );
        assert!(a.fix.is_none());
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "no GNSS: Windows is not asked"
        );
    }

    #[test]
    fn a_chosen_location_reaches_gps_with_gnss() {
        // A PC with a GNSS device and a satellite fix: the chosen place
        // wins, for the app and for all apps, marked as chosen.
        let (s, calls) = service(Some(haifa(fix_source::SATELLITE)), true, true);
        let tlv = ManualLocation::from_degrees(32.0853, 34.7818, 500, "Tel Aviv").unwrap();
        s.set_manual("", Some(tlv.clone())).unwrap();
        let gps = |pkg: &str| {
            s.answer(
                pkg,
                Access::Fine,
                LocationMode::Current,
                true,
                FOREVER,
                FOREVER,
                &|| Access::Fine,
            )
        };
        let a = gps("a.b");
        assert!(a.gnss && a.manual && a.enabled);
        let f = a.fix.unwrap();
        assert_eq!(f.source, fix_source::MANUAL);
        assert_eq!(f.accuracy_mm, 500_000);
        assert!(meters(degrees(&f), (tlv.latitude(), tlv.longitude())) < 0.1);
        let hfa = ManualLocation::from_degrees(32.8, 35.0, 900, "Haifa").unwrap();
        s.set_manual("a.b", Some(hfa.clone())).unwrap();
        let f = gps("a.b").fix.unwrap();
        assert_eq!(f.source, fix_source::MANUAL);
        assert!(meters(degrees(&f), (hfa.latitude(), hfa.longitude())) < 0.1);
        // Approximate location: coarsened as on the other providers.
        let c = s
            .answer(
                "a.b",
                Access::Coarse,
                LocationMode::Current,
                true,
                FOREVER,
                FOREVER,
                &|| Access::Coarse,
            )
            .fix
            .unwrap();
        assert!(c.coarse && c.accuracy_mm >= (COARSE_ACCURACY_M * 1000.0) as u32);
        assert_eq!(calls.load(Ordering::SeqCst), 0, "Windows is not asked");
        // Without a chosen place: the satellite fix again.
        s.set_manual("a.b", None).unwrap();
        s.set_manual("", None).unwrap();
        let a = gps("a.b");
        assert!(!a.manual);
        assert_eq!(a.fix.unwrap().source, fix_source::SATELLITE);
    }

    #[test]
    fn windows_location_for_the_dialog() {
        let (s, _) = service(None, true, false);
        assert_eq!(
            s.windows_location(PROBE_TIMEOUT),
            WindowsLocation::NoPosition
        );
        let (s, calls) = service(Some(haifa(fix_source::WIFI)), true, false);
        assert_eq!(
            s.windows_location(PROBE_TIMEOUT),
            WindowsLocation::Available
        );
        assert_eq!(
            s.windows_location(PROBE_TIMEOUT),
            WindowsLocation::Available
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1, "reused");
        let mut ip = haifa(fix_source::IP_ADDRESS);
        ip.accuracy_m = 50_000.0;
        let (s, _) = service(Some(ip), true, false);
        assert_eq!(s.windows_location(PROBE_TIMEOUT), WindowsLocation::Rough);
    }

    #[test]
    fn gaussian_samples_look_normal() {
        let n = 2000;
        let v: Vec<f64> = (0..n).map(|_| gaussian()).collect();
        let mean = v.iter().sum::<f64>() / n as f64;
        let var = v.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / n as f64;
        assert!(mean.abs() < 0.15, "{mean}");
        assert!((var - 1.0).abs() < 0.2, "{var}");
    }

    /// Windows on this PC: prints what it reports (no assertion on the
    /// answer, which depends on the machine and its settings).
    #[test]
    fn windows_answers_without_failing() {
        let s = LocationService::windows(&std::env::temp_dir().join("andruna-location-win"));
        let (on, gnss) = s.status();
        let t = Instant::now();
        let w = s.windows_location(PROBE_TIMEOUT);
        eprintln!(
            "windows: on={on} gnss={gnss} position={w:?} in {} ms",
            t.elapsed().as_millis()
        );
        if matches!(w, WindowsLocation::Available | WindowsLocation::Rough) {
            let a = s.answer(
                "a.b",
                Access::Fine,
                LocationMode::Last,
                false,
                FOREVER,
                FOREVER,
                &|| Access::Fine,
            );
            let f = a.fix.unwrap();
            eprintln!(
                "windows: accuracy {} m, source {}, age {} s",
                f.accuracy_mm / 1000,
                f.source,
                (now_ms() - f.time_ms) / 1000
            );
        }
    }

    /// The user leaves the app, or takes the permission back, while Windows
    /// looks for the position.
    #[test]
    fn what_ended_while_windows_searched_gets_no_position() {
        let of = |before, after| {
            let (s, calls) = service(Some(haifa(fix_source::WIFI)), true, false);
            let still = || {
                assert_eq!(calls.load(Ordering::SeqCst), 1, "asked before the wait");
                after
            };
            let a = s.answer(
                "a.b",
                before,
                LocationMode::Current,
                false,
                Duration::ZERO,
                FOREVER,
                &still,
            );
            a.fix.map(|f| f.coarse)
        };
        assert_eq!(of(Access::Fine, Access::Fine), Some(false));
        assert_eq!(of(Access::Fine, Access::None), None);
        assert_eq!(of(Access::Coarse, Access::None), None);
        assert_eq!(of(Access::Fine, Access::Coarse), Some(true));
        assert_eq!(of(Access::Coarse, Access::Fine), Some(true));
    }
}
