//! Pictures of an image in place of a camera (ADR 0175): as the legacy
//! API's `takePicture` does, a picture is the next start of a stream the
//! app announced with `andruna_camera_picture`. The first picture is the
//! image the user chose at the preview; each further one asks for an
//! image again, and a Cancel keeps the previous one. Both ends run in this
//! process (a test of its own: the app's side is process-wide), over the
//! channels sysd gives an app process, with no PC camera.

use std::fs::File;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use andruna_media::camera::{Device, Mode, Sink};
use andruna_media::camera_host::{CameraFrame, CameraInfo, CameraMode};
use andruna_media::camera_image::{Image, letterbox_nv12};
use andruna_media::camera_remote::{Choice, ImageSource, NoHooks, Opener};

const EIO: i32 = -5;
const IMAGE: &str = "Andruna image";

/// A PC without cameras.
struct NoCameras;

impl Opener for NoCameras {
    fn devices(&self) -> Vec<Device> {
        Vec::new()
    }
    fn open(
        &self,
        _device: &Device,
        _want: Mode,
        _sink: Sink,
        _ended: Box<dyn FnOnce() + Send>,
    ) -> Result<(Box<dyn Send>, Mode), i32> {
        Err(EIO)
    }
}

/// The user picks the images in turn; a picker after the last one is
/// cancelled.
struct Picks {
    images: Vec<Arc<Image>>,
    picked: AtomicU32,
}

impl ImageSource for Picks {
    fn offers_image(&self) -> bool {
        true
    }
    fn ask(&self, _camera: &str) -> Choice {
        unreachable!("no PC camera")
    }
    fn pick(&self) -> Choice {
        let n = self.picked.fetch_add(1, Ordering::SeqCst) as usize;
        match self.images.get(n) {
            Some(i) => Choice::Image(i.clone()),
            None => Choice::Cancel,
        }
    }
}

/// An image of one color (BGRA).
fn plain(b: u8, g: u8, r: u8) -> Image {
    Image {
        width: 64,
        height: 48,
        bgra: [b, g, r, 255].repeat(64 * 48),
    }
}

fn image_camera() -> u32 {
    let mut v = vec![
        CameraInfo {
            size: 0,
            id: 0,
            facing: 0,
            device: 0,
            modes: 0,
            reserved: 0,
            name: [0; 128],
        };
        16
    ];
    // SAFETY: room for 16 structs.
    let n = unsafe { andruna_media::camera_host::camera_list(v.as_mut_ptr(), 16) };
    assert!(n >= 0);
    v.truncate(n as usize);
    let c = v
        .iter()
        .find(|c| {
            let end = c.name.iter().position(|b| *b == 0).unwrap_or(128);
            &c.name[..end] == IMAGE.as_bytes()
        })
        .expect("the image camera is listed");
    c.id
}

fn open(id: u32, w: u32, h: u32) -> u64 {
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
    assert_eq!(r, 0);
    handle
}

/// Starts the camera and returns the bytes of its third frame (the first
/// may have been sent before the last stop, as the legacy API's picture
/// also lets frames pass), then stops it.
fn frame(handle: u64) -> Vec<u8> {
    let mut buf = vec![0u8; 8 << 20];
    let mut info = CameraFrame::default();
    // SAFETY: a handle of this test.
    assert_eq!(
        unsafe { andruna_media::camera_host::camera_start(handle) },
        0
    );
    let mut r = 0;
    for _ in 0..3 {
        // SAFETY: a handle of this test, a buffer of its length and a
        // writable struct.
        r = unsafe {
            andruna_media::camera_host::camera_frame(
                handle,
                buf.as_mut_ptr().cast(),
                buf.len() as u64,
                10_000_000_000,
                &mut info,
            )
        };
        assert!(r > 0, "frame: {r}");
    }
    // SAFETY: a handle of this test.
    assert_eq!(
        unsafe { andruna_media::camera_host::camera_stop(handle) },
        0
    );
    buf.truncate(r as usize);
    buf
}

/// `takePicture` on `handle`: announced, then the next frame.
fn picture(handle: u64) -> Vec<u8> {
    // SAFETY: a handle of this test.
    assert_eq!(
        unsafe { andruna_media::camera_host::camera_picture(handle) },
        0
    );
    frame(handle)
}

#[test]
fn each_picture_after_the_first_asks_for_an_image() {
    let (control, control_client) = andruna_binder::sys::create_channel().unwrap();
    let (data, data_client) = andruna_binder::sys::create_channel().unwrap();
    let images: Vec<Arc<Image>> = vec![
        Arc::new(plain(0, 0, 255)),
        Arc::new(plain(0, 255, 0)),
        Arc::new(plain(255, 0, 0)),
    ];
    let picks = Arc::new(Picks {
        images: images.clone(),
        picked: AtomicU32::new(0),
    });
    let p2 = picks.clone();
    // Ends when the process does.
    let _served = std::thread::spawn(move || {
        andruna_media::camera_remote::serve_with(
            File::from(control),
            File::from(data),
            || true,
            &NoCameras,
            &*p2,
            &NoHooks,
        )
    });
    andruna_media::camera_remote::set_channels(File::from(control_client), File::from(data_client));
    let picked = || picks.picked.load(Ordering::SeqCst);
    let (w, h) = (640, 480);
    let shows = |bytes: &[u8], i: usize| bytes == letterbox_nv12(&images[i], w, h).as_slice();

    // The legacy API's sequence on one size: the preview's start asks;
    // the first picture is that image, without a question.
    let cam = image_camera();
    let handle = open(cam, w, h);
    assert!(
        shows(&frame(handle), 0),
        "the preview shows the image chosen"
    );
    assert_eq!(picked(), 1);
    assert!(
        shows(&picture(handle), 0),
        "the first picture is that image"
    );
    assert_eq!(picked(), 1);
    // The preview again: the same image, no question.
    assert!(shows(&frame(handle), 0));
    assert_eq!(picked(), 1);
    // The second picture asks, and is the new image; so is the preview.
    assert!(
        shows(&picture(handle), 1),
        "the second picture is the new image"
    );
    assert_eq!(picked(), 2);
    assert!(shows(&frame(handle), 1));

    // A picture at another size, on a stream of its own opened after the
    // preview's closed (as takePicture does): asks too.
    // SAFETY: a handle of this test.
    assert_eq!(
        unsafe { andruna_media::camera_host::camera_close(handle) },
        0
    );
    let shot = open(cam, 1280, 720);
    // SAFETY: a handle of this test.
    assert_eq!(
        unsafe { andruna_media::camera_host::camera_picture(shot) },
        0
    );
    assert_eq!(picked(), 3);
    let bytes = frame(shot);
    assert!(
        bytes == letterbox_nv12(&images[2], 1280, 720),
        "the third image"
    );
    // Cancelled at the next: the picture is the previous image.
    assert!(picture(shot) == letterbox_nv12(&images[2], 1280, 720));
    assert_eq!(picked(), 4);
    // SAFETY: a handle of this test.
    assert_eq!(unsafe { andruna_media::camera_host::camera_close(shot) }, 0);
}
