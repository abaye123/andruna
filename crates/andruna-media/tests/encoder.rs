//! MediaCodec's encoders (Windows' H.264 and AAC): what is encoded here is
//! decoded again and compared.

use std::time::Duration;

use andruna_media::codec::{Codec, FLAG_CODEC_CONFIG, FLAG_END_OF_STREAM, FLAG_KEY_FRAME, Out};
use andruna_media::errno;
use andruna_media::mformat::{self as mf, Format, Value};

const W: usize = 320;
const H: usize = 240;

/// (time, flags, data) of every buffer, and the output format.
type Buffers = Vec<(i64, i32, Vec<u8>)>;

fn drain(c: &Codec) -> (Format, Buffers) {
    let (mut fmt, mut out) = (None, Vec::new());
    loop {
        match c.dequeue(Duration::from_secs(20)).unwrap() {
            Some(Out::FormatChanged(f)) => {
                assert!(out.is_empty(), "the format comes first, and once");
                fmt = Some(f);
            }
            Some(Out::Frame { flags, .. }) if flags & FLAG_END_OF_STREAM != 0 => break,
            Some(Out::Frame {
                data,
                time_us,
                flags,
            }) => out.push((time_us, flags, data)),
            None => panic!("no end of stream"),
        }
    }
    (fmt.expect("an output format"), out)
}

fn video_format(color: i32) -> Format {
    let mut f = Format::new();
    f.set_str(mf::MIME, "video/avc");
    f.set_int(mf::WIDTH, W as i32);
    f.set_int(mf::HEIGHT, H as i32);
    f.set_int(mf::BIT_RATE, 2_000_000);
    f.set_int(mf::FRAME_RATE, 25);
    f.set_int(mf::I_FRAME_INTERVAL, 1);
    f.set_int(mf::COLOR_FORMAT, color);
    f
}

/// Picture `n`: a gradient that moves, over two flat colours.
fn picture(n: usize, planar: bool) -> Vec<u8> {
    let mut v = Vec::with_capacity(W * H * 3 / 2);
    for y in 0..H {
        v.extend((0..W).map(|x| (32 + (x / 2 + y / 4 + 2 * n) % 180) as u8));
    }
    let left = |i: usize| i < W / 4;
    if planar {
        for (a, b) in [(90, 160), (170, 100)] {
            for _ in 0..H / 2 {
                v.extend((0..W / 2).map(|i| if left(i) { a } else { b }));
            }
        }
    } else {
        for _ in 0..H / 2 {
            v.extend((0..W / 2).flat_map(|i| if left(i) { [90, 170] } else { [160, 100] }));
        }
    }
    v
}

fn encode(color: i32, frames: usize, at: impl Fn(usize, &Codec)) -> (Format, Buffers) {
    let c = Codec::create("video/avc", false, true).unwrap();
    assert_eq!(c.info.name, "c2.andruna.avc.encoder");
    c.configure(video_format(color)).unwrap();
    let planar = color == 19;
    for n in 0..frames {
        at(n, &c);
        c.queue(picture(n, planar), 1_000_000 + n as i64 * 40_000, 0)
            .unwrap();
    }
    c.queue(Vec::new(), 0, FLAG_END_OF_STREAM).unwrap();
    drain(&c)
}

