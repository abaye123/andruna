//! Audio endpoints: queries on one multithreaded-apartment worker thread
//! (guest threads never initialize COM), Windows' endpoint notifications,
//! and what an endpoint is in Android's terms.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use windows::Win32::Media::Audio::IMMDeviceEnumerator;

use crate::wasapi::{self, Event, Flow};

/// What kind of endpoint it is (from its form factor and bus).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum DeviceKind {
    Unknown = 0,
    Speaker = 1,
    Headphones = 2,
    Headset = 3,
    Line = 4,
    Spdif = 5,
    Hdmi = 6,
    Handset = 7,
    Microphone = 8,
    UsbDevice = 9,
    UsbHeadset = 10,
    BluetoothA2dp = 11,
    BluetoothSco = 12,
    Remote = 13,
}

/// One active endpoint.
#[derive(Clone, Debug)]
pub struct Device {
    /// A positive id, the same in every process (derived from the
    /// endpoint's Windows id).
    pub id: u32,
    /// The endpoint's Windows id.
    pub key: String,
    pub name: String,
    pub input: bool,
    pub kind: DeviceKind,
    /// The engine's rate and channel count.
    pub rate: u32,
    pub channels: u16,
    pub is_default: bool,
}

/// A positive 31-bit id for an endpoint id string (FNV-1a).
pub fn id_of(key: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in key.bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    (h & 0x7fff_ffff).max(1)
}

/// The kind of an endpoint from `EndpointFormFactor` and the device's
/// enumerator.
pub fn kind_of(input: bool, form_factor: u32, enumerator: &str) -> DeviceKind {
    let e = enumerator.to_ascii_uppercase();
    let bt = e.starts_with("BTH");
    let usb = e == "USB";
    match form_factor {
        0 => DeviceKind::Remote,
        1 if usb => DeviceKind::UsbDevice,
        1 => DeviceKind::Speaker,
        2 => DeviceKind::Line,
        3 if bt => DeviceKind::BluetoothA2dp,
        3 if usb => DeviceKind::UsbHeadset,
        3 => DeviceKind::Headphones,
        4 if usb => DeviceKind::UsbDevice,
        4 => DeviceKind::Microphone,
        5 if bt && input => DeviceKind::BluetoothSco,
        5 if bt => DeviceKind::BluetoothA2dp,
        5 if usb => DeviceKind::UsbHeadset,
        5 => DeviceKind::Headset,
        6 => DeviceKind::Handset,
        7 => DeviceKind::Spdif,
        8 => DeviceKind::Hdmi,
        _ if bt => {
            if input {
                DeviceKind::BluetoothSco
            } else {
                DeviceKind::BluetoothA2dp
            }
        }
        _ if usb => DeviceKind::UsbDevice,
        _ if input => DeviceKind::Microphone,
        _ => DeviceKind::Unknown,
    }
}

type Job = Box<dyn FnOnce(&IMMDeviceEnumerator) + Send>;

/// Runs `f` on the worker thread with the device enumerator; `None` when
/// the audio service cannot be reached.
pub(crate) fn on_worker<T: Send + 'static>(
    f: impl FnOnce(&IMMDeviceEnumerator) -> T + Send + 'static,
) -> Option<T> {
    static TX: OnceLock<Option<Mutex<Sender<Job>>>> = OnceLock::new();
    let tx = TX.get_or_init(|| {
        let (tx, rx) = channel::<Job>();
        let (ok_tx, ok_rx) = channel();
        std::thread::Builder::new()
            .name("andruna-audio-devices".into())
            .spawn(move || {
                let _com = wasapi::ComThread::init();
                let e = match wasapi::enumerator() {
                    Ok(e) => e,
                    Err(err) => {
                        crate::log(true, format_args!("no device enumerator: {err}"));
                        let _ = ok_tx.send(false);
                        return;
                    }
                };
                // Kept registered for the process's lifetime.
                let _watch = wasapi::watch(&e).map_err(|err| {
                    crate::log(true, format_args!("no endpoint notifications: {err}"))
                });
                let _ = ok_tx.send(true);
                while let Ok(job) = rx.recv() {
                    job(&e);
                }
            })
            .ok()?;
        ok_rx.recv().ok().filter(|&ok| ok).map(|_| Mutex::new(tx))
    });
    let tx = tx.as_ref()?;
    let (rtx, rrx) = channel();
    tx.lock()
        .unwrap_or_else(|e| e.into_inner())
        .send(Box::new(move |e| {
            let _ = rtx.send(f(e));
        }))
        .ok()?;
    rrx.recv().ok()
}

