//! The hardware features the PC really has, for the system server's
//! `PackageManager.hasSystemFeature` (ADR 0138): sent once at its start as
//! the `features` control line, read once per process as on Android.
//!
//! - Touch: `android.hardware.touchscreen` and its multitouch levels by the
//!   touch points Windows reports; without a touch screen
//!   `android.hardware.faketouch`, as on Android on PCs (the mouse gives
//!   taps and drags).
//! - `android.hardware.microphone` when Windows has a default input
//!   endpoint (capture is brokered by sysd, ADR 0134).
//! - `android.hardware.location.gps` only with a GNSS device (ADR 0136;
//!   the location service's `gps` provider exists on every PC, ADR 0210).
//! - `android.hardware.type.pc`: always.
//! - Cameras (ADR 0151): `android.hardware.camera.any` with any camera,
//!   `android.hardware.camera` and `android.hardware.camera.front` for the
//!   back and front cameras apps see (a PC camera is offered as both, per
//!   the policy), `android.hardware.camera.external` for a camera plugged
//!   into a PC that has a built-in one. Not autofocus or flash: Andruna
//!   does not control either.
//!   While the user allows an image in place of a camera (ADR 0175), the
//!   camera "Andruna image" is a back camera: `android.hardware.camera`
//!   and `.any` even without a PC camera.
//!
//!   `.autofocus` when one of them focuses by itself (ADR 0253). To know
//!   that takes opening the device, up to half a second: it is measured
//!   once per device, in the background, and kept in
//!   `system\camera-autofocus.txt` (`yes|no <device path>` lines).
//!
//! - Sensors (ADR 0167), each only when Windows reports it:
//!   `android.hardware.sensor.accelerometer`, `.gyroscope`, `.compass`
//!   (a magnetometer), `.light`, `.stepcounter` and `.hinge_angle`.
//!
//! - `android.hardware.nfc` when a contactless PC/SC reader is connected
//!   (ADR 0230). Not `.hce` or `.uicc`: no card emulation.
//!
//! Not declared, though the PC may have the hardware: a gamepad
//! (controllers do not reach apps yet).

use std::collections::HashMap;
use std::path::Path;

use andruna_media::camera::Device;

/// What sysd measured.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Hardware {
    /// Touch points of the touch screen (0: none).
    pub touch_points: u32,
    pub microphone: bool,
    pub gnss: bool,
    pub camera_back: bool,
    pub camera_front: bool,
    pub camera_external: bool,
    pub camera_autofocus: bool,
    /// A contactless card reader (ADR 0230).
    pub nfc: bool,
    /// The Android sensor types present, bit `1 << type` each.
    pub sensor_types: u64,
}

/// This PC's hardware; `system`: sysd's data folder, without which no
/// camera is known to focus.
pub fn detect(system: Option<&Path>) -> Hardware {
    detect_with(system, false, &*andruna_nfc::system_readers())
}

/// This PC's hardware; `image_camera`: the camera "Andruna image" is
/// offered (ADR 0175); `nfc`: the PC/SC readers.
pub fn detect_with(
    system: Option<&Path>,
    image_camera: bool,
    nfc: &dyn andruna_nfc::pcsc::Readers,
) -> Hardware {
    let present = andruna_media::camera::present();
    let panels: Vec<_> = present.iter().map(|d| d.panel).collect();
    Hardware {
        touch_points: touch_points(),
        microphone: andruna_media::devices::default_device(true).is_some(),
        gnss: crate::location::gnss_present(),
        nfc: andruna_nfc::contactless_present(nfc),
        sensor_types: andruna_sensors::host::present()
            .iter()
            .fold(0, |m, p| m | 1u64 << p.info.kind),
        camera_autofocus: system.is_some_and(|s| {
            autofocus(
                &s.join("camera-autofocus.txt"),
                &present,
                andruna_media::camera::devices,
            )
        }),
        ..cameras(&panels, image_camera)
    }
}

/// Whether one of the `present` cameras focuses by itself, as `file` says.
/// When it does not know one of them, `measure` runs on a thread of its own
/// and the next caller gets its answer.
fn autofocus(
    file: &Path,
    present: &[Device],
    measure: impl FnOnce() -> Vec<Device> + Send + 'static,
) -> bool {
    let known: HashMap<String, bool> = std::fs::read_to_string(file)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once(' '))
        .map(|(focuses, link)| (link.to_string(), focuses == "yes"))
        .collect();
    if present.iter().any(|d| !known.contains_key(&d.link)) {
        let (file, mut known) = (file.to_path_buf(), known.clone());
        let _ = std::thread::Builder::new()
            .name("camera-autofocus".into())
            .spawn(move || {
                // A device without modes did not open: not measured.
                let measured = measure().into_iter().filter(|d| !d.modes.is_empty());
                known.extend(measured.map(|d| (d.link, d.autofocus)));
                let mut lines: Vec<String> = known
                    .iter()
                    .map(|(link, f)| format!("{} {link}\n", if *f { "yes" } else { "no" }))
                    .collect();
                lines.sort();
                if let Err(e) = std::fs::write(&file, lines.concat()) {
                    crate::warn!("camera_autofocus_not_kept", error = e);
                }
            });
    }
    present.iter().any(|d| known.get(&d.link) == Some(&true))
}

