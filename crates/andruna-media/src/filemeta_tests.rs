//! Files made here byte by byte, and the same files damaged.

use std::io::Cursor;

use super::*;

fn of(b: &[u8]) -> Found {
    read(&mut Cursor::new(b))
}

fn tiff(big: bool, orientation: u16) -> Vec<u8> {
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
    // IFD0 at 8: orientation, the Exif directory at 38.
    t.extend(u16b(2));
    t.extend([u16b(0x0112), u16b(3)].concat());
    t.extend(u32b(1));
    t.extend([u16b(orientation), u16b(0)].concat());
    t.extend([u16b(0x8769), u16b(4)].concat());
    t.extend([u32b(1), u32b(38)].concat());
    t.extend(u32b(0));
    // The date at 68, the offset at 88.
    t.extend(u16b(2));
    t.extend([u16b(0x9003), u16b(2)].concat());
    t.extend([u32b(20), u32b(68)].concat());
    t.extend([u16b(0x9011), u16b(2)].concat());
    t.extend([u32b(7), u32b(88)].concat());
    t.extend(u32b(0));
    t.extend(b"2026:12:22 18:04:05\0+02:00\0");
    t
}

fn jpeg_file(w: u16, h: u16, orientation: u16, big: bool) -> Vec<u8> {
    let mut b = vec![0xFF, 0xD8];
    let mut exif = b"Exif\0\0".to_vec();
    exif.extend(tiff(big, orientation));
    b.extend([0xFF, 0xE1]);
    b.extend((exif.len() as u16 + 2).to_be_bytes());
    b.extend(exif);
    b.extend([0xFF, 0xC0, 0, 11, 8]);
    b.extend(h.to_be_bytes());
    b.extend(w.to_be_bytes());
    b.extend([1, 1, 0x11, 0, 0xFF, 0xD9]);
    b
}

fn png_file() -> Vec<u8> {
    let mut b = b"\x89PNG\r\n\x1a\n".to_vec();
    b.extend(13u32.to_be_bytes());
    b.extend(b"IHDR");
    b.extend([640u32.to_be_bytes(), 480u32.to_be_bytes()].concat());
    b.extend([8, 2, 0, 0, 0, 0, 0, 0, 0]);
    b.extend([0; 4]);
    b.extend(b"IDAT\0\0\0\0");
    b
}

/// Stands for a cover's file.
const PICTURE: &[u8] = b"\xFF\xD8 a cover \xFF\0\xD9";

fn boxed(kind: &[u8; 4], content: &[u8]) -> Vec<u8> {
    let mut b = (content.len() as u32 + 8).to_be_bytes().to_vec();
    b.extend(kind);
    b.extend(content);
    b
}

fn mp4_file() -> Vec<u8> {
    let mut mvhd = vec![0; 100];
    mvhd[4..8].copy_from_slice(&(2_082_844_800u32 + 1_700_000_000).to_be_bytes());
    mvhd[12..16].copy_from_slice(&600u32.to_be_bytes());
    mvhd[16..20].copy_from_slice(&1500u32.to_be_bytes());
    let mut tkhd = vec![0; 84];
    tkhd[44..48].copy_from_slice(&0x1_0000u32.to_be_bytes());
    tkhd[76..80].copy_from_slice(&(1920u32 << 16).to_be_bytes());
    tkhd[80..84].copy_from_slice(&(1080u32 << 16).to_be_bytes());
    let mut data = vec![0, 0, 0, 1, 0, 0, 0, 0];
    data.extend("\u{5e9}\u{5d9}\u{5e8}".as_bytes());
    // A type, a language, the value.
    let item = |kind: &[u8; 4], ty: u8, value: &[u8]| {
        let data = [&[0, 0, 0, ty, 0, 0, 0, 0], value].concat();
        boxed(kind, &boxed(b"data", &data))
    };
    let items = [
        boxed(b"\xA9nam", &boxed(b"data", &data)),
        item(b"aART", 1, b"All"),
        item(b"\xA9wrt", 1, b"C"),
        item(b"\xA9day", 1, b"2024"),
        item(b"gnre", 0, &[0, 18]),
        item(b"trkn", 0, &[0, 0, 0, 3, 0, 12, 0, 0]),
        item(b"disk", 0, &[0, 0, 0, 1, 0, 2]),
        item(b"cpil", 21, &[1]),
        item(b"covr", 13, PICTURE),
    ]
    .concat();
    let mut meta = vec![0; 4];
    meta.extend(boxed(b"ilst", &items));
    let mut hdlr = vec![0; 24];
    hdlr[8..12].copy_from_slice(b"vide");
    let mut stsz = vec![0; 12];
    stsz[11] = 75;
    let minf = boxed(b"minf", &boxed(b"stbl", &boxed(b"stsz", &stsz)));
    let mdia = boxed(b"mdia", &[boxed(b"hdlr", &hdlr), minf].concat());
    let place = [&[0, 17, 0x15, 0xC7][..], b"+31.7767+035.2345"].concat();
    let moov = [
        boxed(b"mvhd", &mvhd),
        boxed(b"trak", &[boxed(b"tkhd", &tkhd), mdia].concat()),
        // The sound's track has no picture.
        boxed(b"trak", &boxed(b"tkhd", &[0; 84])),
        boxed(
            b"udta",
            &[boxed(b"\xA9xyz", &place), boxed(b"meta", &meta)].concat(),
        ),
    ]
    .concat();
    [
        boxed(b"ftyp", b"isom\0\0\0\0"),
        boxed(b"mdat", &[7; 100]),
        boxed(b"moov", &moov),
    ]
    .concat()
}

