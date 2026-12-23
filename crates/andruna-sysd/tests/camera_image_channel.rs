//! An image in place of a camera on the camera channel (ADR 0175): sysd's
//! side lists the camera "Andruna image" after the PC's cameras, opens
//! nothing and asks nothing when an app opens a camera, asks which source
//! a camera gets at its first start, keeps the answer until the app closes
//! the camera (and opens it again at another size), and sends the image's
//! or the camera's frames. A Cancel fails the start and holds for the
//! other cameras for a short time. Both ends run in this process, over the
//! channels sysd gives an app process, with synthetic PC cameras and a
//! test image source in place of the dialogs.

use std::collections::VecDeque;
use std::fs::File;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use andruna_media::camera_host::{CameraFrame, CameraInfo, CameraMode};
use andruna_media::camera_image::{Image, letterbox_nv12};
use andruna_media::camera_remote::{ANSWER_KEPT, Choice, Hooks, ImageSource, Use};

mod common;

use common::synthetic_camera::{BACK, FRONT, LIAR, SyntheticCameras};

const IMAGE: &str = "Andruna image";
const ECANCELED: i32 = -125;
const ENODEV: i64 = -19;
const EINVAL: i64 = -22;
const EIO: i32 = -5;

/// Answers as the user would, in order; counts the questions.
struct Answers {
    /// The setting.
    on: AtomicBool,
    asked: Mutex<Vec<String>>,
    picked: AtomicU32,
    next: Mutex<VecDeque<Choice>>,
    /// Set: a question waits until the other end is dropped.
    wait: Mutex<Option<mpsc::Receiver<()>>>,
    image: Arc<Image>,
}

impl Answers {
    fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }
    fn will(&self, c: Choice) {
        self.next.lock().unwrap().push_back(c);
    }
}

impl ImageSource for Answers {
    fn offers_image(&self) -> bool {
        self.on.load(Ordering::SeqCst)
    }
    fn ask(&self, camera: &str, _frame: (u32, u32)) -> Choice {
        if !self.offers_image() {
            return Choice::Camera;
        }
        self.asked.lock().unwrap().push(camera.to_string());
        if let Some(r) = self.wait.lock().unwrap().take() {
            let _ = r.recv();
        }
        self.next.lock().unwrap().pop_front().expect("an answer")
    }
    fn pick(&self, _frame: (u32, u32)) -> Choice {
        self.picked.fetch_add(1, Ordering::SeqCst);
        Choice::Image(self.image.clone())
    }
}

/// What sysd's log is told.
#[derive(Default)]
struct Uses(Mutex<Vec<(String, Use)>>);

impl Hooks for Uses {
    fn used(&self, camera: &str, what: Use) {
        self.0.lock().unwrap().push((camera.to_string(), what));
    }
}

