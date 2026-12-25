//! Windows' system media transport controls for the apps' media sessions
//! (ADR 0133): each package's shown session (the system server's
//! `media-session` lines) appears on controls with the package's identity,
//! which Windows shows in its media overlay and on the lock screen, and
//! Windows' buttons and the keyboard's media keys come back as Android key
//! codes for the session.
//!
//! Windows ties the controls to a top-level window of the calling process.
//! The task window belongs to the app's process (ADR 0172), and an app that
//! plays in the background may have none, so each package gets a window of
//! sysd's that is never shown.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::framework::MediaUpdate;

/// Android's `KeyEvent` codes of the media keys.
pub mod key {
    pub const MEDIA_PLAY_PAUSE: i32 = 85;
    pub const MEDIA_STOP: i32 = 86;
    pub const MEDIA_NEXT: i32 = 87;
    pub const MEDIA_PREVIOUS: i32 = 88;
    pub const MEDIA_REWIND: i32 = 89;
    pub const MEDIA_FAST_FORWARD: i32 = 90;
    pub const MEDIA_PLAY: i32 = 126;
    pub const MEDIA_PAUSE: i32 = 127;
}

/// `PlaybackState` action bits.
mod action {
    pub const STOP: u64 = 1;
    pub const PAUSE: u64 = 2;
    pub const PLAY: u64 = 4;
    pub const REWIND: u64 = 8;
    pub const SKIP_TO_PREVIOUS: u64 = 16;
    pub const SKIP_TO_NEXT: u64 = 32;
    pub const FAST_FORWARD: u64 = 64;
    pub const PLAY_PAUSE: u64 = 512;
}

/// How Windows shows a session's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Playing,
    Paused,
    Stopped,
    Changing,
}

/// `PlaybackState`'s state as Windows' playback status.
pub fn status(state: i32) -> Status {
    match state {
        // Playing, fast forwarding, rewinding.
        3..=5 => Status::Playing,
        2 => Status::Paused,
        // Buffering, connecting, skipping.
        6 | 8..=11 => Status::Changing,
        // Stopped, error.
        _ => Status::Stopped,
    }
}

/// Which Windows buttons a session's actions enable.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Buttons {
    pub play: bool,
    pub pause: bool,
    pub stop: bool,
    pub next: bool,
    pub previous: bool,
    pub fast_forward: bool,
    pub rewind: bool,
}

pub fn buttons(actions: u64) -> Buttons {
    let has = |a| actions & a != 0;
    Buttons {
        play: has(action::PLAY) || has(action::PLAY_PAUSE),
        pause: has(action::PAUSE) || has(action::PLAY_PAUSE),
        stop: has(action::STOP),
        next: has(action::SKIP_TO_NEXT),
        previous: has(action::SKIP_TO_PREVIOUS),
        fast_forward: has(action::FAST_FORWARD),
        rewind: has(action::REWIND),
    }
}

/// A package's session as the controls show it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shown {
    pub state: i32,
    pub position_ms: u64,
    pub speed: f32,
    pub duration_ms: u64,
    pub actions: u64,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub art: Option<Vec<u8>>,
}

/// Sends a pressed button (an Android key code) to a package's session.
pub type ButtonSink = Arc<dyn Fn(&str, i32) + Send + Sync>;

/// The controls of every package that shows a session.
pub struct MediaControls {
    sink: ButtonSink,
    entries: Mutex<HashMap<String, Entry>>,
    /// Off in unit tests, which show nothing on the desktop.
    attach: bool,
}

struct Entry {
    shown: Shown,
    controls: Option<sys::Controls>,
}

impl MediaControls {
    pub fn new(sink: ButtonSink) -> Self {
        Self {
            sink,
            entries: Mutex::new(HashMap::new()),
            attach: true,
        }
    }

    /// Applies an update.
    pub fn update(&self, u: MediaUpdate) {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let package = match &u {
            MediaUpdate::Session { package, .. }
            | MediaUpdate::Art { package, .. }
            | MediaUpdate::End { package } => package.clone(),
        };
        if let MediaUpdate::End { .. } = u {
            if let Some(e) = entries.remove(&package)
                && let Some(c) = e.controls
            {
                c.close();
            }
            crate::info!("media_controls_ended", package = package);
            return;
        }
        let entry = entries.entry(package.clone()).or_insert(Entry {
            shown: Shown::default(),
            controls: None,
        });
        match u {
            MediaUpdate::Session {
                state,
                position_ms,
                speed,
                duration_ms,
                actions,
                title,
                artist,
                album,
                ..
            } => {
                entry.shown.state = state;
                entry.shown.position_ms = position_ms;
                entry.shown.speed = speed;
                entry.shown.duration_ms = duration_ms;
                entry.shown.actions = actions;
                entry.shown.title = title;
                entry.shown.artist = artist;
                entry.shown.album = album;
            }
            MediaUpdate::Art { png, .. } => entry.shown.art = png,
            MediaUpdate::End { .. } => unreachable!(),
        }
        if entry.controls.is_none() && self.attach {
            let sink = self.sink.clone();
            let pkg = package.clone();
            match sys::Controls::for_package(&package, Box::new(move |code| sink(&pkg, code))) {
                Ok(c) => entry.controls = Some(c),
                Err(e) => crate::warn!("media_controls_failed", package = package, error = e),
            }
        }
        if let Some(c) = &entry.controls {
            if let Err(e) = c.show(&entry.shown) {
                crate::warn!("media_controls_failed", package = package, error = e);
            } else {
                crate::info!(
                    "media_controls_shown",
                    package = package,
                    status = format!("{:?}", status(entry.shown.state)),
                    title_len = entry.shown.title.len(),
                    art_bytes = entry.shown.art.as_ref().map_or(0, Vec::len)
                );
            }
        }
    }

