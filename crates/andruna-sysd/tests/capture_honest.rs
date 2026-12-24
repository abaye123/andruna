//! Honest capture results through sysd's capture channel (ADR 0134, ADR
//! 0176), with both ends in this process as in `capture_channel.rs`:
//!
//! - Windows' microphone setting turned off: the open fails with `EACCES`
//!   even with `RECORD_AUDIO` (an AudioRecord stays uninitialized), and no
//!   capture runs;
//! - no microphone on the machine (CI runners have none): the open fails
//!   with `ENODEV`, never a stream of silence;
//! - with a microphone: sysd reports that the app uses it from its first
//!   start to its last stop or close, and while an app mutes it the
//!   capture delivers silence (ADR 0273).
//!
//! Runs on every machine: which of the last two holds depends on whether
//! Windows has a default capture endpoint, and the test says which ran.

use std::fs::File;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use andruna_media::errno;
use andruna_media::host::{AudioConfig, open};
use andruna_media::privacy::Consent;
use andruna_media::remote::Hooks;

#[derive(Default)]
struct Recorded {
    /// Windows' setting as the test sets it.
    windows_off: AtomicBool,
    /// Every `in_use` call, in order.
    uses: Mutex<Vec<bool>>,
    muted: Arc<AtomicBool>,
}

impl Hooks for Recorded {
    fn consent(&self) -> Consent {
        if self.windows_off.load(Ordering::SeqCst) {
            Consent::DeniedForDesktopApps
        } else {
            Consent::Allowed
        }
    }

    fn in_use(&self, active: bool) {
        self.uses.lock().unwrap().push(active);
    }

    fn muted(&self) -> Arc<AtomicBool> {
        self.muted.clone()
    }
}

fn mono_16k() -> AudioConfig {
    AudioConfig {
        size: size_of::<AudioConfig>() as u32,
        direction: 1,
        sample_rate: 16_000,
        channels: 1,
        encoding: 1,
        capacity_frames: 1600,
        flags: 0,
    }
}

#[test]
fn capture_is_refused_honestly_and_its_use_is_reported() {
    let (control, control_client) = andruna_binder::sys::create_channel().unwrap();
    let (data, data_client) = andruna_binder::sys::create_channel().unwrap();
    let hooks = Arc::new(Recorded::default());
    hooks.windows_off.store(true, Ordering::SeqCst);
    let h2 = hooks.clone();
    let _served = std::thread::spawn(move || {
        // RECORD_AUDIO is held: only Windows' setting and the device decide.
        andruna_media::remote::serve_with(File::from(control), File::from(data), || true, &*h2)
    });
    andruna_media::remote::set_channels(File::from(control_client), File::from(data_client));

    // Windows' setting is off: refused as a missing permission is, before
    // any endpoint is opened.
    assert_eq!(open(&mono_16k()).err(), Some(errno::EACCES));
    assert!(hooks.uses.lock().unwrap().is_empty());

    hooks.windows_off.store(false, Ordering::SeqCst);
    let has_input = andruna_media::devices::default_device(true).is_some();
    if !has_input {
        if std::env::var_os("ANDRUNA_REQUIRE_AUDIO").is_some() {
            panic!("no audio input on this machine");
        }
        // No microphone: Android's error, not silence.
        assert_eq!(open(&mono_16k()).err(), Some(errno::ENODEV));
        assert!(hooks.uses.lock().unwrap().is_empty());
        println!("no audio input here: the open failed with ENODEV");
        return;
    }

    let (h, info) = open(&mono_16k()).expect("capture through sysd");
    assert_eq!((info.sample_rate, info.channels), (16_000, 1));
    // Opened but not started: not in use yet.
    assert!(hooks.uses.lock().unwrap().is_empty());
    // SAFETY: the host functions, called as guest code calls them.
    unsafe {
        assert_eq!(andruna_media::host::audio_start(h), 0);
        let mut buf = vec![0i16; 1600];
        let n = andruna_media::host::audio_read(h, buf.as_mut_ptr().cast(), 1600, 2_000_000_000);
        assert_eq!(n, 1600, "100 ms of 16 kHz mono");
        // Muted while it captures: once what was captured before is read,
        // the frames go on coming and are silent.
        hooks.muted.store(true, Ordering::SeqCst);
        for _ in 0..5 {
            let n =
                andruna_media::host::audio_read(h, buf.as_mut_ptr().cast(), 1600, 2_000_000_000);
            assert_eq!(n, 1600);
        }
        assert_eq!(buf, vec![0i16; 1600]);
        hooks.muted.store(false, Ordering::SeqCst);
        assert_eq!(andruna_media::host::audio_stop(h), 0);
        assert_eq!(*hooks.uses.lock().unwrap(), vec![true, false]);
        assert_eq!(andruna_media::host::audio_start(h), 0);
        assert_eq!(andruna_media::host::audio_close(h), 0);
    }
    let uses = hooks.uses.lock().unwrap().clone();
    assert_eq!(uses, [true, false, true, false]);
    println!("captured through sysd; use reported from start to stop and to close");
}
