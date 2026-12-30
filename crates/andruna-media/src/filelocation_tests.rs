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
            let n = b.len().min(21 - self.0.position() as usize);
            self.0.read(&mut b[..n])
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
    // Nor is one that is not looked at to its end.
    let mut endless = Fragments::new(1 << 30, 8192, mp4_box(b"free", b""));
    assert!(find(&mut endless).is_err());
}

/// A file of `len` bytes that has `fragment` and then media, again and
/// again.
struct Fragments {
    len: u64,
    at: u64,
    /// With the start of the media.
    fragment: Vec<u8>,
    every: u64,
}

impl Fragments {
    fn new(len: u64, every: u64, mut fragment: Vec<u8>) -> Self {
        fragment.extend(((every - fragment.len() as u64) as u32).to_be_bytes());
        fragment.extend(b"mdat");
        Self {
            len,
            at: 0,
            fragment,
            every,
        }
    }
}

impl Read for Fragments {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let n = (b.len() as u64).min(self.len - self.at) as usize;
        let head = self.fragment.len() as u64;
        b[..n].fill(0xFF);
        let mut i = 0;
        while i < n {
            let at = (self.at + i as u64) % self.every;
            if at >= head {
                i += (self.every - at) as usize;
                continue;
            }
            b[i] = self.fragment[at as usize];
            i += 1;
        }
        self.at += n as u64;
        Ok(n)
    }
}

impl Seek for Fragments {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.at = match to {
            SeekFrom::Start(at) => at,
            SeekFrom::End(n) => self.len.strict_add_signed(n),
            SeekFrom::Current(n) => self.at.strict_add_signed(n),
        };
        Ok(self.at)
    }
}

/// Ten hours in fragments of a second, with a track of pictures and one of
/// sound.
#[test]
fn a_long_video_in_fragments() {
    let traf = [
        mp4_box(b"tfhd", &[0; 20]),
        mp4_box(b"tfdt", &[0; 12]),
        mp4_box(b"trun", &[0; 400]),
    ]
    .concat();
    let moof = [
        mp4_box(b"mfhd", &[0; 8]),
        mp4_box(b"traf", &traf),
        mp4_box(b"traf", &traf),
    ]
    .concat();
    let every = 100_000;
    let mut f = Fragments::new(36_000 * every, every, mp4_box(b"moof", &moof));
    assert_eq!(find(&mut f).unwrap(), []);
}

/// The GPS tags of a block behind `n` other directories.
fn pages(n: u32) -> Vec<u8> {
    let mut t = [&b"MM"[..], &42u16.to_be_bytes(), &8u32.to_be_bytes()].concat();
    for i in 0..n {
        t.extend(0u16.to_be_bytes());
        t.extend((8 + 6 * (i + 1)).to_be_bytes());
    }
    // One with the pointer to the GPS directory, right after it.
    let gps = 8 + 6 * n + 18;
    t.extend([&[0, 1][..], &[0x88, 0x25], &[0, 4], &[0, 0, 0, 1]].concat());
    t.extend([gps.to_be_bytes(), [0; 4]].concat());
    t.extend([&[0, 1][..], &[0, 2], &[0, 2], &[0, 0, 0, 8]].concat());
    t.extend([(gps + 18).to_be_bytes(), [0; 4]].concat());
    t.extend(PLACE);
    t
}

/// The place is found behind many pages; past the most that are looked at
/// the file is an error, and never one without a location.
#[test]
fn a_block_of_many_directories() {
    for n in [0, 1, 15, 16, 200] {
        gone(&pages(n), &[]);
    }
    assert!(find(&mut Cursor::new(pages(MAX_DIRECTORIES as u32))).is_err());
    // One that leads back to itself has no more.
    let mut t = pages(0);
    t[22..26].copy_from_slice(&8u32.to_be_bytes());
    gone(&t, &[]);
}