impl Uses {
    fn take(&self) -> Vec<(String, Use)> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

/// A test image: a horizontal ramp of red, a vertical one of green.
fn ramp(w: u32, h: u32) -> Image {
    let mut bgra = Vec::new();
    for y in 0..h {
        for x in 0..w {
            bgra.extend_from_slice(&[60, (y * 255 / h) as u8, (x * 255 / w) as u8, 255]);
        }
    }
    Image {
        width: w,
        height: h,
        bgra,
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
    if r < 0 {
        return Err(r);
    }
    assert_eq!(
        (got.width, got.height, got.max_fps),
        (w, h, 30),
        "an open answers with the mode"
    );
    Ok(handle)
}

/// `andruna_camera_start`: 0 or a negative errno.
fn start(handle: u64) -> i32 {
    // SAFETY: a handle of this test.
    unsafe { andruna_media::camera_host::camera_start(handle) }
}

/// The next frame's result without starting the camera.
fn frame_error(handle: u64) -> i64 {
    let mut buf = vec![0u8; 8 << 20];
    // SAFETY: a handle of this test, a buffer of its length, no struct.
    unsafe {
        andruna_media::camera_host::camera_frame(
            handle,
            buf.as_mut_ptr().cast(),
            buf.len() as u64,
            100_000_000,
            std::ptr::null_mut(),
        )
    }
}

/// Starts the camera and returns its next frame's bytes.
fn frame(handle: u64) -> (u32, u32, Vec<u8>) {
    let mut buf = vec![0u8; 8 << 20];
    let mut info = CameraFrame::default();
    // SAFETY: a handle of this test, a buffer of its length and a writable
    // struct.
    let r = unsafe {
        assert_eq!(andruna_media::camera_host::camera_start(handle), 0);
        andruna_media::camera_host::camera_frame(
            handle,
            buf.as_mut_ptr().cast(),
            buf.len() as u64,
            10_000_000_000,
            &mut info,
        )
    };
    assert!(r > 0, "frame: {r}");
    buf.truncate(r as usize);
    (info.width, info.height, buf)
}

fn close(handle: u64) {
    // SAFETY: a handle of this test.
    let r = unsafe { andruna_media::camera_host::camera_close(handle) };
    assert_eq!(r, 0);
}

#[test]
fn the_user_is_asked_when_frames_are_wanted() {
    let (control, control_client) = andruna_binder::sys::create_channel().unwrap();
    let (data, data_client) = andruna_binder::sys::create_channel().unwrap();
    let image = Arc::new(ramp(400, 300));
    let answers = Arc::new(Answers {
        on: AtomicBool::new(true),
        asked: Mutex::default(),
        picked: AtomicU32::new(0),
        next: Mutex::default(),
        wait: Mutex::default(),
        image: image.clone(),
    });
    let pc = Arc::new(SyntheticCameras::with_liar());
    let checked = Arc::new(AtomicU32::new(0));
    let uses = Arc::new(Uses::default());
    let (a2, p2, c2, u2) = (answers.clone(), pc.clone(), checked.clone(), uses.clone());
    let _served = std::thread::spawn(move || {
        andruna_media::camera_remote::serve_with(
            File::from(control),
            File::from(data),
            move || {
                c2.fetch_add(1, Ordering::SeqCst);
                true
            },
            &*p2,
            &*a2,
            &*u2,
        )
    });
    andruna_media::camera_remote::set_channels(File::from(control_client), File::from(data_client));
    let picked = || answers.picked.load(Ordering::SeqCst);

    // The PC cameras, then the image camera, back-facing.
    let cams = list();
    let names: Vec<(u32, u32, String)> = cams.iter().map(|c| (c.id, c.facing, name(c))).collect();
    assert_eq!(
        names,
        vec![
            (0, 0, BACK.to_string()),
            (1, 1, FRONT.to_string()),
            (2, 2, LIAR.to_string()),
            (3, 0, IMAGE.to_string()),
        ]
    );
    let mut modes = vec![CameraMode::default(); 16];
    // SAFETY: room for 16 modes.
    let n = unsafe { andruna_media::camera_host::camera_modes(3, modes.as_mut_ptr(), 16) };
    let sizes: Vec<(u32, u32)> = modes[..n as usize]
        .iter()
        .map(|m| (m.width, m.height))
        .collect();
    assert_eq!(
        sizes,
        vec![
            (2592, 1944),
            (1920, 1080),
            (1280, 960),
            (1280, 720),
            (640, 480)
        ]
    );

    // An app that only opens and closes every camera: the permission is
    // checked, nothing is asked and no device is opened. The log says so.
    for c in &cams {
        let h = open(c.id, 640, 480).expect("opens");
        assert_eq!(frame_error(h), EINVAL, "not started");
        close(h);
    }
    assert_eq!(checked.load(Ordering::SeqCst), 4);
    assert!(answers.asked().is_empty());
    assert_eq!((picked(), pc.opened()), (0, 0));
    let log = uses.take();
    assert_eq!(log.len(), 8, "{log:?}");
    for (c, l) in cams.iter().zip(log.chunks(2)) {
        assert_eq!((&l[0].0, &l[1].0), (&name(c), &name(c)));
        assert!(
            matches!(l[0].1, Use::Opened { mode, waits: true } if mode.width == 640),
            "{l:?}"
        );
        assert_eq!(l[1].1, Use::Closed { frames: 0 });
    }

    // The image camera: the picker (no question) at the first start, then
    // the image's frames. Stopped and started again: not asked again.
    let h = open(3, 640, 480).expect("the image camera opens");
    assert_eq!(picked(), 0);
    let (w, hh, bytes) = frame(h);
    assert_eq!(picked(), 1);
    assert_eq!((w, hh), (640, 480));
    assert!(
        bytes == letterbox_nv12(&image, 640, 480),
        "the image's frame"
    );
    // SAFETY: a handle of this test.
    assert_eq!(unsafe { andruna_media::camera_host::camera_stop(h) }, 0);
    frame(h);
    // Closed and opened again at another size (a new preview size): the
    // answer holds, the user is not asked again.
    close(h);
    let h = open(3, 1280, 720).expect("opens again");
    let (w, hh, bytes) = frame(h);
    assert_eq!((w, hh), (1280, 720));
    assert!(bytes == letterbox_nv12(&image, 1280, 720));
    close(h);
    assert_eq!(picked(), 1);
    assert!(answers.asked().is_empty());
    let log = uses.take();
    assert!(log.contains(&(IMAGE.into(), Use::Started { image: true })));

    // A PC camera: Cancel fails the start, without opening the device. The
    // reads end with "the camera went away" instead of waiting.
    let back = open(0, 640, 480).expect("opens");
    let front = open(1, 640, 480).expect("opens");
    answers.will(Choice::Cancel);
    assert_eq!(start(back), ECANCELED);
    assert_eq!(answers.asked(), [BACK]);
    assert_eq!(frame_error(back), ENODEV);
    // The app falls back to its next camera at once: not asked, whether it
    // was open already or opens now.
    assert_eq!(start(front), ECANCELED);
    assert_eq!(frame_error(front), ENODEV);
    close(back);
    close(front);
    let other = open(2, 640, 480).expect("an open still asks nothing");
    assert_eq!(start(other), ECANCELED);
    close(other);
    // A library that opens the camera again after an error, for longer
    // than the answer is kept: it is not available, and nothing is asked.
    let t = Instant::now();
    while t.elapsed() < ANSWER_KEPT + Duration::from_secs(1) {
        std::thread::sleep(Duration::from_millis(700));
        assert_eq!(open(0, 640, 480).err(), Some(ECANCELED));
    }
    assert_eq!(answers.asked(), [BACK]);
    assert_eq!((picked(), pc.opened()), (1, 0));
    assert!(
        uses.take()
            .contains(&(BACK.into(), Use::NotStarted(ECANCELED)))
    );

    // A later start asks again: "Choose an image".
    std::thread::sleep(ANSWER_KEPT + Duration::from_millis(200));
    let h = open(0, 640, 480).expect("opens");
    answers.will(Choice::Image(image.clone()));
    let (w, hh, bytes) = frame(h);
    assert_eq!(answers.asked(), [BACK, BACK]);
    assert_eq!((w, hh), (640, 480));
    assert!(bytes == letterbox_nv12(&image, 640, 480));
    // The picture an app takes is the image too (the JPEG of the frame).
    let mut jpeg = vec![0u8; 1 << 20];
    // SAFETY: valid buffers of their lengths.
    let n = unsafe {
        andruna_media::camera_host::camera_jpeg(
            bytes.as_ptr().cast(),
            640,
            480,
            95,
            jpeg.as_mut_ptr().cast(),
            jpeg.len() as u64,
        )
    };
    assert!(n > 0, "jpeg: {n}");
    let decoded = andruna_media::camera_image::decode(&jpeg[..n as usize]).expect("a JPEG");
    assert_eq!((decoded.width, decoded.height), (640, 480));
    let near = |a: [u8; 4], b: [u8; 4]| (0..3).all(|i| (a[i] as i32 - b[i] as i32).abs() <= 24);
    // The image fills the frame (same shape): its corners and centre.
    for (x, y, ix, iy) in [(16, 16, 10, 10), (624, 464, 390, 290), (320, 240, 200, 150)] {
        assert!(
            near(decoded.pixel(x, y), image.pixel(ix, iy)),
            "({x}, {y}): {:?} vs {:?}",
            decoded.pixel(x, y),
            image.pixel(ix, iy)
        );
    }
    close(h);
    assert_eq!(pc.opened(), 0, "no PC camera was opened");

    // "Use the camera": the device is opened at the start, at the size
    // promised; a new size keeps the answer.
    uses.take();
    let h = open(1, 640, 480).expect("opens");
    assert_eq!(pc.opened(), 0);
    answers.will(Choice::Camera);
    let (w, hh, bytes) = frame(h);
    assert_eq!((w, hh), (640, 480));
    assert!(bytes == pc.frame(640, 480), "the camera's frame");
    close(h);
    let h = open(1, 1280, 720).expect("opens");
    let (w, hh, bytes) = frame(h);
    assert_eq!((w, hh), (1280, 720));
    assert!(bytes == pc.frame(1280, 720));
    close(h);
    assert_eq!(answers.asked(), [BACK, BACK, FRONT]);
    assert_eq!(pc.opened(), 2);
    let log = uses.take();
    assert!(log.contains(&(FRONT.into(), Use::Started { image: false })));
    assert!(
        log.iter()
            .any(|(_, u)| matches!(u, Use::Closed { frames } if *frames > 0))
    );

    // A device that gives another size than the one promised: the start
    // fails and no frame of that size arrives.
    let h = open(2, 640, 480).expect("opens");
    answers.will(Choice::Camera);
    assert_eq!(start(h), EIO);
    assert_eq!(frame_error(h), EINVAL);
    close(h);
    assert_eq!(answers.asked().len(), 4);

    // The app stops the camera on another thread while the question is
    // open: the stop wins whatever the answer, and nothing hangs.
    std::thread::sleep(ANSWER_KEPT + Duration::from_millis(200));
    let h = open(0, 640, 480).expect("opens");
    let (release, wait) = mpsc::channel();
    *answers.wait.lock().unwrap() = Some(wait);
    answers.will(Choice::Camera);
    let starting = std::thread::spawn(move || start(h));
    let t = Instant::now();
    while answers.asked().len() < 5 {
        assert!(t.elapsed() < Duration::from_secs(10), "asked");
        std::thread::sleep(Duration::from_millis(5));
    }
    let closing = std::thread::spawn(move || close(h));
    std::thread::sleep(Duration::from_millis(300));
    drop(release);
    assert_eq!(starting.join().unwrap(), ECANCELED);
    closing.join().unwrap();

    // The setting is turned off: an open opens the device at once and
    // asks nothing, as without it.
    answers.on.store(false, Ordering::SeqCst);
    let before = pc.opened();
    let h = open(1, 640, 480).expect("opens");
    assert_eq!(pc.opened(), before + 1);
    let (_, _, bytes) = frame(h);
    assert!(bytes == pc.frame(640, 480));
    close(h);
    assert_eq!(answers.asked().len(), 5);
    assert_eq!(picked(), 1);
}
