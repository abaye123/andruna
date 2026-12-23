//! `andruna-audio`: Andruna's audio streams from the command line, for
//! checks and measurements on a real machine.
//!
//! ```text
//! andruna-audio devices
//! andruna-audio tone [--hz 440] [--ms 600] [--rate 0] [--amp 0.1] [--low-latency] [--check]
//! andruna-audio latency [--rounds 10] [--rate 0] [--normal]
//! andruna-audio volume
//! andruna-audio record [--ms 10000]
//! andruna-audio capture [--ms 500] [--open-only]
//! andruna-audio clip <out.mp4> [--width 160] [--height 120] [--fps 30] [--frames 30] [--hz 1000]
//! ```
//!
//! `tone --check` captures the default output by loopback while playing
//! and prints the frequency and level that reached the mix. `latency`
//! writes clicks the way a callback-driven low-latency client does (one
//! period whenever one period of room opens) and measures, by loopback,
//! the time from the write to the click in Windows' mix. `record` captures
//! the default output by loopback and lists the sounds it heard (start,
//! length, frequency), for checking what an app plays. `capture` opens the
//! default microphone and prints the level it heard, or the error; with
//! `--open-only` it holds the stream open and never starts it. `clip`
//! writes a test clip with Windows' encoders (ADR 0150): H.264 frames whose
//! gray level names them and an AAC tone.

use std::time::{Duration, Instant};

use andruna_media::analysis::{self, Loopback};
use andruna_media::{Config, Direction, Encoding, Stream, devices};

fn arg<T: std::str::FromStr>(args: &[String], name: &str, default: T) -> T {
    args.windows(2)
        .find(|w| w[0] == name)
        .and_then(|w| w[1].parse().ok())
        .unwrap_or(default)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        Some("devices") => {
            for d in devices::list() {
                println!(
                    "{:>10} {} {:?} {} Hz {} ch{} {}",
                    d.id,
                    if d.input { "in " } else { "out" },
                    d.kind,
                    d.rate,
                    d.channels,
                    if d.is_default { " default" } else { "" },
                    d.name
                );
            }
            0
        }
        Some("tone") => tone(&args),
        Some("latency") => latency(&args),
        Some("record") => record(&args),
        Some("capture") => capture(&args),
        Some("clip") => clip(&args),
        Some("volume") => {
            println!("master {:?}", devices::master(None, None));
            println!("session {:?}", devices::session(None));
            0
        }
        _ => {
            eprintln!(
                "usage: andruna-audio devices | tone [--hz N] [--ms N] [--rate N] [--amp X] [--low-latency] [--check] | latency [--rounds N] [--rate N] [--normal] | volume | clip <out.mp4> [--width N] [--height N] [--fps N] [--frames N] [--hz N]"
            );
            2
        }
    };
    std::process::exit(code);
}

/// Writes a test clip (H.264 frames whose gray level names them, and an AAC
/// tone) with Windows' encoders: the media test app's asset.
fn clip(args: &[String]) -> i32 {
    let Some(out) = args.get(1).filter(|a| !a.starts_with("--")) else {
        eprintln!("clip: an output path is needed");
        return 2;
    };
    let c = andruna_media::synth::Clip {
        width: arg(args, "--width", 160),
        height: arg(args, "--height", 120),
        fps: arg(args, "--fps", 30),
        frames: arg(args, "--frames", 30),
        tone_hz: arg(args, "--hz", 1000),
        video: true,
    };
    let mf = andruna_media::worker::MfThread::init();
    if !mf.ok() {
        eprintln!("clip: Media Foundation does not start");
        return 1;
    }
    match andruna_media::synth::write_mp4(std::path::Path::new(out), &c) {
        Ok(()) => {
            println!("clip: {out}: {c:?}");
            0
        }
        Err(e) => {
            eprintln!("clip: {e}");
            1
        }
    }
}

fn capture(args: &[String]) -> i32 {
    let ms: u64 = arg(args, "--ms", 500);
    println!(
        "input endpoint (level, mute): {:?}",
        devices::capture_master()
    );
    let s = match Stream::open(Config {
        direction: Direction::Input,
        rate: 48_000,
        channels: 1,
        encoding: Encoding::Pcm16,
        capacity_frames: 48_000,
        low_latency: false,
        disconnect_on_change: false,
    }) {
        Ok(s) => s,
        Err(e) => {
            println!("capture: error {e}");
            return 3;
        }
    };
    if args.iter().any(|a| a == "--open-only") {
        println!("capture: open");
        std::thread::sleep(Duration::from_millis(ms));
        return 0;
    }
    s.start();
    let frames = (48 * ms) as usize;
    let mut b = vec![0u8; frames * 2];
    let n = s
        .read(&mut b, Some(Duration::from_millis(ms + 1000)))
        .unwrap_or(0);
    let v: Vec<f32> = b[..n * 2]
        .chunks_exact(2)
        .map(|c| f32::from(i16::from_le_bytes([c[0], c[1]])) / 32768.0)
        .collect();
    println!("capture: {n} frames, rms {:.5}", analysis::rms(&v));
    0
}

