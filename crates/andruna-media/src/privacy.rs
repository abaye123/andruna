//! Windows' microphone privacy setting, read before sysd opens a capture
//! for an app (ADR 0176).
//!
//! Windows keeps the user's choices in the capability access manager's
//! consent store: `...\CapabilityAccessManager\ConsentStore\microphone`,
//! value `Value` (`Allow` or `Deny`), under `HKEY_LOCAL_MACHINE` for
//! "Microphone access" of the whole device and under `HKEY_CURRENT_USER`
//! for the user's own switch; the subkey `NonPackaged` holds "Let desktop
//! apps access your microphone", which governs sysd (a desktop program).
//! A capture Windows refuses would otherwise depend on how the audio
//! engine reports it (an `E_ACCESSDENIED` from the stream's activation, or
//! silent packets on some versions); reading the setting first gives the
//! app Android's error whenever the user turned the microphone off, never
//! silence that pretends to be audio.

/// The consent store key of the microphone, under both roots.
pub const CONSENT_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone";

/// What Windows' setting allows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Consent {
    /// Not turned off (or the store has no entry: the audio engine decides).
    Allowed,
    /// "Microphone access" is off for the whole device.
    DeniedForDevice,
    /// "Microphone access" is off for this user.
    DeniedForUser,
    /// "Let desktop apps access your microphone" is off.
    DeniedForDesktopApps,
}

impl Consent {
    pub fn allowed(self) -> bool {
        self == Consent::Allowed
    }

    /// A short name for logs.
    pub fn name(self) -> &'static str {
        match self {
            Consent::Allowed => "allowed",
            Consent::DeniedForDevice => "device_off",
            Consent::DeniedForUser => "user_off",
            Consent::DeniedForDesktopApps => "desktop_apps_off",
        }
    }
}

fn denies(v: Option<&str>) -> bool {
    v.is_some_and(|s| s.trim().eq_ignore_ascii_case("deny"))
}

/// The decision from the three values (`None`: not present): the device
/// switch first, then the user's, then the one for desktop apps.
pub fn decide(device: Option<&str>, user: Option<&str>, desktop_apps: Option<&str>) -> Consent {
    if denies(device) {
        Consent::DeniedForDevice
    } else if denies(user) {
        Consent::DeniedForUser
    } else if denies(desktop_apps) {
        Consent::DeniedForDesktopApps
    } else {
        Consent::Allowed
    }
}

/// What Windows' microphone setting allows sysd now.
pub fn microphone() -> Consent {
    consent(CONSENT_KEY)
}

/// What Windows' contacts setting allows sysd now (ADR 0231). Windows
/// offers no switch of its own for desktop apps there.
pub fn contacts() -> Consent {
    consent(
        r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\contacts",
    )
}

fn consent(key: &str) -> Consent {
    let desktop = format!(r"{key}\NonPackaged");
    decide(
        sys::read_string(sys::Root::LocalMachine, key, "Value").as_deref(),
        sys::read_string(sys::Root::CurrentUser, key, "Value").as_deref(),
        sys::read_string(sys::Root::CurrentUser, &desktop, "Value").as_deref(),
    )
}

/// The registry read, the only unsafe code of this module.
mod sys {
    use std::ffi::c_void;

    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW,
    };
    use windows::core::HSTRING;

    #[derive(Clone, Copy)]
    pub enum Root {
        LocalMachine,
        CurrentUser,
    }

    /// A `REG_SZ` value, or `None` when the key or value is missing.
    pub fn read_string(root: Root, key: &str, value: &str) -> Option<String> {
        let root: HKEY = match root {
            Root::LocalMachine => HKEY_LOCAL_MACHINE,
            Root::CurrentUser => HKEY_CURRENT_USER,
        };
        let key = HSTRING::from(key);
        let name = HSTRING::from(value);
        // Consent values are short words; 256 UTF-16 units is plenty.
        let mut buf = [0u16; 256];
        let mut size = (buf.len() * 2) as u32;
        // SAFETY: `buf` holds `size` bytes for the value; the key and value
        // names outlive the call; a predefined root key needs no closing.
        let r = unsafe {
            RegGetValueW(
                root,
                &key,
                &name,
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr() as *mut c_void),
                Some(&mut size),
            )
        };
        if r != ERROR_SUCCESS {
            return None;
        }
        let units = (size as usize / 2).min(buf.len());
        let s = &buf[..units];
        let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
        Some(String::from_utf16_lossy(&s[..end]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_stored_or_allowed_is_allowed() {
        assert_eq!(decide(None, None, None), Consent::Allowed);
        assert_eq!(
            decide(Some("Allow"), Some("Allow"), Some("Allow")),
            Consent::Allowed
        );
        // "Prompt" is not a refusal: the audio engine decides.
        assert_eq!(decide(Some("Prompt"), None, None), Consent::Allowed);
    }

    #[test]
    fn each_switch_denies_and_the_widest_is_named() {
        assert_eq!(
            decide(Some("Deny"), Some("Deny"), Some("Deny")),
            Consent::DeniedForDevice
        );
        assert_eq!(
            decide(Some("Allow"), Some("deny"), None),
            Consent::DeniedForUser
        );
        assert_eq!(
            decide(None, Some("Allow"), Some(" Deny ")),
            Consent::DeniedForDesktopApps
        );
        assert!(!Consent::DeniedForDesktopApps.allowed());
        assert_eq!(Consent::DeniedForUser.name(), "user_off");
    }

    #[test]
    fn this_machine_answers_without_failing() {
        // Whatever this machine's setting is, reading it works and gives
        // one of the decisions (a missing key reads as no entry).
        let c = microphone();
        println!("microphone consent here: {}", c.name());
        let missing = r"Software\Andruna\NoSuchKey\ForTests";
        assert!(sys::read_string(sys::Root::CurrentUser, missing, "Value").is_none());
    }
}
