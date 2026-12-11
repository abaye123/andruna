//! Whether the PC is short of memory (ADR 0187, stage 8).
//!
//! While it is, the system server has the apps trim their memory and ends
//! the processes nobody needs, one per second. Windows' own signal
//! (`CreateMemoryResourceNotification`) comes when some 64 MB are left,
//! and the PC is slow long before that. So less than a sixteenth of the
//! physical memory available counts as low too: the threshold apps read
//! from `ActivityManager.getMemoryInfo`.

use std::sync::{Arc, Weak};
use std::time::Duration;

use crate::supervisor::Supervisor;

/// How often the available memory is looked at.
const EVERY: Duration = Duration::from_secs(5);
/// The same while it is low: each process that ends gives some back.
const EVERY_LOW: Duration = Duration::from_millis(500);

/// The PC's physical memory, in bytes, and Windows' signal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Physical {
    pub total: u64,
    pub available: u64,
    /// Windows' low memory notification is set.
    pub signal: bool,
}

/// Whether memory is low with `m`, after it was (`was`) or was not. It is
/// enough again above a twelfth, so that one ended process does not switch
/// back and forth.
pub fn is_low(m: Physical, was: bool) -> bool {
    m.signal || m.available < m.total / if was { 12 } else { 16 }
}

/// Watches the PC's memory for as long as the supervisor lives.
pub fn watch(supervisor: &Arc<Supervisor>) -> std::io::Result<()> {
    let signal = crate::sys::LowMemorySignal::new()?;
    let sup: Weak<Supervisor> = Arc::downgrade(supervisor);
    std::thread::Builder::new()
        .name("memory-watch".into())
        .spawn(move || {
            let mut low = false;
            loop {
                let set = signal.wait(if low { EVERY_LOW } else { EVERY });
                if set && low {
                    // Set for as long as memory is low: no wait above.
                    std::thread::sleep(EVERY_LOW);
                }
                let Some(sup) = sup.upgrade() else { return };
                let Some((total, available)) = crate::sys::physical_memory() else {
                    continue;
                };
                let now = is_low(
                    Physical {
                        total,
                        available,
                        signal: set,
                    },
                    low,
                );
                if now != low {
                    low = now;
                    sup.set_low_memory(low, available);
                }
            }
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn low_below_a_sixteenth_until_above_a_twelfth() {
        let m = |available, signal| Physical {
            total: 16_000,
            available,
            signal,
        };
        assert!(!is_low(m(1000, false), false));
        assert!(is_low(m(999, false), false));
        assert!(is_low(m(1200, false), true), "not enough yet");
        assert!(!is_low(m(1334, false), true));
        assert!(is_low(m(8000, true), false), "Windows says so");
    }
}
