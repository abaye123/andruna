//! VP8, VP9 and AV1 decoded in the process (ADR 0257): every picture is the
//! one FFmpeg decodes from the same file (`tests/data/make.py`), also after
//! a flush, with two decoders at once, and with damaged streams.

use std::time::Duration;

use andruna_media::codec::{Codec, FLAG_CODEC_CONFIG, FLAG_END_OF_STREAM, Out};
use andruna_media::codecs;
use andruna_media::extractor::{self as ex, Extractor};
use andruna_media::mformat::{self as mf, Format};

fn data(name: &str) -> Vec<u8> {
    std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/data")
            .join(name),
    )
    .unwrap()
}

/// The frames of an IVF file.
fn ivf(b: &[u8]) -> Vec<Vec<u8>> {
    let mut at = usize::from(u16::from_le_bytes([b[6], b[7]]));
    let mut v = Vec::new();
    while at + 12 <= b.len() {
        let n = u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) as usize;
        v.push(b[at + 12..at + 12 + n].to_vec());
        at += 12 + n;
    }
    v
}

struct Clip {
    name: String,
    mime: &'static str,
    width: i32,
    height: i32,
    count: usize,
    hash: u64,
    frames: Vec<Vec<u8>>,
}

fn clips() -> Vec<Clip> {
    let table = String::from_utf8(data("video.txt")).unwrap();
    let clips: Vec<Clip> = table
        .lines()
        .map(|l| {
            let f: Vec<&str> = l.split(' ').collect();
            Clip {
                name: f[0].into(),
                mime: match &f[0][..3] {
                    "vp8" => "video/x-vnd.on2.vp8",
                    "vp9" => "video/x-vnd.on2.vp9",
                    _ => "video/av01",
                },
                width: f[1].parse().unwrap(),
                height: f[2].parse().unwrap(),
                count: f[3].parse().unwrap(),
                hash: u64::from_str_radix(f[4], 16).unwrap(),
                frames: ivf(&data(&format!("{}.ivf", f[0]))),
            }
        })
        .collect();
    assert_eq!(clips.len(), 8);
    clips
}

fn open(c: &Clip) -> Codec {
    let codec = Codec::create(c.mime, false, false).unwrap();
    let mut f = Format::new();
    f.set_str(mf::MIME, c.mime);
    f.set_int(mf::WIDTH, c.width);
    f.set_int(mf::HEIGHT, c.height);
    codec.configure(f).unwrap();
    codec
}

/// Queues every frame and the end; the output format, times and hash.
fn play(codec: &Codec, frames: &[Vec<u8>]) -> Result<(Format, Vec<i64>, u64), i32> {
    for (i, f) in frames.iter().enumerate() {
        if codec.queue(f.clone(), i as i64 * 1000, 0).is_err() {
            break; // the error comes with the outputs
        }
    }
    let _ = codec.queue(Vec::new(), 0, FLAG_END_OF_STREAM);
    let (mut fmt, mut times, mut hash) = (codec.output_format(), Vec::new(), 0xcbf2_9ce4_8422_2325);
    loop {
        match codec.dequeue(Duration::from_secs(60))?.expect("an output") {
            Out::FormatChanged(f) => fmt = f,
            Out::Frame { flags, .. } if flags & FLAG_END_OF_STREAM != 0 => break,
            Out::Frame { data, time_us, .. } => {
                times.push(time_us);
                for b in data {
                    hash = (hash ^ u64::from(b)).wrapping_mul(0x100_0000_01b3);
                }
            }
        }
    }
    Ok((fmt, times, hash))
}