static GENERATION: AtomicU32 = AtomicU32::new(1);
static WAKERS: Mutex<Vec<Weak<Event>>> = Mutex::new(Vec::new());

/// The endpoint generation: it changes when an endpoint is added, removed,
/// changes state, or the default changes.
pub fn generation() -> u32 {
    GENERATION.load(Ordering::Acquire)
}

static VOLUME_GEN: AtomicU32 = AtomicU32::new(1);
static VOLUME_WAIT: (Mutex<()>, std::sync::Condvar) = (Mutex::new(()), std::sync::Condvar::new());

/// Called by the endpoint volume callback (and on endpoint changes, which
/// change the volume that applies): wakes [`wait_volume`].
pub(crate) fn volume_changed() {
    VOLUME_GEN.fetch_add(1, Ordering::AcqRel);
    let _g = VOLUME_WAIT.0.lock().unwrap_or_else(|e| e.into_inner());
    VOLUME_WAIT.1.notify_all();
}

/// Waits until the default output's volume or mute changes after
/// generation `seen` (`IAudioEndpointVolumeCallback`), up to `timeout`;
/// returns the current generation. The first call registers the callback;
/// after a default endpoint change it moves to the new endpoint.
pub fn wait_volume(seen: u32, timeout: std::time::Duration) -> u32 {
    thread_local! {
        static WATCH: std::cell::RefCell<Option<wasapi::VolumeWatch>> =
            const { std::cell::RefCell::new(None) };
    }
    on_worker(|e| {
        let key = wasapi::default_device(e, Flow::Render)
            .and_then(|d| wasapi::device_id(&d))
            .ok();
        WATCH.with(|w| {
            let mut w = w.borrow_mut();
            if w.as_ref().map(|v| Some(v.key.as_str())) != Some(key.as_deref()) {
                *w = None;
                *w = wasapi::VolumeWatch::new(e).ok();
            }
        });
    });
    let deadline = std::time::Instant::now() + timeout;
    let mut g = VOLUME_WAIT.0.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        let now_gen = VOLUME_GEN.load(Ordering::Acquire);
        let now = std::time::Instant::now();
        if now_gen != seen || now >= deadline {
            return now_gen;
        }
        g = VOLUME_WAIT
            .1
            .wait_timeout(g, deadline - now)
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
}

/// Called by the notification client: a new generation; every stream
/// thread wakes to check its endpoint.
pub(crate) fn changed() {
    GENERATION.fetch_add(1, Ordering::AcqRel);
    volume_changed();
    let mut w = WAKERS.lock().unwrap_or_else(|e| e.into_inner());
    w.retain(|e| match e.upgrade() {
        Some(e) => {
            e.set();
            true
        }
        None => false,
    });
}

/// Wakes `e` on every endpoint change while it is alive.
pub(crate) fn subscribe(e: &Arc<Event>) {
    WAKERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(Arc::downgrade(e));
}

