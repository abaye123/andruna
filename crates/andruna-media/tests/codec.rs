//! MediaExtractor and MediaCodec on Media Foundation (ADR 0150): a clip
//! made with Windows' encoders (`andruna_media::synth`: H.264 frames whose
//! gray level names them, an AAC tone) and the tone files of `tests/data`
//! go through the extractor (reads served the way guest code serves them)
//! and the decoders; frames, levels, timestamps and tones are checked.

use std::time::Duration;

use andruna_media::codec::{Codec, FLAG_END_OF_STREAM, FLAG_KEY_FRAME, Out};
use andruna_media::extractor::{self as ex, Extractor, Sample};
use andruna_media::mformat::{self as mf, Format};
use andruna_media::{analysis, codecs, errno, synth};

fn data(name: &str) -> Vec<u8> {
    std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/data")
            .join(name),
    )
    .unwrap()
}

/// The clip, made once per test run.
fn clip() -> Vec<u8> {
    static CLIP: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    CLIP.get_or_init(|| {
        let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
        let path = dir.join(format!("andruna-codec-clip-{}.mp4", std::process::id()));
        let p2 = path.clone();
        std::thread::spawn(move || {
            let mf = andruna_media::worker::MfThread::init();
            assert!(mf.ok());
            synth::write_mp4(
                &p2,
                &synth::Clip {
                    width: 160,
                    height: 120,
                    fps: 30,
                    frames: 30,
                    tone_hz: 1000,
                    video: true,
                },
            )
            .expect("Windows' H.264 and AAC encoders write the clip");
        })
        .join()
        .unwrap();
        let v = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        v
    })
    .clone()
}

struct Demuxed {
    formats: Vec<Format>,
    samples: Vec<Sample>,
}

/// Every sample of every track.
fn demux(bytes: &[u8]) -> Demuxed {
    let x = Extractor::new(bytes.len() as u64).unwrap();
    assert_eq!(x.run_on(bytes, ex::OP_OPEN, 0, 0), 0, "open");
    let formats: Vec<Format> = (0..x.track_count())
        .map(|t| Format::decode(&x.format(t).unwrap()).unwrap())
        .collect();
    for t in 0..formats.len() {
        assert_eq!(x.run_on(bytes, ex::OP_SELECT, t as i64, 0), 0);
    }
    assert_eq!(x.run_on(bytes, ex::OP_PEEK, 0, 0), 0);
    let mut samples = Vec::new();
    loop {
        let s = x.with_sample(|s| s.cloned());
        let Some(s) = s else { break };
        samples.push(s);
        assert_eq!(x.run_on(bytes, ex::OP_ADVANCE, 0, 0), 0);
    }
    Demuxed { formats, samples }
}

/// Decodes one track's samples; returns the output format and the frames.
fn decode(format: &Format, samples: &[&Sample]) -> (Format, Vec<(i64, Vec<u8>)>) {
    let mime = format.str(mf::MIME).unwrap();
    let c = Codec::create(mime, false, false).unwrap_or_else(|e| panic!("{mime}: {e}"));
    c.configure(format.clone())
        .unwrap_or_else(|e| panic!("configure {mime}: {e}"));
    for s in samples {
        let key = if s.flags & ex::SAMPLE_FLAG_SYNC != 0 {
            FLAG_KEY_FRAME
        } else {
            0
        };
        c.queue(s.data.clone(), s.time_us, key).unwrap();
    }
    c.queue(Vec::new(), 0, FLAG_END_OF_STREAM).unwrap();
    let mut fmt = None;
    let mut frames = Vec::new();
    loop {
        match c.dequeue(Duration::from_secs(10)).unwrap() {
            Some(Out::FormatChanged(f)) => fmt = Some(f),
            Some(Out::Frame {
                data,
                time_us,
                flags,
            }) => {
                assert!(fmt.is_some(), "the format comes before the first frame");
                if flags & FLAG_END_OF_STREAM != 0 {
                    break;
                }
                frames.push((time_us, data));
            }
            None => panic!("{mime}: no end of stream"),
        }
    }
    (fmt.unwrap(), frames)
}