fn check(c: &Clip, codec: &Codec) {
    let (fmt, times, hash) = play(codec, &c.frames).unwrap();
    let n = &c.name;
    assert_eq!(times.len(), c.count, "{n}: pictures");
    assert!(times.windows(2).all(|t| t[0] < t[1]), "{n}: {times:?}");
    assert_eq!(fmt.int(mf::WIDTH), Some(c.width), "{n}");
    assert_eq!(fmt.int(mf::HEIGHT), Some(c.height), "{n}");
    assert_eq!(fmt.int(mf::STRIDE), Some((c.width + 1) & !1), "{n}");
    assert_eq!(fmt.int(mf::SLICE_HEIGHT), Some((c.height + 1) & !1), "{n}");
    assert_eq!(fmt.int(mf::COLOR_FORMAT), Some(mf::COLOR_FORMAT_NV12));
    let standard = if matches!(n.as_str(), "vp9" | "av1") {
        mf::COLOR_STANDARD_BT709
    } else {
        mf::COLOR_STANDARD_BT601_NTSC
    };
    assert_eq!(fmt.int(mf::COLOR_STANDARD), Some(standard), "{n}");
    assert_eq!(fmt.int(mf::COLOR_RANGE), Some(mf::COLOR_RANGE_LIMITED));
    assert_eq!(hash, c.hash, "{n}: the pictures differ");
}

#[test]
fn every_picture_is_the_reference_decoders() {
    for c in clips() {
        let codec = open(&c);
        check(&c, &codec);
        // A decoder that was flushed starts again at a key frame.
        codec.flush();
        check(&c, &codec);
        // Flushed in the middle of the stream, with inputs waiting.
        for f in &c.frames[..7] {
            codec.queue(f.clone(), 0, 0).unwrap();
        }
        codec.flush();
        check(&c, &codec);
    }
}

#[test]
fn several_decoders_run_at_once() {
    let clips = clips();
    std::thread::scope(|s| {
        for c in clips.iter().chain(&clips) {
            s.spawn(|| check(c, &open(c)));
        }
    });
}

#[test]
fn every_pc_lists_them() {
    for mime in ["video/x-vnd.on2.vp8", "video/x-vnd.on2.vp9", "video/av01"] {
        let i = codecs::find(mime, false, false).unwrap();
        assert!(matches!(i.engine, codecs::Engine::Video(_)), "{mime}");
    }
}

/// An `av1C` record as `csd-0` and as a configuration buffer.
#[test]
fn the_configuration_of_av1_is_taken() {
    let clips = clips();
    let c = clips.iter().find(|c| c.name == "av1").unwrap();
    // The first frame starts with a temporal delimiter (12 00) and the
    // sequence header OBU, which the record repeats.
    let f = &c.frames[0];
    assert_eq!(f[..3], [0x12, 0x00, 0x0a]);
    let mut record = vec![0x81, 0, 0x0c, 0];
    record.extend_from_slice(&f[2..4 + usize::from(f[3])]);
    let codec = open(c);
    codec.queue(record, 0, FLAG_CODEC_CONFIG).unwrap();
    check(c, &codec);
    let codec = open(c);
    codec.queue(vec![0x81], 0, FLAG_CODEC_CONFIG).unwrap();
    check(c, &codec);
}

/// A stream whose picture size changes at a key frame.
#[test]
fn a_new_size_is_a_new_format() {
    let clips = clips();
    for (a, b) in [("vp8", "vp8-odd"), ("vp9", "vp9-odd"), ("av1", "av1-odd")] {
        let find = |n| clips.iter().find(|c| c.name == n).unwrap();
        let (a, b) = (find(a), find(b));
        let codec = open(a);
        let both: Vec<_> = a.frames.iter().chain(&b.frames).cloned().collect();
        let (fmt, times, _) = play(&codec, &both).unwrap();
        assert_eq!(times.len(), a.count + b.count);
        assert_eq!(fmt.int(mf::WIDTH), Some(b.width));
        assert_eq!(fmt.int(mf::CROP_BOTTOM), Some(b.height - 1));
    }
}

