//! `andruna-app --host`: the app host process started by sysd.
//!
//! sysd creates the process suspended inside the package's AppContainer,
//! maps the boot image view into it and resumes it
//! ([ADR 0035](../../../docs/decisions/0035-warm-process-strategy.md)). The
//! process talks to sysd over two inherited anonymous pipes whose handle
//! values are in `ANDRUNA_HOST_CHANNEL` (`<read handle>;<write handle>`),
//! with the host protocol of `andruna_ipc::host`:
//!
//! 1. send `Hello`, receive `Attach` (package, data directory, ART root,
//!    entry, boot image view);
//! 2. register the boot image view with lx ([`andruna_lx::image`]) so ART
//!    maps its image from the view instead of reading the files;
//! 3. send `Running` and start the runtime as [`crate::execute`] does;
//! 4. the guest's `exit_group` sends `Exit` with the status (an exit hook
//!    of the linker); `Stop` from sysd ends the process with status 0.
//!
//! The app's standard output and error are pipes that sysd reads; this
//! process does not touch them.
//!
//! When the app has a task window, `Attach` carries the values of the
//! window channel's handles (inherited, after the two pipe ends in
//! `ANDRUNA_HOST_CHANNEL`); the host opens it as `--compositor` does, so
//! the guest's windows are the compositor's surfaces.
//!
//! A process without a window (started for background work, or its last
//! activity finished) gets one while it runs with [`ToHost::Window`]
//! ([`open_next_window`]).
//!
//! What runs is [`Entry::Main`] (a class's `main`, as `dalvikvm`),
//! [`Entry::Exec`] (a native guest program, as `--exec`), or the framework
//! ([`crate::framework`]): [`Entry::Framework`] runs `ActivityThread.main`
//! for the package and [`Entry::System`] the system server, both through
//! `andruna_app_process --application` (ADR 0051), with the Binder channel,
//! uid, mounts and properties of `Attach`. Without the framework in the ART
//! root the framework entries are refused with what is missing.

use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::net::SocketAddr;
use std::os::windows::io::{FromRawHandle, OwnedHandle, RawHandle};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Condvar, Mutex, mpsc};
use std::time::Duration;

use andruna_ipc::host::{self, Attach, Entry, FromHost, LocalAccess, ToHost};
use andruna_ipc::media::{AGAIN, AGAIN_AFTER, FileReply, FileRequest};
use andruna_ipc::window::FIRST_WINDOW;
use andruna_lx::fs::shared;
use andruna_lx::inet::local::{Access, Ask, Gate};
use andruna_lx::inet::through;

use crate::framework::{self, Role, SystemRoot};
use crate::{
    ART_APEX, Action, ArtRoot, Layout, Mode, Options, connect_compositor, execute, mounted_entries,
    plan,
};

/// Environment variable with the channel's handle values.
pub const CHANNEL_ENV: &str = "ANDRUNA_HOST_CHANNEL";

/// Exit status when the channel or the assignment is unusable.
pub const EXIT_REFUSED: i32 = 2;

/// The write end to sysd, shared by the main thread, the stop listener and
/// the exit hook.
static TO_SYSD: Mutex<Option<File>> = Mutex::new(None);

/// The sign-in's WebView progress as the message to sysd.
fn sign_in_step(p: andruna_webview::progress::Progress) -> host::SignInStep {
    use andruna_webview::progress::Progress;
    use host::SignInStep;
    match p {
        Progress::Unavailable(why) => SignInStep::NoWebView(why),
        Progress::CookiesClearing => SignInStep::CookiesClearing,
        Progress::CookiesCleared => SignInStep::CookiesCleared,
        Progress::Requested => SignInStep::PageRequested,
        Progress::Loaded(status) => SignInStep::PageLoaded(status),
        Progress::NotLoaded(error) => SignInStep::PageNotLoaded(error),
        Progress::Shown => SignInStep::Shown,
        Progress::Hidden => SignInStep::Hidden,
        Progress::CookiesRead => SignInStep::CookiesRead,
    }
}

fn send(m: &FromHost) {
    let mut g = TO_SYSD.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(w) = g.as_mut()
        && host::send(w, &m.encode()).is_err()
    {
        // sysd is gone; the job object ends this process soon.
        *g = None;
    }
}

/// The loopback endpoints outside the container this app may reach
/// through sysd (ADR 0148), as sysd last sent them.
static LOCAL_PROXIES: Mutex<Vec<SocketAddr>> = Mutex::new(Vec::new());

/// A connection asked of sysd and not answered yet.
type Waiter = mpsc::Sender<Result<Vec<u8>, i32>>;

/// Connections asked of sysd and not answered yet, by id.
static PENDING: Mutex<Option<HashMap<u32, Waiter>>> = Mutex::new(None);
static NEXT_ID: AtomicU32 = AtomicU32::new(1);

/// How long a connection through sysd may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// And one through the user's proxy: more than sysd gives the way to the
/// proxy and its answers together.
const THROUGH_TIMEOUT: Duration = Duration::from_secs(120);
/// Linux `ETIMEDOUT`.
const ETIMEDOUT: i32 = 110;

fn set_local_proxies(list: &[String]) {
    let v: Vec<SocketAddr> = list.iter().filter_map(|s| s.parse().ok()).collect();
    *LOCAL_PROXIES.lock().unwrap_or_else(|e| e.into_inner()) = v;
}