/// The camera part of [`Hardware`] for these devices, and the image
/// camera when `image` (ADR 0175).
fn cameras(panels: &[andruna_media::camera::Panel], image: bool) -> Hardware {
    use andruna_media::camera::Panel;
    use andruna_media::camera_remote::{Facing, logical};
    let mut panels = panels.to_vec();
    if image {
        panels.push(Panel::Image);
    }
    let l = logical(&panels);
    let has = |f: Facing| l.iter().any(|c| c.facing == f);
    Hardware {
        camera_back: has(Facing::Back),
        camera_front: has(Facing::Front),
        camera_external: has(Facing::External),
        ..Hardware::default()
    }
}

fn touch_points() -> u32 {
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_MAXIMUMTOUCHES};
    // SAFETY: no pointers.
    let n = unsafe { GetSystemMetrics(SM_MAXIMUMTOUCHES) };
    n.max(0) as u32
}

/// The features `h` gives.
pub fn names(h: &Hardware) -> Vec<&'static str> {
    let mut v = vec!["android.hardware.type.pc"];
    if h.touch_points > 0 {
        v.push("android.hardware.touchscreen");
        v.push("android.hardware.faketouch");
        if h.touch_points >= 2 {
            v.push("android.hardware.touchscreen.multitouch");
            v.push("android.hardware.touchscreen.multitouch.distinct");
            v.push("android.hardware.faketouch.multitouch.distinct");
        }
        if h.touch_points >= 5 {
            v.push("android.hardware.touchscreen.multitouch.jazzhand");
            v.push("android.hardware.faketouch.multitouch.jazzhand");
        }
    } else {
        v.push("android.hardware.faketouch");
    }
    if h.microphone {
        v.push("android.hardware.microphone");
    }
    if h.gnss {
        v.push("android.hardware.location.gps");
    }
    if h.nfc {
        v.push("android.hardware.nfc");
        v.push("android.hardware.nfc.any");
    }
    if h.camera_back || h.camera_front || h.camera_external {
        v.push("android.hardware.camera.any");
    }
    if h.camera_back {
        v.push("android.hardware.camera");
    }
    if h.camera_front {
        v.push("android.hardware.camera.front");
    }
    if h.camera_autofocus {
        v.push("android.hardware.camera.autofocus");
    }
    if h.camera_external {
        v.push("android.hardware.camera.external");
    }
    use andruna_sensors::event as e;
    for (kind, name) in [
        (
            e::TYPE_ACCELEROMETER,
            "android.hardware.sensor.accelerometer",
        ),
        (e::TYPE_GYROSCOPE, "android.hardware.sensor.gyroscope"),
        (e::TYPE_MAGNETIC_FIELD, "android.hardware.sensor.compass"),
        (e::TYPE_LIGHT, "android.hardware.sensor.light"),
        (e::TYPE_STEP_COUNTER, "android.hardware.sensor.stepcounter"),
        (e::TYPE_HINGE_ANGLE, "android.hardware.sensor.hinge_angle"),
    ] {
        if h.sensor_types & (1u64 << kind) != 0 {
            v.push(name);
        }
    }
    v
}

