//! Cameras made here, for the camera tests: a bright still picture sent as
//! a camera sends its frames. The tests do not turn the PC's own cameras
//! on, unless `ANDRUNA_TEST_PC_CAMERA=1` asks for them.

use std::sync::atomic::{AtomicU32, Ordering};

use andruna_media::camera::{Device, Mode, Panel, Sink};
use andruna_media::camera_image::{Image, letterbox_nv12, stream};
use andruna_media::camera_remote::Opener;

pub const BACK: &str = "Synthetic back camera";
pub const FRONT: &str = "Synthetic front camera";
/// Lists 640x480 and gives 320x240 ([`SyntheticCameras::with_liar`]).
pub const LIAR: &str = "Synthetic camera of another size";

/// Whether the tests may turn the PC's cameras on.
pub fn pc_cameras_allowed() -> bool {
    std::env::var_os("ANDRUNA_TEST_PC_CAMERA").is_some_and(|v| v == "1")
}

/// A back and a front camera, 1280x720 and 640x480 at 30 frames a second.
pub struct SyntheticCameras {
    devices: Vec<Device>,
    /// What the cameras see.
    pub picture: Image,
    /// Devices opened so far.
    opened: AtomicU32,
}

fn device(name: &str, panel: Panel) -> Device {
    let mode = |width, height| Mode {
        width,
        height,
        max_fps: 30,
        min_fps: 30,
    };
    Device {
        name: name.into(),
        link: "synthetic".into(),
        panel,
        modes: vec![mode(1280, 720), mode(640, 480)],
    }
}

impl SyntheticCameras {
    pub fn new() -> Self {
        let (w, h) = (320u32, 240u32);
        let mut bgra = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let (r, g) = (120 + x * 130 / w, 120 + y * 130 / h);
                bgra.extend_from_slice(&[160, g as u8, r as u8, 255]);
            }
        }
        Self {
            devices: vec![device(BACK, Panel::Back), device(FRONT, Panel::Front)],
            picture: Image {
                width: w,
                height: h,
                bgra,
            },
            opened: AtomicU32::new(0),
        }
    }

    /// With one more, external, whose frames have another size than the
    /// one it was opened at.
    pub fn with_liar() -> Self {
        let mut s = Self::new();
        s.devices.push(device(LIAR, Panel::External));
        s
    }

    pub fn opened(&self) -> u32 {
        self.opened.load(Ordering::SeqCst)
    }

    /// The bytes of a frame of `w` by `h`.
    pub fn frame(&self, w: u32, h: u32) -> Vec<u8> {
        letterbox_nv12(&self.picture, w, h)
    }
}

impl Opener for SyntheticCameras {
    fn devices(&self) -> Vec<Device> {
        self.devices.clone()
    }

    fn open(
        &self,
        device: &Device,
        want: Mode,
        sink: Sink,
        _ended: Box<dyn FnOnce() + Send>,
    ) -> Result<(Box<dyn Send>, Mode), i32> {
        self.opened.fetch_add(1, Ordering::SeqCst);
        let want = if device.name == LIAR {
            Mode {
                width: 320,
                height: 240,
                ..want
            }
        } else {
            want
        };
        let (s, mode) = stream(&self.picture, want, sink)?;
        Ok((Box::new(s), mode))
    }
}