/// The active endpoints of `flow`, the default one first.
fn describe(e: &IMMDeviceEnumerator, flow: Flow) -> Vec<Device> {
    let default = wasapi::default_device(e, flow)
        .and_then(|d| wasapi::device_id(&d))
        .ok();
    let input = flow == Flow::Capture;
    let mut l: Vec<_> = wasapi::active_devices(e, flow)
        .unwrap_or_default()
        .iter()
        .filter_map(|d| {
            let key = wasapi::device_id(d).ok()?;
            let p = wasapi::props(d);
            let mix = wasapi::mix_format(d).ok();
            Some(Device {
                id: id_of(&key),
                is_default: default.as_deref() == Some(key.as_str()),
                name: p.name,
                input,
                kind: kind_of(input, p.form_factor, &p.enumerator),
                rate: mix.map_or(48_000, |m| m.rate),
                channels: mix.map_or(2, |m| m.channels),
                key,
            })
        })
        .collect();
    l.sort_by_key(|d| !d.is_default);
    l
}

/// The active endpoints, outputs first and each direction's default one
/// first in it (the system server's AudioService reads it so); cached until
/// the next change.
pub fn list() -> Vec<Device> {
    static CACHE: Mutex<Option<(u32, Vec<Device>)>> = Mutex::new(None);
    let g = generation();
    if let Some((cg, l)) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
        && *cg == g
    {
        return l.clone();
    }
    let l = on_worker(|e| {
        let mut l = describe(e, Flow::Render);
        l.extend(describe(e, Flow::Capture));
        l
    })
    .unwrap_or_default();
    *CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some((g, l.clone()));
    l
}

/// The default endpoint of `input` or output.
pub fn default_device(input: bool) -> Option<Device> {
    list()
        .into_iter()
        .find(|d| d.input == input && d.is_default)
}

/// The default output endpoint's master volume and mute; sets them first
/// when given (`level` 0..1).
pub fn master(level: Option<f32>, mute: Option<bool>) -> Option<(f32, bool)> {
    on_worker(move |e| {
        let d = wasapi::default_device(e, Flow::Render).ok()?;
        wasapi::endpoint_volume(&d, level, mute).ok()
    })
    .flatten()
}

/// The default input's level and mute (read only).
pub fn capture_master() -> Option<(f32, bool)> {
    on_worker(move |e| {
        let d = wasapi::default_device(e, Flow::Capture).ok()?;
        wasapi::endpoint_volume(&d, None, None).ok()
    })
    .flatten()
}

/// This process's session volume and mute (its entry in the volume mixer);
/// sets them first when given.
pub fn session(set: Option<(f32, bool)>) -> Option<(f32, bool)> {
    on_worker(move |e| {
        let d = wasapi::default_device(e, Flow::Render).ok()?;
        wasapi::session_volume(&d, set)
            .map_err(|err| crate::log(false, format_args!("session volume: {err}")))
            .ok()
    })
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_kinds() {
        let a = id_of("{0.0.0.00000000}.{abc}");
        assert!(a > 0 && a <= 0x7fff_ffff);
        assert_eq!(a, id_of("{0.0.0.00000000}.{abc}"));
        assert_ne!(a, id_of("{0.0.1.00000000}.{abc}"));
        assert_eq!(kind_of(false, 1, "HDAUDIO"), DeviceKind::Speaker);
        assert_eq!(kind_of(false, 3, "BTHENUM"), DeviceKind::BluetoothA2dp);
        assert_eq!(kind_of(true, 5, "BTHHFENUM"), DeviceKind::BluetoothSco);
        assert_eq!(kind_of(false, 5, "USB"), DeviceKind::UsbHeadset);
        assert_eq!(kind_of(false, 8, "HDAUDIO"), DeviceKind::Hdmi);
        assert_eq!(kind_of(true, 4, "INTELAUDIO"), DeviceKind::Microphone);
    }

    #[test]
    fn lists_endpoints() {
        // The machine's endpoints, when it has an audio service.
        let l = list();
        for d in &l {
            assert!(d.id > 0);
            assert!(d.rate >= 8000, "{d:?}");
            assert!(d.channels >= 1, "{d:?}");
        }
        // Outputs before inputs, each direction's default one first.
        assert!(l.is_sorted_by_key(|d| (d.input, !d.is_default)), "{l:?}");
    }
}