fn record(args: &[String]) -> i32 {
    let ms: u64 = arg(args, "--ms", 10_000);
    let mut lb = match Loopback::start() {
        Ok(l) => l,
        Err(e) => {
            eprintln!("loopback: error {e}");
            return 1;
        }
    };
    lb.record(Duration::from_millis(ms));
    let s = lb.samples();
    let segs = analysis::segments(s, lb.rate, 0.002, 30);
    println!("{} sounds in {} ms", segs.len(), ms);
    for (a, b) in segs {
        let part = &s[a..b];
        println!(
            "at {:>8.3} s for {:>6.1} ms: {:?} Hz, rms {:.4}",
            a as f64 / f64::from(lb.rate),
            (b - a) as f64 * 1000.0 / f64::from(lb.rate),
            analysis::frequency(part, lb.rate).map(|f| f.round()),
            analysis::rms(part)
        );
    }
    0
}

fn tone(args: &[String]) -> i32 {
    let hz: f64 = arg(args, "--hz", 440.0);
    let ms: u64 = arg(args, "--ms", 600);
    let rate: u32 = arg(args, "--rate", 0);
    let amp: f32 = arg(args, "--amp", 0.1);
    let check = args.iter().any(|a| a == "--check");
    let mut lb = if check {
        match Loopback::start() {
            Ok(l) => Some(l),
            Err(e) => {
                eprintln!("loopback: error {e}");
                return 1;
            }
        }
    } else {
        None
    };
    let s = match Stream::open(Config {
        direction: Direction::Output,
        rate,
        channels: 2,
        encoding: Encoding::Pcm16,
        capacity_frames: 0,
        low_latency: args.iter().any(|a| a == "--low-latency"),
        disconnect_on_change: false,
    }) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("open: error {e}");
            return 1;
        }
    };
    let info = s.info();
    println!("opened: {info:?}");
    let frames = (u64::from(info.rate) * ms / 1000) as usize;
    let pcm = analysis::sine_i16(hz, info.rate, amp, frames, 2);
    let bytes: Vec<u8> = pcm.iter().flat_map(|v| v.to_le_bytes()).collect();
    s.start();
    let t = Instant::now();
    let n = s.write(&bytes, None).unwrap_or(0);
    s.stop();
    while s.status().state != andruna_media::State::Stopped as i32
        && t.elapsed() < Duration::from_millis(ms + 2000)
    {
        std::thread::sleep(Duration::from_millis(5));
        if let Some(l) = lb.as_mut() {
            l.poll();
        }
    }
    let st = s.status();
    println!(
        "wrote {n} frames, played {} frames in {} ms, underruns {}",
        st.position,
        t.elapsed().as_millis(),
        st.underruns
    );
    if let Some(mut l) = lb {
        l.record(Duration::from_millis(100));
        let smp = l.samples();
        let f = analysis::frequency(smp, l.rate);
        let loud: Vec<f32> = smp
            .iter()
            .copied()
            .filter(|v| v.abs() > amp * 0.05)
            .collect();
        println!(
            "loopback: {} samples at {} Hz, frequency {:?}, rms {:.4}, tone ratio {:.3}",
            smp.len(),
            l.rate,
            f,
            analysis::rms(&loud),
            analysis::tone_ratio(smp, l.rate, hz)
        );
        if f.is_none_or(|f| (f - hz).abs() > hz * 0.01) {
            return 1;
        }
    }
    0
}