/// Damaged data ends in pictures or an error, never in a crash or a wait
/// without end, and the decoder works again after a flush.
#[test]
fn damaged_streams_do_no_harm() {
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut next = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    let (mut errors, mut runs) = (0, 0);
    for c in clips() {
        let codec = open(&c);
        for round in 0..40 {
            let mut frames = c.frames[..8].to_vec();
            let i = next(frames.len());
            let f = &mut frames[i];
            match round % 4 {
                0 => f.truncate(next(f.len())),
                1 => f.fill(next(256) as u8),
                _ => {
                    for _ in 0..1 + next(12) {
                        let at = next(f.len().min(if round % 4 == 2 { 40 } else { f.len() }));
                        f[at] = next(256) as u8;
                    }
                }
            }
            runs += 1;
            errors += usize::from(play(&codec, &frames).is_err());
            codec.flush();
        }
        check(&c, &codec);
    }
    println!("{errors} of {runs} damaged streams were errors");
    assert!(errors > 0 && errors < runs);
}

#[test]
fn a_size_out_of_range_is_refused() {
    for (w, h) in [(0, 10), (-1, 10), (9000, 10), (10, 9000)] {
        let codec = Codec::create("video/av01", false, false).unwrap();
        let mut f = Format::new();
        f.set_int(mf::WIDTH, w);
        f.set_int(mf::HEIGHT, h);
        assert!(codec.configure(f).is_err(), "{w}x{h}");
    }
}

/// Prints how fast each stream decodes (a measure, not a check).
#[test]
fn speed() {
    for c in clips() {
        let codec = open(&c);
        let t = std::time::Instant::now();
        for _ in 0..10 {
            play(&codec, &c.frames).unwrap();
            codec.flush();
        }
        let pixels = (c.width * c.height) as f64 * (c.count * 10) as f64;
        let rate = pixels / t.elapsed().as_secs_f64();
        println!(
            "{}: {:.0} million pixels a second, {:.0} pictures of 1920x1080",
            c.name,
            rate / 1e6,
            rate / f64::from(1920 * 1080)
        );
    }
}

/// Files as apps open them: MediaExtractor's track goes into the decoder.
#[test]
fn webm_and_mp4_files_play() {
    for (name, mime) in [
        ("clip-vp8.webm", "video/x-vnd.on2.vp8"),
        ("clip-vp9.webm", "video/x-vnd.on2.vp9"),
        ("clip-vp9.mp4", "video/x-vnd.on2.vp9"),
        ("clip-av1.webm", "video/av01"),
        ("clip-av1.mp4", "video/av01"),
    ] {
        let bytes = data(name);
        let x = Extractor::new(bytes.len() as u64).unwrap();
        assert_eq!(x.run_on(&bytes, ex::OP_OPEN, 0, 0), 0, "{name}");
        assert_eq!(x.track_count(), 1, "{name}");
        let format = Format::decode(&x.format(0).unwrap()).unwrap();
        assert_eq!(format.str(mf::MIME), Some(mime), "{name}");
        assert_eq!(x.run_on(&bytes, ex::OP_SELECT, 0, 0), 0);
        assert_eq!(x.run_on(&bytes, ex::OP_PEEK, 0, 0), 0);
        let (mut frames, mut keys) = (Vec::new(), Vec::new());
        while let Some(s) = x.with_sample(|s| s.cloned()) {
            if s.flags & ex::SAMPLE_FLAG_SYNC != 0 {
                keys.push(frames.len());
            }
            frames.push(s.data);
            assert_eq!(x.run_on(&bytes, ex::OP_ADVANCE, 0, 0), 0);
        }
        assert_eq!(frames.len(), 30, "{name}");
        assert_eq!(keys, [0, 15], "{name}: frames to start at");
        let codec = Codec::create(mime, false, false).unwrap();
        codec.configure(format).unwrap();
        let (fmt, times, _) = play(&codec, &frames).unwrap();
        assert_eq!(times.len(), 30, "{name}");
        assert_eq!(fmt.int(mf::WIDTH), Some(160), "{name}");
        // Every place to start at does start.
        codec.flush();
        assert_eq!(play(&codec, &frames[15..]).unwrap().1.len(), 15, "{name}");
    }
}