#[test]
fn pictures_survive_encoding_and_decoding() {
    for color in [mf::COLOR_FORMAT_NV12, 19] {
        let (f, b) = encode(color, 60, |_, _| {});
        assert_eq!(f.str(mf::MIME), Some("video/avc"));
        let (sps, pps) = (f.bytes("csd-0").unwrap(), f.bytes("csd-1").unwrap());
        assert!(sps.starts_with(&[0, 0, 0, 1, 0x67]), "{sps:x?}");
        assert!(pps.starts_with(&[0, 0, 0, 1, 0x68]), "{pps:x?}");
        assert_eq!(b[0].1, FLAG_CODEC_CONFIG);
        assert_eq!(b[0].2, [sps, pps].concat());
        let frames = &b[1..];
        assert_eq!(frames.len(), 60);
        for (n, (t, flags, data)) in frames.iter().enumerate() {
            assert_eq!(*t, 1_000_000 + n as i64 * 40_000);
            // A key frame each second (25 frames), and IDR units say so.
            let key = flags & FLAG_KEY_FRAME != 0;
            assert_eq!(key, n % 25 == 0, "frame {n}");
            let units = andruna_media::mtype::nal_units(data);
            let idr = units.iter().any(|u| u[0] & 0x1f == 5);
            assert_eq!(idr, key, "frame {n}");
            // The parameter sets came once, before the frames.
            assert!(!units.iter().any(|u| matches!(u[0] & 0x1f, 7 | 8)));
        }
        let d = Codec::create("video/avc", false, false).unwrap();
        d.configure(f).unwrap();
        for (t, flags, data) in frames {
            d.queue(data.clone(), *t, *flags).unwrap();
        }
        d.queue(Vec::new(), 0, FLAG_END_OF_STREAM).unwrap();
        let (df, back) = drain(&d);
        assert_eq!(back.len(), 60);
        let stride = df.int(mf::STRIDE).unwrap() as usize;
        let slice = df.int(mf::SLICE_HEIGHT).unwrap() as usize;
        for n in [0, 1, 30, 59] {
            let want = picture(n, false);
            let mut sum = 0u64;
            for y in 0..H * 3 / 2 {
                let row = if y < H { y } else { slice + y - H };
                let got = &back[n].2[row * stride..][..W];
                sum += got
                    .iter()
                    .zip(&want[y * W..])
                    .map(|(a, b)| u64::from(a.abs_diff(*b)))
                    .sum::<u64>();
            }
            let mean = sum as f64 / want.len() as f64;
            assert!(
                mean < 4.0,
                "color {color} frame {n}: mean difference {mean}"
            );
        }
    }
}

#[test]
fn an_app_can_ask_for_a_key_frame() {
    let (_, b) = encode(mf::COLOR_FORMAT_NV12, 20, |n, c| {
        if n == 10 {
            let mut p = Format::new();
            p.set_int(mf::REQUEST_SYNC, 0);
            c.set_parameters(p);
        }
    });
    let keys: Vec<usize> = b[1..]
        .iter()
        .enumerate()
        .filter(|(_, x)| x.1 & FLAG_KEY_FRAME != 0)
        .map(|(n, _)| n)
        .collect();
    assert_eq!(keys, [0, 10]);
}

#[test]
fn an_encoder_without_input_ends() {
    for f in [video_format(mf::COLOR_FORMAT_NV12), audio_format(48_000, 2)] {
        let c = Codec::create(f.str(mf::MIME).unwrap(), false, true).unwrap();
        c.configure(f).unwrap();
        c.queue(Vec::new(), 0, FLAG_END_OF_STREAM).unwrap();
        assert!(drain(&c).1.is_empty());
    }
}

#[test]
fn formats_the_encoder_does_not_take_are_refused() {
    let with = |k: &str, v: i32| {
        let mut f = video_format(mf::COLOR_FORMAT_NV12);
        f.set(k, Value::Int(v));
        Codec::create("video/avc", false, true)
            .unwrap()
            .configure(f)
            .err()
    };
    assert_eq!(with(mf::WIDTH, 320), None);
    assert_eq!(with(mf::WIDTH, 0), Some(errno::EINVAL));
    assert_eq!(with(mf::WIDTH, 321), Some(errno::EOPNOTSUPP));
    assert_eq!(with(mf::WIDTH, 8192), Some(errno::EOPNOTSUPP));
    assert_eq!(with(mf::BIT_RATE, 0), Some(errno::EINVAL));
    assert_eq!(with(mf::FRAME_RATE, 0), Some(errno::EINVAL));
    assert_eq!(with(mf::COLOR_FORMAT, 1), Some(errno::EOPNOTSUPP));
    let audio = |rate, ch| {
        Codec::create("audio/mp4a-latm", false, true)
            .unwrap()
            .configure(audio_format(rate, ch))
            .err()
    };
    assert_eq!(audio(44_100, 1), None);
    // Never encoded at another rate than the app's.
    assert_eq!(audio(16_000, 1), Some(errno::EOPNOTSUPP));
    assert_eq!(audio(48_000, 6), Some(errno::EOPNOTSUPP));
    // A picture shorter than its layout ends the codec with an error.
    let c = Codec::create("video/avc", false, true).unwrap();
    c.configure(video_format(mf::COLOR_FORMAT_NV12)).unwrap();
    c.queue(vec![0; W * H], 0, 0).unwrap();
    assert_eq!(
        c.dequeue(Duration::from_secs(10)).err(),
        Some(errno::EINVAL)
    );
}

