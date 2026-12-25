//! Files made here byte by byte, which say where they were made.

use std::io::Cursor;

use super::*;

/// What stands for a place: no reader may see it.
const PLACE: &[u8] = b"31.7767N";

/// `b` as an app without the permission reads it.
fn redacted(b: &[u8]) -> Vec<u8> {
    let mut out = b.to_vec();
    for c in find(&mut Cursor::new(b)).unwrap() {
        let part = &mut out[c.at as usize..(c.at + c.len) as usize];
        match c.fill {
            Fill::Zero => part.fill(0),
            Fill::Space => part.fill(b' '),
            Fill::Free => part.copy_from_slice(b"free"),
        }
    }
    out
}

fn has(b: &[u8], what: &[u8]) -> bool {
    b.windows(what.len()).any(|w| w == what)
}

/// A TIFF block with an orientation, a latitude of 8 bytes and its
/// reference, `N`, in the entry itself.
fn tiff(big: bool) -> Vec<u8> {
    let u16b = |v: u16| {
        if big {
            v.to_be_bytes()
        } else {
            v.to_le_bytes()
        }
    };
    let u32b = |v: u32| {
        if big {
            v.to_be_bytes()
        } else {
            v.to_le_bytes()
        }
    };
    let mut t = if big { b"MM".to_vec() } else { b"II".to_vec() };
    t.extend(u16b(42));
    t.extend(u32b(8));
    // IFD0 at 8, the GPS directory at 38, the latitude at 68.
    t.extend(u16b(2));
    t.extend([u16b(0x0112), u16b(3)].concat());
    t.extend(u32b(1));
    t.extend([u16b(6), u16b(0)].concat());
    t.extend([u16b(0x8825), u16b(4)].concat());
    t.extend([u32b(1), u32b(38)].concat());
    t.extend(u32b(0));
    t.extend(u16b(2));
    t.extend([u16b(1), u16b(2)].concat());
    t.extend(u32b(2));
    t.extend(b"N\0\0\0");
    t.extend([u16b(2), u16b(5)].concat());
    t.extend([u32b(1), u32b(68)].concat());
    t.extend(u32b(0));
    t.extend(PLACE);
    t.extend(b"after");
    t
}

fn xmp() -> Vec<u8> {
    [
        &b"<rdf:Description xmlns:exif=\"http://ns.adobe.com/exif/1.0/\" exif:GPSLatitude=\""[..],
        PLACE,
        b"\" tiff:Make = 'maker' exif:GPSLongitude = '",
        PLACE,
        b"'><exif:GPSAltitude>",
        PLACE,
        b"</exif:GPSAltitude><exif:GPSStatus/><xmp:Rating>5</xmp:Rating></rdf:Description>",
    ]
    .concat()
}

fn segment(marker: u8, data: &[u8]) -> Vec<u8> {
    let n = (data.len() as u16 + 2).to_be_bytes();
    [&[0xFF, marker][..], &n, data].concat()
}

fn jpeg(parts: &[Vec<u8>]) -> Vec<u8> {
    let mut b = vec![0xFF, 0xD8];
    parts.iter().for_each(|p| b.extend(p));
    b.extend(segment(0xC0, &[8, 0, 3, 0, 4, 1, 1, 0x11, 0]));
    b.extend([0xFF, 0xDA, 1, 2, 3, 0xFF, 0xD9]);
    b
}

fn mp4_box(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    [&(data.len() as u32 + 8).to_be_bytes()[..], kind, data].concat()
}

/// The place is gone, what `kept` names is not, nor did anything move.
fn gone(b: &[u8], kept: &[&[u8]]) -> Vec<u8> {
    assert!(has(b, PLACE));
    let r = redacted(b);
    assert_eq!(r.len(), b.len());
    assert!(!has(&r, PLACE), "{}", r.escape_ascii());
    for k in kept {
        assert!(has(&r, k), "{} in {}", k.escape_ascii(), r.escape_ascii());
    }
    r
}

