//! InputChannel ends that an app process created for the task window it
//! owns (ADR 0172, task T5 of `docs/plan/app-owned-window.md`).
//!
//! With `window_owner=app` the app process runs the compositor for its own
//! task window, so it creates the window's InputChannels itself
//! (`andruna_app::window_input`) and its window procedure publishes
//! pointer, key and wheel input on them in that process, with no hop
//! through sysd. The app's end of each channel must still reach
//! `ViewRootImpl` through the system server's `addToDisplay` (`@andruna
//! input-channel` and `child-input`, ADR 0086), and a process in an
//! AppContainer cannot duplicate a handle into the system server. So the
//! app gives that end up and names its handle value in its own process;
//! sysd takes it from there ([`take_from_app`]) and duplicates it into the
//! system server ([`pass_on`]), as it does with the ends its own compositor
//! creates.
//!
//! The app is not trusted. The value it names is looked up in the app's
//! own handle table, so it can only name the app's own objects. sysd takes
//! the handle with `DUPLICATE_CLOSE_SOURCE` (the app keeps no copy) and
//! passes it on only when it is an end of a message-mode pipe
//! ([`andruna_seqpacket::is_seqpacket`]); anything else is closed and
//! refused, before anything reaches the system server.
//!
//! The exchange on the window channel ([`andruna_ipc::window`]): for
//! `@andruna input-channel` sysd sends [`ToApp::InputChannel`] and waits
//! for [`FromApp::InputChannel`] with the value ([`REPLY_TIMEOUT`]); for
//! `child-input` the same with [`ToApp::ChildInput`]. Binding, hiding and
//! removing a further window's channel are sent on as
//! [`ToApp::BindChildInput`], [`ToApp::UnplaceChildInput`] and
//! [`ToApp::RemoveChildInput`]. The app process is opened by its id for
//! `PROCESS_DUP_HANDLE`; the id cannot name another process meanwhile,
//! since the supervisor holds the app's process handle until it ends.
//!
//! All `unsafe` code of the module is the `DuplicateHandle` and
//! `OpenProcess` calls and taking ownership of their results.

use std::collections::HashMap;
use std::ffi::c_void;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use andruna_compositor::child_input::ChildFlags;
use andruna_compositor::compositor::{SurfaceId, WindowId};
use andruna_compositor::geom::Rect;
use andruna_ipc::window::{self as proto, FromApp, ToApp};
use andruna_seqpacket::SeqPacket;
use windows::Win32::Foundation::{
    DUPLICATE_CLOSE_SOURCE, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE,
};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_DUP_HANDLE};

use super::WindowManager;
use super::broker::{Effect, Outcome};
use crate::{info, warn};

/// How long sysd waits for the app's answer to an InputChannel request.
pub const REPLY_TIMEOUT: Duration = Duration::from_secs(5);

/// Requests by window and id, and where their answer goes.
type Waiting = HashMap<(WindowId, u32), mpsc::SyncSender<FromApp>>;

/// The InputChannel requests waiting for the app's answer.
#[derive(Default)]
pub(super) struct Replies {
    next: AtomicU32,
    waiting: Mutex<Waiting>,
    /// The window service's tokens of the main channels, with the id of the
    /// request that made each, which is the app's name for it.
    main: Mutex<HashMap<(WindowId, u64), u32>>,
}

impl Replies {
    fn waiting(&self) -> std::sync::MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn main(&self) -> std::sync::MutexGuard<'_, HashMap<(WindowId, u64), u32>> {
        self.main.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The bits of [`ToApp::BindChildInput`] for the compositor's flags.
pub fn flag_bits(f: ChildFlags) -> u32 {
    let mut bits = 0;
    if f.touch_modal {
        bits |= proto::CHILD_INPUT_TOUCH_MODAL;
    }
    if f.focusable {
        bits |= proto::CHILD_INPUT_FOCUSABLE;
    }
    if f.watch_outside {
        bits |= proto::CHILD_INPUT_WATCH_OUTSIDE;
    }
    bits
}

fn not_connected() -> io::Error {
    io::Error::new(
        io::ErrorKind::NotConnected,
        "the app's window channel is not connected",
    )
}

/// The InputChannels of windows the app process owns.
impl WindowManager {
    /// The window's main InputChannel, created by the app: the app's end,
    /// taken out of the app's process.
    pub(super) fn app_input_channel(&self, window: WindowId, token: u64) -> io::Result<SeqPacket> {
        match self.ask_app(window, |id| ToApp::InputChannel { id })? {
            FromApp::InputChannel {
                handle: Some(value),
                id,
            } => {
                let open: Vec<WindowId> = self.state().tasks.keys().copied().collect();
                let mut main = self.input_replies.main();
                main.retain(|(w, _), _| open.contains(w));
                main.insert((window, token), id);
                drop(main);
                let app = self.open_app(window)?;
                let end = take_from_app(app.as_raw_handle(), value);
                if let Err(e) = &end {
                    warn!("app_input_channel_refused", window = window.0, error = e);
                }
                info!("app_input_channel", window = window.0);
                end
            }
            _ => Err(io::Error::other("the app created no InputChannel")),
        }
    }

