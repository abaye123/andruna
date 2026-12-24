//! Information elements of 802.11 beacons and probe responses. Any device
//! in range can send them, so every length is checked and nothing here
//! panics or allocates by a number that was received.

/// The most bytes of elements that are read or passed on for one access
/// point. A beacon's body is at most 2304 bytes.
pub const MAX_IES: usize = 2304;

const ID_RSN: u8 = 48;
const ID_VENDOR: u8 = 221;
const ID_EXTENSION: u8 = 255;

/// The elements of `data` as (id, body). Ends at the first one that does
/// not fit.
pub fn elements(data: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    let mut rest = &data[..data.len().min(MAX_IES)];
    std::iter::from_fn(move || {
        let (&[id, len], tail) = rest.split_first_chunk::<2>()?;
        let (body, next) = tail.split_at_checked(usize::from(len))?;
        rest = next;
        Some((id, body))
    })
}

/// What a network asks of who joins it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Security {
    pub wep: bool,
    /// WPA or WPA2 with a password.
    pub psk: bool,
    /// Only the first WPA (no RSN element).
    pub wpa1_only: bool,
    /// WPA3 with a password.
    pub sae: bool,
    /// Enhanced open: encrypted, without a password.
    pub owe: bool,
    /// An open network that announces an enhanced open twin.
    pub owe_transition: bool,
    /// Accounts (802.1X), of any kind.
    pub enterprise: bool,
}

impl Security {
    /// No password, account or encryption.
    pub fn is_open(&self) -> bool {
        !(self.wep || self.psk || self.sae || self.owe || self.enterprise)
    }
}

/// One RSN or WPA element.
#[derive(Default)]
struct Suites {
    pairwise: Vec<&'static str>,
    akms: Vec<u8>,
    capabilities: u16,
}

/// Reads `count` suites of 4 bytes with `oui`; `None` when they do not fit.
fn suites<'a>(b: &'a [u8], oui: &[u8; 3]) -> Option<(Vec<u8>, &'a [u8])> {
    let (n, rest) = b.split_first_chunk::<2>()?;
    let n = usize::from(u16::from_le_bytes(*n));
    let (list, rest) = rest.split_at_checked(n.checked_mul(4)?)?;
    let v = list
        .chunks_exact(4)
        .filter(|s| s[..3] == oui[..])
        .map(|s| s[3])
        .collect();
    Some((v, rest))
}

fn cipher(t: u8) -> Option<&'static str> {
    Some(match t {
        2 => "TKIP",
        4 => "CCMP",
        8 => "GCMP-128",
        9 => "GCMP-256",
        _ => return None,
    })
}

/// The suites after the group cipher. What is missing at the end has the
/// standard's default; what does not fit makes the element unusable.
fn read_suites(b: &[u8], oui: &[u8; 3], default: &'static str) -> Option<Suites> {
    let mut s = Suites::default();
    // Version (2 bytes) and group cipher (4).
    let (version, rest) = b.split_first_chunk::<2>()?;
    if u16::from_le_bytes(*version) != 1 {
        return None;
    }
    let defaults = |s: &mut Suites| {
        if s.pairwise.is_empty() {
            s.pairwise.push(default);
        }
        if s.akms.is_empty() {
            s.akms.push(1);
        }
    };
    let Some((_, rest)) = rest.split_at_checked(4) else {
        defaults(&mut s);
        return Some(s);
    };
    if rest.is_empty() {
        defaults(&mut s);
        return Some(s);
    }
    let (pairwise, rest) = suites(rest, oui)?;
    for c in pairwise.into_iter().filter_map(cipher) {
        if !s.pairwise.contains(&c) {
            s.pairwise.push(c);
        }
    }
    if rest.is_empty() {
        defaults(&mut s);
        return Some(s);
    }
    let (akms, rest) = suites(rest, oui)?;
    for a in akms {
        if !s.akms.contains(&a) {
            s.akms.push(a);
        }
    }
    if let Some((c, _)) = rest.split_first_chunk::<2>() {
        s.capabilities = u16::from_le_bytes(*c);
    }
    Some(s)
}