#[test]
fn a_jpeg_loses_its_gps_tags_alone() {
    for big in [true, false] {
        let exif = segment(0xE1, &[b"Exif\0\0", &tiff(big)[..]].concat());
        let b = jpeg(&[segment(0xE0, b"JFIF\0"), exif.clone()]);
        let r = gone(&b, &[b"JFIF", b"after"]);
        assert!(has(&b, b"N\0\0\0") && !has(&r, b"N\0\0\0"));
        // The orientation, and all but 12 bytes.
        let found = crate::filemeta::read(&mut Cursor::new(&r));
        assert_eq!(found.orientation, 90);
        assert_eq!((found.width, found.height), (4, 3));
        let changed = b.iter().zip(&r).filter(|(a, b)| a != b).count();
        assert_eq!(changed, PLACE.len() + 1);
        // Two of them, and a segment before that makes no sense.
        let bad = segment(0xE1, b"Exif\0\0MMMM");
        gone(&jpeg(&[bad, exif.clone(), exif]), &[]);
    }
}

#[test]
fn an_xmp_packet_loses_its_gps_properties_alone() {
    let packet = segment(0xE1, &[XMP, &xmp()[..]].concat());
    let r = gone(
        &jpeg(&[packet]),
        &[
            b"maker",
            b"<xmp:Rating>5<",
            b"</exif:GPSAltitude>",
            b"= '  ",
        ],
    );
    // As many quotes and ends as before.
    let count = |b: &[u8], c| b.iter().filter(|x| **x == c).count();
    assert_eq!(count(&r, b'"'), 4);
    assert_eq!(count(&r, b'>'), count(&xmp(), b'>'));
}

#[test]
fn the_other_kinds_of_pictures() {
    let chunk =
        |kind: &[u8], d: &[u8]| [&(d.len() as u32).to_be_bytes()[..], kind, d, &[0; 4]].concat();
    let png = [
        &b"\x89PNG\r\n\x1a\n"[..],
        &chunk(b"IHDR", &[0; 13]),
        &chunk(b"eXIf", &tiff(true)),
        &chunk(
            b"iTXt",
            &[b"XML:com.adobe.xmp\0\0\0\0\0", &xmp()[..]].concat(),
        ),
        &chunk(b"IEND", b""),
    ]
    .concat();
    gone(&png, &[b"IHDR", b"after", b"maker"]);

    let riff = |kind: &[u8], d: &[u8]| {
        let pad = vec![0; d.len() & 1];
        [kind, &(d.len() as u32).to_le_bytes()[..], d, &pad].concat()
    };
    for start in [&b""[..], b"Exif\0\0"] {
        let webp = [
            &b"RIFF\0\0\0\0WEBP"[..],
            &riff(b"VP8L", b"odd"),
            &riff(b"EXIF", &[start, &tiff(false)[..]].concat()),
            &riff(b"XMP ", &xmp()),
        ]
        .concat();
        gone(&webp, &[b"odd", b"after", b"maker"]);
    }
    gone(&tiff(false), &[b"after"]);
}

/// A HEIC's EXIF is an item in the file's data, its XMP one in `idat`.
#[test]
fn a_heic_loses_both() {
    let exif = [&6u32.to_be_bytes()[..], b"Exif\0\0", &tiff(true)].concat();
    let infe = |id: u16, kind: &[u8]| {
        let d = [&[2, 0, 0, 0][..], &id.to_be_bytes(), &[0, 0], kind, b"\0"].concat();
        mp4_box(b"infe", &d)
    };
    let iinf = [
        &[0, 0, 0, 0, 0, 2][..],
        &infe(1, b"Exif"),
        &infe(2, b"mime"),
    ]
    .concat();
    let file = |exif_at: u32| {
        let mut iloc = vec![1, 0, 0, 0, 0x44, 0, 0, 2];
        for (id, method, at, n) in [(1u16, 0u16, exif_at, exif.len()), (2, 1, 0, xmp().len())] {
            iloc.extend([id.to_be_bytes(), method.to_be_bytes(), [0, 0], [0, 1]].concat());
            iloc.extend([at.to_be_bytes(), (n as u32).to_be_bytes()].concat());
        }
        let meta = [
            &[0; 4][..],
            &mp4_box(b"hdlr", &[0; 20]),
            &mp4_box(b"iinf", &iinf),
            &mp4_box(b"iloc", &iloc),
            &mp4_box(b"idat", &xmp()),
        ]
        .concat();
        let head = [mp4_box(b"ftyp", b"heic\0\0\0\0"), mp4_box(b"meta", &meta)].concat();
        let at = head.len() as u32 + 8;
        ([head, mp4_box(b"mdat", &exif)].concat(), at)
    };
    let (_, at) = file(0);
    let (b, _) = file(at);
    gone(&b, &[b"after", b"maker"]);
}