/// Every entry of a directory counts.
#[test]
fn a_directory_of_many_entries() {
    let n = 2000u16;
    let mut t = [&b"MM"[..], &42u16.to_be_bytes(), &8u32.to_be_bytes()].concat();
    t.extend(n.to_be_bytes());
    for _ in 1..n {
        t.extend([0, 1, 0, 3, 0, 0, 0, 1, 0, 0, 0, 0]);
    }
    let gps = 10 + u32::from(n) * 12 + 4;
    t.extend([&[0x88, 0x25, 0, 4, 0, 0, 0, 1][..], &gps.to_be_bytes()].concat());
    t.extend([0; 4]);
    t.extend(
        [
            &[0, 1, 0, 2, 0, 2, 0, 0, 0, 8][..],
            &(gps + 18).to_be_bytes(),
        ]
        .concat(),
    );
    t.extend([0; 4]);
    t.extend(PLACE);
    gone(&t, &[]);
}

/// Boxes deeper than are looked into are not without a location.
#[test]
fn boxes_that_are_too_deep() {
    let nested = |n: usize| (0..n).fold(mp4_box(b"loci", PLACE), |b, _| mp4_box(b"udta", &b));
    gone(&nested(MAX_DEPTH), &[]);
    assert!(find(&mut Cursor::new(nested(MAX_DEPTH + 1))).is_err());
}