    /// Which main channel has the focus. One the app did not make has none.
    pub(super) fn app_focus_input_channel(
        &self,
        window: WindowId,
        token: Option<u64>,
    ) -> io::Result<()> {
        let id = token.and_then(|t| self.input_replies.main().get(&(window, t)).copied());
        self.send_input(window, ToApp::FocusInputChannel { id })
    }

    /// A further window's InputChannel, created by the app: its id and
    /// the app's end, taken out of the app's process.
    pub(super) fn app_child_input(&self, window: WindowId) -> io::Result<(u64, SeqPacket)> {
        match self.ask_app(window, |id| ToApp::ChildInput { id })? {
            FromApp::ChildInput {
                channel: Some((child, value)),
                ..
            } => {
                let app = self.open_app(window)?;
                let end = take_from_app(app.as_raw_handle(), value);
                if let Err(e) = &end {
                    warn!("app_child_input_refused", window = window.0, error = e);
                }
                let end = end?;
                if child == 0 {
                    return Err(io::Error::other("the app named child input 0"));
                }
                Ok((child, end))
            }
            _ => Err(io::Error::other("the app created no child InputChannel")),
        }
    }

    /// Places a further window's channel in the app's window.
    pub(super) fn app_bind_child_input(
        &self,
        window: WindowId,
        child: u64,
        surface: SurfaceId,
        rect: Rect,
        flags: ChildFlags,
    ) -> io::Result<()> {
        self.send_input(
            window,
            ToApp::BindChildInput {
                child,
                surface: surface.0,
                rect: proto::Rect::new(rect.left, rect.top, rect.right, rect.bottom),
                flags: flag_bits(flags),
            },
        )
    }

    pub(super) fn app_unplace_child_input(&self, window: WindowId, child: u64) -> io::Result<()> {
        self.send_input(window, ToApp::UnplaceChildInput { child })
    }

    pub(super) fn app_remove_child_input(&self, window: WindowId, child: u64) -> io::Result<()> {
        self.send_input(window, ToApp::RemoveChildInput { child })
    }

    fn send_input(&self, window: WindowId, m: ToApp) -> io::Result<()> {
        if self.send(window, m) {
            Ok(())
        } else {
            Err(not_connected())
        }
    }