fn audio_format(rate: i32, channels: i32) -> Format {
    let mut f = Format::new();
    f.set_str(mf::MIME, "audio/mp4a-latm");
    f.set_int(mf::SAMPLE_RATE, rate);
    f.set_int(mf::CHANNEL_COUNT, channels);
    f.set_int(mf::BIT_RATE, 128_000);
    f.set_int(mf::AAC_PROFILE, 2);
    f
}

#[test]
fn a_tone_survives_encoding_and_decoding() {
    for (rate, ch) in [(44_100, 1), (48_000, 2)] {
        let c = Codec::create("audio/mp4a-latm", false, true).unwrap();
        c.configure(audio_format(rate, ch)).unwrap();
        // One second of 1 kHz, in buffers of 1000 frames.
        let pcm: Vec<u8> = (0..rate)
            .flat_map(|n| {
                let v = (f64::from(n) * 1000.0 * std::f64::consts::TAU / f64::from(rate)).sin();
                let s = ((v * 12_000.0) as i16).to_le_bytes();
                std::iter::repeat_n(s, ch as usize).flatten()
            })
            .collect();
        for (k, b) in pcm.chunks(1000 * 2 * ch as usize).enumerate() {
            c.queue(b.to_vec(), k as i64 * 1_000_000_000 / i64::from(rate), 0)
                .unwrap();
        }
        c.queue(Vec::new(), 1_000_000, FLAG_END_OF_STREAM).unwrap();
        let (f, b) = drain(&c);
        assert_eq!(b[0].1, FLAG_CODEC_CONFIG);
        assert_eq!(Some(&b[0].2[..]), f.bytes("csd-0"));
        // 1024 frames each, in order.
        let n = b.len() - 1;
        let want = rate as usize / 1024;
        assert!((want..want + 4).contains(&n), "{n} frames");
        assert!(b[1..].windows(2).all(|w| w[0].0 < w[1].0));
        let d = Codec::create("audio/mp4a-latm", false, false).unwrap();
        d.configure(f).unwrap();
        for (t, _, data) in &b[1..] {
            d.queue(data.clone(), *t, FLAG_KEY_FRAME).unwrap();
        }
        d.queue(Vec::new(), 0, FLAG_END_OF_STREAM).unwrap();
        let (df, back) = drain(&d);
        assert_eq!(df.int(mf::SAMPLE_RATE), Some(rate));
        assert_eq!(df.int(mf::CHANNEL_COUNT), Some(ch));
        let left: Vec<i16> = back
            .iter()
            .flat_map(|b| b.2.chunks_exact(2 * ch as usize))
            .map(|c| i16::from_le_bytes([c[0], c[1]]))
            .collect();
        // The middle half second: 1000 rising zero crossings a second.
        let mid = &left[rate as usize / 4..rate as usize * 3 / 4];
        let up = mid.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count();
        assert!((499..=501).contains(&up), "{up} periods in half a second");
        let peak = mid.iter().map(|v| v.unsigned_abs()).max().unwrap();
        assert!((11_000..13_500).contains(&peak), "peak {peak}");
    }
}