/// The metadata of an iPhone's videos: names in `keys`, values in `ilst`.
#[test]
fn a_quicktime_video_loses_its_location_keys() {
    let names = [
        &b"com.apple.quicktime.make"[..],
        b"com.apple.quicktime.location.ISO6709",
        b"com.apple.quicktime.location.accuracy.horizontal",
    ];
    let mut keys = [[0; 4], (names.len() as u32).to_be_bytes()].concat();
    for n in names {
        keys.extend(mp4_box(b"mdta", n));
    }
    let value = |i: u32, v: &[u8]| {
        let data = [&[0, 0, 0, 1, 0, 0, 0, 0][..], v].concat();
        mp4_box(&i.to_be_bytes(), &mp4_box(b"data", &data))
    };
    let ilst = [value(1, b"Apple"), value(2, PLACE), value(3, PLACE)].concat();
    for version in [&b""[..], &[0; 4]] {
        let meta = [
            version,
            &mp4_box(b"hdlr", &[0; 24]),
            &mp4_box(b"keys", &keys),
            &mp4_box(b"ilst", &ilst),
        ]
        .concat();
        for moov in [
            mp4_box(b"meta", &meta),
            mp4_box(b"trak", &mp4_box(b"meta", &meta)),
        ] {
            let b = [mp4_box(b"ftyp", b"qt  \0\0\0\0"), mp4_box(b"moov", &moov)].concat();
            // The values alone: every box stays as it was.
            let r = gone(&b, &[b"Apple", b"location.ISO6709"]);
            let changed = b.iter().zip(&r).filter(|(a, b)| a != b).count();
            assert_eq!(changed, 2 * PLACE.len());
        }
    }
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

/// `packet` in a picture.
fn with_xmp(packet: &[u8]) -> Vec<u8> {
    jpeg(&[segment(0xE1, &[XMP, packet].concat())])
}

/// What is no end of an element is not taken for one.
#[test]
fn an_xmp_element_with_its_own_name_in_it() {
    for inner in [&b"/x:GPSA"[..], b"", b"/x:GPSA31.7767N"] {
        let b = with_xmp(&[b"<x:GPSA>", inner, b"</x:GPSA><kept/>"].concat());
        let r = redacted(&b);
        assert!(!has(&r, PLACE) && has(&r, b"</x:GPSA><kept/>"));
    }
}

/// Elements whose end is far away cost no search each.
#[test]
fn an_xmp_packet_of_many_open_elements() {
    let mut b = [
        &b"\x89PNG\r\n\x1A\n"[..],
        &(4u32 << 20).to_be_bytes(),
        b"iTXt",
    ]
    .concat();
    let end = b.len() + (4 << 20);
    while b.len() < end - 8 {
        b.extend(b"<x:GPSA ");
    }
    b.resize(end - 2, b' ');
    b.extend(b"/>");
    let begin = std::time::Instant::now();
    assert_eq!(find(&mut Cursor::new(b)).unwrap(), []);
    assert!(begin.elapsed().as_secs() < 5, "{:?}", begin.elapsed());
}

/// Values on top of each other are written once.
#[test]
fn cuts_do_not_overlap() {
    let n = 65_535u16;
    let mut t = b"MM\0\x2A\0\0\0\x08\0\x01".to_vec();
    t.extend([0x88, 0x25, 0, 4, 0, 0, 0, 1, 0, 0, 0, 26, 0, 0, 0, 0]);
    t.extend(n.to_be_bytes());
    for i in 0..u32::from(n) {
        t.extend([0, 2, 0, 7]);
        t.extend((2u32 << 20).to_be_bytes());
        t.extend((32 + i).to_be_bytes());
    }
    t.resize(2 << 20, 1);
    let cuts = find(&mut Cursor::new(&t)).unwrap();
    assert!(cuts.iter().map(|c| c.len).sum::<u64>() <= t.len() as u64);
    assert!(cuts.is_sorted_by(|a, b| a.at + a.len <= b.at));
    assert!(redacted(&t)[32..].iter().all(|b| *b == 0));
}

/// A HEIF file of many items and places costs no search for each.
#[test]
fn a_heif_of_many_items() {
    let infe = [&[2, 0, 0, 0, 0, 1, 0, 0][..], b"Exif\0"].concat();
    let iinf = [&[0; 6][..], &mp4_box(b"infe", &infe).repeat(300_000)].concat();
    // One item in many parts, each past the end.
    let mut iloc = vec![0, 0, 0, 0, 0x44, 0, 0, 1, 0, 2, 0, 0];
    iloc.extend(60_000u16.to_be_bytes());
    iloc.extend([0xFF; 8].repeat(60_000));
    let parts = [
        &[0; 4][..],
        &mp4_box(b"iinf", &iinf),
        &mp4_box(b"iloc", &iloc),
    ]
    .concat();
    let b = [mp4_box(b"ftyp", b"heic\0\0\0\0"), mp4_box(b"meta", &parts)].concat();
    let begin = std::time::Instant::now();
    let _ = find(&mut Cursor::new(b));
    assert!(begin.elapsed().as_secs() < 5, "{:?}", begin.elapsed());
}

/// A file cut off somewhere loses the place that is still in it.
#[test]
fn files_that_end_early() {
    let place = mp4_box(b"udta", &mp4_box(b"\xA9xyz", PLACE));
    let moov = mp4_box(b"moov", &[&place[..], &[0; 500]].concat());
    let whole = [mp4_box(b"ftyp", b"isom\0\0\0\0"), moov].concat();
    gone(&whole[..whole.len() - 100], &[]);
    // In the middle of the box itself.
    gone(&whole[..whole.len() - 500], &[]);
    // Boxes larger than the one they are in, up to where they say.
    let mut large = place.clone();
    large[..4].copy_from_slice(&(place.len() as u32 + 40).to_be_bytes());
    gone(&[mp4_box(b"moov", &large), vec![0; 10]].concat(), &[]);
    let mut small = [mp4_box(b"moov", &place), vec![0; 10]].concat();
    small[..4].copy_from_slice(&20u32.to_be_bytes());
    gone(&small, &[]);
    // An XMP packet.
    let b = with_xmp(&xmp());
    let end = b.windows(PLACE.len()).rposition(|w| w == PLACE).unwrap() + PLACE.len();
    gone(&b[..end], &[]);
    // The metadata of an iPhone's video, whose last box says too much.
    let keys = [
        &[0, 0, 0, 0, 0, 0, 0, 1][..],
        &mp4_box(b"mdta", b"a.location"),
    ]
    .concat();
    let data = mp4_box(b"data", &[&[0; 8][..], PLACE].concat());
    let mut ilst = mp4_box(b"ilst", &mp4_box(&[0, 0, 0, 1], &data));
    ilst[3] += 50;
    let meta = [&[0; 4][..], &mp4_box(b"keys", &keys), &ilst].concat();
    gone(&mp4_box(b"moov", &mp4_box(b"meta", &meta)), &[]);
}