/// Android's name of an RSN key management suite.
fn akm(t: u8) -> Option<&'static str> {
    Some(match t {
        1 => "EAP/SHA1",
        2 => "PSK",
        3 => "FT/EAP",
        4 => "FT/PSK",
        5 => "EAP/SHA256",
        6 => "PSK-SHA256",
        8 => "SAE",
        9 => "FT/SAE",
        11 => "EAP_SUITE_B",
        12 => "EAP_SUITE_B_192",
        18 => "OWE",
        24 => "SAE_EXT_KEY",
        25 => "FT/SAE_EXT_KEY",
        _ => return None,
    })
}

/// A network's security and Android's `ScanResult.capabilities`.
/// `privacy` is the privacy bit of the beacon's capability field.
pub fn describe(ies: &[u8], privacy: bool) -> (Security, String) {
    let mut s = Security::default();
    let mut text = String::new();
    let (mut rsn, mut wpa, mut wps) = (None, None, false);
    for (id, body) in elements(ies) {
        match id {
            ID_RSN if rsn.is_none() => {
                rsn = read_suites(body, &[0x00, 0x0f, 0xac], "CCMP");
            }
            ID_VENDOR => match body.split_first_chunk::<4>() {
                Some(([0x00, 0x50, 0xf2, 1], rest)) if wpa.is_none() => {
                    wpa = read_suites(rest, &[0x00, 0x50, 0xf2], "TKIP");
                }
                Some(([0x00, 0x50, 0xf2, 4], _)) => wps = true,
                // Wi-Fi Alliance, OWE transition.
                Some(([0x50, 0x6f, 0x9a, 0x1c], _)) => s.owe_transition = true,
                _ => {}
            },
            ID_EXTENSION => {}
            _ => {}
        }
    }
    let mut add = |name: &str, akms: &[&str], ciphers: &[&str]| {
        if !akms.is_empty() {
            text.push_str(&format!(
                "[{name}-{}-{}]",
                akms.join("+"),
                ciphers.join("+")
            ));
        }
    };
    if let Some(w) = &wpa {
        // The first WPA has two suites, numbered as RSN's.
        let names: Vec<&str> = w
            .akms
            .iter()
            .filter_map(|a| match a {
                1 => Some("EAP"),
                2 => Some("PSK"),
                _ => None,
            })
            .collect();
        s.enterprise |= w.akms.contains(&1);
        s.psk |= w.akms.contains(&2);
        s.wpa1_only = s.psk && rsn.is_none();
        add("WPA", &names, &w.pairwise);
    }
    if let Some(r) = &rsn {
        let names: Vec<&str> = r.akms.iter().copied().filter_map(akm).collect();
        // Android repeats an RSN network that WPA2 devices can join under
        // the name apps have always looked for.
        let old: Vec<&str> = r
            .akms
            .iter()
            .copied()
            .filter(|a| matches!(a, 1..=6))
            .filter_map(akm)
            .collect();
        add("WPA2", &old, &r.pairwise);
        add("RSN", &names, &r.pairwise);
        for a in &r.akms {
            match a {
                2 | 4 | 6 => s.psk = true,
                8 | 9 | 24 | 25 => s.sae = true,
                18 => s.owe = true,
                1 | 3 | 5 | 11 | 12 => s.enterprise = true,
                _ => {}
            }
        }
    }
    if rsn.is_none() && wpa.is_none() && privacy {
        s.wep = true;
        text.push_str("[WEP]");
    }
    text.push_str("[ESS]");
    if let Some(r) = &rsn {
        if r.capabilities & 0x40 != 0 {
            text.push_str("[MFPR]");
        }
        if r.capabilities & 0x80 != 0 {
            text.push_str("[MFPC]");
        }
    }
    if s.owe_transition && s.is_open() {
        text.push_str("[RSN-OWE_TRANSITION-CCMP]");
    }
    if wps {
        text.push_str("[WPS]");
    }
    (s, text)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// An RSN element with these key management suites.
    pub(crate) fn rsn(akms: &[u8]) -> Vec<u8> {
        let mut b = vec![1, 0, 0x00, 0x0f, 0xac, 4, 1, 0, 0x00, 0x0f, 0xac, 4];
        b.extend((akms.len() as u16).to_le_bytes());
        for a in akms {
            b.extend([0x00, 0x0f, 0xac, *a]);
        }
        b.extend([0x80, 0]);
        let mut e = vec![ID_RSN, b.len() as u8];
        e.extend(b);
        e
    }

    #[test]
    fn the_kinds_of_networks() {
        let (s, t) = describe(&[], false);
        assert!(s.is_open());
        assert_eq!(t, "[ESS]");
        let (s, t) = describe(&[0, 2, b'h', b'i'], true);
        assert!(s.wep && !s.is_open());
        assert_eq!(t, "[WEP][ESS]");
        let (s, t) = describe(&rsn(&[2]), true);
        assert!(s.psk && !s.sae && !s.wpa1_only);
        assert_eq!(t, "[WPA2-PSK-CCMP][RSN-PSK-CCMP][ESS][MFPC]");
        let (s, t) = describe(&rsn(&[8]), true);
        assert!(s.sae && !s.psk);
        assert_eq!(t, "[RSN-SAE-CCMP][ESS][MFPC]");
        let (s, t) = describe(&rsn(&[2, 8]), true);
        assert!(s.sae && s.psk);
        assert_eq!(t, "[WPA2-PSK-CCMP][RSN-PSK+SAE-CCMP][ESS][MFPC]");
        let (s, _) = describe(&rsn(&[18]), true);
        assert!(s.owe && !s.is_open());
        let (s, t) = describe(&rsn(&[1]), true);
        assert!(s.enterprise && !s.psk);
        assert_eq!(t, "[WPA2-EAP/SHA1-CCMP][RSN-EAP/SHA1-CCMP][ESS][MFPC]");
        // The first WPA, with TKIP, and WPS beside it.
        let wpa = [
            221, 22, 0, 0x50, 0xf2, 1, 1, 0, 0, 0x50, 0xf2, 2, 1, 0, 0, 0x50, 0xf2, 2, 1, 0, 0,
            0x50, 0xf2, 2, 221, 4, 0, 0x50, 0xf2, 4,
        ];
        let (s, t) = describe(&wpa, true);
        assert!(s.psk && s.wpa1_only);
        assert_eq!(t, "[WPA-PSK-TKIP][ESS][WPS]");
    }

    #[test]
    fn what_does_not_fit_is_left_out() {
        // A length past the end, a lone byte.
        assert_eq!(elements(&[48, 20, 1]).count(), 0);
        assert_eq!(elements(&[7]).count(), 0);
        // Suite counts past the element.
        for count in [2u16, 0x4000, 0xffff] {
            let mut b = vec![48, 14, 1, 0, 0, 0x0f, 0xac, 4];
            b.extend(count.to_le_bytes());
            b.extend([0, 0x0f, 0xac, 4, 0, 0]);
            let (s, t) = describe(&b, true);
            // Its security cannot be told: never "open".
            assert!(!s.is_open(), "{t}");
        }
        assert_eq!(elements(&vec![0; MAX_IES * 4]).count(), MAX_IES / 2);
    }

    /// Bytes at random, whole and cut, and real elements with bytes changed:
    /// nothing panics, and the text stays short.
    #[test]
    fn any_bytes() {
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let base: Vec<u8> = [rsn(&[2, 8, 18]), rsn(&[1]), vec![221, 4, 0, 0x50, 0xf2, 1]].concat();
        for round in 0..200_000 {
            let mut b = if round % 2 == 0 {
                (0..next() % 80).map(|_| next() as u8).collect()
            } else {
                base.clone()
            };
            for _ in 0..next() % 4 {
                if !b.is_empty() {
                    let i = next() as usize % b.len();
                    b[i] = next() as u8;
                }
            }
            b.truncate(next() as usize % (b.len() + 1));
            let (_, t) = describe(&b, next() & 1 == 0);
            assert!(t.len() < 1024);
        }
    }
}