    /// Sends the request `make` builds with a new id and waits for the
    /// app's answer (InputChannels here, surfaces in
    /// [`super::app_surface`]).
    pub(super) fn ask_app(
        &self,
        window: WindowId,
        make: impl FnOnce(u32) -> ToApp,
    ) -> io::Result<FromApp> {
        let id = self.input_replies.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::sync_channel(1);
        self.input_replies.waiting().insert((window, id), tx);
        let r = if self.send(window, make(id)) {
            rx.recv_timeout(REPLY_TIMEOUT).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the app did not answer the request",
                )
            })
        } else {
            Err(not_connected())
        };
        self.input_replies.waiting().remove(&(window, id));
        // An answer that came just after the wait ended: its handle is
        // taken and closed, not left open in the app.
        if r.is_err()
            && let Ok(late) = rx.try_recv()
        {
            self.discard(window, &late);
        }
        r
    }

    /// Takes the answers to InputChannel requests out of what the broker
    /// passed on (`Effect::Other`) and hands them to the waiting request.
    pub(super) fn take_input_replies(&self, window: WindowId, mut o: Outcome) -> Outcome {
        o.effects.retain(|e| match e {
            Effect::Other(
                m @ (FromApp::InputChannel { .. }
                | FromApp::ChildInput { .. }
                | FromApp::SurfaceAdded { .. }),
            ) => {
                self.input_reply(window, m.clone());
                false
            }
            _ => true,
        });
        o
    }

    fn input_reply(&self, window: WindowId, m: FromApp) {
        let id = match &m {
            FromApp::InputChannel { id, .. }
            | FromApp::ChildInput { id, .. }
            | FromApp::SurfaceAdded { id, .. } => *id,
            _ => return,
        };
        let waiter = self.input_replies.waiting().remove(&(window, id));
        // Without a waiting request (it gave up), the handle is closed.
        let unclaimed = match waiter {
            Some(tx) => match tx.try_send(m) {
                Ok(()) => return,
                Err(mpsc::TrySendError::Full(m) | mpsc::TrySendError::Disconnected(m)) => m,
            },
            None => m,
        };
        self.discard(window, &unclaimed);
    }

    /// Closes the handle an answer names in the app's process, or removes
    /// the surface an answer added, when nobody waits for it.
    fn discard(&self, window: WindowId, m: &FromApp) {
        let value = match m {
            FromApp::SurfaceAdded {
                surface: Some(s), ..
            } => {
                self.send(window, ToApp::RemoveSurface { surface: *s });
                return;
            }
            FromApp::InputChannel {
                handle: Some(h), ..
            } => *h,
            FromApp::ChildInput {
                channel: Some((_, h)),
                ..
            } => *h,
            _ => return,
        };
        if let Ok(app) = self.open_app(window) {
            let _ = take_from_app(app.as_raw_handle(), value);
        }
    }

    /// The app process of `window`, for `PROCESS_DUP_HANDLE`.
    fn open_app(&self, window: WindowId) -> io::Result<OwnedHandle> {
        let pid = self
            .state()
            .tasks
            .get(&window)
            .and_then(|t| t.pid)
            .ok_or_else(|| io::Error::other("the window's app process is not known"))?;
        open_process(pid)
    }
}

/// Opens process `pid` for `PROCESS_DUP_HANDLE`.
pub fn open_process(pid: u32) -> io::Result<OwnedHandle> {
    // SAFETY: no pointers; the result is checked.
    let h = unsafe { OpenProcess(PROCESS_DUP_HANDLE, false, pid) }.map_err(io::Error::from)?;
    // SAFETY: a new process handle of this process that nothing else owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(h.0) })
}

/// This process's pseudo handle (`GetCurrentProcess`).
pub fn current_process() -> RawHandle {
    -1isize as RawHandle
}

/// Whether `value` can be a kernel handle in a process: not 0, a multiple
/// of 4, and below 2^32 (which also excludes pseudo handles such as -1).
pub fn plausible_handle(value: u64) -> bool {
    value != 0 && value.is_multiple_of(4) && value <= u64::from(u32::MAX)
}

/// Takes the handle `value` out of the app process `app` (a handle with
/// `PROCESS_DUP_HANDLE`): the app's copy is closed whatever the handle
/// is, and the end is returned only when it is an InputChannel end (a
/// message-mode pipe).
pub fn take_from_app(app: RawHandle, value: u64) -> io::Result<SeqPacket> {
    if !plausible_handle(value) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{value:#x} is not a handle value"),
        ));
    }
    let mut local = HANDLE::default();
    // SAFETY: `app` is a process handle the caller holds for the call;
    // `value` is only a number resolved in that process's handle table (an
    // unknown value makes the call fail); `local` receives a new handle of
    // this process.
    unsafe {
        DuplicateHandle(
            HANDLE(app),
            HANDLE(value as usize as *mut c_void),
            HANDLE(current_process()),
            &mut local,
            0,
            false,
            DUPLICATE_SAME_ACCESS | DUPLICATE_CLOSE_SOURCE,
        )
    }
    .map_err(io::Error::from)?;
    // SAFETY: a new handle of this process that nothing else owns.
    let owned = unsafe { OwnedHandle::from_raw_handle(local.0) };
    SeqPacket::from_handle(owned).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("the app named a handle that is not an InputChannel end: {e}"),
        )
    })
}

