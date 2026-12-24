//! The PC's Wi-Fi for apps (ADR 0267), run by sysd for the system server's
//! WifiService and ConnectivityService.
//!
//! - [`radio`]: what is asked of Windows, as a trait. [`wlan`] is Windows'
//!   WLAN API; tests have an adapter of their own, because a test must not
//!   move the PC to another network.
//! - [`ie`]: the information elements access points send, as untrusted
//!   input: a network's security and Android's `capabilities` text.
//! - [`profile`]: the temporary profile a network is joined with. Windows
//!   is given it with the connection and never stores it.
//! - [`journal`]: what has to be put back, written before the PC leaves its
//!   network.
//! - [`session`]: one network joined for an app at a time, and the way back.
//! - [`wire`] and [`service`]: the messages with the system server.
//!
//! The invariant: when a network joined for an app ends, for whatever
//! reason, the PC is on the network it was on before (or on the one the user
//! chose meanwhile), and nothing of the app's network is left in Windows.

pub mod ie;
pub mod journal;
pub mod profile;
pub mod radio;
pub mod service;
pub mod session;
pub mod wire;
pub mod wlan;

/// A password on its way to Windows: never printed, cleared when dropped.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Passphrase(String);

impl Passphrase {
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }

    /// The text, for the profile and the wire only.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Passphrase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_empty() {
            "Passphrase(none)"
        } else {
            "Passphrase(<redacted>)"
        })
    }
}

impl Drop for Passphrase {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}

/// Overwrites a text that held a password.
pub(crate) fn wipe(s: &mut String) {
    let mut b = std::mem::take(s).into_bytes();
    b.fill(0);
    // Keeps the zeroing from being optimized away as a dead store.
    std::hint::black_box(&b);
}