/// Whether `target` is one of the local proxies (an IPv4-mapped IPv6
/// address matches its IPv4 form).
fn is_local_proxy(list: &[SocketAddr], target: &SocketAddr) -> bool {
    list.iter()
        .any(|p| p.port() == target.port() && p.ip().to_canonical() == target.ip().to_canonical())
}

/// lx's loopback connector: a connection to a local proxy is made by sysd.
fn connect_through_sysd(family: i32, target: SocketAddr) -> Option<Result<Vec<u8>, i32>> {
    let listed = is_local_proxy(
        &LOCAL_PROXIES.lock().unwrap_or_else(|e| e.into_inner()),
        &target,
    );
    listed.then(|| ask_sysd_to_connect(family, target))
}

/// Has sysd make a connection and duplicate it into this process.
fn ask_sysd_to_connect(family: i32, target: SocketAddr) -> Result<Vec<u8>, i32> {
    ask_for_socket(CONNECT_TIMEOUT, |id| FromHost::Connect {
        id,
        family,
        target: target.to_string(),
    })
}

fn ask_for_socket(
    timeout: Duration,
    request: impl FnOnce(u32) -> FromHost,
) -> Result<Vec<u8>, i32> {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = mpsc::channel();
    PENDING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashMap::new)
        .insert(id, tx);
    send(&request(id));
    let r = rx.recv_timeout(timeout);
    if let Some(m) = PENDING.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        m.remove(&id);
    }
    // An answer that came between the two counts.
    r.or_else(|_| rx.try_recv()).unwrap_or(Err(ETIMEDOUT))
}

/// lx's way through the user's proxy (ADR 0289).
struct ThroughSysd;

impl through::Way for ThroughSysd {
    fn connect(&self, family: i32, host: &through::Host, port: u16) -> Result<Vec<u8>, i32> {
        let host = match host {
            through::Host::Ip(ip) => ip.to_string(),
            through::Host::Name(n) => n.clone(),
        };
        ask_for_socket(THROUGH_TIMEOUT, |id| FromHost::Through {
            id,
            family,
            host,
            port,
        })
    }

    fn refused(&self, what: through::Refused) {
        let what = match what {
            through::Refused::Datagram => "a datagram (UDP) to outside the local network",
            through::Refused::Incoming => "something from outside the local network",
            through::Refused::Lookup => "a question to the resolver for more than an address",
        };
        eprintln!("andruna-app: all connections go through the app's proxy; refused: {what}");
    }
}

/// Whether the app may use the local network (ADR 0247), as sysd says.
struct LocalNetwork {
    state: Mutex<LocalState>,
    changed: Condvar,
    /// Sends the question to sysd.
    ask: fn(),
}

#[derive(Default)]
struct LocalState {
    answer: Option<Access>,
    asked: bool,
}

/// Longer than sysd waits for the user.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(660);

impl LocalNetwork {
    const fn new(ask: fn()) -> Self {
        Self {
            state: Mutex::new(LocalState {
                answer: None,
                asked: false,
            }),
            changed: Condvar::new(),
            ask,
        }
    }

    fn set(&self, a: LocalAccess) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).answer = Some(match a {
            LocalAccess::Refused => Access::Refused,
            LocalAccess::Allowed => Access::Allowed,
            LocalAccess::ThroughSysd => Access::ThroughHost,
        });
        self.changed.notify_all();
    }

    fn access(&self, ask: Ask, timeout: Duration) -> Option<Access> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.answer.is_some() || ask == Ask::No {
            return st.answer;
        }
        if !st.asked {
            st.asked = true;
            (self.ask)();
        }
        if ask == Ask::Start {
            return None;
        }
        let (st, _) = self
            .changed
            .wait_timeout_while(st, timeout, |s| s.answer.is_none())
            .unwrap_or_else(|e| e.into_inner());
        // No answer is not a yes.
        Some(st.answer.unwrap_or(Access::Refused))
    }
}

static LOCAL_NETWORK: LocalNetwork = LocalNetwork::new(|| send(&FromHost::LocalNetwork));

/// lx's gate of the local network.
struct SysdGate;

impl Gate for SysdGate {
    fn access(&self, ask: Ask) -> Option<Access> {
        LOCAL_NETWORK.access(ask, ANSWER_TIMEOUT)
    }

    fn connect(&self, family: i32, target: SocketAddr) -> Result<Vec<u8>, i32> {
        ask_sysd_to_connect(family, target)
    }
}

/// The adapter of the app's connections (ADR 0250).
fn set_route(r: host::Route) {
    use andruna_lx::inet::route;
    route::set_user(match r {
        host::Route::Auto => route::Route::Auto,
        host::Route::Adapter(i) => route::Route::Adapter(i),
        host::Route::Gone => route::Route::Gone,
    });
}

/// The proxy of the process's WebViews (ADR 0250), with `all` for all they do
/// (ADR 0289).
fn web_proxy(p: &host::WebProxy, all: bool) -> andruna_webview::Proxy {
    use andruna_webview::Proxy;
    let through = match p {
        // There is always one then.
        host::WebProxy::Windows | host::WebProxy::None if all => return Proxy::Only(None),
        host::WebProxy::Windows => return Proxy::Windows,
        host::WebProxy::None => return Proxy::None,
        host::WebProxy::Through(e) => e.parse::<SocketAddr>().ok(),
    };
    let port = through.ok_or("no address".to_string()).and_then(|to| {
        crate::web_way::start(std::sync::Arc::new(move || {
            let info = ask_sysd_to_connect(2, to)
                .inspect_err(|e| eprintln!("andruna-app: a WebView connection: errno {e}"))
                .ok()?;
            andruna_lx::inet::stream_of(&info)
        }))
        .map_err(|e| e.to_string())
    });
    match port {
        Ok(p) if all => Proxy::Only(Some(p)),
        Ok(p) => Proxy::Loopback(p),
        // No way out is not the way past the user's choice.
        Err(e) => {
            eprintln!("andruna-app: the WebViews have no way out: {e}");
            if all {
                Proxy::Only(None)
            } else {
                Proxy::Unavailable
            }
        }
    }
}

