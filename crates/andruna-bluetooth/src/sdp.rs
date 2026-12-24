//! Service records (SDP) as another device sent them: which services it
//! offers. The bytes come from the radio, so every length is checked and
//! nothing is trusted (Bluetooth Core Specification, volume 3, part B).

/// A Bluetooth UUID as a number, the first byte highest.
pub type Uuid = u128;

/// `0000xxxx-0000-1000-8000-00805f9b34fb`.
const BASE: Uuid = 0x0000_0000_0000_1000_8000_0080_5f9b_34fb;
/// The attribute with a record's service classes.
const SERVICE_CLASS_ID_LIST: u16 = 0x0001;
/// The most services one device is taken to have.
pub const MAX_UUIDS: usize = 128;

pub fn uuid32(short: u32) -> Uuid {
    BASE | Uuid::from(short) << 96
}

const UINT: u8 = 1;
const UUID: u8 = 3;
const SEQUENCE: u8 = 6;

/// The first data element of `b`: its type, its value and what follows.
fn element(b: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&head, rest) = b.split_first()?;
    let (ty, size) = (head >> 3, head & 7);
    let (len, rest) = match size {
        // Nil has no value.
        0 if ty == 0 => (0, rest),
        0..=4 => (1usize << size, rest),
        _ => {
            let (l, rest) = rest.split_at_checked(1 << (size - 5))?;
            let len = l.iter().fold(0usize, |n, b| n << 8 | usize::from(*b));
            (len, rest)
        }
    };
    let (value, rest) = rest.split_at_checked(len)?;
    Some((ty, value, rest))
}

fn uuid(value: &[u8]) -> Option<Uuid> {
    let n = value.iter().fold(0, |n: u128, b| n << 8 | Uuid::from(*b));
    match value.len() {
        2 | 4 => Some(uuid32(n as u32)),
        16 => Some(n),
        _ => None,
    }
}

/// The service classes of one record, the most specific first; empty for a
/// record without any or one that makes no sense.
pub fn service_classes(record: &[u8]) -> Vec<Uuid> {
    let mut out = Vec::new();
    let Some((SEQUENCE, mut b, _)) = element(record) else {
        return out;
    };
    while let Some((id_ty, id, rest)) = element(b) {
        let Some((ty, value, rest)) = element(rest) else {
            break;
        };
        b = rest;
        if (id_ty, id) != (UINT, &SERVICE_CLASS_ID_LIST.to_be_bytes()[..]) || ty != SEQUENCE {
            continue;
        }
        let mut list = value;
        while let Some((ty, v, rest)) = element(list) {
            list = rest;
            if ty == UUID
                && out.len() < MAX_UUIDS
                && let Some(u) = uuid(v)
            {
                out.push(u);
            }
        }
        break;
    }
    out
}

/// The services of a device: the first class of each record, each once.
pub fn services<'a>(records: impl IntoIterator<Item = &'a [u8]>) -> Vec<Uuid> {
    let mut out = Vec::new();
    for r in records {
        for u in service_classes(r) {
            if !out.contains(&u) && out.len() < MAX_UUIDS {
                out.push(u);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A serial port record: handle, classes 0x1101 and one of 128 bits,
    /// protocols.
    fn record() -> Vec<u8> {
        let mut classes = vec![0x19, 0x11, 0x01, 0x1c];
        classes.extend(0x1234_5678_0000_1000_8000_0080_5f9b_0001u128.to_be_bytes());
        let mut b = vec![0x09, 0, 0, 0x0a, 0, 1, 0, 1];
        b.extend([0x09, 0, 1, 0x35, classes.len() as u8]);
        b.extend(&classes);
        b.extend([0x09, 0, 4, 0x35, 5, 0x35, 3, 0x19, 1, 0]);
        let mut r = vec![0x36, 0, b.len() as u8];
        r.extend(b);
        r
    }

    #[test]
    fn a_record() {
        let want = [uuid32(0x1101), 0x1234_5678_0000_1000_8000_0080_5f9b_0001];
        assert_eq!(service_classes(&record()), want);
        let r = record();
        assert_eq!(services([&r[..], &[], &r[..]]), want, "each once");
        assert_eq!(services([]), []);
        assert_eq!(uuid32(0x1101), 0x0000_1101_0000_1000_8000_0080_5f9b_34fb);
    }

    #[test]
    fn what_makes_no_sense_is_nothing() {
        for b in [
            &[][..],
            &[0x35],
            &[0x35, 200, 1],
            &[0x37, 0xff, 0xff, 0xff, 0xff],
            &[0x09, 0, 1],
            // A list of classes that is a number, and a UUID of 8 bytes.
            &[0x35, 6, 0x09, 0, 1, 0x09, 1, 1],
            &[0x35, 14, 0x09, 0, 1, 0x35, 9, 0x1b, 1, 2, 3, 4, 5, 6, 7, 8],
        ] {
            assert_eq!(service_classes(b), [], "{b:?}");
        }
    }

    /// Records with any bytes changed, cut or put in: no panic, and never
    /// more than the limit.
    #[test]
    fn any_bytes() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for n in 0..200_000 {
            let mut b = record();
            if n % 3 == 0 {
                b = (0..next() % 64).map(|_| next() as u8).collect();
            }
            for _ in 0..next() % 5 {
                if b.is_empty() {
                    break;
                }
                let at = next() as usize % b.len();
                match next() % 3 {
                    0 => b[at] = next() as u8,
                    1 => b.truncate(at),
                    _ => b.insert(at, next() as u8),
                }
            }
            assert!(service_classes(&b).len() <= b.len());
        }
        // More services than a device can have.
        let lists: Vec<Vec<u8>> = (0..9u8)
            .map(|k| {
                let head = [0x35, 0xfd, 0x09, 0, 1, 0x35, 0xf6];
                let classes = (0..82).flat_map(|n| [0x19, k, n]);
                let mut r: Vec<u8> = head.into_iter().chain(classes).collect();
                r[1] = (r.len() - 2) as u8;
                r
            })
            .collect();
        assert_eq!(service_classes(&lists[0]).len(), 82);
        let n = services(lists.iter().map(Vec::as_slice)).len();
        assert_eq!(n, MAX_UUIDS);
    }
}