    /// What a package's controls show, if any.
    pub fn shown(&self, package: &str) -> Option<Shown> {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(package)
            .map(|e| e.shown.clone())
    }
}

#[cfg(windows)]
mod sys {
    use super::{Shown, Status, buttons, key, status};
    use windows::Foundation::{TimeSpan, TypedEventHandler};
    use windows::Media::{
        MediaPlaybackStatus, MediaPlaybackType, SystemMediaTransportControls,
        SystemMediaTransportControlsButton, SystemMediaTransportControlsButtonPressedEventArgs,
        SystemMediaTransportControlsTimelineProperties,
    };
    use windows::Storage::Streams::{IRandomAccessStream, RandomAccessStreamReference};
    use windows::Win32::Foundation::E_OUTOFMEMORY;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::WinRT::{BSOS_DEFAULT, CreateRandomAccessStreamOverStream};
    use windows::Win32::System::WinRT::{
        ISystemMediaTransportControlsInterop, RO_INIT_MULTITHREADED, RoInitialize,
    };
    use windows::Win32::UI::Shell::SHCreateMemStream;
    use windows::core::{HSTRING, factory};

    pub struct Controls {
        smtc: SystemMediaTransportControls,
        token: i64,
        /// Destroyed after the controls were taken away ([`Self::close`]).
        _window: crate::sys::HiddenWindow,
    }

    fn ensure_winrt() {
        // SAFETY: no pointers; an already initialized thread answers
        // S_FALSE or RPC_E_CHANGED_MODE, both fine for the calls below
        // (the controls are agile objects).
        let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
    }

    fn to_ticks(ms: u64) -> TimeSpan {
        TimeSpan {
            Duration: (ms as i64).saturating_mul(10_000),
        }
    }

    impl Controls {
        /// Controls that Windows shows as the app `package`; `on_button`
        /// gets the Android key code of each pressed button.
        pub fn for_package(
            package: &str,
            on_button: Box<dyn Fn(i32) + Send + Sync>,
        ) -> windows::core::Result<Self> {
            ensure_winrt();
            let window = crate::sys::HiddenWindow::new("Andruna.sysd.Media", package)?;
            // Windows names the app and shows its icon by this identity.
            let id = andruna_pkg::desktop::app_user_model_id(package);
            andruna_compositor::sys::shell::set_app_user_model_id(
                andruna_compositor::sys::win::Hwnd(window.handle()),
                &id,
            )?;
            let interop =
                factory::<SystemMediaTransportControls, ISystemMediaTransportControlsInterop>()?;
            // SAFETY: a live top-level window of this process.
            let smtc: SystemMediaTransportControls =
                unsafe { interop.GetForWindow(HWND(window.handle() as *mut _)) }?;
            let token = smtc.ButtonPressed(&TypedEventHandler::<
                SystemMediaTransportControls,
                SystemMediaTransportControlsButtonPressedEventArgs,
            >::new(move |_, args| {
                if let Some(args) = args.as_ref() {
                    let code = match args.Button()? {
                        SystemMediaTransportControlsButton::Play => key::MEDIA_PLAY,
                        SystemMediaTransportControlsButton::Pause => key::MEDIA_PAUSE,
                        SystemMediaTransportControlsButton::Stop => key::MEDIA_STOP,
                        SystemMediaTransportControlsButton::Next => key::MEDIA_NEXT,
                        SystemMediaTransportControlsButton::Previous => key::MEDIA_PREVIOUS,
                        SystemMediaTransportControlsButton::FastForward => key::MEDIA_FAST_FORWARD,
                        SystemMediaTransportControlsButton::Rewind => key::MEDIA_REWIND,
                        _ => return Ok(()),
                    };
                    on_button(code);
                }
                Ok(())
            }))?;
            smtc.SetIsEnabled(true)?;
            Ok(Self {
                smtc,
                token,
                _window: window,
            })
        }

