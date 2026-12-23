//! A camera list sysd could not make (ADR 0151): when Media Foundation
//! fails to enumerate at an app process's first list, the app sees no
//! camera for that call, and the next list asks sysd again instead of
//! keeping the empty answer for the process's lifetime. Both ends run in
//! this process (a test of its own: the app's side is process-wide), over
//! the channels sysd gives an app process, with a device list that fails
//! once.

use std::fs::File;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use andruna_media::camera::{Device, Mode, Panel, Sink};
use andruna_media::camera_host::CameraInfo;
use andruna_media::camera_remote::Opener;

const EIO: i32 = -5;
const NAME: &str = "Listed on the second try";

/// Fails the first list, as Media Foundation does for a moment; never
/// opens a device.
struct FailsOnce {
    lists: AtomicU32,
}

impl Opener for FailsOnce {
    fn devices(&self) -> Vec<Device> {
        self.try_devices().unwrap_or_default()
    }

    fn try_devices(&self) -> Result<Vec<Device>, i32> {
        if self.lists.fetch_add(1, Ordering::SeqCst) == 0 {
            return Err(EIO);
        }
        Ok(vec![Device {
            name: NAME.into(),
            link: "synthetic".into(),
            panel: Panel::Front,
            modes: vec![Mode {
                width: 320,
                height: 240,
                max_fps: 30,
                min_fps: 30,
            }],
            autofocus: false,
        }])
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

#[test]
fn a_failed_first_list_is_asked_again() {
    let (control, control_client) = andruna_binder::sys::create_channel().unwrap();
    let (data, data_client) = andruna_binder::sys::create_channel().unwrap();
    let opener = Arc::new(FailsOnce {
        lists: AtomicU32::new(0),
    });
    let o2 = opener.clone();
    // Ends when the process does.
    let _served = std::thread::spawn(move || {
        andruna_media::camera_remote::serve(File::from(control), File::from(data), || true, &*o2)
    });
    andruna_media::camera_remote::set_channels(File::from(control_client), File::from(data_client));

    // The first list failed in sysd: no camera now.
    assert!(list().is_empty());
    assert_eq!(opener.lists.load(Ordering::SeqCst), 1);
    // The next asks again and gets the PC's camera (a front camera is
    // offered as back and front).
    let cams = list();
    assert_eq!(opener.lists.load(Ordering::SeqCst), 2);
    assert_eq!(
        cams.len(),
        2,
        "{:?}",
        cams.iter().map(name).collect::<Vec<_>>()
    );
    assert!(cams.iter().all(|c| name(c) == NAME));
    // Kept once listed, as on Android: sysd is not asked a third time.
    assert_eq!(list().len(), 2);
    assert_eq!(opener.lists.load(Ordering::SeqCst), 2);
}
