//! Autofocus on the camera channel (ADR 0253): the list says which camera
//! focuses, a scan is answered by the frames that follow it, and a camera
//! with a fixed lens refuses it. Both ends run in this process, over the
//! channels sysd gives an app process, with synthetic PC cameras.

use std::fs::File;
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_media::camera_host::{self, CameraFrame, CameraInfo, CameraMode};

mod common;

use common::synthetic_camera::SyntheticCameras;

const RUN: u32 = 0;
const SCAN: u32 = 1;
const FREE: u32 = 0;
const SCANNING: u32 = 1;
const FOCUSED: u32 = 2;
const EINVAL: i32 = -22;
const EOPNOTSUPP: i32 = -95;

fn list() -> Vec<CameraInfo> {
    let mut v: Vec<CameraInfo> = Vec::with_capacity(8);
    // SAFETY: room for 8 structs, of which the call fills the ones it
    // returns.
    unsafe {
        let n = camera_host::camera_list(v.as_mut_ptr(), 8);
        assert!(n >= 0);
        v.set_len(n as usize);
    }
    v
}

fn open(id: u32) -> u64 {
    let want = CameraMode {
        width: 640,
        height: 480,
        max_fps: 30,
        min_fps: 0,
    };
    let mut got = CameraMode::default();
    let mut handle = 0u64;
    // SAFETY: valid structs and handle.
    unsafe {
        assert_eq!(
            camera_host::camera_open(id, &want, &mut got, &mut handle),
            0
        );
        assert_eq!(camera_host::camera_start(handle), 0);
    }
    handle
}

/// The next frame's focus word.
fn focus(handle: u64) -> u32 {
    let mut buf = vec![0u8; 640 * 480 * 3 / 2];
    let mut info = CameraFrame::default();
    // SAFETY: a buffer of its length and a writable struct.
    let r = unsafe {
        camera_host::camera_frame(
            handle,
            buf.as_mut_ptr().cast(),
            buf.len() as u64,
            10_000_000_000,
            &mut info,
        )
    };
    assert!(r > 0, "frame: {r}");
    info.focus
}

fn ask(handle: u64, op: u32, number: u32) -> i32 {
    // SAFETY: plain values.
    unsafe { camera_host::camera_focus(handle, op, number) }
}

/// Reads frames until one has the word `want`; the words seen before it.
fn until(handle: u64, want: u32) -> Vec<u32> {
    let end = Instant::now() + Duration::from_secs(10);
    let mut seen = Vec::new();
    loop {
        let f = focus(handle);
        if f == want {
            return seen;
        }
        assert!(Instant::now() < end, "never {want:#x}: {seen:x?}");
        if seen.last() != Some(&f) {
            seen.push(f);
        }
    }
}

#[test]
fn a_scan_is_answered_by_the_frames() {
    let (control, control_client) = andruna_binder::sys::create_channel().unwrap();
    let (data, data_client) = andruna_binder::sys::create_channel().unwrap();
    let pc = Arc::new(SyntheticCameras::new());
    let p2 = pc.clone();
    let _served = std::thread::spawn(move || {
        andruna_media::camera_remote::serve(File::from(control), File::from(data), || true, &*p2)
    });
    andruna_media::camera_remote::set_channels(File::from(control_client), File::from(data_client));

    let cams = list();
    let focuses: Vec<(u32, bool)> = cams.iter().map(|c| (c.id, c.autofocus != 0)).collect();
    assert_eq!(focuses, [(0, true), (1, false)]);

    let back = open(0);
    assert_eq!(focus(back), FREE, "nothing was asked");
    assert_eq!(ask(back, SCAN, 1), 0);
    let seen = until(back, 1 << 8 | FOCUSED);
    assert_eq!(seen.last(), Some(&(1 << 8 | SCANNING)), "{seen:x?}");
    assert_eq!(focus(back), 1 << 8 | FOCUSED, "it stays");
    // Free again, then a second scan with its own number.
    assert_eq!(ask(back, RUN, 2), 0);
    until(back, 2 << 8 | FREE);
    assert_eq!(ask(back, SCAN, 255), 0);
    until(back, 255 << 8 | FOCUSED);
    assert_eq!(
        *pc.lens.lock().unwrap(),
        ["run", "hold 40", "run", "run", "hold 40"]
    );
    // Not an operation.
    assert_eq!(ask(back, 9, 3), EINVAL);
    // SAFETY: a handle of this test.
    assert_eq!(unsafe { camera_host::camera_close(back) }, 0);
    assert_eq!(ask(back, SCAN, 4), EINVAL, "closed");

    // A fixed lens.
    let front = open(1);
    assert_eq!(ask(front, SCAN, 1), EOPNOTSUPP);
    assert_eq!(focus(front), FREE);
    // SAFETY: a handle of this test.
    assert_eq!(unsafe { camera_host::camera_close(front) }, 0);
}