/// The control line: `features <name[=version],...>`; `vulkan`: the
/// features of the graphics driver ([`crate::vulkan`]), the only ones with
/// a version.
pub fn line(h: &Hardware, vulkan: &[String]) -> String {
    let mut v: Vec<&str> = names(h);
    v.extend(vulkan.iter().map(String::as_str));
    format!("features {}\n", v.join(","))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn features_follow_the_hardware() {
        let none = Hardware::default();
        assert_eq!(
            line(&none, &[]),
            "features android.hardware.type.pc,android.hardware.faketouch\n"
        );
        assert_eq!(
            line(&none, &["android.hardware.vulkan.level=0".into()]),
            "features android.hardware.type.pc,android.hardware.faketouch,android.hardware.vulkan.level=0\n"
        );
        let all = Hardware {
            touch_points: 10,
            microphone: true,
            gnss: true,
            ..Hardware::default()
        };
        let n = names(&all);
        for f in [
            "android.hardware.touchscreen",
            "android.hardware.touchscreen.multitouch.jazzhand",
            "android.hardware.microphone",
            "android.hardware.location.gps",
        ] {
            assert!(n.contains(&f), "{f}");
        }
        let two = names(&Hardware {
            touch_points: 2,
            ..Hardware::default()
        });
        assert!(two.contains(&"android.hardware.touchscreen.multitouch.distinct"));
        assert!(!two.contains(&"android.hardware.touchscreen.multitouch.jazzhand"));
        assert!(!n.iter().any(|f| f.starts_with("android.hardware.camera")));
        assert!(!n.iter().any(|f| f.starts_with("android.hardware.sensor")));
    }

    #[test]
    fn nfc_only_with_a_contactless_reader() {
        let n = names(&Hardware {
            nfc: true,
            ..Hardware::default()
        });
        assert!(n.contains(&"android.hardware.nfc"));
        assert!(!n.iter().any(|f| f.starts_with("android.hardware.nfc.hce")));
        let none = names(&Hardware::default());
        assert!(!none.iter().any(|f| f.starts_with("android.hardware.nfc")));
    }

    #[test]
    fn sensors_give_their_features_only_when_present() {
        use andruna_sensors::event as e;
        let n = names(&Hardware {
            sensor_types: 1 << e::TYPE_ACCELEROMETER | 1 << e::TYPE_LIGHT,
            ..Hardware::default()
        });
        assert!(n.contains(&"android.hardware.sensor.accelerometer"));
        assert!(n.contains(&"android.hardware.sensor.light"));
        assert!(!n.contains(&"android.hardware.sensor.gyroscope"));
        assert!(!n.contains(&"android.hardware.sensor.compass"));
    }

    #[test]
    fn a_pc_camera_gives_the_back_and_front_features() {
        use andruna_media::camera::Panel;
        let laptop = names(&cameras(&[Panel::Front], false));
        for f in [
            "android.hardware.camera.any",
            "android.hardware.camera",
            "android.hardware.camera.front",
        ] {
            assert!(laptop.contains(&f), "{f}");
        }
        assert!(!laptop.contains(&"android.hardware.camera.external"));
        let two = names(&cameras(&[Panel::Front, Panel::External], false));
        assert!(two.contains(&"android.hardware.camera.external"));
        let desktop = names(&cameras(&[Panel::External], false));
        assert!(desktop.contains(&"android.hardware.camera"));
        assert!(!desktop.contains(&"android.hardware.camera.external"));
        assert!(!names(&cameras(&[], false)).contains(&"android.hardware.camera.any"));
    }

    #[test]
    fn a_camera_is_measured_once_for_autofocus() {
        use andruna_media::camera::{Mode, Panel};
        let dir = std::env::temp_dir().join(format!("andruna-autofocus-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("camera-autofocus.txt");
        fn device(link: &str, opens: bool, autofocus: bool) -> Device {
            Device {
                name: String::new(),
                link: link.into(),
                panel: Panel::External,
                modes: vec![
                    Mode {
                        width: 640,
                        height: 480,
                        max_fps: 30,
                        min_fps: 30
                    };
                    usize::from(opens)
                ],
                autofocus,
            }
        }
        let wait_for = |text: &str| {
            let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
            while std::fs::read_to_string(&file).unwrap_or_default() != text {
                assert!(std::time::Instant::now() < end, "never {text:?}");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        // Without a camera nothing is measured.
        assert!(!autofocus(&file, &[], || unreachable!()));
        let one = [device(r"\\?\usb#a b", false, false)];
        // Not known yet, and one that does not open stays so.
        assert!(!autofocus(&file, &one, || {
            vec![
                device(r"\\?\usb#a b", true, true),
                device("c", false, false),
            ]
        }));
        wait_for("yes \\\\?\\usb#a b\n");
        assert!(autofocus(&file, &one, || panic!("measured again")));
        // A second one is measured; one that is not there does not count.
        let two = [device("c", false, false)];
        assert!(!autofocus(&file, &two, || vec![device("c", true, false)]));
        wait_for("no c\nyes \\\\?\\usb#a b\n");
        assert!(!autofocus(&file, &two, || panic!("measured again")));
        std::fs::remove_dir_all(&dir).unwrap();
        let h = Hardware {
            camera_autofocus: true,
            ..cameras(&[Panel::External], false)
        };
        assert!(names(&h).contains(&"android.hardware.camera.autofocus"));
    }

    #[test]
    fn the_image_camera_gives_the_back_camera_features() {
        use andruna_media::camera::Panel;
        // No PC camera: the image camera alone, as the back camera.
        let none = names(&cameras(&[], true));
        assert!(none.contains(&"android.hardware.camera.any"));
        assert!(none.contains(&"android.hardware.camera"));
        assert!(!none.contains(&"android.hardware.camera.front"));
        assert!(!none.contains(&"android.hardware.camera.external"));
        // With a PC camera: what it gives, and nothing more.
        assert_eq!(
            names(&cameras(&[Panel::Front], true)),
            names(&cameras(&[Panel::Front], false))
        );
        // Off: nothing changes.
        assert_eq!(cameras(&[], false), Hardware::default());
    }
}
