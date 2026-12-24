//! Whether Windows sets its clock and its time zone by itself (Settings >
//! Time & language > Date & time). Apps read it as
//! `Settings.Global.AUTO_TIME` and `AUTO_TIME_ZONE` (ADR 0203): an app that
//! relies on the right time asks the user to turn them on, and goes no
//! further without.
//!
//! It reaches the system server as an `auto-time` control line ([`line`]),
//! when the framework starts and after each change ([`watch`]).

/// The two switches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AutoTime {
    pub time: bool,
    pub zone: bool,
}

/// The time service's settings: `Type` says where it takes the time from,
/// `NoSync` when from nowhere.
const TIME: &str = r"SYSTEM\CurrentControlSet\Services\W32Time\Parameters";
/// The service that follows the PC's place with the time zone. The switch
/// in Settings is its start type.
const ZONE: &str = r"SYSTEM\CurrentControlSet\Services\tzautoupdate";
/// `SERVICE_DISABLED`
const DISABLED: u32 = 4;

/// The switches as they are now.
pub fn current() -> AutoTime {
    of(
        &sys::string(TIME, "Type").unwrap_or_default(),
        sys::number(ZONE, "Start"),
    )
}

/// The switches for the two values; a value that is not there is a switch
/// that is off.
fn of(time_from: &str, zone_start: Option<u32>) -> AutoTime {
    AutoTime {
        time: !time_from.is_empty() && !time_from.eq_ignore_ascii_case("NoSync"),
        zone: zone_start.is_some_and(|s| s != DISABLED),
    }
}

/// The control line that carries `a` into the system server.
pub fn line(a: AutoTime) -> String {
    format!("auto-time {} {}\n", u8::from(a.time), u8::from(a.zone))
}

/// Calls `f` with the switches after each change of them.
pub fn watch(f: impl Fn(AutoTime) + Send + 'static) {
    use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;
    let mut last = current();
    if let Err(e) = crate::regwatch::watch(
        "auto-time-watch",
        &[(HKEY_LOCAL_MACHINE, TIME), (HKEY_LOCAL_MACHINE, ZONE)],
        std::time::Duration::from_millis(500),
        move || {
            let now = current();
            if now != last {
                last = now;
                f(now);
            }
        },
    ) {
        crate::warn!("auto_time_watch_failed", error = e);
    }
}

mod sys {
    use std::ffi::c_void;

    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{
        HKEY_LOCAL_MACHINE, REG_ROUTINE_FLAGS, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW,
    };
    use windows::core::HSTRING;

    /// Reads a value of the machine's registry into `buf`; whether it is
    /// there, of a type in `flags`, and fits.
    fn read<T>(key: &str, name: &str, flags: REG_ROUTINE_FLAGS, buf: &mut [T]) -> bool {
        let (key, name) = (HSTRING::from(key), HSTRING::from(name));
        let mut size = std::mem::size_of_val(buf) as u32;
        // SAFETY: the value goes into `buf`, `size` its size in bytes; the
        // strings outlive the call.
        let r = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                &key,
                &name,
                flags,
                None,
                Some(buf.as_mut_ptr() as *mut c_void),
                Some(&mut size),
            )
        };
        r == ERROR_SUCCESS
    }

    pub fn string(key: &str, name: &str) -> Option<String> {
        let mut buf = [0u16; 64];
        read(key, name, RRF_RT_REG_SZ, &mut buf).then(|| {
            let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            String::from_utf16_lossy(&buf[..len])
        })
    }

    pub fn number(key: &str, name: &str) -> Option<u32> {
        let mut v = [0u32];
        read(key, name, RRF_RT_REG_DWORD, &mut v).then_some(v[0])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switches_of_windows_values() {
        let on = |time, zone| AutoTime { time, zone };
        // A home PC, one in a domain, and the switches turned off.
        assert_eq!(of("NTP", Some(3)), on(true, true));
        assert_eq!(of("NT5DS", Some(3)), on(true, true));
        assert_eq!(of("NoSync", Some(DISABLED)), on(false, false));
        assert_eq!(of("NTP", Some(DISABLED)), on(true, false));
        assert_eq!(of("", None), on(false, false));
    }

    #[test]
    fn the_line_has_both() {
        let a = AutoTime {
            time: true,
            zone: false,
        };
        assert_eq!(line(a), "auto-time 1 0\n");
        assert_eq!(line(AutoTime::default()), "auto-time 0 0\n");
    }

    /// The keys have not moved: every Windows 11 has both values.
    #[test]
    fn this_pc_has_the_values() {
        assert!(sys::string(TIME, "Type").is_some_and(|t| !t.is_empty()));
        assert!(sys::number(ZONE, "Start").is_some());
        assert_eq!(sys::string(TIME, "no such value"), None);
    }
}
