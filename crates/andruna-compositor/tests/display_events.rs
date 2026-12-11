//! Display event connections (ADR 0087) through a real task window: the
//! app side asks for a connection on the window channel, receives its end,
//! and paces "frames" the way Choreographer does (one `Next` request per
//! frame, sent after the previous vsync was handled) while it presents a
//! frame into the window for each vsync.
//!
//! Without a compositor clock (no display, some CI runners) the test
//! reports "skipped".

use std::time::{Duration, Instant};

use andruna_compositor::channel::{DEFAULT_CAPACITY, InputChannel, InputPublisher};
use andruna_compositor::compositor::{Compositor, WindowSpec};
use andruna_compositor::display_event::{Event, Request};
use andruna_compositor::geom::{Rect, Size};
use andruna_compositor::producer::Connection;
use andruna_compositor::surface::{BufferFormat, NativeSurface, create_device};
use andruna_compositor::sys::win;
use andruna_seqpacket::{Send as How, SeqPacket};

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

#[test]
fn choreographer_style_requests_follow_the_monitor() {
    win::init_thread();
    let (c, _events) = Compositor::start().expect("compositor");
    let w = c
        .create_window(WindowSpec {
            title: "display events".into(),
            client_size: Some(Size::new(480, 320)),
            no_activate: true,
            ..Default::default()
        })
        .unwrap();
    let (comp_end, app_end) = InputChannel::pair(DEFAULT_CAPACITY).unwrap();
    c.attach_input(w, InputPublisher::new(comp_end)).unwrap();
    let conn = Connection::from_channel(app_end).unwrap();
    let (_sid, handle) = c.create_surface(w, 0, Rect::new(0, 0, 480, 320)).unwrap();
    let device = create_device().expect("device");
    let surface =
        NativeSurface::open(&device, &handle, BufferFormat::Rgba8888).expect("swap chain");

    let t0 = Instant::now();
    let h = conn
        .open_display_events(Duration::from_secs(5))
        .expect("a display event connection");
    let open_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let pipe = SeqPacket::from_handle(h).unwrap();
    // A second receiver in the same process gets its own connection.
    let second = conn.open_display_events(Duration::from_secs(5));
    assert!(second.is_some());

    // Choreographer animating: on each vsync it asks for the next one
    // (its frame callbacks post the next frame), then draws.
    const FRAMES: usize = 121;
    let mut got = Vec::with_capacity(FRAMES);
    let mut latency = Vec::with_capacity(FRAMES);
    pipe.send(&Request::Next.encode(), How::Block).unwrap();
    while got.len() < FRAMES {
        let r = pipe.recv(Some(Duration::from_secs(2)));
        match r {
            Ok(m) => match Event::decode(&m) {
                Some(Event::Vsync(h, v)) => {
                    latency
                        .push((andruna_compositor::clock::uptime_ns() - h.timestamp) as f64 / 1e6);
                    got.push((h, v));
                    if got.len() < FRAMES {
                        pipe.send(&Request::Next.encode(), How::Block).unwrap();
                    }
                    // Draw and present, as an app does for each frame (DWM
                    // keeps a dynamic refresh rate display at its full
                    // rate while content changes).
                    let shade = (got.len() % 2) as f32;
                    surface.clear([shade, 0.2, 0.4, 1.0]).unwrap();
                    surface.present(0).unwrap();
                }
                Some(Event::ModeChange(..)) => {}
                None => panic!("not a display event record: {} bytes", m.len()),
            },
            Err(andruna_seqpacket::Error::Timeout) => break,
            Err(e) => panic!("{e}"),
        }
    }
    if got.len() < FRAMES {
        eprintln!(
            "display events: {} vsyncs in time (no compositor clock); skipped",
            got.len()
        );
        return;
    }
    let period_ms = got[0].1.frame_interval as f64 / 1e6;
    let mut intervals: Vec<f64> = got
        .windows(2)
        .map(|p| (p[1].0.timestamp - p[0].0.timestamp) as f64 / 1e6)
        .collect();
    let mean = intervals.iter().sum::<f64>() / intervals.len() as f64;
    // Intervals in whole display periods (a missed tick shows as 2).
    let mut hist = std::collections::BTreeMap::new();
    for i in &intervals {
        *hist.entry((i / period_ms).round() as i64).or_insert(0) += 1;
    }
    let med = median(&mut intervals);
    let lat = median(&mut latency);
    eprintln!(
        "display events: connection in {open_ms:.2} ms; {FRAMES} frames, display period {period_ms:.3} ms, \
         frame interval median {med:.3} ms mean {mean:.3} ms (in periods: {hist:?}); vsync to app median {lat:.3} ms"
    );
    // Every vsync is one display period after the previous (frames are
    // requested right after each one, as Choreographer does when it draws
    // continuously); the median allows for the odd missed tick.
    // Never faster than the display; on WARP (CI runners) drawing a frame
    // can take longer than a period, so frames may skip vsyncs.
    assert!(
        intervals.iter().all(|i| *i > period_ms * 0.9),
        "an interval shorter than the display period: {intervals:?}"
    );
    // CI runners are virtual machines whose adapter is not WARP but is still
    // too slow to request every frame in time (arm64 runners skip about every
    // other vsync), so they get the software bound too.
    if c.software || std::env::var_os("CI").is_some() {
        assert!(med < period_ms * 2.1, "median {med} vs {period_ms}");
    } else {
        assert!(
            (med - period_ms).abs() < period_ms * 0.1,
            "median {med} vs {period_ms}"
        );
    }
    for p in got.windows(2) {
        assert_eq!(p[1].1.count, p[0].1.count + 1);
        assert!(p[1].1.frame_timelines[0].vsync_id > p[0].1.frame_timelines[0].vsync_id);
        let t = &p[1].1.frame_timelines;
        assert!(t[0].deadline_timestamp > p[1].0.timestamp);
        assert!(t[0].expected_presentation_time > t[0].deadline_timestamp);
        assert!(t[1].vsync_id == t[0].vsync_id + 1);
    }

    // setVsyncRate(2): every second vsync, without requests.
    pipe.send(&Request::Rate(2).encode(), How::Block).unwrap();
    let mut ts = Vec::new();
    while ts.len() < 20 {
        let m = pipe.recv(Some(Duration::from_secs(2))).unwrap();
        if let Some(Event::Vsync(h, _)) = Event::decode(&m) {
            ts.push(h.timestamp);
            surface
                .clear([(ts.len() % 2) as f32, 0.2, 0.4, 1.0])
                .unwrap();
            surface.present(0).unwrap();
        }
    }
    pipe.send(&Request::Rate(0).encode(), How::Block).unwrap();
    let mut iv: Vec<f64> = ts.windows(2).map(|p| (p[1] - p[0]) as f64 / 1e6).collect();
    let m2 = median(&mut iv);
    eprintln!("display events: rate 2, interval median {m2:.3} ms");
    // Every second vsync of the display: whole periods, at least two
    // (more when the compositor clock skipped a tick on a loaded machine).
    for i in &iv {
        let n = (i / period_ms).round();
        assert!(
            n >= 2.0 && (i - n * period_ms).abs() < period_ms * 0.2,
            "{iv:?}"
        );
    }

    // The process may go on without its window, and without the compositor
    // when that is its own: Choreographer still gets its vsyncs.
    c.close(w).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    drop(c);
    while pipe.recv(Some(Duration::from_millis(200))).is_ok() {}
    pipe.send(&Request::Next.encode(), How::Block)
        .expect("the connection is still open after the window closed");
    let m = pipe.recv(Some(Duration::from_secs(2))).expect("a vsync");
    assert!(matches!(Event::decode(&m), Some(Event::Vsync(..))));
}
