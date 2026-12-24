//! The input devices the compositor reports, as the framework's
//! `InputManager` sees them (`getInputDeviceIds`, `getInputDevice`): one
//! Android device per kind of Windows input ([`super::device`]), with the
//! sources, keyboard type and motion ranges of the events the compositor
//! produces for it.
//!
//! The system `input` service (andruna_inputd, ADR 0054) gets them as the
//! text of [`to_config`]:
//!
//! ```text
//! device <id> <sources> <keyboard type> <has key character map 0|1> <name>
//! range <axis> <source> <min> <max> <flat> <fuzz> <resolution>
//! keys <key code> <key code> ...
//! ```
//!
//! (`range` and `keys` lines belong to the device above them; numbers are
//! decimal, sources, axes and key codes are Android's values.)

use super::{device, keys};
use crate::android::{keycode, motion, source};

/// `InputDevice.KEYBOARD_TYPE_*`.
pub const KEYBOARD_TYPE_NONE: i32 = 0;
pub const KEYBOARD_TYPE_ALPHABETIC: i32 = 2;

/// `InputDevice.MotionRange`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MotionRange {
    pub axis: u32,
    pub source: u32,
    pub min: f32,
    pub max: f32,
    pub flat: f32,
    pub fuzz: f32,
    pub resolution: f32,
}

/// One input device.
#[derive(Clone, Debug, PartialEq)]
pub struct DeviceInfo {
    pub id: i32,
    pub name: &'static str,
    pub sources: u32,
    pub keyboard_type: i32,
    /// Whether the device has a key character map (keyboards: the base
    /// map with the layout's overlay).
    pub has_kcm: bool,
    /// The key codes the compositor sends for the device, as
    /// `InputDevice.hasKeys` answers them.
    pub keys: Vec<i32>,
    pub ranges: Vec<MotionRange>,
}

fn range(axis: u32, source: u32, min: f32, max: f32, resolution: f32) -> MotionRange {
    MotionRange {
        axis,
        source,
        min,
        max,
        flat: 0.0,
        fuzz: 0.0,
        resolution,
    }
}

/// The devices for a display of `width` x `height` pixels (the touch and
/// pointer coordinate ranges).
pub fn all(width: i32, height: i32) -> Vec<DeviceInfo> {
    let (w, h) = ((width.max(1) - 1) as f32, (height.max(1) - 1) as f32);
    let diag = w.max(h);
    let xy = |s: u32| {
        [
            range(motion::AXIS_X, s, 0.0, w, 0.0),
            range(motion::AXIS_Y, s, 0.0, h, 0.0),
        ]
    };
    let ts = source::TOUCHSCREEN;
    let ms = source::MOUSE;
    let ps = source::STYLUS;
    vec![
        DeviceInfo {
            id: device::VIRTUAL_KEYBOARD,
            name: "Virtual",
            sources: source::KEYBOARD,
            keyboard_type: KEYBOARD_TYPE_ALPHABETIC,
            has_kcm: true,
            keys: vec![keycode::BACK],
            ranges: vec![],
        },
        DeviceInfo {
            id: device::KEYBOARD,
            name: "Andruna keyboard",
            sources: source::KEYBOARD,
            keyboard_type: KEYBOARD_TYPE_ALPHABETIC,
            has_kcm: true,
            keys: keys::key_codes(),
            ranges: vec![],
        },
        DeviceInfo {
            id: device::MOUSE,
            name: "Andruna mouse",
            sources: ms,
            keyboard_type: KEYBOARD_TYPE_NONE,
            has_kcm: false,
            keys: vec![],
            ranges: xy(ms)
                .into_iter()
                .chain([
                    range(motion::AXIS_VSCROLL, ms, -1.0, 1.0, 0.0),
                    range(motion::AXIS_HSCROLL, ms, -1.0, 1.0, 0.0),
                ])
                .collect(),
        },
        DeviceInfo {
            id: device::TOUCHSCREEN,
            name: "Andruna touchscreen",
            sources: ts,
            keyboard_type: KEYBOARD_TYPE_NONE,
            has_kcm: false,
            keys: vec![],
            ranges: xy(ts)
                .into_iter()
                .chain([
                    range(motion::AXIS_PRESSURE, ts, 0.0, 1.0, 0.0),
                    range(motion::AXIS_SIZE, ts, 0.0, 1.0, 0.0),
                    range(motion::AXIS_TOUCH_MAJOR, ts, 0.0, diag, 0.0),
                    range(motion::AXIS_TOUCH_MINOR, ts, 0.0, diag, 0.0),
                    range(
                        motion::AXIS_ORIENTATION,
                        ts,
                        -std::f32::consts::FRAC_PI_2,
                        std::f32::consts::FRAC_PI_2,
                        0.0,
                    ),
                ])
                .collect(),
        },
        DeviceInfo {
            id: device::STYLUS,
            name: "Andruna pen",
            sources: ps,
            keyboard_type: KEYBOARD_TYPE_NONE,
            has_kcm: false,
            keys: vec![],
            ranges: xy(ps)
                .into_iter()
                .chain([
                    range(motion::AXIS_PRESSURE, ps, 0.0, 1.0, 0.0),
                    range(motion::AXIS_TILT, ps, 0.0, std::f32::consts::FRAC_PI_2, 0.0),
                    range(
                        motion::AXIS_ORIENTATION,
                        ps,
                        -std::f32::consts::PI,
                        std::f32::consts::PI,
                        0.0,
                    ),
                ])
                .collect(),
        },
    ]
}

/// The text form andruna_inputd reads (see the module documentation).
pub fn to_config(devices: &[DeviceInfo]) -> String {
    let mut s = String::new();
    for d in devices {
        s.push_str(&format!(
            "device {} {} {} {} {}\n",
            d.id,
            d.sources,
            d.keyboard_type,
            u8::from(d.has_kcm),
            d.name
        ));
        if !d.keys.is_empty() {
            s.push_str("keys");
            for k in &d.keys {
                s.push_str(&format!(" {k}"));
            }
            s.push('\n');
        }
        for r in &d.ranges {
            s.push_str(&format!(
                "range {} {} {} {} {} {} {}\n",
                r.axis, r.source, r.min, r.max, r.flat, r.fuzz, r.resolution
            ));
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn devices_match_what_the_compositor_sends() {
        let d = all(1920, 1080);
        let ids: Vec<i32> = d.iter().map(|d| d.id).collect();
        assert_eq!(ids, [-1, 1, 2, 3, 4]);
        let ts = d.iter().find(|d| d.id == device::TOUCHSCREEN).unwrap();
        assert_eq!(ts.sources, source::TOUCHSCREEN);
        assert_eq!(ts.ranges[0].max, 1919.0);
        assert_eq!(ts.ranges[1].max, 1079.0);
        let c = to_config(&d);
        assert!(
            c.starts_with(
                "device -1 257 2 1 Virtual\nkeys 4\ndevice 1 257 2 1 Andruna keyboard\nkeys 4 7 8 "
            ),
            "{c}"
        );
        assert!(c.contains("\nrange 0 4098 0 1919 0 0 0\n"), "{c}");
        // Keys a PC's keyboard has, and one only a game controller has.
        let keyboard = d.iter().find(|d| d.id == device::KEYBOARD).unwrap();
        for k in [keycode::ENTER, keycode::A, keycode::DPAD_UP, keycode::BACK] {
            assert!(keyboard.keys.contains(&k), "{k}");
        }
        const BUTTON_A: i32 = 96;
        assert!(!keyboard.keys.contains(&BUTTON_A));
        assert!(ts.keys.is_empty());
    }
}
