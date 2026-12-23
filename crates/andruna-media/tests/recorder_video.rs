//! MediaRecorder with a video source (ADR 0259): encoded pictures and the
//! sound of a source in one file, read back with Windows' reader.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use andruna_media::codec::{Codec as MediaCodec, FLAG_END_OF_STREAM, Out};
use andruna_media::errno;
use andruna_media::extractor::Extractor;
use andruna_media::mformat::{self as mf, Format};
use andruna_media::movie::VideoConfig;
use andruna_media::recorder::{
    Codec, Container, INFO_MAX_DURATION_REACHED, Recorder, RecorderConfig, Source, params,
};

const W: usize = 160;
const H: usize = 120;

/// Silence in real time.
#[derive(Default)]
struct Quiet(AtomicBool);

impl Source for Quiet {
    fn start(&self) -> i32 {
        self.0.store(true, Ordering::SeqCst);
        0
    }
    fn stop(&self) {
        self.0.store(false, Ordering::SeqCst);
    }
    fn read(&self, dst: &mut [u8], timeout: Duration) -> Result<usize, i32> {
        std::thread::sleep(timeout);
        if !self.0.load(Ordering::SeqCst) {
            return Ok(0);
        }
        dst.fill(0);
        Ok(dst.len() / 2)
    }
}

/// `n` encoded pictures 40 ms apart, and the encoder's output format.
fn pictures(n: usize) -> (Format, Vec<(i64, i32, Vec<u8>)>) {
    let mut f = Format::new();
    f.set_str(mf::MIME, "video/avc");
    f.set_int(mf::WIDTH, W as i32);
    f.set_int(mf::HEIGHT, H as i32);
    f.set_int(mf::BIT_RATE, 500_000);
    f.set_int(mf::FRAME_RATE, 25);
    f.set_int(mf::I_FRAME_INTERVAL, 1);
    f.set_int(mf::COLOR_FORMAT, mf::COLOR_FORMAT_NV12);
    let c = MediaCodec::create("video/avc", false, true).unwrap();
    c.configure(f).unwrap();
    for k in 0..n {
        let mut p = vec![(40 + 5 * (k % 30)) as u8; W * H];
        p.resize(W * H * 3 / 2, 128);
        c.queue(p, k as i64 * 40_000, 0).unwrap();
    }
    c.queue(Vec::new(), 0, FLAG_END_OF_STREAM).unwrap();
    let (mut fmt, mut out) = (None, Vec::new());
    loop {
        match c.dequeue(Duration::from_secs(20)).unwrap() {
            Some(Out::FormatChanged(f)) => fmt = Some(f),
            Some(Out::Frame { flags, .. }) if flags & FLAG_END_OF_STREAM != 0 => break,
            Some(Out::Frame {
                data,
                time_us,
                flags,
            }) => out.push((time_us, flags, data)),
            None => panic!("no end of stream"),
        }
    }
    (fmt.unwrap(), out)
}

fn config(silent: bool) -> RecorderConfig {
    RecorderConfig {
        output_format: 2,
        audio_encoder: 3,
        video: Some(VideoConfig {
            rotation: 90,
            location: Some((317_683, 352_137)),
        }),
        silent,
        ..Default::default()
    }
}

/// Does the writes there are, as the guest does on the app's file.
fn write_out(r: &Recorder, file: &mut Vec<u8>) {
    let mut buf = [0u8; 5000];
    loop {
        let (n, at) = r.take(&mut buf);
        if n == 0 {
            return;
        }
        let (at, end) = (at as usize, at as usize + n);
        assert!(at <= file.len(), "no hole");
        file.resize(file.len().max(end), 0);
        file[at..end].copy_from_slice(&buf[..n]);
    }
}

/// (type, rotation, times of its samples) of each track.
fn read(file: &[u8]) -> Vec<(String, Option<i32>, Vec<i64>)> {
    use andruna_media::extractor as ex;
    let x = Extractor::new(file.len() as u64).unwrap();
    assert_eq!(x.run_on(file, ex::OP_OPEN, 0, 0), 0, "open");
    let mut tracks = Vec::new();
    for t in 0..x.track_count() {
        let f = Format::decode(&x.format(t).unwrap()).unwrap();
        let mime = f.str(mf::MIME).unwrap().to_string();
        tracks.push((mime, f.int(mf::ROTATION), Vec::new()));
        assert_eq!(x.run_on(file, ex::OP_SELECT, t as i64, 0), 0);
    }
    assert_eq!(x.run_on(file, ex::OP_PEEK, 0, 0), 0);
    while let Some((t, us)) = x.with_sample(|s| s.map(|s| (s.track, s.time_us))) {
        tracks[t as usize].2.push(us);
        assert_eq!(x.run_on(file, ex::OP_ADVANCE, 0, 0), 0);
    }
    tracks.sort();
    tracks
}

