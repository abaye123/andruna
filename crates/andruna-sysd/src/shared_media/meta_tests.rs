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

pub(crate) fn jpeg_file(w: u16, h: u16, orientation: u16, big: bool) -> Vec<u8> {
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
    let mut meta = vec![0; 4];
    meta.extend(boxed(b"ilst", &boxed(b"\xA9nam", &boxed(b"data", &data))));
    let moov = [
        boxed(b"mvhd", &mvhd),
        boxed(b"trak", &boxed(b"tkhd", &tkhd)),
        // The sound's track has no picture.
        boxed(b"trak", &boxed(b"tkhd", &[0; 84])),
        boxed(b"udta", &boxed(b"meta", &meta)),
    ]
    .concat();
    [
        boxed(b"ftyp", b"isom\0\0\0\0"),
        boxed(b"mdat", &[7; 100]),
        boxed(b"moov", &moov),
    ]
    .concat()
}

fn mp3_file() -> Vec<u8> {
    let frame =
        |id: &[u8; 4], b: &[u8]| [&id[..], &(b.len() as u32).to_be_bytes(), &[0, 0], b].concat();
    let frames = [
        frame(b"TIT2", b"\x00Song"),
        frame(b"APIC", &[1; 300]),
        frame(b"TPE1", b"\x01\xFF\xFE\xD0\x05\xD1\x05"),
        frame(b"TALB", b"\x03Album\0Other"),
    ]
    .concat();
    let n = frames.len() as u32;
    let mut b = b"ID3\x03\0\0".to_vec();
    b.extend([n >> 21, n >> 14, n >> 7, n].map(|v| (v & 0x7F) as u8));
    b.extend(frames);
    // MPEG 1 layer 3, 128 kbit/s: 16000 bytes are a second.
    b.extend([0xFF, 0xFB, 0x90, 0]);
    b.extend([0; 31_996]);
    b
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
    b.extend(2u32.to_le_bytes());
    for c in ["title=T", "ARTIST=A"] {
        b.extend((c.len() as u32).to_le_bytes());
        b.extend(c.as_bytes());
    }
    b
}

fn flac_file() -> Vec<u8> {
    let mut b = b"fLaC\0\0\0\x22".to_vec();
    let mut info = [0; 34];
    info[10..18].copy_from_slice(&(44_100u64 << 44 | 88_200).to_be_bytes());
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
        let i = &f.info;
        assert_eq!((i.width, i.height, i.orientation), (4000, 3000, degrees));
        assert_eq!(f.taken, taken);
    }
    let sizes: Vec<(u32, u32)> = files()[2..7]
        .iter()
        .map(|b| of(b).info)
        .map(|i| (i.width, i.height))
        .collect();
    assert_eq!(
        sizes,
        [(640, 480), (320, 240), (30, 20), (800, 600), (1920, 1080)]
    );
    let f = of(&webp_file());
    assert_eq!((f.info.orientation, f.taken), (270, taken));
    let f = of(&mp4_file());
    assert_eq!((f.info.duration_ms, f.info.orientation), (2500, 90));
    assert_eq!(f.info.title, "\u{5e9}\u{5d9}\u{5e8}");
    assert_eq!(f.taken.unwrap().written_ms, 1_700_000_000_000);
    let i = of(&mp3_file()).info;
    assert_eq!(i.duration_ms, 2000);
    assert_eq!(
        (&*i.title, &*i.artist, &*i.album),
        ("Song", "\u{5d0}\u{5d1}", "Album")
    );
    assert_eq!(of(&wav_file()).info.duration_ms, 500);
    for (b, ms) in [(flac_file(), 2000), (ogg_file(), 3000)] {
        let i = of(&b).info;
        assert_eq!((i.duration_ms, &*i.title, &*i.artist), (ms, "T", "A"));
    }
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
            let _ = of(&f[..n]);
        }
    }
    for _ in 0..rounds {
        let mut b = files[next(files.len())].clone();
        // The headers are at the start; of the MP3 and WAV the rest is
        // sound.
        b.truncate(600);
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
        let i = of(&b).info;
        assert!(i.width <= MAX_SIDE && i.height <= MAX_SIDE);
        assert!(i.orientation.is_multiple_of(90) && i.orientation < 360);
        assert!(i.duration_ms <= MAX_DURATION_MS);
        assert!(i.title.chars().count() <= MAX_TEXT);
    }
}
