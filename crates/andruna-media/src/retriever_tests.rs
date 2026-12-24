use super::*;
use crate::filemeta::read_with_picture;

fn format(kind: &str, ints: &[(&str, i32)], us: i64) -> Format {
    let mut f = Format::new();
    f.set_str(mf::MIME, kind);
    for (k, v) in ints {
        f.set_int(k, *v);
    }
    f.set_long(mf::DURATION, us);
    f
}

/// `key=value` of all keys, by number.
fn said(f: &Format) -> Vec<String> {
    let mut v: Vec<(u32, String)> =
        f.0.iter()
            .filter_map(|(k, _)| Some((k.parse().ok()?, f.str(k)?.to_string())))
            .collect();
    v.sort();
    v.iter().map(|(k, v)| format!("{k}={v}")).collect()
}

#[test]
fn a_video_says_what_androids_says() {
    let tracks = [
        format("audio/mp4a-latm", &[(mf::SAMPLE_RATE, 48_000)], 1_021_333),
        format(
            "video/avc",
            &[
                (mf::WIDTH, 160),
                (mf::HEIGHT, 120),
                (mf::ROTATION, 90),
                (mf::COLOR_STANDARD, 1),
                (mf::COLOR_TRANSFER, 3),
                (mf::COLOR_RANGE, 2),
            ],
            1_000_499,
        ),
    ];
    let mut found = Found {
        video_frames: 30,
        ..Default::default()
    };
    found.picture = vec![1, 2, 3];
    let head = b"\0\0\0\x18ftypisom";
    let f = metadata(head, 100_000, &tracks, Some(5), &found);
    assert_eq!(
        said(&f),
        [
            "9=1021",
            "10=2",
            "12=video/mp4",
            "16=yes",
            "17=yes",
            "18=160",
            "19=120",
            // The file's bits over the time of the longest track.
            "20=783290",
            "24=90",
            "32=30",
            "35=1",
            "36=3",
            "37=2",
            "38=48000",
            "40=video/avc",
        ]
    );
    assert_eq!(f.bytes(PICTURE), Some(&[1, 2, 3][..]));
    // Without its video it is a sound file.
    let f = metadata(head, 100_000, &tracks[..1], None, &Found::default());
    assert_eq!(f.str("12"), Some("audio/mp4"));
    assert_eq!(
        (f.str("17"), f.str("24"), f.get(PICTURE)),
        (None, None, None)
    );
}

#[test]
fn a_sound_says_its_own_bit_rate() {
    let track = format(
        "audio/mpeg",
        &[(mf::SAMPLE_RATE, 44_100), (mf::BIT_RATE, 128_000)],
        2_000_000,
    );
    let mut id3 = b"ID3\x03\0\0\0\0\0\x0FTIT2\0\0\0\x05\0\0\0Song".to_vec();
    id3.extend([0xFF, 0xFB, 0x90, 0]);
    id3.resize(1000, 0);
    let found = read_with_picture(&mut std::io::Cursor::new(&id3));
    let f = metadata(&id3, 32_000, &[track], None, &found);
    assert_eq!(
        said(&f),
        [
            "7=Song",
            "9=2000",
            "10=1",
            "12=audio/mpeg",
            "16=yes",
            "20=128000",
            "38=44100"
        ]
    );
}

#[test]
fn containers_have_androids_names() {
    let webm = b"\x1A\x45\xDF\xA3\x9F\x42\x82\x84webm";
    let mkv = b"\x1A\x45\xDF\xA3\xA3\x42\x82\x88matroska";
    assert_eq!(container(webm, true), Some("video/webm"));
    assert_eq!(container(mkv, true), Some("video/x-matroska"));
    assert_eq!(container(mkv, false), Some("audio/x-matroska"));
    assert_eq!(
        container(b"RIFF\0\0\0\0WAVEfmt ", false),
        Some("audio/x-wav")
    );
    assert_eq!(container(b"OggS", false), Some("audio/ogg"));
    // By their track.
    for (head, track, mime) in [
        (&b"fLaC"[..], "audio/flac", "audio/flac"),
        (&b"\xFF\xF1"[..], "audio/mp4a-latm", "audio/aac-adts"),
        (&b"#!AMR\n"[..], "audio/3gpp", "audio/3gpp"),
    ] {
        let f = metadata(head, 9, &[format(track, &[], 0)], None, &Found::default());
        assert_eq!(f.str("12"), Some(mime));
        // No time: no average of it.
        assert_eq!((f.str("9"), f.str("20")), (Some("0"), None));
    }
}

#[test]
fn pictures_are_turned_clockwise() {
    // 1 2 3
    // 4 5 6
    let px: Vec<u8> = (1..=6).flat_map(|p| [p; 4]).collect();
    let at = |degrees| {
        let (w, h, px) = turned(px.clone(), 3, 2, degrees);
        let px: Vec<u8> = px.chunks(4).map(|c| c[0]).collect();
        (w, h, px)
    };
    assert_eq!(at(0), (3, 2, vec![1, 2, 3, 4, 5, 6]));
    assert_eq!(at(90), (2, 3, vec![4, 1, 5, 2, 6, 3]));
    assert_eq!(at(180), (3, 2, vec![6, 5, 4, 3, 2, 1]));
    assert_eq!(at(270), (2, 3, vec![3, 6, 2, 5, 1, 4]));
}

#[test]
fn a_layout_that_makes_no_sense_is_refused() {
    let raw = |ints: &[(&str, i32)]| Raw {
        nv12: vec![0; 16 * 16 * 3 / 2],
        time_us: 0,
        layout: format("video/raw", ints, 0),
    };
    let size = [(mf::WIDTH, 16), (mf::HEIGHT, 16)];
    let p = upright(&raw(&size), 0).unwrap();
    assert_eq!((p.width, p.height, p.rgba.len()), (16, 16, 1024));
    for more in [
        (mf::HEIGHT, 32),
        (mf::HEIGHT, 0),
        (mf::WIDTH, -16),
        (mf::WIDTH, i32::MAX),
        (mf::STRIDE, 4096),
        (mf::CROP_LEFT, 17),
        (mf::CROP_TOP, 16),
    ] {
        let ints: Vec<_> = size
            .into_iter()
            .filter(|(k, _)| *k != more.0)
            .chain([more])
            .collect();
        assert_eq!(upright(&raw(&ints), 0), Err(errno::EIO), "{more:?}");
    }
}

/// A layout that says more than the decoder gave is an error before memory
/// for its picture is taken: 65536 x 65536 pixels are 16 GiB.
#[test]
fn a_layout_larger_than_its_picture_is_refused() {
    let raw = |w: i32, h: i32, stride: i32, slice: i32| {
        let mut layout = Format::new();
        layout.set_int(mf::WIDTH, w);
        layout.set_int(mf::HEIGHT, h);
        layout.set_int(mf::STRIDE, stride);
        layout.set_int(mf::SLICE_HEIGHT, slice);
        Raw {
            nv12: vec![128; 16 * 16 * 3 / 2],
            layout,
            time_us: 0,
        }
    };
    assert!(upright(&raw(16, 16, 16, 16), 0).is_ok());
    for (w, h, stride, slice) in [
        (1 << 16, 1 << 16, 1 << 16, 1 << 16),
        (1 << 16, 1 << 16, 0, 0),
        (32, 16, 16, 16),
        (16, 32, 16, 16),
        (16, 17, 16, 17),
    ] {
        let got = upright(&raw(w, h, stride, slice), 0).map(|p| (p.width, p.height));
        assert_eq!(got, Err(errno::EIO), "{w}x{h}, {stride}, {slice}");
    }
}
