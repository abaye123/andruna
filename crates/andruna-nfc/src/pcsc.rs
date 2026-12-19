//! The readers and cards the service works with. [`crate::winscard`] is
//! the implementation on Windows; tests bring their own.

use std::time::Duration;

/// A reader and what is on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReaderState {
    pub name: String,
    /// The reader reads contactless cards.
    pub contactless: bool,
    /// A card that answers is on the reader.
    pub present: bool,
    /// Changes with every card put on or taken off.
    pub count: u16,
    /// The card's answer to reset, as PC/SC reports it.
    pub atr: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The card (or its reader) is gone, or was reset by another program.
    Lost,
    /// Windows' smart card service does not run (no reader was ever
    /// connected).
    NoService,
    /// Another failure, with its PC/SC status.
    Other(i32),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Lost => f.write_str("the card is gone"),
            Self::NoService => f.write_str("no smart card service"),
            Self::Other(c) => write!(f, "smart card error {c:#010x}"),
        }
    }
}

impl std::error::Error for Error {}

pub trait Readers: Send + Sync {
    /// The readers now, waiting at most `timeout` while they are as in
    /// `last` (a reader or a card came or went).
    fn wait(&self, last: &[ReaderState], timeout: Duration) -> Result<Vec<ReaderState>, Error>;

    /// Connects to the card on `reader`.
    fn connect(&self, reader: &str) -> Result<Box<dyn Card>, Error>;
}

/// A connected card; the connection ends when it is dropped.
pub trait Card: Send {
    /// Sends one command APDU and returns the response with its status
    /// word. Commands of class `FF` are for the reader (PC/SC part 3).
    fn transmit(&mut self, apdu: &[u8]) -> Result<Vec<u8>, Error>;

    /// Resets the card: the applications it selected are forgotten.
    fn reset(&mut self) -> Result<(), Error>;
}

/// Parts of the names of readers that read contactless cards. PC/SC has
/// no property that says it; a reader with another name counts once a
/// contactless card was on it ([`crate::atr::is_contactless`]).
const CONTACTLESS_NAMES: [&str; 14] = [
    "PICC",
    "CONTACTLESS",
    "NFC",
    "RFID",
    "ACR122",
    "ACR125",
    "ACR128",
    "SCL01",
    "SCL3711",
    "5021 CL",
    "5022",
    "5321",
    "5422",
    "5427",
];

/// Whether `name` is a contactless reader's.
pub fn contactless_name(name: &str) -> bool {
    let n = name.to_ascii_uppercase();
    CONTACTLESS_NAMES.iter().any(|p| n.contains(p)) || n.contains(" CL ") || n.contains("-CL ")
}

#[cfg(test)]
mod tests {
    use super::contactless_name;

    #[test]
    fn contactless_readers_by_name() {
        for yes in [
            "ACS ACR122 0",
            "ACS ACR122U PICC Interface 0",
            "ACS ACR1252 1S CL Reader PICC 0",
            "HID Global OMNIKEY 5022 Smart Card Reader 0",
            "OMNIKEY CardMan 5x21-CL 0",
            "Identiv uTrust 3700 F CL Reader 0",
            "SCM Microsystems Inc. SCL011 Contactless Reader 0",
            "Microsoft IFD NFC 0",
        ] {
            assert!(contactless_name(yes), "{yes}");
        }
        for no in [
            "Alcor Micro USB Smart Card Reader 0",
            "Gemalto USB SmartCard Reader 0",
            "Windows Hello for Business 1",
            "Yubico YubiKey OTP+FIDO+CCID 0",
        ] {
            assert!(!contactless_name(no), "{no}");
        }
    }
}
