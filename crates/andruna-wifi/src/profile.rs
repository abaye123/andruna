//! The profile a network is joined with (Windows' WLAN_profile schema). It
//! is given to `WlanConnect` as a temporary profile: Windows uses it for
//! that connection and does not store it.

use crate::Passphrase;

/// The start of the name of every profile of Andruna. Only names that start
/// so and end in 32 hex digits are ever deleted.
const PREFIX: &str = "Andruna temporary network ";

/// How a network is joined.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Open,
    /// Enhanced open.
    Owe,
    Wpa2,
    Wpa3,
}

/// Why a profile cannot be made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Invalid {
    Ssid,
    Passphrase,
}

/// A new name that no other profile has.
pub fn new_name() -> std::io::Result<String> {
    use windows::Win32::Security::Cryptography::{
        BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
    };
    let mut b = [0u8; 16];
    // SAFETY: `b` is writable for its length; no algorithm handle is needed
    // with the system's generator.
    unsafe { BCryptGenRandom(None, &mut b, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }
        .ok()
        .map_err(std::io::Error::other)?;
    Ok(format!("{PREFIX}{}", hex(&b)))
}

/// Whether a profile of this name is Andruna's.
pub fn is_ours(name: &str) -> bool {
    name.strip_prefix(PREFIX).is_some_and(|h| {
        h.len() == 32
            && h.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

pub(crate) fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

/// `s` as XML text. Control characters, which XML cannot carry, are refused
/// before ([`check`]).
fn escape(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
}

/// Whether `key` is a key of 64 hex digits instead of a password.
fn is_raw_key(key: &str) -> bool {
    key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Whether Windows can join a network with these.
pub fn check(ssid: &[u8], kind: Kind, key: &Passphrase) -> Result<(), Invalid> {
    if ssid.is_empty() || ssid.len() > 32 {
        return Err(Invalid::Ssid);
    }
    let key = key.expose();
    let text = (8..=63).contains(&key.len()) && key.bytes().all(|b| (0x20..0x7f).contains(&b));
    let ok = match kind {
        Kind::Open | Kind::Owe => key.is_empty(),
        Kind::Wpa2 => text || is_raw_key(key),
        Kind::Wpa3 => text,
    };
    if ok { Ok(()) } else { Err(Invalid::Passphrase) }
}

/// The profile `name` for `ssid`. The caller clears the text after use.
pub fn xml(
    name: &str,
    ssid: &[u8],
    hidden: bool,
    kind: Kind,
    key: &Passphrase,
) -> Result<String, Invalid> {
    check(ssid, kind, key)?;
    let (auth, encryption) = match kind {
        Kind::Open => ("open", "none"),
        Kind::Owe => ("OWE", "AES"),
        Kind::Wpa2 => ("WPA2PSK", "AES"),
        Kind::Wpa3 => ("WPA3SAE", "AES"),
    };
    // Room for all of it: a text that grows leaves copies of the password.
    let mut x = String::with_capacity(2048);
    x.push_str("<?xml version=\"1.0\"?>");
    x.push_str("<WLANProfile xmlns=\"http://www.microsoft.com/networking/WLAN/profile/v1\"><name>");
    escape(name, &mut x);
    x.push_str("</name><SSIDConfig><SSID><hex>");
    x.push_str(&hex(ssid).to_uppercase());
    x.push_str("</hex></SSID><nonBroadcast>");
    x.push_str(if hidden { "true" } else { "false" });
    x.push_str("</nonBroadcast></SSIDConfig><connectionType>ESS</connectionType>");
    x.push_str("<connectionMode>manual</connectionMode><MSM><security><authEncryption>");
    x.push_str("<authentication>");
    x.push_str(auth);
    x.push_str("</authentication><encryption>");
    x.push_str(encryption);
    x.push_str("</encryption><useOneX>false</useOneX></authEncryption>");
    if !key.expose().is_empty() {
        x.push_str("<sharedKey><keyType>");
        x.push_str(if is_raw_key(key.expose()) {
            "networkKey"
        } else {
            "passPhrase"
        });
        x.push_str("</keyType><protected>false</protected><keyMaterial>");
        escape(key.expose(), &mut x);
        x.push_str("</keyMaterial></sharedKey>");
    }
    x.push_str("</security></MSM></WLANProfile>");
    Ok(x)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        let (a, b) = (new_name().unwrap(), new_name().unwrap());
        assert_ne!(a, b);
        assert!(is_ours(&a) && is_ours(&b));
        for n in [
            "Home",
            "Andruna temporary network ",
            "Andruna temporary network 0123",
            "Andruna temporary network 0123456789abcdef0123456789abcdeg",
            "x Andruna temporary network 0123456789abcdef0123456789abcdef",
        ] {
            assert!(!is_ours(n), "{n}");
        }
    }

    #[test]
    fn profiles() {
        let none = Passphrase::default();
        let x = xml("n", b"Lamp-1", false, Kind::Open, &none).unwrap();
        assert!(x.contains("<hex>4C616D702D31</hex>"));
        assert!(x.contains("<authentication>open</authentication><encryption>none"));
        assert!(!x.contains("sharedKey"));
        assert!(x.contains("<connectionMode>manual</connectionMode>"));
        // Nothing an app gives becomes markup.
        let key = Passphrase::new("a</keyMaterial>&'\"");
        let x = xml("n", b"</hex>", true, Kind::Wpa2, &key).unwrap();
        assert!(x.contains("<hex>3C2F6865783E</hex>"));
        assert!(x.contains("<keyMaterial>a&lt;/keyMaterial&gt;&amp;&apos;&quot;</keyMaterial>"));
        assert!(x.contains("<nonBroadcast>true</nonBroadcast>"));
        assert!(x.capacity() == 2048, "it did not grow");
        let raw = Passphrase::new("0123456789abcdef".repeat(4));
        let x = xml("n", b"a", false, Kind::Wpa2, &raw).unwrap();
        assert!(x.contains("<keyType>networkKey</keyType>"));
        let x = xml("n", b"a", false, Kind::Wpa3, &Passphrase::new("12345678")).unwrap();
        assert!(x.contains("WPA3SAE") && x.contains("passPhrase"));
    }

    #[test]
    fn what_windows_cannot_join_is_refused() {
        let key = |s: &str| Passphrase::new(s);
        assert_eq!(check(b"", Kind::Open, &key("")), Err(Invalid::Ssid));
        assert_eq!(check(&[1; 33], Kind::Open, &key("")), Err(Invalid::Ssid));
        assert_eq!(check(&[0xff; 32], Kind::Open, &key("")), Ok(()));
        let bad = Err(Invalid::Passphrase);
        assert_eq!(check(b"a", Kind::Open, &key("12345678")), bad);
        for k in ["", "1234567", "1234567\n", "\u{5d0}2345678"] {
            assert_eq!(check(b"a", Kind::Wpa2, &key(k)), bad, "{k:?}");
        }
        assert_eq!(check(b"a", Kind::Wpa2, &key(&"z".repeat(64))), bad);
        assert_eq!(check(b"a", Kind::Wpa3, &key(&"a".repeat(64))), bad);
        assert_eq!(format!("{:?}", key("secret-1")), "Passphrase(<redacted>)");
    }
}