fn on_connected(id: u32, result: Result<Vec<u8>, i32>) {
    let tx = PENDING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
        .and_then(|m| m.remove(&id));
    let left = match tx {
        Some(tx) => tx.send(result).err().map(|e| e.0),
        None => Some(result),
    };
    if let Some(Ok(info)) = left {
        // Nobody waits for it any more.
        andruna_lx::inet::discard(&info);
    }
}

/// Lets guest code reach the local proxies sysd names (ADR 0148), and the
/// local network as sysd says (ADR 0247).
fn enable_network(a: &Attach) {
    set_local_proxies(&a.local_proxies);
    set_route(a.route);
    if a.through {
        through::set_way(Box::new(ThroughSysd));
        through::require();
    }
    andruna_lx::inet::set_loopback_connector(Box::new(connect_through_sysd));
    if a.local_network {
        LOCAL_NETWORK.set(LocalAccess::Allowed);
    }
    andruna_lx::inet::local::set_gate(Box::new(SysdGate));
}

/// Files of the apps' shared storage asked of sysd and not answered yet.
static STORAGE: Mutex<Option<HashMap<u32, mpsc::Sender<FileReply>>>> = Mutex::new(None);

/// How long sysd may take for one file.
const STORAGE_TIMEOUT: Duration = Duration::from_secs(20);
/// Linux `EIO`.
const EIO: i32 = 5;

/// `/sdcard/Andruna` in this process: sysd opens each file, after it
/// checked what this app may do (ADR 0255).
struct SysdTree;

impl SysdTree {
    fn ask(request: FileRequest) -> Result<FileReply, i32> {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        STORAGE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(HashMap::new)
            .insert(id, tx);
        send(&FromHost::Storage { id, request });
        let r = rx.recv_timeout(STORAGE_TIMEOUT);
        if let Some(m) = STORAGE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            m.remove(&id);
        }
        // An answer that came between the two is dropped with its handle.
        match r.or_else(|_| rx.try_recv()) {
            Ok(FileReply::Error(e)) => Err(e),
            Ok(r) => Ok(r),
            Err(_) => Err(EIO),
        }
    }

    fn handle(value: u64) -> std::os::windows::io::OwnedHandle {
        // SAFETY: sysd duplicated the handle into this process for this one
        // answer, and nothing else in the process knows it.
        unsafe { std::os::windows::io::FromRawHandle::from_raw_handle(value as *mut _) }
    }
}

impl shared::Tree for SysdTree {
    fn open(
        &self,
        path: &str,
        how: shared::Open,
    ) -> Result<std::os::windows::io::OwnedHandle, i32> {
        let request = FileRequest::Open {
            path: path.into(),
            read: how.read,
            write: how.write,
            append: how.append,
            create: how.create,
            new: how.new,
            truncate: how.truncate,
        };
        loop {
            return match Self::ask(request.clone()) {
                Ok(FileReply::Handle(h)) => Ok(Self::handle(h)),
                Ok(_) => Err(EIO),
                Err(AGAIN) => {
                    std::thread::sleep(AGAIN_AFTER);
                    continue;
                }
                Err(e) => Err(e),
            };
        }
    }

    fn find(&self, path: &str) -> Result<shared::Found, i32> {
        match Self::ask(FileRequest::Stat { path: path.into() })? {
            FileReply::Handle(h) => Ok(shared::Found::File(Self::handle(h))),
            FileReply::Directory { modified_ms } => Ok(shared::Found::Directory { modified_ms }),
            _ => Err(EIO),
        }
    }

    fn list(&self, path: &str, from: usize) -> Result<(Vec<(String, bool)>, bool), i32> {
        match Self::ask(FileRequest::List {
            path: path.into(),
            from: from as u32,
        })? {
            FileReply::Entries { entries, more } => Ok((
                entries.into_iter().map(|e| (e.name, e.directory)).collect(),
                more,
            )),
            _ => Err(EIO),
        }
    }

    fn delete(&self, path: &str) -> Result<(), i32> {
        match Self::ask(FileRequest::Delete { path: path.into() })? {
            FileReply::Done => Ok(()),
            _ => Err(EIO),
        }
    }
}

fn on_stored(id: u32, reply: FileReply) {
    let tx = STORAGE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
        .and_then(|m| m.remove(&id));
    let left = match tx {
        Some(tx) => tx.send(reply).err().map(|e| e.0),
        None => Some(reply),
    };
    if let Some(FileReply::Handle(h)) = left {
        // Nobody waits for it any more.
        drop(SysdTree::handle(h));
    }
}

fn on_exit(code: i32) {
    if andruna_lx::image::region().is_some() {
        let s = andruna_lx::image::stats();
        eprintln!(
            "andruna-app: boot image view: {} KiB adopted, {} KiB copied",
            s.adopted / 1024,
            s.copied / 1024
        );
    }
    send(&FromHost::Exit { code, crash: None });
    let _ = TO_SYSD.lock().map(|mut g| g.as_mut().map(|w| w.flush()));
}

