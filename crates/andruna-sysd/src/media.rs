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
//!
//! Windows can take seconds to give the controls (the first ones on a busy
//! PC did). The updates come on the thread that reads the system server's
//! lines, where the answers of closing apps wait behind them, so a thread of
//! its own talks to Windows.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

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

/// The controls of one package.
trait Controls {
    fn show(&self, s: &Shown) -> Result<(), String>;
    /// Takes them away.
    fn close(self: Box<Self>);
}

/// Makes the controls of a package; the buttons go to the sink.
type Open = Box<dyn Fn(&str, &ButtonSink) -> Result<Box<dyn Controls>, String> + Send>;

/// The controls of every package that shows a session.
pub struct MediaControls {
    shared: Arc<Shared>,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    shown: HashMap<String, Shown>,
    /// The packages whose controls are not brought up to date yet, the
    /// oldest change first; each is there once.
    due: VecDeque<String>,
    ended: bool,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl MediaControls {
    pub fn new(sink: ButtonSink) -> Self {
        Self::with(sink, Box::new(sys::open))
    }

    fn with(sink: ButtonSink, open: Open) -> Self {
        let shared = Arc::new(Shared::default());
        let mine = shared.clone();
        let spawned = std::thread::Builder::new()
            .name("media-controls".into())
            .spawn(move || keep_up(&mine, &sink, &open));
        if let Err(e) = spawned {
            crate::warn!("media_controls_failed", package = "-", error = e);
        }
        Self { shared }
    }

    /// Applies an update. Does not wait for Windows.
    pub fn update(&self, u: MediaUpdate) {
        let mut state = self.shared.lock();
        let package = match u {
            MediaUpdate::Session {
                package,
                state: playback,
                position_ms,
                speed,
                duration_ms,
                actions,
                title,
                artist,
                album,
            } => {
                let shown = state.shown.entry(package.clone()).or_default();
                *shown = Shown {
                    state: playback,
                    position_ms,
                    speed,
                    duration_ms,
                    actions,
                    title,
                    artist,
                    album,
                    art: shown.art.take(),
                };
                package
            }
            MediaUpdate::Art { package, png } => {
                state.shown.entry(package.clone()).or_default().art = png;
                package
            }
            MediaUpdate::End { package } => {
                state.shown.remove(&package);
                package
            }
        };
        if !state.due.contains(&package) {
            state.due.push_back(package);
        }
        self.shared.changed.notify_one();
    }

    /// What a package's controls show, if any, or will once Windows gave
    /// them.
    pub fn shown(&self, package: &str) -> Option<Shown> {
        self.shared.lock().shown.get(package).cloned()
    }
}

impl Drop for MediaControls {
    fn drop(&mut self) {
        self.shared.lock().ended = true;
        self.shared.changed.notify_one();
    }
}

/// Brings Windows' controls up to date with what the packages show, until
/// the [`MediaControls`] are dropped.
fn keep_up(shared: &Shared, sink: &ButtonSink, open: &Open) {
    let mut controls: HashMap<String, Box<dyn Controls>> = HashMap::new();
    loop {
        let (package, shown) = {
            let mut state = shared
                .changed
                .wait_while(shared.lock(), |s| !s.ended && s.due.is_empty())
                .unwrap_or_else(|e| e.into_inner());
            if state.ended {
                return;
            }
            let Some(package) = state.due.pop_front() else {
                continue;
            };
            let shown = state.shown.get(&package).cloned();
            (package, shown)
        };
        let Some(shown) = shown else {
            if let Some(c) = controls.remove(&package) {
                c.close();
            }
            crate::info!("media_controls_ended", package = package);
            continue;
        };
        if !controls.contains_key(&package) {
            match open(&package, sink) {
                Ok(c) => {
                    controls.insert(package.clone(), c);
                }
                Err(e) => crate::warn!("media_controls_failed", package = package, error = e),
            }
        }
        if let Some(c) = controls.get(&package) {
            match c.show(&shown) {
                Err(e) => crate::warn!("media_controls_failed", package = package, error = e),
                Ok(()) => crate::info!(
                    "media_controls_shown",
                    package = package,
                    status = format!("{:?}", status(shown.state)),
                    title_len = shown.title.len(),
                    art_bytes = shown.art.as_ref().map_or(0, Vec::len)
                ),
            }
        }
    }
}

#[cfg(windows)]
mod sys {
    use super::{ButtonSink, Shown, Status, buttons, key, status};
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
        /// Destroyed after the controls were taken away ([`Self::take_away`]).
        _window: crate::sys::HiddenWindow,
    }