fn latency(args: &[String]) -> i32 {
    let rounds: usize = arg(args, "--rounds", 10);
    let rate: u32 = arg(args, "--rate", 0);
    let low = !args.iter().any(|a| a == "--normal");
    let mut lb = match Loopback::start() {
        Ok(l) => l,
        Err(e) => {
            eprintln!("loopback: error {e}");
            return 1;
        }
    };
    let s = match Stream::open(Config {
        direction: Direction::Output,
        rate,
        channels: 2,
        encoding: Encoding::Float,
        capacity_frames: 0,
        low_latency: low,
        disconnect_on_change: false,
    }) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("open: error {e}");
            return 1;
        }
    };
    let info = s.info();
    let burst = info.burst_frames.max(1);
    // The buffer size (AAudio's): one period queues nothing beyond the
    // endpoint's demand on a low-latency stream.
    let q: u32 = arg(args, "--queue", 1);
    let set = s.set_threshold(q * burst);
    println!(
        "stream: {} Hz (engine {} Hz), period {burst} frames ({:.2} ms), queue {set} frames, Windows stream latency {} frames, low latency {}",
        info.rate,
        info.device_rate,
        f64::from(burst) * 1000.0 / f64::from(info.rate),
        info.latency_frames,
        info.low_latency
    );
    lb.record(Duration::from_millis(200));
    s.start();
    let click: Vec<u8> = (0..burst as usize)
        .flat_map(|n| {
            let x = (2.0 * std::f32::consts::PI * 1000.0 * n as f32 / info.rate as f32).sin() * 0.2;
            let b = x.to_le_bytes();
            [b, b].concat()
        })
        .collect();
    let mut writes: Vec<i64> = Vec::new();
    // The frame index of each click and the stream's (position, time)
    // samples: Windows' own view of when a frame is presented.
    let mut click_frames: Vec<u64> = Vec::new();
    let mut clock: Vec<(u64, i64)> = Vec::new();
    let begin = Instant::now();
    let mut next = Instant::now() + Duration::from_millis(300);
    // As AAudio's callback thread does: wait for any room (the endpoint's
    // demand on a low-latency stream), fill exactly that.
    let mut click_left = 0usize;
    while writes.len() < rounds || click_left > 0 {
        let n = s.wait(1, Duration::from_millis(100)).unwrap_or(0) as usize;
        if n == 0 {
            continue;
        }
        let n = n.min(burst as usize * 4);
        if click_left == 0 && Instant::now() >= next && writes.len() < rounds {
            writes.push(andruna_lx::time::monotonic_ns() as i64);
            click_frames.push(s.status().written);
            click_left = burst as usize;
            next = Instant::now() + Duration::from_millis(250);
        }
        let mut buf = vec![0u8; n * 8];
        if click_left > 0 {
            let k = click_left.min(n);
            let off = (burst as usize - click_left) * 8;
            buf[..k * 8].copy_from_slice(&click[off..off + k * 8]);
            click_left -= k;
        }
        s.write(&buf, Some(Duration::ZERO)).ok();
        lb.poll();
        let st = s.status();
        if st.position_ns != 0 {
            clock.push((st.position, st.position_ns));
        }
        if begin.elapsed() > Duration::from_secs(30) {
            break;
        }
    }
    lb.record(Duration::from_millis(300));
    s.stop_now();
    let st = s.status();
    let smp = lb.samples().to_vec();
    let mut lat = Vec::new();
    for &t in &writes {
        // The first loud sample at or after the write, within 200 ms.
        let Some(from) = lb.index_at(t) else {
            continue;
        };
        let to = (from + lb.rate as usize / 5).min(smp.len());
        if from >= to {
            continue;
        }
        if let Some(k) = analysis::onset(&smp[from..to], 0.05) {
            let at = lb.time_of(from + k).unwrap();
            lat.push((at - t) as f64 / 1e6);
        }
    }
    let mut presented = Vec::new();
    for (k, &w) in click_frames.iter().enumerate() {
        if let Some(&(p, t)) = clock.iter().find(|(p, _)| *p >= w) {
            let at = t - ((p - w) as i64) * 1_000_000_000 / i64::from(info.rate);
            presented.push((at - writes[k]) as f64 / 1e6);
        }
    }
    presented.sort_by(f64::total_cmp);
    if !presented.is_empty() {
        println!(
            "write to presented (the stream's clock): median {:.2} ms, min {:.2}, max {:.2}",
            presented[presented.len() / 2],
            presented[0],
            presented[presented.len() - 1]
        );
    }
    if lat.is_empty() {
        eprintln!(
            "no click found in the loopback capture ({} samples)",
            smp.len()
        );
        return 1;
    }
    lat.sort_by(f64::total_cmp);
    let med = lat[lat.len() / 2];
    println!(
        "write to mix: {} clicks, min {:.2} ms, median {med:.2} ms, max {:.2} ms; underruns {}",
        lat.len(),
        lat[0],
        lat[lat.len() - 1],
        st.underruns
    );
    println!(
        "with Windows' stream latency: median {:.2} ms",
        med + f64::from(info.latency_frames) * 1000.0 / f64::from(info.rate)
    );
    0
}
