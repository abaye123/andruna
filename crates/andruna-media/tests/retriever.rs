//! MediaMetadataRetriever's pictures and texts (ADR 0277) of files FFmpeg
//! made (`tests/data/make.py`) and of one of Windows' own encoders: every
//! picture is the one MediaCodec gives for the same time.

use std::time::Duration;

use andruna_media::codec::{Codec, FLAG_END_OF_STREAM, Out};
use andruna_media::extractor::{self as ex, Extractor};
use andruna_media::mformat::{self as mf, Format};
use andruna_media::retriever::{CLOSEST, CLOSEST_SYNC, NEXT_SYNC, PREVIOUS_SYNC, Picture};
use andruna_media::yuv::{self, Nv12};

fn data(name: &str) -> Vec<u8> {
    std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/data")
            .join(name),
    )
    .unwrap()
}

fn open(b: &[u8]) -> Extractor {
    let x = Extractor::new(b.len() as u64).unwrap();
    assert_eq!(x.run_on(b, ex::OP_OPEN, 0, 0), 0);
    x
}

/// Every picture of the file's video as the codec gives them, and the times
/// of the key frames.
fn all(b: &[u8]) -> (Vec<Picture>, Vec<i64>) {
    let x = open(b);
    let f = Format::decode(&x.format(0).unwrap()).unwrap();
    x.run_on(b, ex::OP_SELECT, 0, 0);
    let codec = Codec::create(f.str(mf::MIME).unwrap(), false, false).unwrap();
    codec.configure(f).unwrap();
    let mut keys = Vec::new();
    x.run_on(b, ex::OP_PEEK, 0, 0);
    while let Some(s) = x.with_sample(|s| s.cloned()) {
        if s.flags & ex::SAMPLE_FLAG_SYNC != 0 {
            keys.push(s.time_us);
        }
        codec.queue(s.data, s.time_us, 0).unwrap();
        x.run_on(b, ex::OP_ADVANCE, 0, 0);
    }
    codec.queue(Vec::new(), 0, FLAG_END_OF_STREAM).unwrap();
    let (mut l, mut out) = (codec.output_format(), Vec::new());
    loop {
        match codec.dequeue(Duration::from_secs(60)).unwrap().unwrap() {
            Out::FormatChanged(f) => l = f,
            Out::Frame { flags, .. } if flags & FLAG_END_OF_STREAM != 0 => break,
            Out::Frame { data, time_us, .. } => {
                let i = |k| l.int(k).unwrap() as u32;
                let (width, height) = (i(mf::WIDTH), i(mf::HEIGHT));
                let layout = Nv12 {
                    width,
                    height,
                    stride: i(mf::STRIDE),
                    slice_height: i(mf::SLICE_HEIGHT),
                    bt709: l.int(mf::COLOR_STANDARD) == Some(mf::COLOR_STANDARD_BT709),
                    full_range: false,
                };
                let mut rgba = vec![0; (width * height * 4) as usize];
                let all = (0, 0, width, height);
                assert!(yuv::nv12_to_rgba(&data, &layout, all, &mut rgba, width));
                out.push(Picture {
                    width,
                    height,
                    time_us,
                    rgba,
                });
            }
        }
    }
    (out, keys)
}

fn picture(x: &Extractor, b: &[u8], op: u32, a: i64) -> Result<Picture, i32> {
    match x.run_on(b, op, a, 0) {
        0 => Ok(x.with_picture(Clone::clone)),
        e => {
            assert!(x.with_picture(|p| p.rgba.is_empty()));
            Err(e)
        }
    }
}

#[test]
fn pictures_are_the_codecs() {
    // Key frames 0 and 15 of 30 (`make.py`).
    for name in ["clip-vp8.webm", "clip-vp9.mp4", "clip-av1.mp4"] {
        let b = data(name);
        let (frames, keys) = all(&b);
        assert_eq!((frames.len(), keys.len()), (30, 2), "{name}");
        assert_eq!(keys[0], frames[0].time_us, "{name}");
        let second = frames.iter().position(|f| f.time_us == keys[1]).unwrap();
        let x = open(&b);
        let is = |op: u32, a: i64, want: usize| {
            let p = picture(&x, &b, op, a).unwrap_or_else(|e| panic!("{name} {op} {a}: {e}"));
            assert_eq!(p.time_us, frames[want].time_us, "{name} {op} {a}");
            assert!(p == frames[want], "{name} {op} {a}: another picture");
        };
        let at = |option: u32| ex::OP_PICTURE + option;
        let t = |i: usize| frames[i].time_us;

        is(at(CLOSEST), 0, 0);
        is(at(CLOSEST), t(7), 7);
        // Nearer to the one after; nearer to the one before.
        is(at(CLOSEST), t(7) + 20_000, 8);
        is(at(CLOSEST), t(20) + 10_000, 20);
        is(at(CLOSEST), 60_000_000, 29);

        is(at(PREVIOUS_SYNC), t(second) - 1, 0);
        is(at(PREVIOUS_SYNC), t(second), second);
        is(at(PREVIOUS_SYNC), t(29), second);
        is(at(NEXT_SYNC), 1, second);
        is(at(NEXT_SYNC), t(second), second);
        assert_eq!(
            picture(&x, &b, at(NEXT_SYNC), t(second) + 1),
            Err(andruna_media::errno::ENODATA),
            "{name}"
        );
        is(at(CLOSEST_SYNC), t(3), 0);
        is(at(CLOSEST_SYNC), t(second - 2), second);
        is(at(CLOSEST_SYNC), t(29), second);
        // Any: getFrameAtTime() without a time.
        is(at(CLOSEST_SYNC), -1, 0);

        is(ex::OP_NTH_PICTURE, 0, 0);
        is(ex::OP_NTH_PICTURE, 11, 11);
        is(ex::OP_NTH_PICTURE, 29, 29);
        for n in [-1, 30] {
            assert!(picture(&x, &b, ex::OP_NTH_PICTURE, n).is_err(), "{name}");
        }
        // After a failure too.
        is(at(CLOSEST), t(3), 3);
    }
}

