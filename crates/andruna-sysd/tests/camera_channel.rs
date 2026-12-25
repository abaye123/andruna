//! The camera channel (ADR 0151, andruna-media's `camera_remote`): sysd's
//! side opens a camera only when the check allows it and sends its frames
//! to the app's side, which reads them through the camera host functions.
//! Both ends run in this process here, over the same channels sysd gives
//! an app process.
//!
//! A synthetic device (frames made here) runs on every machine. With
//! `ANDRUNA_TEST_PC_CAMERA=1` the PC's real cameras are listed after it and
//! the first is captured; without it they are never turned on (that part
//! is skipped and says so).

use std::fs::File;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use andruna_media::camera::{Device, Frame, Mode, Panel, Sink};
use andruna_media::camera_host::{CameraFrame, CameraInfo, CameraMode};
use andruna_media::camera_remote::{Hooks, MediaFoundation, NoImages, Opener};

mod common;

const SYNTHETIC: &str = "Synthetic camera";

struct Synthetic {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Synthetic {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// A synthetic device first, then the PC's cameras when they are allowed.
struct TestOpener {
    opened: AtomicU32,
}

impl Opener for TestOpener {
    fn devices(&self) -> Vec<Device> {
        let mut v = vec![Device {
            name: SYNTHETIC.into(),
            link: "synthetic".into(),
            panel: Panel::External,
            modes: vec![Mode {
                width: 320,
                height: 240,
                max_fps: 30,
                min_fps: 30,
            }],
            autofocus: false,
        }];
        if common::synthetic_camera::pc_cameras_allowed() {
            v.extend(MediaFoundation.devices());
        }
        v
    }