#[test]
fn the_clip_demuxes_into_avc_and_aac() {
    let d = demux(&clip());
    assert_eq!(d.formats.len(), 2);
    let v = d
        .formats
        .iter()
        .position(|f| f.str(mf::MIME) == Some("video/avc"))
        .expect("an AVC track");
    let a = d
        .formats
        .iter()
        .position(|f| f.str(mf::MIME) == Some("audio/mp4a-latm"))
        .expect("an AAC track");
    let vf = &d.formats[v];
    assert_eq!(
        (vf.int(mf::WIDTH), vf.int(mf::HEIGHT)),
        (Some(160), Some(120))
    );
    assert!(
        vf.bytes("csd-0").unwrap().starts_with(&[0, 0, 0, 1, 0x67]),
        "SPS with a start code"
    );
    assert!(
        vf.bytes("csd-1").unwrap().starts_with(&[0, 0, 0, 1, 0x68]),
        "PPS with a start code"
    );
    let af = &d.formats[a];
    assert_eq!(af.int(mf::SAMPLE_RATE), Some(48_000));
    assert_eq!(af.int(mf::CHANNEL_COUNT), Some(1));
    assert_eq!(af.bytes("csd-0").map(<[u8]>::len), Some(2));
    let dur = vf.long(mf::DURATION).unwrap();
    assert!((900_000..=1_100_000).contains(&dur), "duration {dur}");
    let video: Vec<&Sample> = d.samples.iter().filter(|s| s.track == v as i32).collect();
    assert_eq!(video.len(), 30);
    // The clip has one key frame, its first.
    for (n, s) in video.iter().enumerate() {
        assert_eq!(s.flags & ex::SAMPLE_FLAG_SYNC != 0, n == 0, "sample {n}");
    }
    for s in &video {
        let d = &s.data;
        assert!(
            d.starts_with(&[0, 0, 0, 1]) || d.starts_with(&[0, 0, 1]),
            "Annex B samples"
        );
    }
    // Interleaved by time across the tracks.
    let audio: Vec<&Sample> = d.samples.iter().filter(|s| s.track == a as i32).collect();
    assert!(audio.len() > 40);
}

#[test]
fn h264_frames_decode_with_their_levels_and_times() {
    let d = demux(&clip());
    let v = d
        .formats
        .iter()
        .position(|f| f.str(mf::MIME) == Some("video/avc"))
        .unwrap();
    let samples: Vec<&Sample> = d.samples.iter().filter(|s| s.track == v as i32).collect();
    let (fmt, frames) = decode(&d.formats[v], &samples);
    assert_eq!(fmt.int(mf::COLOR_FORMAT), Some(mf::COLOR_FORMAT_NV12));
    let w = fmt.int(mf::WIDTH).unwrap() as usize;
    let stride = fmt.int(mf::STRIDE).unwrap() as usize;
    assert!(w >= 160 && stride >= w);
    assert_eq!(fmt.int(mf::CROP_RIGHT), Some(159));
    assert_eq!(fmt.int(mf::CROP_BOTTOM), Some(119));
    assert_eq!(frames.len(), 30);
    for (i, (t, data)) in frames.iter().enumerate() {
        let want_t = i as i64 * 1_000_000 / 30;
        assert!((t - want_t).abs() <= 1_000, "frame {i} at {t} us");
        // The mean luma of the picture's middle names the frame.
        let mut sum = 0u64;
        let mut n = 0u64;
        for y in 40..80 {
            for x in 40..120 {
                sum += u64::from(data[y * stride + x]);
                n += 1;
            }
        }
        let mean = sum as f32 / n as f32;
        let want = synth::luma(i as u32);
        assert!(
            (mean - want).abs() < 2.5,
            "frame {i}: luma {mean}, wanted {want}"
        );
    }
}