/// Parses `<read>;<write>` handle values. Further values (the window
/// channel's handles, which `Attach` names) may follow.
pub fn parse_channel(v: &str) -> Result<(usize, usize), String> {
    let mut it = v.split(';');
    let (Some(a), Some(b)) = (it.next(), it.next()) else {
        return Err(format!("{CHANNEL_ENV} is not `<read>;<write>`: {v}"));
    };
    let p = |s: &str| {
        s.trim()
            .parse::<usize>()
            .ok()
            .filter(|h| *h != 0)
            .ok_or_else(|| format!("{CHANNEL_ENV}: invalid handle `{s}`"))
    };
    Ok((p(a)?, p(b)?))
}

/// The capture channels sysd passed (ADR 0134): the control channel is the
/// value at the position `ANDRUNA_CAPTURE_CHANNEL` names among
/// `ANDRUNA_HOST_CHANNEL`'s, the data channel the next one.
pub fn capture_channels() -> Option<(File, File)> {
    channel_pair("ANDRUNA_CAPTURE_CHANNEL")
}

/// The camera channels sysd passed (ADR 0151), named by
/// `ANDRUNA_CAMERA_CHANNEL` as the capture channels are.
pub fn camera_channels() -> Option<(File, File)> {
    channel_pair("ANDRUNA_CAMERA_CHANNEL")
}

/// Names the window channel of a window this process owns.
pub const WINDOW_CHANNEL_ENV: &str = "ANDRUNA_WINDOW_CHANNEL";

/// The window channel of a window this process owns (ADR 0172): with
/// sysd's `window_owner` setting at `app`, `ANDRUNA_WINDOW_CHANNEL` names
/// the read end (sysd to the app) among `ANDRUNA_HOST_CHANNEL`'s values,
/// the write end the next one, as the capture channels are named.
pub fn window_channels() -> Option<(File, File)> {
    channel_pair(WINDOW_CHANNEL_ENV)
}

/// How long the host waits for sysd's window spec and the window.
const WINDOW_WAIT: Duration = Duration::from_secs(30);

/// Held by the thread of the process's first window while it has it: the
/// next first one waits for the end of the one before. No other window has
/// the number of one before it (ADR 0270).
static FIRST_WINDOW_TURN: Mutex<()> = Mutex::new(());

/// Opens the window `number` this process owns from sysd's spec on the
/// window channel and makes its surfaces the guest's windows; the channel keeps
/// running on a thread of its own. `opened` hears once, on that thread,
/// when the window is the guest's or why there is none.
fn own_window(
    number: u32,
    from_sysd: File,
    to_sysd: File,
    opened: impl FnOnce(Result<(), String>) + Send + 'static,
) -> Result<(), String> {
    let run = move || {
        let _turn = (number == FIRST_WINDOW)
            .then(|| FIRST_WINDOW_TURN.lock().unwrap_or_else(|e| e.into_inner()));
        let mut opened = Some(opened);
        let mut connection = None;
        let r = crate::window_host::serve(from_sysd, to_sysd, |c, hwnd| {
            let r = crate::attach_guest_window(number, c, hwnd).map(|c| connection = Some(c));
            if let Some(f) = opened.take() {
                f(r);
            }
        });
        if let Err(e) = &r {
            eprintln!("andruna-app: window channel: {e}");
        }
        if let Some(c) = connection {
            crate::detach_guest_window(number, &c);
        }
        if let Some(f) = opened.take() {
            f(Err(r.err().map_or_else(
                || "the window channel closed before the window opened".into(),
                |e| e.to_string(),
            )));
        }
    };
    std::thread::Builder::new()
        .name("window-channel".into())
        .spawn(run)
        .map(|_| ())
        .map_err(|e| format!("cannot start the window channel thread: {e}"))
}

/// [`own_window`] at the start of the process: waits for it.
fn open_own_window(from_sysd: File, to_sysd: File) -> Result<(), String> {
    let (tx, rx) = mpsc::channel();
    own_window(FIRST_WINDOW, from_sysd, to_sysd, move |r| {
        let _ = tx.send(r);
    })?;
    rx.recv_timeout(WINDOW_WAIT)
        .map_err(|_| "the app's window did not open".to_string())??;
    andruna_linker::profile::mark("own window opened");
    Ok(())
}

/// sysd gives the running process the window `number` ([`ToHost::Window`]):
/// the ends of its channel. sysd sees on the channel whether the window opens.
fn open_next_window(number: u32, read: u64, write: u64) {
    // SAFETY: sysd duplicated these two handles into this process for this
    // message; nothing else in the process knows them, and they are taken
    // once, here.
    let (r, w) = unsafe {
        (
            OwnedHandle::from_raw_handle(read as usize as RawHandle),
            OwnedHandle::from_raw_handle(write as usize as RawHandle),
        )
    };
    crate::task_windows::opening(number);
    let opened = move |r: Result<(), String>| {
        if let Err(e) = r {
            eprintln!("andruna-app: no window {number}: {e}");
            crate::task_windows::failed(number);
        }
    };
    if let Err(e) = own_window(number, File::from(r), File::from(w), opened) {
        opened(Err(e));
    }
}

/// The guest's window channel: the window this process owns when sysd
/// passed a window channel, else sysd's compositor's (`window`).
fn connect_window(window: Option<&str>) -> Result<(), String> {
    if let Some((r, w)) = window_channels() {
        return open_own_window(r, w);
    }
    if let Some(h) = window {
        connect_compositor(h)?;
        andruna_linker::profile::mark("compositor connected");
    }
    Ok(())
}