    pub fn open(package: &str, sink: &ButtonSink) -> Result<Box<dyn super::Controls>, String> {
        let (sink, pkg) = (sink.clone(), package.to_string());
        Controls::for_package(package, Box::new(move |code| sink(&pkg, code)))
            .map(|c| Box::new(c) as _)
            .map_err(|e| e.to_string())
    }

    impl super::Controls for Controls {
        fn show(&self, s: &Shown) -> Result<(), String> {
            self.update(s).map_err(|e| e.to_string())
        }

        fn close(self: Box<Self>) {
            self.take_away();
        }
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
        fn for_package(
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

        fn update(&self, s: &Shown) -> windows::core::Result<()> {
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

        fn take_away(self) {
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
    use super::{ButtonSink, Controls};
    pub fn open(_: &str, _: &ButtonSink) -> Result<Box<dyn Controls>, String> {
        Err("no media controls on this platform".into())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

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

    fn session(package: &str, title: &str) -> MediaUpdate {
        MediaUpdate::Session {
            package: package.into(),
            state: 3,
            position_ms: 1000,
            speed: 1.0,
            duration_ms: 180_000,
            actions: action::PLAY_PAUSE,
            title: title.into(),
            artist: "Artist".into(),
            album: String::new(),
        }
    }

    /// Windows' side: says what it is asked for.
    struct Told(String, mpsc::Sender<String>);

    impl Controls for Told {
        fn show(&self, s: &Shown) -> Result<(), String> {
            let _ = self.1.send(format!("{} {} {:?}", self.0, s.title, s.art));
            Ok(())
        }
        fn close(self: Box<Self>) {
            let _ = self.1.send(format!("{} closed", self.0));
        }
    }

    const SOON: Duration = Duration::from_secs(20);

    /// The updates come on the thread that reads the system server's lines:
    /// none waits for Windows, which here gives no controls before the test
    /// lets it.
    #[test]
    fn updates_do_not_wait_for_windows() {
        let (tell, told) = mpsc::channel();
        let (go_on, wait) = mpsc::channel::<()>();
        let open: Open = Box::new(move |package, _| {
            let _ = tell.send(format!("{package} opens"));
            wait.recv_timeout(SOON).map_err(|e| e.to_string())?;
            Ok(Box::new(Told(package.to_string(), tell.clone())))
        });
        let m = Arc::new(MediaControls::with(Arc::new(|_, _| {}), open));
        let (done, returned) = mpsc::channel();
        let updates = m.clone();
        std::thread::spawn(move || {
            updates.update(session("a.b", "One"));
            updates.update(session("c.d", "Gone"));
            updates.update(MediaUpdate::End {
                package: "c.d".into(),
            });
            updates.update(MediaUpdate::Art {
                package: "a.b".into(),
                png: Some(vec![1, 2, 3]),
            });
            updates.update(session("a.b", "Two"));
            let _ = done.send(());
        });
        returned
            .recv_timeout(Duration::from_secs(5))
            .expect("an update waited for Windows");
        // What is shown is known at once.
        let s = m.shown("a.b").unwrap();
        assert_eq!(
            (s.state, s.title.as_str(), s.art.as_deref()),
            (3, "Two", Some(&[1u8, 2, 3][..]))
        );
        assert!(m.shown("c.d").is_none());

        // Windows gets there, to the last state of each package.
        go_on.send(()).unwrap();
        let mut got = Vec::new();
        while got.last().map(String::as_str) != Some("a.b Two Some([1, 2, 3])") {
            got.push(told.recv_timeout(SOON).expect("told"));
        }
        assert_eq!(got[0], "a.b opens");
        assert!(!got.iter().any(|l| l.starts_with("c.d")), "{got:?}");
        m.update(MediaUpdate::End {
            package: "a.b".into(),
        });
        assert_eq!(told.recv_timeout(SOON).unwrap(), "a.b closed");
        assert!(m.shown("a.b").is_none());
    }
}
