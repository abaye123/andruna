//! Contactless cards for Android's NFC service (ADR 0230), on a PC/SC
//! reader connected to the PC. App processes never open the reader: the
//! system server's NFC service asks sysd, which calls this crate.
//!
//! - [`pcsc`]: the readers and cards as the service uses them.
//! - [`winscard`]: the same on Windows' smart card API.
//! - [`atr`]: what a contactless card's ATR and ATS say about it.
//! - [`service`]: watches the readers, finds cards, sends APDUs.
//! - [`wire`]: the messages between the system server and sysd.
//!
//! Card data goes only between the reader and the app: logs and errors
//! carry lengths and status codes, never bytes of a card.

pub mod atr;
pub mod pcsc;
pub mod service;
pub mod winscard;
pub mod wire;

use std::sync::Arc;

/// The PC's readers.
pub fn system_readers() -> Arc<dyn pcsc::Readers> {
    Arc::new(winscard::WinReaders::default())
}

/// Whether a contactless reader is connected now.
pub fn contactless_present(readers: &dyn pcsc::Readers) -> bool {
    readers
        .wait(&[], std::time::Duration::ZERO)
        .is_ok_and(|l| l.iter().any(|r| r.contactless))
}