/// Encoded pictures and sound in one file, read back by the extractor.
#[test]
fn a_muxed_file_has_every_sample_at_its_time() {
    use andruna_media::extractor::{self as ex, Extractor};
    use andruna_media::mux::{Muxer, OUTPUT_MPEG_4};

    let (vf, video) = encode(mf::COLOR_FORMAT_NV12, 50, |_, _| {});
    let c = Codec::create("audio/mp4a-latm", false, true).unwrap();
    c.configure(audio_format(48_000, 2)).unwrap();
    for k in 0..48 {
        // Two seconds, from the same start as the pictures.
        c.queue(vec![0; 2000 * 4], 1_000_000 + k * 2000 * 1000 / 48, 0)
            .unwrap();
    }
    c.queue(Vec::new(), 0, FLAG_END_OF_STREAM).unwrap();
    let (af, audio) = drain(&c);

    let mut m = Muxer::new(OUTPUT_MPEG_4).unwrap();
    assert_eq!(m.add_track(vf.clone()), Ok(0));
    assert_eq!(m.add_track(af.clone()), Ok(1));
    m.set_rotation(90).unwrap();
    m.start().unwrap();
    let mut both: Vec<_> = video.iter().map(|b| (0, b)).collect();
    both.extend(audio.iter().map(|b| (1, b)));
    both.sort_by_key(|(_, b)| b.0);
    for (t, (time, flags, data)) in &both {
        m.write(*t, data, *time, *flags).unwrap();
    }
    m.stop().unwrap();
    let mut file = Vec::new();
    for w in m.take() {
        let (at, end) = (w.offset as usize, w.offset as usize + w.data.len());
        file.resize(file.len().max(end), 0);
        file[at..end].copy_from_slice(&w.data);
    }

    let x = Extractor::new(file.len() as u64).unwrap();
    assert_eq!(x.run_on(&file, ex::OP_OPEN, 0, 0), 0, "open");
    assert_eq!(x.track_count(), 2);
    let mut back = [Vec::new(), Vec::new()];
    let mut to = Vec::new();
    for t in 0..2 {
        let f = Format::decode(&x.format(t).unwrap()).unwrap();
        let is_video = f.str(mf::MIME) == Some("video/avc");
        if is_video {
            assert_eq!(f.int(mf::WIDTH), Some(W as i32));
            assert_eq!(f.int(mf::HEIGHT), Some(H as i32));
            assert_eq!(f.int(mf::ROTATION), Some(90));
            assert_eq!(f.bytes("csd-0"), vf.bytes("csd-0"));
        } else {
            assert_eq!(f.int(mf::SAMPLE_RATE), Some(48_000));
            assert_eq!(f.bytes("csd-0"), af.bytes("csd-0"));
        }
        to.push(usize::from(!is_video));
        assert_eq!(x.run_on(&file, ex::OP_SELECT, t as i64, 0), 0);
    }
    assert_eq!(x.run_on(&file, ex::OP_PEEK, 0, 0), 0);
    while let Some(s) = x.with_sample(|s| s.cloned()) {
        back[to[s.track as usize]].push(s);
        assert_eq!(x.run_on(&file, ex::OP_ADVANCE, 0, 0), 0);
    }
    for (got, sent) in back.iter().zip([&video[1..], &audio[1..]]) {
        assert_eq!(got.len(), sent.len());
        let start = sent[0].0;
        for (n, (g, s)) in got.iter().zip(sent).enumerate() {
            // The file starts at its first sample.
            let off = (g.time_us - (s.0 - start)).abs();
            assert!(off <= 100, "sample {n}: {} for {}", g.time_us, s.0 - start);
            // Windows' reader puts the parameter sets before key frames.
            assert!(g.data.ends_with(&s.2), "sample {n}");
            let key = g.flags & ex::SAMPLE_FLAG_SYNC != 0;
            assert_eq!(key, s.1 & FLAG_KEY_FRAME != 0, "sample {n}");
        }
    }
}