/// [`take_from_app`], then the end duplicated into `target` (a handle
/// with `PROCESS_DUP_HANDLE`, the system server): its value there, which
/// `target` owns from now on. sysd keeps no copy.
pub fn pass_on(app: RawHandle, value: u64, target: RawHandle) -> io::Result<u64> {
    let end = take_from_app(app, value)?;
    Ok(end.duplicate_into(target, false)? as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::io::IntoRawHandle;
    use std::time::Duration;

    /// The value an app would name: its end, given up.
    fn given_up(end: SeqPacket) -> u64 {
        end.into_handle().into_raw_handle() as usize as u64
    }

    fn adopt(value: u64) -> SeqPacket {
        // SAFETY: a handle value this test owns and passes on once.
        let h = unsafe { OwnedHandle::from_raw_handle(value as usize as RawHandle) };
        SeqPacket::from_handle(h).unwrap()
    }

    #[test]
    fn handle_values_are_checked_before_windows_sees_them() {
        for v in [0, 2, 6, 1 << 33, u64::MAX] {
            let e = take_from_app(current_process(), v).err().unwrap();
            assert_eq!(e.kind(), io::ErrorKind::InvalidInput, "{v:#x}");
        }
        assert!(plausible_handle(4));
        assert!(plausible_handle(u64::from(u32::MAX) - 3));
    }

    #[test]
    fn an_input_channel_end_is_taken_and_works() {
        let (dispatcher, app) = SeqPacket::pair().unwrap();
        let taken = take_from_app(current_process(), given_up(app)).unwrap();
        dispatcher
            .send(b"key", andruna_seqpacket::Send::Block)
            .unwrap();
        assert_eq!(taken.recv(Some(Duration::from_secs(5))).unwrap(), b"key");
        taken
            .send(b"finished", andruna_seqpacket::Send::Block)
            .unwrap();
        assert_eq!(
            dispatcher.recv(Some(Duration::from_secs(5))).unwrap(),
            b"finished"
        );
    }

    #[test]
    fn passed_on_into_the_target_process() {
        let (dispatcher, app) = SeqPacket::pair().unwrap();
        let there = pass_on(current_process(), given_up(app), current_process()).unwrap();
        assert!(plausible_handle(there));
        let end = adopt(there);
        dispatcher
            .send(b"motion", andruna_seqpacket::Send::Block)
            .unwrap();
        assert_eq!(end.recv(Some(Duration::from_secs(5))).unwrap(), b"motion");
    }

    /// The exchange over the window channel's pipes, with this process as
    /// the app: sysd asks for the main and a child InputChannel, takes the
    /// ends the app gives up and gets working channels; bind, unplace and
    /// remove reach the app; an answer without a channel, or naming a
    /// handle that is not an InputChannel end, is an error.
    #[test]
    fn sysd_takes_the_channels_the_app_creates() {
        use crate::wm::broker::tests as b;
        use crate::wm::{TaskSpec, WindowManager, WindowOwner, WindowSettings};
        use andruna_ipc::window::{self as proto, FromApp, ToApp};

        if WindowOwner::from_env().is_some_and(|o| o != WindowOwner::App) {
            return;
        }
        let dir = std::env::temp_dir().join(format!("andruna-wm-input-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("window-settings.txt"), "window_owner=app\n").unwrap();
        let wm = WindowManager::new();
        wm.set_window_settings(Some(WindowSettings::new(dir.clone())));
        let mut opened = wm
            .open_task(&TaskSpec {
                package: "org.example.input".into(),
                title: "Input".into(),
                ..Default::default()
            })
            .unwrap();
        let w = opened.window;
        let (mut from_sysd, mut to_sysd) = opened.app_pipes.take().unwrap();
        wm.serve_app(w, std::process::id());
        match proto::recv_to_app(&mut from_sysd).unwrap() {
            Some(ToApp::Spec(_)) => {}
            m => panic!("{m:?}"),
        }
        let own = crate::sys::TestWindow::new().unwrap();
        let send = |to: &mut std::io::PipeWriter, m: FromApp| proto::send(to, &m.encode()).unwrap();
        send(&mut to_sysd, FromApp::Created { hwnd: own.0 as u64 });
        send(&mut to_sysd, b::configuration(0));

        // The app: answers each request as andruna-app does, with ends
        // whose dispatcher sides it keeps; reports the other messages.
        let (seen_tx, seen) = std::sync::mpsc::channel();
        let app = std::thread::spawn(move || {
            let mut dispatchers = Vec::new();
            let mut file = None;
            while let Ok(Some(m)) = proto::recv_to_app(&mut from_sysd) {
                let reply = match &m {
                    ToApp::InputChannel { id } if dispatchers.is_empty() => {
                        let (d, a) = SeqPacket::pair().unwrap();
                        dispatchers.push(d);
                        Some(FromApp::InputChannel {
                            id: *id,
                            handle: Some(given_up(a)),
                        })
                    }
                    // A second request: a lying app names a file.
                    ToApp::InputChannel { id } if file.is_none() => {
                        let path = std::env::temp_dir()
                            .join(format!("andruna-wm-input-file-{}", std::process::id()));
                        std::fs::write(&path, b"x").unwrap();
                        let f = std::fs::File::open(&path).unwrap();
                        file = Some(path);
                        Some(FromApp::InputChannel {
                            id: *id,
                            handle: Some(f.into_raw_handle() as usize as u64),
                        })
                    }
                    ToApp::InputChannel { id } => Some(FromApp::InputChannel {
                        id: *id,
                        handle: None,
                    }),
                    ToApp::ChildInput { id } => {
                        let (d, a) = SeqPacket::pair().unwrap();
                        dispatchers.push(d);
                        Some(FromApp::ChildInput {
                            id: *id,
                            channel: Some((7, given_up(a))),
                        })
                    }
                    _ => None,
                };
                match reply {
                    Some(r) => send(&mut to_sysd, r),
                    None => {
                        let _ = seen_tx.send(m);
                    }
                }
                // Each new end gets a message from its dispatcher.
                if let Some(d) = dispatchers.last() {
                    let _ = d.send(b"hello", andruna_seqpacket::Send::NonBlock);
                }
            }
            if let Some(p) = file {
                let _ = std::fs::remove_file(p);
            }
            drop(to_sysd);
        });

        let main = wm
            .input_channel(w, 40)
            .expect("the app's main InputChannel");
        assert_eq!(main.recv(Some(Duration::from_secs(5))).unwrap(), b"hello");
        let (child, end) = wm.child_input(w).expect("the app's child InputChannel");
        assert_eq!(child, 7);
        assert_eq!(end.recv(Some(Duration::from_secs(5))).unwrap(), b"hello");
        let flags = ChildFlags {
            touch_modal: true,
            focusable: false,
            watch_outside: true,
        };
        wm.bind_child_input(w, 7, SurfaceId(3), Rect::new(1, 2, 30, 40), flags)
            .unwrap();
        wm.unplace_child_input(w, 7).unwrap();
        wm.remove_child_input(w, 7).unwrap();
        let next = || seen.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(
            next(),
            ToApp::BindChildInput {
                child: 7,
                surface: 3,
                rect: proto::Rect::new(1, 2, 30, 40),
                flags: proto::CHILD_INPUT_TOUCH_MODAL | proto::CHILD_INPUT_WATCH_OUTSIDE,
            }
        );
        assert_eq!(next(), ToApp::UnplaceChildInput { child: 7 });
        assert_eq!(next(), ToApp::RemoveChildInput { child: 7 });
        // The app knows its main channel by the id of the request.
        for token in [Some(40), None, Some(99)] {
            wm.focus_input_channel(w, token).unwrap();
        }
        let ToApp::FocusInputChannel { id: Some(_) } = next() else {
            panic!("the channel has no name");
        };
        assert_eq!(next(), ToApp::FocusInputChannel { id: None });
        assert_eq!(next(), ToApp::FocusInputChannel { id: None });

        // A file is not an InputChannel end; no channel is an error too.
        let e = wm.input_channel(w, 41).err().unwrap();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData, "{e}");
        assert!(wm.input_channel(w, 42).is_err());

        // The stand-in app ends when sysd lets go of the channel.
        drop(app);
        wm.close(w);
        drop(wm);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn flag_bits_are_the_protocols() {
        assert_eq!(flag_bits(ChildFlags::default()), 0);
        assert_eq!(
            flag_bits(ChildFlags {
                touch_modal: true,
                focusable: true,
                watch_outside: true,
            }),
            0x7
        );
    }

    #[test]
    fn other_handles_are_refused() {
        // A byte-mode pipe is not an InputChannel end.
        let (reader, _writer) = std::io::pipe().unwrap();
        let v = reader.into_raw_handle() as usize as u64;
        let e = pass_on(current_process(), v, current_process())
            .err()
            .unwrap();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        // Nor is a file.
        let path = std::env::temp_dir().join(format!("andruna-app-input-{}", std::process::id()));
        std::fs::write(&path, b"x").unwrap();
        let f = std::fs::File::open(&path).unwrap();
        let v = f.into_raw_handle() as usize as u64;
        let e = take_from_app(current_process(), v).err().unwrap();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        let _ = std::fs::remove_file(&path);
    }
}