    fn open(
        &self,
        device: &Device,
        want: Mode,
        mut sink: Sink,
        ended: Box<dyn FnOnce() + Send>,
    ) -> Result<(Box<dyn Send>, Mode), i32> {
        self.opened.fetch_add(1, Ordering::SeqCst);
        if device.link != "synthetic" {
            return MediaFoundation.open(device, want, sink, ended);
        }
        let stop = Arc::new(AtomicBool::new(false));
        let s2 = stop.clone();
        let (w, h) = (want.width, want.height);
        let thread = std::thread::spawn(move || {
            let mut data = vec![0u8; andruna_media::camera::nv12_bytes(w, h)];
            let mut n = 0u8;
            while !s2.load(Ordering::SeqCst) {
                n = n.wrapping_add(1);
                data[0] = n;
                sink(&Frame {
                    width: w,
                    height: h,
                    data: &data,
                    time_ns: andruna_lx::time::monotonic_ns() as i64,
                    focus: 0,
                });
                std::thread::sleep(Duration::from_millis(33));
            }
        });
        Ok((
            Box::new(Synthetic {
                stop,
                thread: Some(thread),
            }),
            Mode {
                width: w,
                height: h,
                max_fps: 30,
                min_fps: 30,
            },
        ))
    }
}

/// The app is in use while this is `false` (ADR 0248).
struct Blocked(Arc<AtomicBool>);

impl Hooks for Blocked {
    fn blocked(&self) -> Arc<AtomicBool> {
        self.0.clone()
    }
}

fn list() -> Vec<CameraInfo> {
    let mut v = vec![
        CameraInfo {
            size: 0,
            id: 0,
            facing: 0,
            device: 0,
            modes: 0,
            autofocus: 0,
            name: [0; 128],
        };
        16
    ];
    // SAFETY: room for 16 structs.
    let n = unsafe { andruna_media::camera_host::camera_list(v.as_mut_ptr(), 16) };
    assert!(n >= 0);
    v.truncate(n as usize);
    v
}

fn name(c: &CameraInfo) -> String {
    let end = c.name.iter().position(|b| *b == 0).unwrap_or(128);
    String::from_utf8_lossy(&c.name[..end]).into_owned()
}

fn open(id: u32, w: u32, h: u32) -> Result<u64, i32> {
    let want = CameraMode {
        width: w,
        height: h,
        max_fps: 30,
        min_fps: 0,
    };
    let mut got = CameraMode::default();
    let mut handle = 0u64;
    // SAFETY: valid structs and handle.
    let r = unsafe { andruna_media::camera_host::camera_open(id, &want, &mut got, &mut handle) };
    if r < 0 { Err(r) } else { Ok(handle) }
}

/// Reads `n` frames; their timestamps increase.
fn frames(handle: u64, n: usize) -> Vec<CameraFrame> {
    let mut buf = vec![0u8; 8 << 20];
    let mut out = Vec::new();
    for _ in 0..n {
        let mut info = CameraFrame::default();
        // SAFETY: a buffer of its length and a writable struct.
        let r = unsafe {
            andruna_media::camera_host::camera_frame(
                handle,
                buf.as_mut_ptr().cast(),
                buf.len() as u64,
                30_000_000_000,
                &mut info,
            )
        };
        assert!(r > 0, "frame: {r}");
        assert_eq!(
            r as usize,
            andruna_media::camera::nv12_bytes(info.width, info.height)
        );
        if let Some(last) = out.last() {
            let last: &CameraFrame = last;
            assert!(info.time_ns > last.time_ns);
            assert!(info.sequence > last.sequence);
        }
        out.push(info);
    }
    out
}

#[test]
fn cameras_go_through_the_check() {
    // Without the channels: no cameras.
    assert!(list().is_empty());
    assert_eq!(open(0, 320, 240).err(), Some(-19));

    let (control, control_client) = andruna_binder::sys::create_channel().unwrap();
    let (data, data_client) = andruna_binder::sys::create_channel().unwrap();
    let allow = Arc::new(AtomicBool::new(false));
    let asked = Arc::new(AtomicU32::new(0));
    let (a2, n2) = (allow.clone(), asked.clone());
    let opener = Arc::new(TestOpener {
        opened: AtomicU32::new(0),
    });
    let o2 = opener.clone();
    let blocked = Arc::new(AtomicBool::new(false));
    let hooks = Blocked(blocked.clone());
    let served = std::thread::spawn(move || {
        andruna_media::camera_remote::serve_with(
            File::from(control),
            File::from(data),
            move || {
                n2.fetch_add(1, Ordering::SeqCst);
                a2.load(Ordering::SeqCst)
            },
            &*o2,
            &NoImages,
            &hooks,
        )
    });
    andruna_media::camera_remote::set_channels(File::from(control_client), File::from(data_client));

    let cams = list();
    eprintln!(
        "cameras: {:?}",
        cams.iter()
            .map(|c| (c.id, c.facing, name(c)))
            .collect::<Vec<_>>()
    );
    let synthetic = cams.iter().find(|c| name(c) == SYNTHETIC).expect("listed");
    let real: Vec<&CameraInfo> = cams.iter().filter(|c| name(c) != SYNTHETIC).collect();
    if real.is_empty() {
        // Alone, it is offered as back (id 0) and front (id 1).
        assert_eq!(
            cams.iter().map(|c| c.facing).collect::<Vec<_>>(),
            vec![0, 1]
        );
    } else {
        assert_eq!(synthetic.facing, 2, "external beside a built-in camera");
        assert_eq!(cams[0].facing, 0);
    }

    // Denied: EACCES, and the device was not opened.
    assert_eq!(open(synthetic.id, 320, 240).err(), Some(-13));
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    assert_eq!(opener.opened.load(Ordering::SeqCst), 0);
    // A size the camera does not have: refused before the check.
    assert_eq!(open(synthetic.id, 333, 111).err(), Some(-22));
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    // No such camera.
    assert_eq!(open(99, 320, 240).err(), Some(-19));

    // Allowed: frames arrive after start, with increasing timestamps.
    allow.store(true, Ordering::SeqCst);
    let h = open(synthetic.id, 320, 240).expect("opens");
    // SAFETY: plain handle calls.
    unsafe {
        let mut buf = vec![0u8; 1 << 20];
        let mut info = CameraFrame::default();
        // Not started: no frame.
        assert_eq!(
            andruna_media::camera_host::camera_frame(
                h,
                buf.as_mut_ptr().cast(),
                buf.len() as u64,
                100_000_000,
                &mut info
            ),
            -22
        );
        assert_eq!(andruna_media::camera_host::camera_start(h), 0);
    }
    let f = frames(h, 10);
    assert_eq!((f[0].width, f[0].height), (320, 240));
    // SAFETY: plain handle calls.
    unsafe {
        assert_eq!(andruna_media::camera_host::camera_stop(h), 0);
        assert_eq!(andruna_media::camera_host::camera_close(h), 0);
        assert_eq!(andruna_media::camera_host::camera_close(h), -22);
    }

    // Two cameras run when the app is not in use any more: both end as if
    // unplugged, none starts, and one opened when it is in use again runs.
    let two = [
        open(synthetic.id, 320, 240).unwrap(),
        open(synthetic.id, 320, 240).unwrap(),
    ];
    let start = |h| {
        // SAFETY: a handle of this test.
        unsafe { andruna_media::camera_host::camera_start(h) }
    };
    for h in two {
        assert_eq!(start(h), 0);
        frames(h, 3);
    }
    blocked.store(true, Ordering::SeqCst);
    for h in two {
        let mut buf = vec![0u8; 1 << 20];
        let mut info = CameraFrame::default();
        let end = std::time::Instant::now() + Duration::from_secs(10);
        let ended = loop {
            // SAFETY: a buffer of its length and a writable struct.
            let r = unsafe {
                andruna_media::camera_host::camera_frame(
                    h,
                    buf.as_mut_ptr().cast(),
                    buf.len() as u64,
                    1_000_000_000,
                    &mut info,
                )
            };
            if r < 0 {
                break r;
            }
            assert!(std::time::Instant::now() < end, "frames go on");
        };
        assert_eq!(ended, -19);
    }
    blocked.store(false, Ordering::SeqCst);
    for h in two {
        assert_eq!(start(h), -19, "an ended stream does not come back");
        // SAFETY: a handle of this test.
        assert_eq!(unsafe { andruna_media::camera_host::camera_close(h) }, 0);
    }
    let h = open(synthetic.id, 320, 240).unwrap();
    blocked.store(true, Ordering::SeqCst);
    // Refused (EPERM), or ended as if unplugged (ENODEV) when the camera's
    // own thread sees first that the app is not in use.
    let refused = start(h);
    assert!([-1, -19].contains(&refused), "started: {refused}");
    // Nobody is asked for an app that is not in use.
    let before = asked.load(Ordering::SeqCst);
    assert_eq!(open(synthetic.id, 320, 240).err(), Some(-1));
    assert_eq!(asked.load(Ordering::SeqCst), before);
    blocked.store(false, Ordering::SeqCst);
    // SAFETY: a handle of this test.
    assert_eq!(unsafe { andruna_media::camera_host::camera_close(h) }, 0);
    let h = open(synthetic.id, 320, 240).unwrap();
    assert_eq!(start(h), 0);
    frames(h, 3);
    // SAFETY: a handle of this test.
    assert_eq!(unsafe { andruna_media::camera_host::camera_close(h) }, 0);

    // The PC's own camera, when it has one.
    match real.first() {
        None => eprintln!(
            "skipped: no camera, or ANDRUNA_TEST_PC_CAMERA=1 is not set (the real capture is not tested)"
        ),
        Some(c) => {
            let mut modes = vec![CameraMode::default(); 64];
            // SAFETY: room for 64 modes.
            let n =
                unsafe { andruna_media::camera_host::camera_modes(c.id, modes.as_mut_ptr(), 64) };
            assert!(n > 0, "a real camera has sizes");
            modes.truncate(n as usize);
            let m = *modes.iter().find(|m| m.width <= 1280).unwrap_or(&modes[0]);
            match open(c.id, m.width, m.height) {
                Err(e) => eprintln!(
                    "skipped: {} did not open ({e}): Windows' camera privacy setting or another program",
                    name(c)
                ),
                Ok(h) => {
                    // SAFETY: a handle of this test.
                    assert_eq!(unsafe { andruna_media::camera_host::camera_start(h) }, 0);
                    let f = frames(h, 10);
                    assert_eq!((f[0].width, f[0].height), (m.width, m.height));
                    eprintln!(
                        "{}: 10 frames of {}x{} in {} ms",
                        name(c),
                        m.width,
                        m.height,
                        (f[9].time_ns - f[0].time_ns) / 1_000_000
                    );
                    // SAFETY: a handle of this test.
                    assert_eq!(unsafe { andruna_media::camera_host::camera_close(h) }, 0);
                }
            }
        }
    }
    drop(served);
}
