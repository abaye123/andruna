//! What PC/SC says about a contactless card: its ATR, which the reader
//! makes up (PC/SC part 3, 3.1.3.2.3), and a type A card's ATS.

/// The card's type of ISO 14443, as far as PC/SC says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Unknown = 0,
    A = 1,
    B = 2,
}

/// A contactless card as the app's `Tag` describes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Description {
    pub kind: Kind,
    /// The card speaks ISO 14443-4 (`IsoDep`).
    pub iso_dep: bool,
    /// Type A: the historical bytes of the ATS.
    pub historical: Vec<u8>,
    /// Type B: the application data of the ATQB (4 bytes).
    pub app_data: Vec<u8>,
    /// Type B: the protocol information of the ATQB (3 bytes).
    pub prot_info: Vec<u8>,
}

/// The historical bytes of a contactless card's ATR
/// (`3B 8n 80 01 <n bytes> <check byte>`).
fn historical(atr: &[u8]) -> Option<&[u8]> {
    if atr.len() < 5 || atr[0] != 0x3b || atr[1] & 0xf0 != 0x80 || atr[2..4] != [0x80, 0x01] {
        return None;
    }
    let n = usize::from(atr[1] & 0x0f);
    let check = atr[1..].iter().fold(0, |a, b| a ^ b);
    (atr.len() == 5 + n && check == 0).then(|| &atr[4..4 + n])
}

/// Whether `atr` is a contactless card's.
pub fn is_contactless(atr: &[u8]) -> bool {
    historical(atr).is_some()
}

/// The registered application provider of PC/SC, before a storage card's
/// standard.
const STORAGE: [u8; 8] = [0x80, 0x4f, 0x0c, 0xa0, 0x00, 0x00, 0x03, 0x06];

/// The historical bytes of an ATS (`TL T0 [TA] [TB] [TC] historical`).
fn ats_historical(ats: &[u8]) -> Option<&[u8]> {
    let (&tl, rest) = ats.split_first()?;
    if usize::from(tl) != ats.len() {
        return None;
    }
    let Some((&t0, rest)) = rest.split_first() else {
        return Some(&[]);
    };
    let interface = (t0 & 0x70).count_ones() as usize;
    rest.get(interface..)
}

/// The card whose ATR is `atr`; `ats` is what the reader answered to "get
/// ATS" (`FF CA 01 00 00`), which only type A cards have. None for a card
/// that is not contactless.
pub fn describe(atr: &[u8], ats: Option<&[u8]>) -> Option<Description> {
    let hist = historical(atr)?;
    let mut d = Description {
        kind: Kind::Unknown,
        iso_dep: true,
        historical: Vec::new(),
        app_data: Vec::new(),
        prot_info: Vec::new(),
    };
    if let Some(rest) = hist.strip_prefix(&STORAGE) {
        d.iso_dep = false;
        d.kind = match rest.first() {
            Some(1..=3) => Kind::A,
            Some(5..=7) => Kind::B,
            _ => Kind::Unknown,
        };
        return Some(d);
    }
    if let Some(h) = ats.and_then(ats_historical) {
        d.kind = Kind::A;
        d.historical = h.to_vec();
    } else if hist.len() == 8 {
        // Type B: application data, protocol information and MBLI.
        d.kind = Kind::B;
        d.app_data = hist[..4].to_vec();
        d.prot_info = hist[4..7].to_vec();
    } else {
        // A reader without "get ATS": the ATR repeats the ATS's bytes.
        d.kind = Kind::A;
        d.historical = hist.to_vec();
    }
    Some(d)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_check(mut b: Vec<u8>) -> Vec<u8> {
        b.push(b[1..].iter().fold(0, |a, b| a ^ b));
        b
    }

    #[test]
    fn type_a_with_and_without_an_ats() {
        // The example of a reader manual: ATS 06 75 77 81 02 80.
        let atr = with_check(vec![0x3b, 0x81, 0x80, 0x01, 0x80]);
        let d = describe(&atr, Some(&[0x06, 0x75, 0x77, 0x81, 0x02, 0x80])).unwrap();
        assert_eq!((d.kind, d.iso_dep), (Kind::A, true));
        assert_eq!(d.historical, [0x80]);
        let d = describe(&atr, None).unwrap();
        assert_eq!((d.kind, d.historical), (Kind::A, vec![0x80]));
        // An ATS of its length byte only.
        let none = with_check(vec![0x3b, 0x80, 0x80, 0x01]);
        let d = describe(&none, Some(&[1])).unwrap();
        assert_eq!((d.kind, d.historical), (Kind::A, vec![]));
    }

    #[test]
    fn type_b() {
        let atr = with_check(vec![
            0x3b, 0x88, 0x80, 0x01, 1, 2, 3, 4, 0x77, 0x81, 0x81, 0x00,
        ]);
        let d = describe(&atr, None).unwrap();
        assert_eq!((d.kind, d.iso_dep), (Kind::B, true));
        assert_eq!(d.app_data, [1, 2, 3, 4]);
        assert_eq!(d.prot_info, [0x77, 0x81, 0x81]);
        assert!(d.historical.is_empty());
    }

    #[test]
    fn storage_cards() {
        let atr = with_check(vec![
            0x3b, 0x8f, 0x80, 0x01, 0x80, 0x4f, 0x0c, 0xa0, 0, 0, 3, 6, 3, 0, 1, 0, 0, 0, 0,
        ]);
        let d = describe(&atr, None).unwrap();
        assert_eq!((d.kind, d.iso_dep), (Kind::A, false));
    }

    #[test]
    fn contact_cards_are_not_contactless() {
        // A contact card's ATR, a bad check byte, a cut one.
        assert!(!is_contactless(&[0x3b, 0x65, 0, 0, 1, 2, 3, 4, 5]));
        assert!(!is_contactless(&[0x3b, 0x81, 0x80, 0x01, 0x80, 0x00]));
        assert!(!is_contactless(&[0x3b, 0x88, 0x80, 0x01]));
        assert!(!is_contactless(&[]));
    }
}