fn check_tone(name: &str, fmt: &Format, frames: &[(i64, Vec<u8>)]) {
    let rate = fmt.int(mf::SAMPLE_RATE).unwrap() as u32;
    let ch = fmt.int(mf::CHANNEL_COUNT).unwrap() as usize;
    let mono: Vec<f32> = frames
        .iter()
        .flat_map(|(_, d)| {
            d.chunks_exact(2 * ch)
                .map(|c| f32::from(i16::from_le_bytes([c[0], c[1]])) / 32768.0)
                .collect::<Vec<_>>()
        })
        .collect();
    let ms = mono.len() as u64 * 1000 / u64::from(rate);
    let f = analysis::frequency(&mono, rate).unwrap_or(0.0);
    println!(
        "{name}: {rate} Hz, {ch} ch, {ms} ms, {f:.1} Hz, {} buffers",
        frames.len()
    );
    assert!((f - 1000.0).abs() < 5.0, "{name}: {f} Hz");
    // Output times rise.
    assert!(frames.windows(2).all(|w| w[1].0 >= w[0].0), "{name}: times");
}

#[test]
fn aac_of_the_clip_decodes_to_the_tone() {
    let d = demux(&clip());
    let a = d
        .formats
        .iter()
        .position(|f| f.str(mf::MIME) == Some("audio/mp4a-latm"))
        .unwrap();
    let samples: Vec<&Sample> = d.samples.iter().filter(|s| s.track == a as i32).collect();
    let (fmt, frames) = decode(&d.formats[a], &samples);
    check_tone("clip", &fmt, &frames);
}

#[test]
fn tone_files_demux_and_decode() {
    for (name, mime) in [
        ("tone.m4a", "audio/mp4a-latm"),
        ("tone.aac", "audio/mp4a-latm"),
        ("tone.mp3", "audio/mpeg"),
        ("tone.flac", "audio/flac"),
        ("tone.ogg", "audio/vorbis"),
        ("tone.opus", "audio/opus"),
    ] {
        let d = demux(&data(name));
        assert_eq!(d.formats.len(), 1, "{name}");
        assert_eq!(
            d.formats[0].str(mf::MIME),
            Some(mime),
            "{name}: {:?}",
            d.formats[0]
        );
        let dur = d.formats[0].long(mf::DURATION).unwrap_or(0);
        assert!((400_000..=700_000).contains(&dur), "{name}: duration {dur}");
        let s: Vec<&Sample> = d.samples.iter().collect();
        assert!(
            s.windows(2).all(|w| w[1].time_us >= w[0].time_us),
            "{name}: sample times"
        );
        let (fmt, frames) = decode(&d.formats[0], &s);
        check_tone(name, &fmt, &frames);
    }
}

#[test]
fn seeking_goes_to_a_sync_sample_before() {
    let bytes = clip();
    let x = Extractor::new(bytes.len() as u64).unwrap();
    assert_eq!(x.run_on(&bytes, ex::OP_OPEN, 0, 0), 0);
    let v = (0..x.track_count())
        .find(|&t| {
            Format::decode(&x.format(t).unwrap()).unwrap().str(mf::MIME) == Some("video/avc")
        })
        .unwrap();
    assert_eq!(x.run_on(&bytes, ex::OP_SELECT, v as i64, 0), 0);
    assert_eq!(x.run_on(&bytes, ex::OP_SEEK, 500_000, 0), 0);
    assert_eq!(x.run_on(&bytes, ex::OP_PEEK, 0, 0), 0);
    let s = x.with_sample(|s| s.cloned()).unwrap();
    assert!(s.time_us <= 500_000, "{}", s.time_us);
    assert!(s.flags & ex::SAMPLE_FLAG_SYNC != 0);
}

#[test]
fn unknown_types_have_no_codec() {
    assert_eq!(
        Codec::create("video/x-andruna-none", false, false).err(),
        Some(errno::ENOENT)
    );
    assert_eq!(
        Codec::create("c2.andruna.none.decoder", true, false).err(),
        Some(errno::ENOENT)
    );
    assert_eq!(
        Codec::create("video/mpeg2", false, true).err(),
        Some(errno::ENOENT)
    );
    assert!(codecs::find("video/avc", false, false).is_some());
}
