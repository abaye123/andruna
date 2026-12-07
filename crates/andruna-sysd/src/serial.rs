//! Andruna's device serial number (ADR 0178, "Device serial").
//!
//! A device has a serial (`ro.serialno`, what `Build.getSerial()` returns
//! to a privileged caller, and what microG's check-in sends). Andruna's
//! is its own: 16 random characters, generated once per Andruna
//! installation (per user data directory) and kept by sysd in
//! `system\device-serial.txt`. It is never the PC's firmware serial or
//! any other hardware serial, so it identifies nothing outside Andruna.

use std::io;
use std::path::{Path, PathBuf};

const FILE: &str = "device-serial.txt";
const HEADER: &str = "andruna-device-serial 1";
/// The serial's length.
pub const LEN: usize = 16;

fn path(root: &Path) -> PathBuf {
    root.join("system").join(FILE)
}

/// Whether `s` is a serial Andruna makes: [`LEN`] characters `0-9A-Z`,
/// at least one of them not `0`.
pub fn valid(s: &str) -> bool {
    s.len() == LEN
        && s.bytes()
            .all(|b| b.is_ascii_digit() || b.is_ascii_uppercase())
        && s.bytes().any(|b| b != b'0')
}

fn parse(text: &str) -> Option<String> {
    let mut lines = text.lines().map(str::trim);
    if lines.next()? != HEADER {
        return None;
    }
    let s = lines.next()?;
    valid(s).then(|| s.to_string())
}

/// A new serial from `bytes` random bytes (one character per byte).
fn from_random(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKLMNPQRSTUVWX";
    bytes
        .iter()
        .take(LEN)
        .map(|b| ALPHABET[usize::from(b & 31)] as char)
        .collect()
}

/// The serial of the installation whose data is under `root`: the stored
/// one, or a new random one, stored first. Two callers racing get the
/// same value (the first one written wins).
pub fn get_or_create(root: &Path) -> io::Result<String> {
    let p = path(root);
    if let Some(s) = std::fs::read_to_string(&p).ok().as_deref().and_then(parse) {
        return Ok(s);
    }
    let mut serial = from_random(&crate::appcontainer::random_bytes(LEN)?);
    while !valid(&serial) {
        serial = from_random(&crate::appcontainer::random_bytes(LEN)?);
    }
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = p.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&tmp, format!("{HEADER}\n{serial}\n"))?;
    // A file there that is not readable as a serial is replaced; a valid
    // one written meanwhile by another process is kept.
    if std::fs::read_to_string(&p)
        .ok()
        .as_deref()
        .and_then(parse)
        .is_none()
    {
        let _ = std::fs::remove_file(&p);
    }
    let linked = std::fs::hard_link(&tmp, &p);
    let _ = std::fs::remove_file(&tmp);
    match linked {
        Ok(()) => Ok(serial),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            let text = std::fs::read_to_string(&p)?;
            parse(&text).ok_or_else(|| io::Error::other("device serial file unreadable"))
        }
        Err(e) => Err(e),
    }
}

/// `ro.serialno` and `ro.boot.serialno` for the framework.
pub fn properties(serial: &str) -> Vec<String> {
    vec![
        format!("ro.serialno={serial}"),
        format!("ro.boot.serialno={serial}"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(tag: &str) -> PathBuf {
        let r = std::env::temp_dir().join(format!("andruna-serial-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&r);
        r
    }

    #[test]
    fn generated_once_and_kept() {
        let r = root("once");
        let a = get_or_create(&r).unwrap();
        assert!(valid(&a), "{a}");
        // A restart reads the same serial.
        assert_eq!(get_or_create(&r).unwrap(), a);
        assert_eq!(get_or_create(&r).unwrap(), a);
        // Another installation gets another one.
        let other = root("other");
        assert_ne!(get_or_create(&other).unwrap(), a);
        // An unreadable file is replaced by a valid serial.
        std::fs::write(path(&r), "unknown\n").unwrap();
        let b = get_or_create(&r).unwrap();
        assert!(valid(&b));
        assert_eq!(get_or_create(&r).unwrap(), b);
        let _ = std::fs::remove_dir_all(&r);
        let _ = std::fs::remove_dir_all(&other);
    }

    #[test]
    fn unit_tests_cannot_reach_the_users_data() {
        let err = crate::Layout::for_current_user().unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn format() {
        assert!(valid("0123456789ABCDEF"));
        for bad in [
            "unknown",
            "",
            "0000000000000000",
            "0123456789abcdef",
            "0123456789ABCDE",
            "0123456789ABCDEF0",
        ] {
            assert!(!valid(bad), "{bad:?}");
        }
        assert_eq!(from_random(&[0, 1, 31, 32, 255]), "01X0X");
        assert_eq!(
            parse("andruna-device-serial 1\nABCDEFGH12345678\n").unwrap(),
            "ABCDEFGH12345678"
        );
        assert_eq!(parse("ABCDEFGH12345678\n"), None);
    }

    #[test]
    fn not_the_firmware_serial() {
        // The serial comes from the random generator alone: the firmware's
        // serial (when Windows has one) is never it.
        let r = root("firmware");
        let s = get_or_create(&r).unwrap();
        let fw = firmware_serial();
        assert!(fw.is_empty() || !fw.eq_ignore_ascii_case(&s));
        let _ = std::fs::remove_dir_all(&r);
        assert_eq!(
            properties("ABCDEFGH12345678"),
            [
                "ro.serialno=ABCDEFGH12345678",
                "ro.boot.serialno=ABCDEFGH12345678",
            ]
        );
    }

    /// SMBIOS's system serial as Windows keeps it, only to show it is not
    /// used.
    fn firmware_serial() -> String {
        let out = std::process::Command::new("reg")
            .args([
                "query",
                r"HKLM\HARDWARE\DESCRIPTION\System\BIOS",
                "/v",
                "SystemSerialNumber",
            ])
            .output();
        out.ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .and_then(|s| {
                s.lines()
                    .find(|l| l.contains("SystemSerialNumber"))
                    .and_then(|l| l.split_whitespace().last().map(str::to_string))
            })
            .unwrap_or_default()
    }
}