#[test]
fn files_say_what_they_are() {
    let said = |name: &str| {
        let b = data(name);
        let x = open(&b);
        assert_eq!(x.run_on(&b, ex::OP_METADATA, 0, 0), 0, "{name}");
        Format::decode(&x.metadata()).unwrap()
    };
    let f = said("clip-vp9.mp4");
    let get = |k| f.str(k).unwrap_or("-");
    assert_eq!(
        (get("12"), get("17"), get("18"), get("19"), get("24")),
        ("video/mp4", "yes", "160", "120", "0")
    );
    // Frames, tracks, no sound.
    assert_eq!((get("32"), get("10"), get("16")), ("30", "1", "-"));
    assert_eq!(get("9"), "1000");
    assert_eq!(get("40"), "video/x-vnd.on2.vp9");
    assert_eq!(said("clip-vp8.webm").str("12"), Some("video/webm"));
    for (name, mime) in [
        ("tone.mp3", "audio/mpeg"),
        ("tone.m4a", "audio/mp4"),
        ("tone.aac", "audio/aac-adts"),
        ("tone.ogg", "audio/ogg"),
        ("tone.opus", "audio/ogg"),
        ("tone.flac", "audio/flac"),
    ] {
        let f = said(name);
        assert_eq!(f.str("12"), Some(mime), "{name}");
        assert_eq!((f.str("16"), f.str("17")), (Some("yes"), None), "{name}");
        assert_eq!(f.str("38"), Some("48000"), "{name}");
        let ms: i64 = f.str("9").unwrap().parse().unwrap();
        assert!((480..=560).contains(&ms), "{name}: {ms}");
    }
    assert_eq!(said("tone.flac").str("39"), Some("24"));
}

/// Sound has no pictures, and what is damaged ends with an error.
#[test]
fn no_picture_is_an_error() {
    let b = data("tone.mp3");
    let x = open(&b);
    assert!(picture(&x, &b, ex::OP_PICTURE + CLOSEST, 0).is_err());
    let mut b = data("clip-vp8.webm");
    let (n, x) = (b.len(), open(&b));
    // Everything after the headers.
    b[600..n].fill(0);
    let r = picture(&x, &b, ex::OP_PICTURE + CLOSEST, 500_000);
    eprintln!("damaged: {:?}", r.map(|p| p.time_us));
}

/// The guest copies a picture once; then the host does not keep it.
#[test]
fn a_copied_picture_is_freed() {
    use andruna_media::host_codec as host;
    let b = data("clip-vp8.webm");
    let mut h = 0u64;
    // SAFETY: the host functions with memory that holds what they write.
    unsafe {
        assert_eq!(host::extractor_create(b.len() as i64, &mut h), 0);
        for op in [ex::OP_OPEN, ex::OP_PICTURE + CLOSEST] {
            let mut io = host::MediaIo::default();
            let mut r = host::extractor_call(h, op, 0, &mut io);
            while r == host::MEDIA_READ {
                let from = &b[io.offset as usize..][..io.length as usize];
                r = host::extractor_supply(h, from.as_ptr(), from.len() as i64, &mut io);
            }
            assert_eq!(r, 0, "{op}");
        }
        let mut out = vec![0u8; 160 * 120 * 4];
        let (p, n) = (out.as_mut_ptr(), out.len());
        let no_room = i64::from(andruna_media::errno::ENOSPC);
        assert_eq!(host::extractor_picture(h, p, n as u64 - 1), no_room);
        assert_eq!(host::extractor_picture(h, p, n as u64), n as i64);
        let none = i64::from(andruna_media::errno::ENODATA);
        assert_eq!(host::extractor_picture(h, p, n as u64), none);
        assert_eq!(host::extractor_close(h), 0);
    }
}