/// An MP3 file with an ID3v2 tag of these frames.
fn mp3_with(version: u8, flags: u8, frames: &[u8]) -> Vec<u8> {
    let n = frames.len() as u32;
    let mut b = [b'I', b'D', b'3', version, 0, flags].to_vec();
    b.extend([n >> 21, n >> 14, n >> 7, n].map(|v| (v & 0x7F) as u8));
    b.extend(frames);
    // MPEG 1 layer 3, 128 kbit/s: 16000 bytes are a second.
    b.extend([0xFF, 0xFB, 0x90, 0]);
    b.extend([0; 31_996]);
    b
}

fn frame3(id: &[u8; 4], b: &[u8]) -> Vec<u8> {
    [&id[..], &(b.len() as u32).to_be_bytes(), &[0, 0], b].concat()
}

fn mp3_file() -> Vec<u8> {
    let picture = [&b"\x01image/jpeg\0\x03\xFF\xFE\xD0\x05\0\0"[..], PICTURE].concat();
    let frames = [
        frame3(b"TIT2", b"\x00Song"),
        frame3(b"APIC", &picture),
        frame3(b"TPE1", b"\x01\xFF\xFE\xD0\x05\xD1\x05"),
        frame3(b"TALB", b"\x03Album\0Other"),
        frame3(b"TCON", b"\x00(17)"),
        frame3(b"TRCK", b"\x003/12"),
    ]
    .concat();
    mp3_with(3, 0, &frames)
}

fn wav_file() -> Vec<u8> {
    let mut b = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0".to_vec();
    b.extend(8000u32.to_le_bytes());
    b.extend(16_000u32.to_le_bytes());
    b.extend([2, 0, 16, 0]);
    b.extend(b"data");
    // More than there is.
    b.extend(u32::MAX.to_le_bytes());
    b.extend([0; 8000]);
    b
}

fn vorbis_comments() -> Vec<u8> {
    let mut b = 1u32.to_le_bytes().to_vec();
    b.push(b'x');
    // PICTURE in FLAC's form, in base64.
    let picture = "METADATA_BLOCK_PICTURE=\
                   AAAAAwAAAAppbWFnZS9qcGVnAAAAAWQAAAAAAAAAAAAAAAAAAAAAAAAADv/YIGEgY292ZXIg/wDZ";
    let all = [
        "title=T",
        "ARTIST=A",
        "Album Artist=B",
        "DATE=2020-02-03",
        "LYRICIST=W",
        "TRACKNUMBER=7",
        picture,
    ];
    b.extend((all.len() as u32).to_le_bytes());
    for c in all {
        b.extend((c.len() as u32).to_le_bytes());
        b.extend(c.as_bytes());
    }
    b
}

