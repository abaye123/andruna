//! Which Bluetooth radio system servers get (ADR 0268): the PC's, unless a
//! test says otherwise.

use std::sync::{Arc, OnceLock};

use andruna_bluetooth::classic::Classic;

static DEFAULT: OnceLock<Arc<dyn Classic>> = OnceLock::new();

/// The radio of this process's system servers that are given none
/// ([`crate::Supervisor::set_bluetooth`]), in place of the PC's. Tests call
/// it first of all, so that no system server they start reads the PC's own.
pub fn set_default(radio: Arc<dyn Classic>) {
    let _ = DEFAULT.set(radio);
}

pub(crate) fn default_radio() -> Arc<dyn Classic> {
    DEFAULT
        .get()
        .cloned()
        .unwrap_or_else(|| Arc::new(andruna_bluetooth::win::Windows))
}