/// Vsyncs `--check-display-events` asks for, and how long it waits for
/// each.
const CHECK_FRAMES: u32 = 30;
const CHECK_WAIT: Duration = Duration::from_secs(2);

/// `andruna-app --window-host`: only the window this process owns, from
/// the window channel sysd passed, without a guest (tests and the
/// development tools). Returns when sysd closes the channel.
///
/// The window channel becomes the process's, as for a guest. With
/// `check_display_events` (`--check-display-events`) a thread opens a
/// display event connection on it as the guest's Choreographer does
/// ([`crate::display::check`]) and writes what it saw to standard error:
/// `display events: <n> vsyncs, period <ns> ns` or
/// `display events failed: <why>`.
pub fn run_window_only(check_display_events: bool) -> i32 {
    let Some((r, w)) = window_channels() else {
        eprintln!("andruna-app: {WINDOW_CHANNEL_ENV} names no window channel");
        return EXIT_REFUSED;
    };
    let opened = |c, hwnd| {
        if let Err(e) = crate::attach_guest_window(FIRST_WINDOW, c, hwnd) {
            eprintln!("andruna-app: {e}");
            return;
        }
        if !check_display_events {
            return;
        }
        let spawned = std::thread::Builder::new()
            .name("display-events-check".into())
            .spawn(|| match crate::display::check(CHECK_FRAMES, CHECK_WAIT) {
                Ok(c) => eprintln!(
                    "andruna-app: display events: {} vsyncs, period {} ns",
                    c.vsyncs, c.period_ns
                ),
                Err(e) => eprintln!("andruna-app: display events failed: {e}"),
            });
        if let Err(e) = spawned {
            eprintln!("andruna-app: display events failed: no thread: {e}");
        }
    };
    match crate::window_host::serve(r, w, opened) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("andruna-app: window channel: {e}");
            EXIT_REFUSED
        }
    }
}

fn channel_pair(env: &str) -> Option<(File, File)> {
    let at: usize = std::env::var(env).ok()?.parse().ok()?;
    let v = std::env::var(CHANNEL_ENV).ok()?;
    let values: Vec<usize> = v
        .split(';')
        .skip(at)
        .take(2)
        .map(|s| s.trim().parse::<usize>().ok().filter(|h| *h != 0))
        .collect::<Option<_>>()?;
    let [control, data] = values[..] else {
        return None;
    };
    // SAFETY: sysd passes these handles in the process's handle list for
    // this process alone; nothing else takes them, and each pair is taken
    // once (at start).
    Some(unsafe {
        (
            File::from(OwnedHandle::from_raw_handle(control as RawHandle)),
            File::from(OwnedHandle::from_raw_handle(data as RawHandle)),
        )
    })
}

fn open_channel() -> Result<(File, File), String> {
    let v = std::env::var(CHANNEL_ENV)
        .map_err(|_| format!("{CHANNEL_ENV} is not set; --host is started by sysd"))?;
    let (r, w) = parse_channel(&v)?;
    // SAFETY: sysd passes these handles in the process's handle list for
    // this process alone; nothing else in the process owns or closes them,
    // and they are taken exactly once here.
    let (r, w) = unsafe {
        (
            OwnedHandle::from_raw_handle(r as RawHandle),
            OwnedHandle::from_raw_handle(w as RawHandle),
        )
    };
    Ok((File::from(r), File::from(w)))
}

/// Guest directory and Windows directory pairs.
pub type Mounts = Vec<(String, PathBuf)>;

/// The framework start of an assignment with the framework or system
/// entry: what runs, the system root, and the mounts besides the
/// layout's own.
pub fn framework_for(a: &Attach) -> Result<(framework::Start, Option<SystemRoot>, Mounts), String> {
    let role = match &a.entry {
        Entry::Framework { start_seq, .. } => Role::App {
            package: a.package.clone(),
            start_seq: *start_seq,
        },
        Entry::System => Role::System,
        Entry::Main { .. } | Entry::Exec { .. } => return Err("not a framework entry".into()),
    };
    let system = (!a.system_root.is_empty()).then(|| SystemRoot::new(&a.system_root));
    let mut art_options = a.runtime_options.clone();
    if a.boot_image.is_some() {
        art_options.push("-Xnorelocate".into());
    }
    let mut mounts = Mounts::new();
    for m in &a.mounts {
        if !m.guest.starts_with('/') || m.guest.split('/').any(|c| c == "." || c == "..") {
            return Err(format!("invalid guest mount `{}`", m.guest));
        }
        mounts.push((m.guest.clone(), PathBuf::from(&m.host)));
    }
    Ok((
        framework::Start {
            role,
            mode: Mode::parse(&a.mode)?,
            art_options,
            boot_image: true,
        },
        system,
        mounts,
    ))
}

/// `name=value` entries as pairs; malformed entries are refused.
pub fn properties(entries: &[String]) -> Result<Vec<(&str, &str)>, String> {
    entries
        .iter()
        .map(|e| {
            e.split_once('=')
                .filter(|(k, _)| !k.is_empty())
                .ok_or_else(|| format!("invalid property `{e}`"))
        })
        .collect()
}

