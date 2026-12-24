//! What is asked of Windows about Wi-Fi. [`crate::wlan::Wlan`] answers in
//! the product; tests have an adapter of their own.

use std::sync::Arc;

use crate::ie::Security;

/// An adapter's identifier in Windows (`{...}`, as its network interface
/// has it).
pub type AdapterId = String;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// Windows' location consent for Wi-Fi is missing.
    Denied,
    /// No such adapter (any more).
    Gone,
    /// The radio is off.
    Off,
    Other(u32),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Denied => f.write_str("Windows does not allow it (location privacy)"),
            Self::Gone => f.write_str("the adapter is gone"),
            Self::Off => f.write_str("the radio is off"),
            Self::Other(e) => write!(f, "Windows error {e}"),
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// One adapter. Reading it needs no consent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Adapter {
    pub id: AdapterId,
    pub radio_on: bool,
    pub connected: bool,
}

/// The network an adapter is on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Connection {
    /// The profile's name. Only compared and given back to Windows; never
    /// logged or sent to an app.
    pub profile: String,
    /// Joined with a profile stored in Windows, so that its name is enough
    /// to go back.
    pub stored: bool,
    pub ssid: Vec<u8>,
    pub bssid: [u8; 6],
    pub rssi: i32,
    pub rx_kbps: u32,
    pub tx_kbps: u32,
    pub kind: Option<crate::profile::Kind>,
}

/// One access point in range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccessPoint {
    pub ssid: Vec<u8>,
    pub bssid: [u8; 6],
    pub rssi: i32,
    pub frequency_mhz: u32,
    /// How long ago it was last heard.
    pub age_ms: u32,
    pub security: Security,
    /// Android's `ScanResult.capabilities`.
    pub capabilities: String,
    pub elements: Vec<u8>,
}

/// A network to join with a temporary profile.
pub struct Join<'a> {
    pub profile_xml: &'a str,
    pub ssid: &'a [u8],
    /// The access points that may be used; empty for any of the network.
    pub bssids: &'a [[u8; 6]],
}

/// Something changed: a scan ended, an adapter connected, disconnected,
/// came or went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notice {
    ScanDone { ok: bool },
    Changed,
}

pub type Listener = Arc<dyn Fn(Notice) + Send + Sync>;

pub trait Radio: Send + Sync {
    fn adapters(&self) -> Result<Vec<Adapter>>;
    /// Asks the user for Windows' consent when Windows wants that; whether
    /// there is one.
    fn consent(&self) -> bool;
    fn current(&self, id: &AdapterId) -> Result<Option<Connection>>;
    /// Starts a scan; [`Notice::ScanDone`] follows.
    fn scan(&self, id: &AdapterId) -> Result<()>;
    fn access_points(&self, id: &AdapterId) -> Result<Vec<AccessPoint>>;
    /// Whether Windows has a stored profile of this name.
    fn has_profile(&self, id: &AdapterId, name: &str) -> Result<bool>;
    /// The stored profiles that are Andruna's ([`crate::profile::is_ours`]).
    fn own_profiles(&self, id: &AdapterId) -> Result<Vec<String>>;
    /// Tells `listener` of changes until the guard is dropped.
    fn watch(&self, listener: Listener) -> Result<Box<dyn Send>>;

    // --- What moves the PC to another network -------------------------------

    /// Starts to join a network; the adapter leaves the one it is on.
    fn join(&self, id: &AdapterId, join: &Join) -> Result<()>;
    /// Starts to go back to the network of a stored profile.
    fn rejoin(&self, id: &AdapterId, profile: &str) -> Result<()>;
    /// Leaves the network the adapter is on.
    fn leave(&self, id: &AdapterId) -> Result<()>;
    /// Deletes a stored profile that is Andruna's; any other name is
    /// refused.
    fn delete_own_profile(&self, id: &AdapterId, name: &str) -> Result<()>;
}