        pub fn show(&self, s: &Shown) -> windows::core::Result<()> {
            ensure_winrt();
            let b = buttons(s.actions);
            let c = &self.smtc;
            c.SetIsPlayEnabled(b.play)?;
            c.SetIsPauseEnabled(b.pause)?;
            c.SetIsStopEnabled(b.stop)?;
            c.SetIsNextEnabled(b.next)?;
            c.SetIsPreviousEnabled(b.previous)?;
            c.SetIsFastForwardEnabled(b.fast_forward)?;
            c.SetIsRewindEnabled(b.rewind)?;
            c.SetPlaybackStatus(match status(s.state) {
                Status::Playing => MediaPlaybackStatus::Playing,
                Status::Paused => MediaPlaybackStatus::Paused,
                Status::Stopped => MediaPlaybackStatus::Stopped,
                Status::Changing => MediaPlaybackStatus::Changing,
            })?;
            let d = c.DisplayUpdater()?;
            d.SetType(MediaPlaybackType::Music)?;
            let m = d.MusicProperties()?;
            m.SetTitle(&HSTRING::from(s.title.as_str()))?;
            m.SetArtist(&HSTRING::from(s.artist.as_str()))?;
            m.SetAlbumTitle(&HSTRING::from(s.album.as_str()))?;
            match &s.art {
                Some(png) => {
                    // A memory stream over the PNG, without the
                    // asynchronous writers.
                    // SAFETY: `png` outlives the call, which copies it.
                    let mem = unsafe { SHCreateMemStream(Some(png)) }
                        .ok_or_else(|| windows::core::Error::from_hresult(E_OUTOFMEMORY))?;
                    // SAFETY: `mem` is a live IStream.
                    let stream: IRandomAccessStream =
                        unsafe { CreateRandomAccessStreamOverStream(&mem, BSOS_DEFAULT) }?;
                    d.SetThumbnail(&RandomAccessStreamReference::CreateFromStream(&stream)?)?;
                }
                None => d.SetThumbnail(None)?,
            }
            d.Update()?;
            if s.duration_ms > 0 {
                let t = SystemMediaTransportControlsTimelineProperties::new()?;
                t.SetStartTime(to_ticks(0))?;
                t.SetEndTime(to_ticks(s.duration_ms))?;
                t.SetMinSeekTime(to_ticks(0))?;
                t.SetMaxSeekTime(to_ticks(s.duration_ms))?;
                t.SetPosition(to_ticks(s.position_ms.min(s.duration_ms)))?;
                c.UpdateTimelineProperties(&t)?;
            }
            Ok(())
        }

        pub fn close(self) {
            ensure_winrt();
            let _ = self.smtc.RemoveButtonPressed(self.token);
            let _ = self
                .smtc
                .DisplayUpdater()
                .and_then(|d| d.ClearAll().and_then(|_| d.Update()));
            let _ = self.smtc.SetPlaybackStatus(MediaPlaybackStatus::Closed);
            let _ = self.smtc.SetIsEnabled(false);
        }
    }
}

#[cfg(not(windows))]
mod sys {
    use super::Shown;
    pub struct Controls;
    impl Controls {
        pub fn for_package(_: &str, _: Box<dyn Fn(i32) + Send + Sync>) -> Result<Self, String> {
            Err("no media controls on this platform".into())
        }
        pub fn show(&self, _: &Shown) -> Result<(), String> {
            Ok(())
        }
        pub fn close(self) {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_and_actions_map_to_windows() {
        assert_eq!(status(3), Status::Playing);
        assert_eq!(status(2), Status::Paused);
        assert_eq!(status(1), Status::Stopped);
        assert_eq!(status(6), Status::Changing);
        assert_eq!(status(7), Status::Stopped);
        let b = buttons(action::PLAY_PAUSE | action::SKIP_TO_NEXT);
        assert!(b.play && b.pause && b.next);
        assert!(!b.stop && !b.previous && !b.fast_forward && !b.rewind);
        assert_eq!(buttons(0), Buttons::default());
    }

    #[test]
    fn updates_build_the_shown_session() {
        let pressed = Arc::new(Mutex::new(Vec::new()));
        let p = pressed.clone();
        let mut m = MediaControls::new(Arc::new(move |pkg: &str, code| {
            p.lock().unwrap().push((pkg.to_string(), code))
        }));
        m.attach = false;
        m.update(MediaUpdate::Session {
            package: "a.b".into(),
            state: 3,
            position_ms: 1000,
            speed: 1.0,
            duration_ms: 180_000,
            actions: action::PLAY_PAUSE,
            title: "Song".into(),
            artist: "Artist".into(),
            album: String::new(),
        });
        m.update(MediaUpdate::Art {
            package: "a.b".into(),
            png: Some(vec![1, 2, 3]),
        });
        let s = m.shown("a.b").unwrap();
        assert_eq!(
            (s.state, s.title.as_str(), s.art.as_deref()),
            (3, "Song", Some(&[1u8, 2, 3][..]))
        );
        m.update(MediaUpdate::End {
            package: "a.b".into(),
        });
        assert!(m.shown("a.b").is_none());
        assert!(pressed.lock().unwrap().is_empty());
    }
}