/// The command-line options equivalent to an assignment.
pub fn options_for(a: &Attach) -> Result<Options, String> {
    let action = match &a.entry {
        Entry::Main {
            classpath,
            class,
            args,
        } => Action::Run {
            classpath: classpath.iter().map(PathBuf::from).collect(),
            class: class.clone(),
            args: args.clone(),
        },
        Entry::Exec { program, args } => Action::Exec {
            exe: PathBuf::from(program),
            args: args.clone(),
        },
        Entry::Framework { .. } | Entry::System => {
            return Err("the framework entry has no command line; see framework_for".into());
        }
    };
    let mut art_options = a.runtime_options.clone();
    if a.boot_image.is_some() {
        // The view is at the image's own address; relocating would copy it.
        art_options.push("-Xnorelocate".into());
    }
    Ok(Options {
        art_root: Some(PathBuf::from(&a.art_root)),
        data: Some(PathBuf::from(&a.data_dir)),
        mode: Mode::parse(&a.mode)?,
        no_boot_image: false,
        art_options,
        compositor: a.window.clone(),
        framework: false,
        adopt_handles: false,
        action,
    })
}

/// What a host prints when it has a console window (tests look for it).
pub const CONSOLE_WINDOW_LINE: &str = "andruna-app: this host process has a console window";