#[test]
fn a_video_loses_its_location_boxes() {
    let place = [&[0, 8, 0x15, 0xC7][..], PLACE].concat();
    let udta = [
        mp4_box(b"\xA9xyz", &place),
        mp4_box(b"loci", &place),
        mp4_box(b"name", b"kept"),
    ]
    .concat();
    let uuid = [&XMP_UUID[..], &xmp()].concat();
    let b = [
        mp4_box(b"ftyp", b"isom\0\0\0\0"),
        mp4_box(b"moov", &mp4_box(b"udta", &udta)),
        mp4_box(b"uuid", &uuid),
        mp4_box(b"mdat", b"31.7767 in the video itself"),
    ]
    .concat();
    let r = gone(&b, &[b"kept", b"maker", b"free", b"in the video itself"]);
    assert!(!has(&r, b"loci"));
}

#[test]
fn a_file_without_a_location_is_given_as_it_is() {
    let plain = segment(
        0xE1,
        b"http://ns.adobe.com/xap/1.0/\0<xmp:Rating>5</xmp:Rating>",
    );
    for b in [
        &b""[..],
        b"x",
        b"no picture at all",
        &jpeg(&[plain]),
        &mp4_box(b"ftyp", b"isom\0\0\0\0"),
    ] {
        assert_eq!(find(&mut Cursor::new(b)).unwrap(), []);
    }
}

/// A file that cannot be read is not one without a location.
#[test]
fn what_cannot_be_looked_at_is_an_error() {
    struct Broken(Cursor<Vec<u8>>);
    impl Read for Broken {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            if self.0.position() > 20 {
                return Err(io::Error::other("the drive is gone"));
            }
            self.0.read(b)
        }
    }
    impl Seek for Broken {
        fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
            self.0.seek(to)
        }
    }
    let exif = segment(0xE1, &[b"Exif\0\0", &tiff(true)[..]].concat());
    let b = jpeg(&[segment(0xE0, &[0; 30]), exif]);
    assert!(find(&mut Broken(Cursor::new(b))).is_err());
    // More segments than are looked at.
    let many = jpeg(&vec![segment(0xE0, b""); MAX_READS]);
    assert!(find(&mut Cursor::new(many)).is_err());
}

/// No damage has it read outside the file, or go on for ever.
#[test]
fn damaged_files() {
    let exif = segment(0xE1, &[b"Exif\0\0", &tiff(true)[..]].concat());
    let packet = segment(0xE1, &[XMP, &xmp()[..]].concat());
    let video = mp4_box(b"moov", &mp4_box(b"udta", &mp4_box(b"loci", PLACE)));
    let files = [jpeg(&[exif, packet]), tiff(false), video];
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = |below: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % below.max(1) as u64) as usize
    };
    for _ in 0..20_000 {
        let mut b = files[next(files.len())].clone();
        for _ in 0..=next(5) {
            let at = next(b.len());
            match next(3) {
                0 => b[at] = next(256) as u8,
                1 => b[at] = [0, 0xFF, 0x7F, 0x80][next(4)],
                _ => b.truncate(at.max(1)),
            }
        }
        for c in find(&mut Cursor::new(&b)).unwrap() {
            assert!(c.at + c.len <= b.len() as u64, "{c:?} of {}", b.len());
        }
    }
}
