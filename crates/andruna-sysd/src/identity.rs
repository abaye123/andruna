//! The device identity Andruna presents (docs/spec/06-compatibility-policy.md,
//! "Device identity"): the PC's real manufacturer and model, and Andruna's
//! own brand, product, device and fingerprint. Never another device's
//! profile.
//!
//! Every framework process gets these as system properties, so
//! `android.os.Build` reports them to apps, and microG puts them into its
//! device check-in ([`crate::checkin`]).

/// Andruna's brand, product, device and hardware name, as
/// `andruna-lx`'s property defaults have them.
pub const ANDRUNA: &str = "andruna";

/// `ro.build.version.release` and `ro.build.version.sdk` (andruna-lx's
/// defaults).
pub const RELEASE: &str = "17";
pub const SDK: u32 = 37;

/// `ro.build.id`: Andruna's own build line.
pub const BUILD_ID: &str = "ANDRUNA";

/// What a value from the firmware that names nothing reads as.
const UNKNOWN: &str = "unknown";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceIdentity {
    /// The PC's manufacturer (`Build.MANUFACTURER`).
    pub manufacturer: String,
    /// The PC's model (`Build.MODEL`).
    pub model: String,
    pub brand: String,
    pub product: String,
    pub device: String,
    pub hardware: String,
    pub build_id: String,
    /// `ro.build.version.incremental`: Andruna's version.
    pub incremental: String,
    pub release: String,
    pub sdk: u32,
    /// `brand/product/device:release/id/incremental:user/release-keys`.
    pub fingerprint: String,
    /// `ro.bootloader`: what starts Andruna's system, sysd, at this
    /// version (`andruna-<incremental>`).
    pub bootloader: String,
    /// `ro.build.date.utc`: when this build was made (seconds since 1970,
    /// the time sysd's executable was written).
    pub build_time: u64,
}

/// The time the running executable was written, else now.
fn build_time() -> u64 {
    let t = std::env::current_exe()
        .and_then(std::fs::metadata)
        .and_then(|m| m.modified())
        .unwrap_or_else(|_| std::time::SystemTime::now());
    t.duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl DeviceIdentity {
    /// Andruna's identity on a PC made by `manufacturer`, model `model`
    /// (as the firmware names them; placeholders read as `unknown`).
    pub fn new(manufacturer: &str, model: &str) -> Self {
        let incremental = env!("CARGO_PKG_VERSION").replace(['-', '+'], ".");
        let fingerprint = format!(
            "{ANDRUNA}/{ANDRUNA}/{ANDRUNA}:{RELEASE}/{BUILD_ID}/{incremental}:user/release-keys"
        );
        Self {
            manufacturer: clean(manufacturer),
            model: clean(model),
            brand: ANDRUNA.into(),
            product: ANDRUNA.into(),
            device: ANDRUNA.into(),
            hardware: ANDRUNA.into(),
            build_id: BUILD_ID.into(),
            bootloader: format!("{ANDRUNA}-{incremental}"),
            build_time: build_time(),
            incremental,
            release: RELEASE.into(),
            sdk: SDK,
            fingerprint,
        }
    }

    /// This PC's identity: manufacturer and model from the firmware's
    /// system information (SMBIOS, as Windows keeps it).
    pub fn of_this_pc() -> Self {
        let (m, p) = sys::firmware();
        Self::new(&m, &p)
    }

    /// This PC's identity, read once.
    pub fn current() -> &'static Self {
        static ID: std::sync::OnceLock<DeviceIdentity> = std::sync::OnceLock::new();
        ID.get_or_init(Self::of_this_pc)
    }

    /// The system properties `android.os.Build` reads (`key=value`).
    pub fn properties(&self) -> Vec<String> {
        let date = self.build_time.to_string();
        [
            ("ro.bootloader", self.bootloader.as_str()),
            ("ro.build.date.utc", &date),
            ("ro.product.manufacturer", self.manufacturer.as_str()),
            ("ro.product.model", &self.model),
            ("ro.product.brand", &self.brand),
            ("ro.product.name", &self.product),
            ("ro.product.device", &self.device),
            ("ro.hardware", &self.hardware),
            ("ro.build.id", &self.build_id),
            ("ro.build.display.id", &self.build_id),
            ("ro.build.version.incremental", &self.incremental),
            ("ro.build.fingerprint", &self.fingerprint),
        ]
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect()
    }
}

/// A firmware string as Android shows it: trimmed, printable ASCII, and
/// `unknown` for an empty value or an OEM placeholder.
fn clean(s: &str) -> String {
    let s: String = s
        .trim()
        .chars()
        .filter(|c| c.is_ascii_graphic() || *c == ' ')
        .collect();
    let lower = s.to_ascii_lowercase();
    let placeholder = lower.is_empty()
        || lower.contains("to be filled")
        || lower == "system manufacturer"
        || lower == "system product name"
        || lower == "default string"
        || lower == "o.e.m.";
    if placeholder { UNKNOWN.into() } else { s }
}

#[cfg(windows)]
mod sys {
    use std::ffi::c_void;

    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::HSTRING;

    const BIOS: &str = r"HARDWARE\DESCRIPTION\System\BIOS";

    fn value(name: &str) -> String {
        let key = HSTRING::from(BIOS);
        let name = HSTRING::from(name);
        let mut buf = [0u16; 256];
        let mut size = std::mem::size_of_val(&buf) as u32;
        // SAFETY: a string value into `buf`, `size` its size in bytes; the
        // strings outlive the call.
        let r = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                &key,
                &name,
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr() as *mut c_void),
                Some(&mut size),
            )
        };
        if r != ERROR_SUCCESS {
            return String::new();
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..len])
    }

    /// `SystemManufacturer` and `SystemProductName` (SMBIOS type 1).
    pub fn firmware() -> (String, String) {
        (value("SystemManufacturer"), value("SystemProductName"))
    }
}

#[cfg(not(windows))]
mod sys {
    pub fn firmware() -> (String, String) {
        (String::new(), String::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn andruna_names_itself_and_the_pc_names_the_hardware() {
        let id = DeviceIdentity::new("  Contoso Ltd. ", "Surface Thing 7");
        assert_eq!(id.manufacturer, "Contoso Ltd.");
        assert_eq!(id.model, "Surface Thing 7");
        assert_eq!(id.brand, "andruna");
        assert_eq!(id.product, "andruna");
        assert_eq!(id.device, "andruna");
        assert!(
            id.fingerprint
                .starts_with("andruna/andruna/andruna:17/ANDRUNA/"),
            "{}",
            id.fingerprint
        );
        assert!(id.fingerprint.ends_with(":user/release-keys"));
        let props = id.properties();
        assert!(props.contains(&"ro.product.manufacturer=Contoso Ltd.".to_string()));
        assert!(props.contains(&"ro.product.model=Surface Thing 7".to_string()));
        assert!(props.contains(&format!("ro.build.fingerprint={}", id.fingerprint)));
    }

    #[test]
    fn firmware_placeholders_read_as_unknown() {
        for p in [
            "",
            "To Be Filled By O.E.M.",
            "System manufacturer",
            "Default string",
        ] {
            assert_eq!(clean(p), "unknown", "{p:?}");
        }
        assert_eq!(clean("Lenovo\u{0}"), "Lenovo");
    }

    #[test]
    fn this_pc_has_an_identity() {
        let id = DeviceIdentity::of_this_pc();
        assert!(!id.manufacturer.is_empty() && !id.model.is_empty());
        assert_eq!(id.brand, ANDRUNA);
    }
}