/// Registers the boot image view sysd mapped with lx.
fn adopt_boot_image(b: &host::BootImage) -> Result<(), String> {
    let extents = b
        .extents
        .iter()
        .map(|x| {
            if x.path
                .split('/')
                .any(|c| c.is_empty() || c == "." || c == "..")
            {
                return Err(format!("invalid boot image path `{}`", x.path));
            }
            // The ART root's `framework` directory (the framework's boot
            // image extension) is `/system/framework`; the rest is the ART
            // module's.
            let path = match x.path.strip_prefix("framework/") {
                Some(rest) => format!("{}/{rest}", crate::SYSTEM_FRAMEWORK),
                None => format!("{ART_APEX}/{}", x.path),
            };
            Ok(andruna_lx::image::Extent {
                path: path.into_bytes(),
                offset: x.offset,
                addr: x.addr as usize,
                len: x.len as usize,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    andruna_lx::image::adopt(b.base as usize, b.size as usize, extents).map_err(|e| {
        format!(
            "the boot image view at {:#x} (+{:#x}) is not usable: {e:?}",
            b.base, b.size
        )
    })
}

/// Runs the host. Returns only on failure (the guest ends the process).
pub fn run() -> i32 {
    andruna_linker::profile::mark("andruna-app host main");
    let (mut from_sysd, to_sysd) = match open_channel() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("andruna-app: {e}");
            return EXIT_REFUSED;
        }
    };
    *TO_SYSD.lock().unwrap_or_else(|e| e.into_inner()) = Some(to_sysd);
    send(&FromHost::Hello {
        pid: std::process::id(),
        version: env!("CARGO_PKG_VERSION").into(),
    });
    if andruna_lx::fs::stream::has_console_window() {
        // sysd starts hosts without a console window; one here is a bug a
        // user sees (and closing it ends the app).
        eprintln!("{CONSOLE_WINDOW_LINE}");
    }
    let attach = match host::recv_to_host(&mut from_sysd) {
        Ok(Some(ToHost::Attach(a))) => *a,
        Ok(Some(ToHost::Stop)) | Ok(None) => return 0,
        Ok(Some(_)) => {
            send(&FromHost::Refused {
                message: "the first message is not the assignment".into(),
            });
            return EXIT_REFUSED;
        }
        Err(e) => {
            send(&FromHost::Refused {
                message: format!("cannot read the assignment: {e}"),
            });
            return EXIT_REFUSED;
        }
    };
    match start(&attach, from_sysd) {
        Ok(never) => match never {},
        Err(message) => {
            eprintln!("andruna-app: {message}");
            send(&FromHost::Refused { message });
            EXIT_REFUSED
        }
    }
}

fn start(a: &Attach, from_sysd: File) -> Result<std::convert::Infallible, String> {
    // First: without it nothing was prepared either (no boot image), and a
    // later step would report that instead of the processor.
    andruna_linker::tls::supported().map_err(|e| e.to_string())?;
    // The process's Android uid (and its group, as Android gives every app
    // a group of its own): getuid() is what the framework puts in the
    // process's AttributionSource, which providers check against the
    // Binder calling uid that sysd registered.
    andruna_lx::process::set_ids(a.uid, a.uid);
    andruna_lx::properties::define(&properties(&a.properties)?);
    enable_network(a);
    if let Some(b) = a.binder {
        // SAFETY: the host has not started any thread yet (the channel
        // thread starts later), so nothing reads the environment
        // concurrently. The binder device takes the inherited channel from
        // this variable on its first open (ADR 0036).
        unsafe { std::env::set_var(andruna_binder::transport::HANDLE_ENV, b.to_string()) };
    }
    if matches!(a.entry, Entry::Framework { .. } | Entry::System) {
        return start_framework(a, from_sysd);
    }
    let opts = options_for(a)?;
    if let Some(b) = &a.boot_image {
        adopt_boot_image(b)?;
    }
    let art = match ArtRoot::locate(opts.art_root.as_deref(), None) {
        Ok(a) => a,
        // A native program needs no ART (as with `--exec`).
        Err(_) if matches!(opts.action, Action::Exec { .. }) => {
            ArtRoot::empty_in(opts.data.as_deref())?
        }
        Err(e) => return Err(e),
    };
    let layout = Layout::new(art, opts.data.as_deref());
    let p = plan(&opts, &layout)?;
    layout.install(&mounted_entries(&opts.action))?;
    keep_std_streams(true)?;
    connect_window(opts.compositor.as_deref())?;
    run_attached(p, from_sysd)
}

fn keep_std_streams(null_input: bool) -> Result<(), String> {
    andruna_lx::fs::stream::keep_std_streams(null_input)
        .map_err(|e| format!("standard streams: errno {}", e.0))
}

fn start_framework(a: &Attach, from_sysd: File) -> Result<std::convert::Infallible, String> {
    let (start, system, mut mounts) = framework_for(a)?;
    mounts.extend(framework::mounts());
    if let Some(b) = &a.boot_image {
        adopt_boot_image(b)?;
    }
    let unavailable = |e: String| format!("the framework entry is not available: {e}");
    let art = ArtRoot::locate(Some(Path::new(&a.art_root)), None).map_err(unavailable)?;
    let layout = Layout::new(art, Some(Path::new(&a.data_dir)));
    let p = framework::plan(&start, &layout, system.as_ref()).map_err(unavailable)?;
    // An isolated service's process has neither the app's data nor its other
    // processes (ADR 0262).
    let isolated = (99_000..=99_999).contains(&a.uid);
    framework::prepare(&start, &layout.data, isolated)?;
    layout.install_with(&[], &mounts)?;
    framework::mount_system_libs(&p.search)?;
    // The system server's standard input is sysd's control pipe.
    keep_std_streams(!matches!(a.entry, Entry::System))?;
    connect_window(a.window.as_deref())?;
    if matches!(a.entry, Entry::Framework { .. }) {
        shared::set(Box::new(SysdTree));
        // The app's processes may signal each other and see each other in
        // /proc (ADR 0262). Without it the app runs, alone as far as it
        // can tell.
        if !isolated && let Err(e) = andruna_lx::sibling::join(&a.package) {
            eprintln!(
                "andruna-app: the app's other processes are not reachable: errno {}",
                e.0
            );
        }
        // And connect to each other's sockets by name (ADR 0272); an
        // isolated one knows its own names only.
        if !isolated {
            andruna_lx::socket::join(&a.package);
        }
        let profile = if a.google_sign_in {
            host::SIGN_IN_WEBVIEW_PROFILE
        } else {
            host::WEBVIEW_PROFILE
        };
        crate::configure_webview(
            Path::new(&a.data_dir),
            profile,
            web_proxy(&a.web_proxy, a.through),
        );
        // Until sysd says that the app is in use (ADR 0248).
        andruna_webview::host::set_in_use(andruna_webview::host::InUse {
            camera: false,
            microphone: false,
        });
        andruna_webview::host::set_local_network(|| {
            matches!(
                LOCAL_NETWORK.access(Ask::No, Duration::ZERO),
                Some(Access::Allowed | Access::ThroughHost)
            )
        });
        if a.google_sign_in {
            // microG waits without a limit and shows no error of its page:
            // sysd ends a sign-in that does not get on (ADR 0191).
            andruna_webview::progress::observe(Box::new(|p| {
                send(&FromHost::SignIn(sign_in_step(p)))
            }));
        }
    }
    if matches!(a.entry, Entry::System) {
        // sysd passes the system server its broker channel and the files
        // of document grants as handles duplicated into this process; the
        // services open them as /dev/andruna-handle/<value> (ADR 0089).
        andruna_lx::handles::enable();
    }
    if std::env::var_os("ANDRUNA_APP_TRACE").is_some() {
        eprintln!("andruna-app: {} {}", p.exe.display(), p.argv.join(" "));
    }
    run_attached(p, from_sysd)
}

/// Sends `Running` and runs the guest program; the channel thread ends the
/// process on `Stop`.
fn run_attached(p: crate::Plan, mut from_sysd: File) -> Result<std::convert::Infallible, String> {
    andruna_linker::process::set_exit_hook(on_exit);
    std::thread::Builder::new()
        .name("sysd-channel".into())
        .spawn(move || {
            loop {
                match host::recv_to_host(&mut from_sysd) {
                    Ok(Some(ToHost::Stop)) => {
                        andruna_linker::process::exit_process(0);
                    }
                    Ok(Some(ToHost::Attach(_))) => continue,
                    Ok(Some(ToHost::LocalProxies(v))) => set_local_proxies(&v),
                    Ok(Some(ToHost::Route(r))) => set_route(r),
                    Ok(Some(ToHost::Window {
                        number,
                        read,
                        write,
                    })) => open_next_window(number, read, write),
                    Ok(Some(ToHost::Connected { id, result })) => on_connected(id, result),
                    Ok(Some(ToHost::Stored { id, reply })) => on_stored(id, reply),
                    Ok(Some(ToHost::LocalNetwork(a))) => LOCAL_NETWORK.set(a),
                    Ok(Some(ToHost::InUse { camera, microphone })) => {
                        andruna_webview::host::set_in_use(andruna_webview::host::InUse {
                            camera,
                            microphone,
                        });
                    }
                    // sysd closed the channel: it ends the process through
                    // the job when it needs to.
                    Ok(None) | Err(_) => break,
                }
            }
        })
        .map_err(|e| format!("cannot start the channel thread: {e}"))?;
    crate::memory_maps::start();
    send(&FromHost::Running);
    andruna_linker::profile::mark("host attached");
    execute(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attach(entry: Entry, boot: bool) -> Attach {
        Attach {
            package: "com.example.app".into(),
            data_dir: r"C:\d".into(),
            art_root: r"C:\art".into(),
            entry,
            mode: "int".into(),
            runtime_options: vec!["-Xmx64m".into()],
            boot_image: boot.then(|| host::BootImage {
                base: 0x6000_0000,
                size: 0x1_0000,
                extents: vec![],
            }),
            window: None,
            uid: 10_001,
            binder: None,
            system_root: String::new(),
            mounts: vec![],
            properties: vec!["servicemanager.ready=true".into()],
            local_proxies: vec![],
            google_sign_in: false,
            local_network: false,
            route: host::Route::Auto,
            web_proxy: host::WebProxy::Windows,
            through: false,
        }
    }

    #[test]
    fn local_proxies_match_mapped_addresses() {
        let list: Vec<SocketAddr> = vec!["127.0.0.1:8888".parse().unwrap()];
        for (t, want) in [
            ("127.0.0.1:8888", true),
            ("[::ffff:127.0.0.1]:8888", true),
            ("127.0.0.1:8889", false),
            ("[::1]:8888", false),
        ] {
            assert_eq!(is_local_proxy(&list, &t.parse().unwrap()), want, "{t}");
        }
    }

    /// sysd is asked once, no answer is not a yes, and a change arrives.
    #[test]
    fn the_local_network_asks_sysd_once() {
        static ASKED: AtomicU32 = AtomicU32::new(0);
        static N: LocalNetwork = LocalNetwork::new(|| {
            ASKED.fetch_add(1, Ordering::SeqCst);
        });
        let soon = Duration::from_millis(50);
        assert_eq!(N.access(Ask::No, soon), None);
        assert_eq!(ASKED.load(Ordering::SeqCst), 0);
        assert_eq!(N.access(Ask::Start, soon), None);
        assert_eq!(N.access(Ask::Wait, soon), Some(Access::Refused));
        let waiting: Vec<_> = (0..2)
            .map(|_| std::thread::spawn(|| N.access(Ask::Wait, Duration::from_secs(30))))
            .collect();
        N.set(LocalAccess::ThroughSysd);
        for t in waiting {
            assert_eq!(t.join().unwrap(), Some(Access::ThroughHost));
        }
        assert_eq!(ASKED.load(Ordering::SeqCst), 1);
        N.set(LocalAccess::Refused);
        assert_eq!(N.access(Ask::Start, soon), Some(Access::Refused));
    }

    #[test]
    fn channel_values() {
        assert_eq!(parse_channel("12;34"), Ok((12, 34)));
        assert_eq!(parse_channel("12;34;56;78;9a"), Ok((12, 34)));
        assert!(parse_channel("12").is_err());
        assert!(parse_channel("0;3").is_err());
        assert!(parse_channel("a;3").is_err());
    }

    #[test]
    fn assignment_to_options() {
        let main = Entry::Main {
            classpath: vec![r"C:\app\hello.dex".into()],
            class: "Hello".into(),
            args: vec!["x".into()],
        };
        let o = options_for(&attach(main.clone(), true)).unwrap();
        assert_eq!(o.mode, Mode::Int);
        assert_eq!(o.art_options, vec!["-Xmx64m", "-Xnorelocate"]);
        assert_eq!(o.data, Some(PathBuf::from(r"C:\d")));
        assert_eq!(
            o.action,
            Action::Run {
                classpath: vec![PathBuf::from(r"C:\app\hello.dex")],
                class: "Hello".into(),
                args: vec!["x".into()],
            }
        );
        let o = options_for(&attach(main, false)).unwrap();
        assert_eq!(o.art_options, vec!["-Xmx64m"]);
        assert_eq!(o.compositor, None);
        let mut a = attach(
            Entry::Exec {
                program: r"C:\app\gles_window".into(),
                args: vec!["5".into()],
            },
            false,
        );
        a.window = Some("1a4:10000:1b0:1b4".into());
        let o = options_for(&a).unwrap();
        assert_eq!(o.compositor.as_deref(), Some("1a4:10000:1b0:1b4"));
        assert_eq!(
            o.action,
            Action::Exec {
                exe: PathBuf::from(r"C:\app\gles_window"),
                args: vec!["5".into()],
            }
        );
        let fw = Entry::Framework {
            activity: None,
            start_seq: 3,
        };
        let e = options_for(&attach(fw, false)).unwrap_err();
        assert!(e.contains("framework"), "{e}");
        assert_eq!(
            properties(&["a.b=1".into(), "c=".into()]).unwrap(),
            vec![("a.b", "1"), ("c", "")]
        );
        assert!(properties(&["=x".into()]).is_err());
    }

    #[test]
    fn framework_assignment() {
        let mut a = attach(
            Entry::Framework {
                activity: Some(".Main".into()),
                start_seq: 9,
            },
            true,
        );
        a.system_root = r"C:\andruna\system".into();
        a.mounts = vec![host::Mount {
            guest: "/data/app/com.example.app".into(),
            host: r"C:\apps\com.example.app".into(),
        }];
        let (start, system, mounts) = framework_for(&a).unwrap();
        assert_eq!(
            start.role,
            Role::App {
                package: "com.example.app".into(),
                start_seq: 9
            }
        );
        assert_eq!(start.art_options, vec!["-Xmx64m", "-Xnorelocate"]);
        assert_eq!(system, Some(SystemRoot::new(r"C:\andruna\system")));
        assert_eq!(
            mounts,
            vec![(
                "/data/app/com.example.app".to_string(),
                PathBuf::from(r"C:\apps\com.example.app")
            )]
        );
        a.entry = Entry::System;
        a.system_root.clear();
        let (start, system, _) = framework_for(&a).unwrap();
        assert_eq!((start.role, system), (Role::System, None));
        a.mounts[0].guest = "/data/../x".into();
        assert!(framework_for(&a).is_err());
    }
}