fn flac_file() -> Vec<u8> {
    let mut b = b"fLaC\0\0\0\x22".to_vec();
    let mut info = [0; 34];
    // 24 bits a sample.
    info[10..18].copy_from_slice(&(44_100u64 << 44 | 23 << 36 | 88_200).to_be_bytes());
    b.extend(info);
    let c = vorbis_comments();
    b.extend((0x8400_0000 | c.len() as u32).to_be_bytes());
    b.extend(c);
    b
}

fn ogg_file() -> Vec<u8> {
    let page = |granule: u64, b: &[u8]| {
        let mut p = b"OggS\0\0".to_vec();
        p.extend(granule.to_le_bytes());
        p.extend([0; 12]);
        p.extend([1, b.len() as u8]);
        p.extend(b);
        p
    };
    let mut head = b"OpusHead\x01\x02".to_vec();
    head.extend(312u16.to_le_bytes());
    head.extend([0; 7]);
    [
        page(0, &head),
        page(0, &[&b"OpusTags"[..], &vorbis_comments()].concat()),
        page(48_000 * 3 + 312, &[0; 20]),
    ]
    .concat()
}

fn webp_file() -> Vec<u8> {
    let mut b = b"RIFF\0\0\0\0WEBPVP8X\x0A\0\0\0".to_vec();
    b.extend([0, 0, 0, 0, 0x1F, 3, 0, 0x57, 2, 0]);
    let t = tiff(false, 8);
    b.extend(b"EXIF");
    b.extend((t.len() as u32).to_le_bytes());
    b.extend(t);
    b
}

fn files() -> Vec<Vec<u8>> {
    let mut gif = b"GIF89a".to_vec();
    gif.extend([0x40, 1, 0xF0, 0, 0, 0, 0]);
    let mut bmp = b"BM".to_vec();
    bmp.extend([0; 12]);
    bmp.extend(40u32.to_le_bytes());
    bmp.extend(30i32.to_le_bytes());
    bmp.extend((-20i32).to_le_bytes());
    bmp.extend([0; 8]);
    vec![
        jpeg_file(4000, 3000, 6, true),
        jpeg_file(4000, 3000, 3, false),
        png_file(),
        gif,
        bmp,
        webp_file(),
        mp4_file(),
        mp3_file(),
        wav_file(),
        flac_file(),
        ogg_file(),
    ]
}

#[test]
fn files_say_what_they_are() {
    let taken = Some(Taken {
        // 2026-12-22 18:04:05.
        written_ms: 1_797_962_645_000,
        offset: Some(120),
    });
    for (big, orientation, degrees) in [(true, 6, 90), (false, 3, 180), (false, 1, 0)] {
        let f = of(&jpeg_file(4000, 3000, orientation, big));
        assert_eq!((f.width, f.height, f.orientation), (4000, 3000, degrees));
        assert_eq!(f.taken, taken);
    }
    let sizes: Vec<(u32, u32)> = files()[2..7]
        .iter()
        .map(|b| of(b))
        .map(|f| (f.width, f.height))
        .collect();
    assert_eq!(
        sizes,
        [(640, 480), (320, 240), (30, 20), (800, 600), (1920, 1080)]
    );
    let f = of(&webp_file());
    assert_eq!((f.orientation, f.taken), (270, taken));
    let f = of(&mp4_file());
    assert_eq!((f.duration_ms, f.orientation), (2500, 90));
    assert_eq!(f.tags.get(Tag::Title), "\u{5e9}\u{5d9}\u{5e8}");
    assert_eq!(f.taken.unwrap().written_ms, 1_700_000_000_000);
    let f = of(&mp3_file());
    assert_eq!(f.duration_ms, 2000);
    assert_eq!(f.tags.get(Tag::Title), "Song");
    assert_eq!(f.tags.get(Tag::Artist), "\u{5d0}\u{5d1}");
    assert_eq!(f.tags.get(Tag::Album), "Album");
    assert_eq!(of(&wav_file()).duration_ms, 500);
    for (b, ms) in [(flac_file(), 2000), (ogg_file(), 3000)] {
        let f = of(&b);
        assert_eq!(f.duration_ms, ms);
        assert_eq!(
            (f.tags.get(Tag::Title), f.tags.get(Tag::Artist)),
            ("T", "A")
        );
    }
}