fn near(times: &[i64], step: i64, what: &str) {
    for (n, t) in times.iter().enumerate() {
        let want = n as i64 * step;
        assert!((t - want).abs() <= 100, "{what} {n}: {t} for {want}");
    }
}

#[test]
fn sound_and_pictures_are_one_file_also_before_stop() {
    let (fmt, video) = pictures(60);
    let p = params(Codec::Aac, 48_000, 1, 96_000);
    let r = Recorder::with_source(
        Box::new(Quiet::default()),
        Container::Mpeg4,
        Codec::Aac,
        p,
        &config(false),
    )
    .unwrap();
    assert_eq!(r.start(), 0);
    // Sound comes before the first picture is encoded.
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(r.video(&video[0].2, 0, 1), Err(errno::EINVAL), "no format");
    r.video_format(fmt).unwrap();
    let mut file = Vec::new();
    for (k, (time, flags, data)) in video.iter().enumerate() {
        r.video(data, *time, *flags).unwrap();
        std::thread::sleep(Duration::from_millis(40));
        if k % 5 == 0 {
            write_out(&r, &mut file);
        }
    }
    // The process ends here: what is in the file plays.
    write_out(&r, &mut file);
    let cut = read(&file);
    assert_eq!(cut[0].0, "audio/mp4a-latm");
    assert_eq!(cut[1].0, "video/avc");
    assert!(cut[0].2.len() > 60, "{} sound frames", cut[0].2.len());
    assert!(cut[1].2.len() >= 25, "{} pictures", cut[1].2.len());
    near(&cut[1].2, 40_000, "picture of a cut file");

    let len = r.stop().unwrap();
    write_out(&r, &mut file);
    assert_eq!(file.len() as u64, len);
    let whole = read(&file);
    // The config buffer is no picture.
    assert_eq!(whole[1].2.len(), 60);
    assert_eq!(whole[1].1, Some(90));
    near(&whole[1].2, 40_000, "picture");
    near(&whole[0].2, 1_024_000_000 / 48_000, "sound frame");
    let end = *whole[0].2.last().unwrap();
    assert!((1_500_000..4_000_000).contains(&end), "sound ends at {end}");
}

#[test]
fn a_video_may_have_no_sound_and_ends_at_its_limit() {
    let (fmt, video) = pictures(60);
    let cfg = RecorderConfig {
        max_duration_ms: 1000,
        ..config(true)
    };
    let r = Recorder::prepare(&cfg).unwrap();
    assert_eq!(r.start(), 0);
    r.video_format(fmt).unwrap();
    for (time, flags, data) in &video {
        r.video(data, *time, *flags).unwrap();
    }
    assert_eq!(
        r.next_event(Duration::from_secs(1)),
        INFO_MAX_DURATION_REACHED
    );
    assert_eq!(r.next_event(Duration::ZERO), 0, "told once");
    let len = r.stop().unwrap();
    let mut file = Vec::new();
    write_out(&r, &mut file);
    assert_eq!(file.len() as u64, len);
    let t = read(&file);
    assert_eq!(t.len(), 1);
    assert_eq!(t[0].2.len(), 26, "up to the one at a second");
}

#[test]
fn the_size_limit_holds_for_the_whole_file() {
    let (fmt, video) = pictures(60);
    let all: usize = video.iter().map(|v| v.2.len()).sum();
    let limit = all as i64 / 2 + 3000;
    let cfg = RecorderConfig {
        max_file_bytes: limit,
        ..config(true)
    };
    let r = Recorder::prepare(&cfg).unwrap();
    r.video_format(fmt).unwrap();
    for (time, flags, data) in &video {
        r.video(data, *time, *flags).unwrap();
    }
    let len = r.stop().unwrap() as i64;
    let largest = video.iter().map(|v| v.2.len()).max().unwrap() as i64;
    assert!(len <= limit + largest, "{len} for {limit}");
    assert!(len > limit / 2, "{len} for {limit}");
}

#[test]
fn a_recording_without_a_picture_fails_at_stop() {
    let r = Recorder::prepare(&config(true)).unwrap();
    assert_eq!(r.start(), 0);
    assert_eq!(r.stop(), Err(errno::ENODATA));
    // A container without video, and no rotation by 45 degrees.
    let mut c = config(true);
    c.output_format = 6;
    assert_eq!(Recorder::prepare(&c).err(), Some(errno::EOPNOTSUPP));
    let mut c = config(true);
    c.video = Some(VideoConfig {
        rotation: 45,
        location: None,
    });
    assert_eq!(Recorder::prepare(&c).err(), Some(errno::EINVAL));
}