#[test]
fn the_tags_are_all_read() {
    let tags = |b: &[u8]| {
        let f = of(b);
        let mut v: Vec<(Tag, String)> = f.tags.0;
        v.sort_by_key(|(t, _)| *t as u32);
        v.into_iter()
            .skip_while(|(t, _)| *t as u32 <= Tag::Album as u32)
            .map(|(t, s)| format!("{t:?}={s}"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    // The ID3v1 number of "gnre" is one less.
    assert_eq!(
        tags(&mp4_file()),
        "AlbumArtist=All Composer=C Genre=17 Year=2024 \
         Date=20231114T221320.000Z Track=3/12 Disc=1/2 Compilation=1 \
         Location=+31.7767+035.2345/"
    );
    assert_eq!(of(&mp4_file()).video_frames, 75);
    assert_eq!(tags(&mp3_file()), "Genre=(17) Track=3/12");
    let vorbis = "AlbumArtist=B Writer=W Date=2020-02-03 Track=7";
    assert_eq!(tags(&flac_file()), vorbis);
    assert_eq!(tags(&ogg_file()), vorbis);
    assert_eq!((of(&flac_file()).bits, of(&wav_file()).bits), (24, 16));

    // Before the first of January 1904 there is nothing; Android gives the
    // date of a file without one as this.
    assert_eq!(written_date(0).unwrap(), "19040101T000000.000Z");
    assert_eq!(
        written_date(2_082_844_800 + 1_709_209_800).unwrap(),
        "20240229T123000.000Z"
    );
    assert_eq!(written_date(u64::MAX), None);
}

#[test]
fn pictures_are_read_when_asked_for() {
    for b in [mp4_file(), mp3_file(), flac_file(), ogg_file()] {
        assert_eq!(of(&b).picture, b"");
        assert_eq!(read_with_picture(&mut Cursor::new(&b)).picture, PICTURE);
    }
}

#[test]
fn the_other_forms_of_id3() {
    // ID3v2.2: names of three letters, lengths of three bytes.
    let frame2 = |id: &[u8; 3], b: &[u8]| [&id[..], &[0, 0, b.len() as u8], b].concat();
    let picture = [&b"\x00JPG\x03\0"[..], PICTURE].concat();
    let b = mp3_with(
        2,
        0,
        &[
            frame2(b"TT2", b"\x00Old"),
            frame2(b"TYE", b"\x001999"),
            frame2(b"PIC", &picture),
        ]
        .concat(),
    );
    let f = read_with_picture(&mut Cursor::new(&b));
    assert_eq!(
        (f.tags.get(Tag::Title), f.tags.get(Tag::Year)),
        ("Old", "1999")
    );
    assert_eq!(f.picture, PICTURE);

    // Unsynchronised: a 0 after every 0xFF, in all of an ID3v2.3 tag and in
    // the frames of an ID3v2.4 one.
    let apart = |b: &[u8]| {
        b.iter()
            .flat_map(|c| [&[*c][..], if *c == 0xFF { &[0] } else { &[] }].concat())
            .collect::<Vec<u8>>()
    };
    let title = b"\x01\xFF\xFE\xD0\x05";
    let picture = [&b"\x00image/jpeg\0\x03\0"[..], PICTURE].concat();
    let v3 = [frame3(b"TIT2", title), frame3(b"APIC", &picture)].concat();
    let b3 = mp3_with(3, 0x80, &apart(&v3));
    let frame4 = |id: &[u8; 4], b: &[u8]| {
        let length = [0, 0, 0, b.len() as u8];
        let b = [&length[..], &apart(b)].concat();
        [&id[..], &[0, 0, 0, b.len() as u8, 0, 3], &b].concat()
    };
    let v4 = [frame4(b"TIT2", title), frame4(b"APIC", &picture)].concat();
    let b4 = mp3_with(4, 0x80, &v4);
    for b in [b3, b4] {
        let f = read_with_picture(&mut Cursor::new(&b));
        assert_eq!(f.tags.get(Tag::Title), "\u{5d0}");
        assert_eq!(f.picture, PICTURE);
        assert_eq!(f.duration_ms, 2000);
    }

    // ID3v1, at the end.
    let mut b = vec![0xFF, 0xFB, 0x90, 0];
    b.resize(16_000 - 128, 0);
    b.extend(b"TAG");
    for (s, n) in [
        ("Last", 30),
        ("Who", 30),
        ("", 30),
        ("1987", 4),
        ("note", 28),
    ] {
        b.extend(s.as_bytes());
        b.resize(b.len() + n - s.len(), 0);
    }
    b.extend([0, 5, 13]);
    let t = of(&b).tags;
    let got = [
        Tag::Title,
        Tag::Artist,
        Tag::Album,
        Tag::Year,
        Tag::Track,
        Tag::Genre,
    ]
    .map(|k| t.get(k));
    assert_eq!(got, ["Last", "Who", "", "1987", "5", "13"]);
}

/// A comment packet over several pages, as one with a picture is.
#[test]
fn ogg_comments_may_span_pages() {
    // Padding may follow the comments.
    let whole = [&b"OpusTags"[..], &vorbis_comments(), &[7; 100]].concat();
    let (a, b) = whole.split_at(255);
    let page = |lacing: &[u8], b: &[u8]| {
        let mut p = b"OggS\0\0".to_vec();
        p.extend([0; 20]);
        p.push(lacing.len() as u8);
        p.extend(lacing);
        p.extend(b);
        p
    };
    let mut head = b"OpusHead\x01\x02".to_vec();
    head.extend([0; 9]);
    assert!(b.len() < 255);
    // The first page of the comments ends without their end.
    let file = [
        page(&[19], &head),
        page(&[255], a),
        page(&[b.len() as u8, 3], &[b, b"abc"].concat()),
    ]
    .concat();
    let mut s = Source {
        len: file.len() as u64,
        f: &mut Cursor::new(&file),
        bytes: MAX_BYTES,
        reads: MAX_READS,
        picture: 0,
    };
    assert_eq!(ogg_comments(&mut s, 1 << 20).unwrap(), whole);
    // Up to what is allowed.
    assert_eq!(ogg_comments(&mut s, 260).unwrap(), whole[..260]);
}

#[test]
fn dates_that_do_not_exist_are_refused() {
    assert_eq!(exif_date("1970:01:01 00:00:00"), Some(0));
    assert_eq!(exif_date("2024:02:29 00:00:00"), Some(1_709_164_800_000));
    for s in [
        "",
        "0000:00:00 00:00:00",
        "2023:02:29 00:00:00",
        "2023:13:01 00:00:00",
        "2023:01:01 24:00:00",
        "    :  :     :  :  ",
        "+023:01:01 00:00:00",
    ] {
        assert_eq!(exif_date(s), None, "{s}");
    }
    assert_eq!(exif_zone("-05:30"), Some(-330));
    assert_eq!(exif_zone("99:00"), None);
}

/// Damaged files: no panic, no endless loop, no more reading than allowed.
/// `ANDRUNA_FUZZ_ITERATIONS` runs more of them.
#[test]
fn fuzz_damaged_files() {
    let rounds: u64 = std::env::var("ANDRUNA_FUZZ_ITERATIONS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(40_000);
    let files = files();
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = |below: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % below.max(1) as u64) as usize
    };
    for f in &files {
        for n in 0..f.len().min(400) {
            let _ = read_with_picture(&mut Cursor::new(&f[..n]));
        }
    }
    for _ in 0..rounds {
        let mut b = files[next(files.len())].clone();
        // The headers are at the start; of the MP3 and WAV the rest is
        // sound.
        b.truncate(1200);
        for _ in 0..=next(6) {
            let at = next(b.len());
            match next(5) {
                0 => b[at] = next(256) as u8,
                1 => b[at] = [0, 0xFF, 0x7F, 0x80][next(4)],
                2 => b.truncate(at.max(1)),
                3 => {
                    let end = (at + 4).min(b.len());
                    b[at..end].fill([0, 0xFF][next(2)]);
                }
                _ => {
                    let end = (at + next(40)).min(b.len());
                    let part = b[at..end].to_vec();
                    let to = next(b.len());
                    b.splice(to..to, part);
                }
            }
        }
        let f = read_with_picture(&mut Cursor::new(&b));
        assert!(f.width <= MAX_SIDE && f.height <= MAX_SIDE);
        assert!(f.orientation.is_multiple_of(90) && f.orientation < 360);
        assert!(f.duration_ms <= MAX_DURATION_MS);
        assert!(f.tags.0.iter().all(|(_, s)| s.chars().count() <= MAX_TEXT));
        assert!(f.picture.len() <= b.len());
    }
}
