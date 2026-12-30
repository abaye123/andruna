//! The host channel: sysd and one app host process (`andruna-app --host`).
//!
//! sysd creates two anonymous pipes for each host and passes one end of
//! each in the process's handle list ([ADR 0036](../../../docs/decisions/0036-appcontainer-file-access-and-sysd-channel.md)):
//! the host reads [`ToHost`] messages from one and writes [`FromHost`]
//! messages to the other. Nothing is named, so nothing else on the machine
//! can open the channel.
//!
//! Frames use the length prefix and header layout of [`crate::proto`]
//! (`u32` length, `u16` version, `u16` kind, `u32` id), with their own
//! version [`HOST_PROTOCOL_VERSION`] and kinds; the id is always 0. Body
//! encoding is the same: little-endian integers, `u8` booleans, strings as
//! `u16` byte length and UTF-8, lists as `u16` count and items.
//!
//! The exchange:
//!
//! 1. host: [`FromHost::Hello`] as soon as it runs.
//! 2. sysd: [`ToHost::Attach`]: the package, what to run, the boot
//!    image sysd mapped into the process before it was resumed and, when
//!    the app has a task window, the values of the window channel's
//!    handles it inherited ([`Attach::window`]).
//! 3. host: [`FromHost::Running`] just before the runtime starts, or
//!    [`FromHost::Refused`] (and exit) when the assignment cannot run.
//! 4. host, any time: [`FromHost::MissingFunctions`]. The app's standard
//!    output and error are not on this channel: they are pipes sysd reads
//!    itself, so nothing written before the process ends is lost.
//! 5. host: [`FromHost::Exit`] with the exit status and, when the app
//!    crashed, a [`Crash`] report; then the process ends.
//!
//! sysd may send [`ToHost::Stop`] at any time; the host ends with status 0
//! without a crash report. It sends [`ToHost::LocalProxies`] when the
//! loopback endpoints the app may reach change (ADR 0148); the first list
//! is part of [`Attach`]. The host asks for a connection to one of them
//! with [`FromHost::Connect`]; sysd answers [`ToHost::Connected`] with the
//! same id. A process that runs without a task window gets one with
//! [`ToHost::Window`] (ADR 0187, stage 6). A path in other apps' shared
//! storage is asked with [`FromHost::Storage`] and answered with
//! [`ToHost::Stored`] (ADR 0255). What the process's pages may capture with
//! ([`ToHost::InUse`], ADR 0248) is sent after [`Attach`] and at each
//! change; until then it is nothing. A host that ends without
//! [`FromHost::Exit`]
//! (killed, or a fault in the host itself) is reported by sysd from its
//! exit code.

use std::io::{self, Read, Write};

use crate::media::{FileReply, FileRequest};
use crate::proto::{DecodeError, HEADER_LEN, read_frame, write_frame};

/// Version of the host channel protocol.
pub const HOST_PROTOCOL_VERSION: u16 = 12;

/// The folder in a package's data directory with its WebViews' profile
/// (WebView2's user data folder).
pub const WEBVIEW_PROFILE: &str = "webview2";

/// The same for the Google sign-in's WebView ([`Attach::google_sign_in`]):
/// sysd deletes it when the sign-in ends.
pub const SIGN_IN_WEBVIEW_PROFILE: &str = "webview2-sign-in";

/// Longest crash summary, in bytes.
pub const MAX_SUMMARY: usize = 8192;

mod kind {
    pub const ATTACH: u16 = 0x0101;
    pub const STOP: u16 = 0x0102;
    pub const LOCAL_PROXIES: u16 = 0x0103;
    pub const CONNECTED: u16 = 0x0104;
    pub const WINDOW: u16 = 0x0105;
    pub const STORED: u16 = 0x0108;
    pub const LOCAL_ACCESS: u16 = 0x0106;
    pub const ROUTE: u16 = 0x0107;
    pub const IN_USE: u16 = 0x0109;

    pub const HELLO: u16 = 0x0181;
    pub const RUNNING: u16 = 0x0182;
    pub const REFUSED: u16 = 0x0183;
    pub const MISSING: u16 = 0x0184;
    pub const EXIT: u16 = 0x0185;
    pub const CONNECT: u16 = 0x0186;
    pub const SIGN_IN: u16 = 0x0187;
    pub const STORAGE: u16 = 0x0189;
    pub const LOCAL_NETWORK: u16 = 0x0188;
    pub const THROUGH: u16 = 0x018A;
}

/// What the host runs for the package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    /// `main` of `class` with the class path (Windows paths), as
    /// `dalvikvm` runs it. Tag 1.
    Main {
        classpath: Vec<String>,
        class: String,
        args: Vec<String>,
    },
    /// The Android framework entry (`ActivityThread.main` through an
    /// `app_process`-like start), with the activity to open (`None`: the
    /// launcher activity). The activity is the system server's to launch
    /// (ADR 0051); the host only starts the framework. `start_seq` pairs
    /// the process's `attachApplication` with that launch. Tag 2.
    Framework {
        activity: Option<String>,
        start_seq: u64,
    },
    /// A native guest program (an Android ELF executable, Windows path)
    /// with its arguments, as `andruna-app --exec` runs it. For
    /// development and tests (native GL programs). Tag 3.
    Exec { program: String, args: Vec<String> },
    /// The system server: the framework's services in Java
    /// (`org.andruna.server.SystemServer`, ADR 0051). Tag 4.
    System,
}

/// A directory of the Windows file system mounted into the guest tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    /// Absolute guest path (for example `/data/app/com.example.app`).
    pub guest: String,
    /// Windows directory.
    pub host: String,
}

/// One run of file pages in the boot image view: bytes
/// `[offset, offset+len)` of the file at `path` are at `[addr, addr+len)`.
/// `path` is relative to the ART root with `/` separators (for example
/// `javalib/x86_64/boot.oat`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Extent {
    pub path: String,
    pub offset: u64,
    pub addr: u64,
    pub len: u64,
}

/// The boot image view sysd mapped into the process before it ran:
/// `[base, base+size)`, read-only, holding [`BootImage::extents`] and
/// zeros elsewhere.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BootImage {
    pub base: u64,
    pub size: u64,
    pub extents: Vec<Extent>,
}

/// The assignment of a host process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attach {
    pub package: String,
    /// The package's data directory (Windows path), mounted as the guest
    /// root.
    pub data_dir: String,
    /// The ART root (Windows path).
    pub art_root: String,
    pub entry: Entry,
    /// `int`, `jit` or `aot`.
    pub mode: String,
    /// Extra runtime options (`-X...`).
    pub runtime_options: Vec<String>,
    pub boot_image: Option<BootImage>,
    /// The task window's channel (andruna-compositor's window channel):
    /// the inherited handle values in the host process, in the command
    /// line form of `ChannelHandles::to_arg`
    /// (`section:capacity:to_app:to_compositor`, hexadecimal). `None`: the
    /// app has no window.
    pub window: Option<String>,
    /// The Android uid of the process (the package's uid; 1000 for the
    /// system server). Binder identity comes from sysd, not from this.
    pub uid: u32,
    /// The process's private channel to the Binder broker: its inherited
    /// handle value (ADR 0036), or `None` without Binder.
    pub binder: Option<u64>,
    /// The system root whose `lib64` holds libbinder and its libraries
    /// (Windows path); empty when there is none.
    pub system_root: String,
    /// More directories to mount (the package's code, for example).
    pub mounts: Vec<Mount>,
    /// System properties sysd defines for the process (`name=value`), on
    /// top of the runtime's defaults (ADR 0019): `servicemanager.ready`
    /// once servicemanager runs.
    pub properties: Vec<String>,
    /// The loopback endpoints outside the container the app may connect
    /// to through sysd (`ip:port`, `[ip6]:port`): the proxy Windows is
    /// configured to use when it runs on this PC (ADR 0148).
    pub local_proxies: Vec<String>,
    /// The process shows the Google sign-in (ADR 0180): its WebViews use
    /// [`SIGN_IN_WEBVIEW_PROFILE`].
    pub google_sign_in: bool,
    /// The process may use the local network (ADR 0247), and its token says
    /// so. Without it, the first use asks sysd ([`FromHost::LocalNetwork`]).
    pub local_network: bool,
    /// Which adapter the process's connections use (ADR 0250).
    pub route: Route,
    /// The proxy of its WebViews.
    pub web_proxy: WebProxy,
    /// All of its connections go through the app's own proxy
    /// ([`FromHost::Through`], ADR 0289), for as long as it runs.
    pub through: bool,
}

/// Which adapter of the PC a process's connections use.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Route {
    /// The one Windows chooses.
    #[default]
    Auto,
    /// The one with this interface index.
    Adapter(u32),
    /// The user chose one that is not connected, and no other.
    Gone,
}

impl Route {
    fn write(self, w: &mut W) {
        let (kind, index) = match self {
            Self::Auto => (0, 0),
            Self::Adapter(i) => (1, i),
            Self::Gone => (2, 0),
        };
        w.u8(kind);
        w.u32(index);
    }

    fn read(r: &mut R<'_>) -> Result<Self, DecodeError> {
        let (kind, index) = (r.u8()?, r.u32()?);
        Ok(match kind {
            0 => Self::Auto,
            1 => Self::Adapter(index),
            2 => Self::Gone,
            v => return Err(DecodeError::UnknownKind(u16::from(v))),
        })
    }
}

/// The proxy of a process's WebViews, for as long as it runs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum WebProxy {
    /// The one in Windows' settings.
    #[default]
    Windows,
    None,
    /// The app's way out through sysd, one of [`Attach::local_proxies`].
    Through(String),
}

/// What a process may do on the local network ([`ToHost::LocalNetwork`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalAccess {
    Refused,
    Allowed,
    /// Allowed after the process started, which its token does not know:
    /// sysd makes its TCP connections ([`FromHost::Connect`]).
    ThroughSysd,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToHost {
    Attach(Box<Attach>),
    /// End the app now (status 0, no crash report).
    Stop,
    /// The loopback endpoints the app may now reach through sysd, as in
    /// [`Attach::local_proxies`].
    LocalProxies(Vec<String>),
    /// The answer to [`FromHost::Connect`] `id`: the `WSAPROTOCOL_INFOW`
    /// bytes of the connected socket sysd duplicated into the host, or the
    /// Linux errno of the failure.
    Connected {
        id: u32,
        result: Result<Vec<u8>, i32>,
    },
    /// The process gets a task window of its own (ADR 0172) while it runs:
    /// the app's ends of a new window channel, as handle values sysd
    /// duplicated into it. `number` says which of the process's windows it
    /// is (ADR 0270): 1 in place of the first one, which is closed.
    Window {
        number: u32,
        read: u64,
        write: u64,
    },
    /// The answer to [`FromHost::Storage`] `id`.
    Stored {
        id: u32,
        reply: FileReply,
    },
    /// Which adapter the process's connections use from now on.
    Route(Route),
    /// Whether the process may use the local network from now on: the
    /// answer to [`FromHost::LocalNetwork`], or the user changed it.
    LocalNetwork(LocalAccess),
    /// Whether the app is in use, for the devices the process captures with
    /// by itself: the camera and the microphone of its web pages.
    InUse {
        camera: bool,
        microphone: bool,
    },
}

/// What kind of crash ended the app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CrashKind {
    /// An exception no Java code caught. Code 1.
    UncaughtException,
    /// A fault in native or compiled code that no handler took (a fatal
    /// signal). Code 2.
    NativeFault,
    /// The runtime aborted (`abort`, a failed check). Code 3.
    Abort,
    /// A non-zero exit without a recognized report. Code 4.
    Other,
}

impl CrashKind {
    fn to_u8(self) -> u8 {
        match self {
            Self::UncaughtException => 1,
            Self::NativeFault => 2,
            Self::Abort => 3,
            Self::Other => 4,
        }
    }
    fn from_u8(v: u8) -> Result<Self, DecodeError> {
        Ok(match v {
            1 => Self::UncaughtException,
            2 => Self::NativeFault,
            3 => Self::Abort,
            4 => Self::Other,
            k => return Err(DecodeError::UnknownKind(u16::from(k))),
        })
    }
}

/// A crash report: its kind and a summary for the user and the log (the
/// exception and its first frames, or the fault and where it happened).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Crash {
    pub kind: CrashKind,
    pub summary: String,
}

/// How far the sign-in's WebView came ([`FromHost::SignIn`]). No address,
/// page content or cookie is in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignInStep {
    /// No WebView can be shown, and why.
    NoWebView(String),
    /// microG asked to delete every cookie: the user pressed "Sign in".
    CookiesClearing,
    /// The cookies are deleted; microG checks in next.
    CookiesCleared,
    /// microG asked for Google's page.
    PageRequested,
    /// The page's document arrived, with this HTTP status (0: none).
    PageLoaded(i32),
    /// The page did not load: WebView2's web error status.
    PageNotLoaded(i32),
    /// The page is on the screen.
    Shown,
    /// The page is not on the screen any more.
    Hidden,
    /// microG read the cookies of the page.
    CookiesRead,
}

impl SignInStep {
    fn parts(&self) -> (u8, i32, &str) {
        match self {
            Self::NoWebView(why) => (0, 0, why),
            Self::CookiesClearing => (1, 0, ""),
            Self::CookiesCleared => (2, 0, ""),
            Self::PageRequested => (3, 0, ""),
            Self::PageLoaded(status) => (4, *status, ""),
            Self::PageNotLoaded(error) => (5, *error, ""),
            Self::Shown => (6, 0, ""),
            Self::Hidden => (7, 0, ""),
            Self::CookiesRead => (8, 0, ""),
        }
    }

    fn from_parts(step: u8, code: i32, text: String) -> Result<Self, DecodeError> {
        Ok(match step {
            0 => Self::NoWebView(text),
            1 => Self::CookiesClearing,
            2 => Self::CookiesCleared,
            3 => Self::PageRequested,
            4 => Self::PageLoaded(code),
            5 => Self::PageNotLoaded(code),
            6 => Self::Shown,
            7 => Self::Hidden,
            8 => Self::CookiesRead,
            _ => return Err(DecodeError::UnknownKind(kind::SIGN_IN)),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FromHost {
    Hello {
        pid: u32,
        version: String,
    },
    Running,
    /// The assignment cannot run; the host exits after this.
    Refused {
        message: String,
    },
    /// Missing-function counters (`<area>:<entry point>`, calls).
    MissingFunctions {
        entries: Vec<(String, u64)>,
    },
    /// The app ended with `code` (its `exit_group` status). `crash` is set
    /// when the host itself recognized a crash; sysd adds what the app
    /// wrote to standard error.
    Exit {
        code: i32,
        crash: Option<Crash>,
    },
    /// Connect a TCP socket of Linux `family` (`AF_INET`, `AF_INET6`) to
    /// `target` (`ip:port`, one of the local proxies, or a device of the
    /// local network after [`LocalAccess::ThroughSysd`]) and duplicate it
    /// into this process; sysd answers [`ToHost::Connected`].
    Connect {
        id: u32,
        family: i32,
        target: String,
    },
    /// Connect a TCP socket of Linux `family` through the app's own proxy to
    /// `host`, a name or an address, which the proxy resolves, and `port`;
    /// sysd answers [`ToHost::Connected`].
    Through {
        id: u32,
        family: i32,
        host: String,
        port: u16,
    },
    /// The Google sign-in's WebView ([`Attach::google_sign_in`]) came this
    /// far.
    SignIn(SignInStep),
    /// A file or directory of the apps' shared storage, by a path of the
    /// app (ADR 0255); sysd checks what this app may do and answers
    /// [`ToHost::Stored`].
    Storage {
        id: u32,
        request: FileRequest,
    },
    /// The app uses the local network for the first time: sysd asks the
    /// user when that is due and answers [`ToHost::LocalNetwork`].
    LocalNetwork,
}

struct W(Vec<u8>);

impl W {
    fn new(kind: u16) -> Self {
        let mut v = Vec::with_capacity(64);
        v.extend_from_slice(&HOST_PROTOCOL_VERSION.to_le_bytes());
        v.extend_from_slice(&kind.to_le_bytes());
        v.extend_from_slice(&0u32.to_le_bytes());
        Self(v)
    }
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn str(&mut self, s: &str) {
        let mut end = s.len().min(u16::MAX as usize);
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        self.u16(end as u16);
        self.0.extend_from_slice(&s.as_bytes()[..end]);
    }
    fn strs(&mut self, v: &[String]) {
        let n = v.len().min(u16::MAX as usize);
        self.u16(n as u16);
        for s in &v[..n] {
            self.str(s);
        }
    }
}

struct R<'a>(&'a [u8]);

impl<'a> R<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        if self.0.len() < n {
            return Err(DecodeError::Truncated);
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, DecodeError> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }
    fn u32(&mut self) -> Result<u32, DecodeError> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn u64(&mut self) -> Result<u64, DecodeError> {
        let mut a = [0u8; 8];
        a.copy_from_slice(self.take(8)?);
        Ok(u64::from_le_bytes(a))
    }
    fn bool(&mut self) -> Result<bool, DecodeError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            b => Err(DecodeError::InvalidBool(b)),
        }
    }
    fn str(&mut self) -> Result<String, DecodeError> {
        let n = self.u16()? as usize;
        let b = self.take(n)?;
        String::from_utf8(b.to_vec()).map_err(|_| DecodeError::InvalidUtf8)
    }
    fn strs(&mut self) -> Result<Vec<String>, DecodeError> {
        let n = self.u16()? as usize;
        // Each string needs at least its two length bytes.
        if n > self.0.len() / 2 {
            return Err(DecodeError::Truncated);
        }
        (0..n).map(|_| self.str()).collect()
    }
    fn rest(&mut self) -> &'a [u8] {
        std::mem::take(&mut self.0)
    }
    fn end(&self) -> Result<(), DecodeError> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(DecodeError::TrailingBytes)
        }
    }
}

/// An error of [`crate::media`], which the broker channel shares.
fn storage_error(e: crate::broker::DecodeError) -> DecodeError {
    use crate::broker::DecodeError as E;
    match e {
        E::TrailingBytes => DecodeError::TrailingBytes,
        E::InvalidUtf8 => DecodeError::InvalidUtf8,
        E::UnknownKind(k) => DecodeError::UnknownKind(k),
        _ => DecodeError::Truncated,
    }
}

fn header(payload: &[u8]) -> Result<(u16, R<'_>), DecodeError> {
    if payload.len() < HEADER_LEN {
        return Err(DecodeError::Truncated);
    }
    let mut r = R(payload);
    let version = r.u16()?;
    if version != HOST_PROTOCOL_VERSION {
        return Err(DecodeError::UnsupportedVersion(version));
    }
    let kind = r.u16()?;
    let _id = r.u32()?;
    Ok((kind, r))
}

impl ToHost {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Self::Stop => W::new(kind::STOP).0,
            Self::LocalProxies(v) => {
                let mut w = W::new(kind::LOCAL_PROXIES);
                w.strs(v);
                w.0
            }
            Self::Connected { id, result } => {
                let mut w = W::new(kind::CONNECTED);
                w.u32(*id);
                match result {
                    Ok(info) => {
                        w.u8(1);
                        let n = info.len().min(u16::MAX as usize);
                        w.u16(n as u16);
                        w.0.extend_from_slice(&info[..n]);
                    }
                    Err(e) => {
                        w.u8(0);
                        w.u32(*e as u32);
                    }
                }
                w.0
            }
            Self::Stored { id, reply } => {
                let mut w = W::new(kind::STORED);
                w.u32(*id);
                w.0.extend_from_slice(&reply.encode());
                w.0
            }
            Self::Window {
                number,
                read,
                write,
            } => {
                let mut w = W::new(kind::WINDOW);
                w.u32(*number);
                w.u64(*read);
                w.u64(*write);
                w.0
            }
            Self::Route(r) => {
                let mut w = W::new(kind::ROUTE);
                r.write(&mut w);
                w.0
            }
            Self::LocalNetwork(a) => {
                let mut w = W::new(kind::LOCAL_ACCESS);
                w.u8(match a {
                    LocalAccess::Refused => 0,
                    LocalAccess::Allowed => 1,
                    LocalAccess::ThroughSysd => 2,
                });
                w.0
            }
            Self::InUse { camera, microphone } => {
                let mut w = W::new(kind::IN_USE);
                w.u8(u8::from(*camera) | u8::from(*microphone) << 1);
                w.0
            }
            Self::Attach(a) => {
                let mut w = W::new(kind::ATTACH);
                w.str(&a.package);
                w.str(&a.data_dir);
                w.str(&a.art_root);
                match &a.entry {
                    Entry::Main {
                        classpath,
                        class,
                        args,
                    } => {
                        w.u8(1);
                        w.strs(classpath);
                        w.str(class);
                        w.strs(args);
                    }
                    Entry::Framework {
                        activity,
                        start_seq,
                    } => {
                        w.u8(2);
                        w.u8(u8::from(activity.is_some()));
                        w.str(activity.as_deref().unwrap_or(""));
                        w.u64(*start_seq);
                    }
                    Entry::Exec { program, args } => {
                        w.u8(3);
                        w.str(program);
                        w.strs(args);
                    }
                    Entry::System => w.u8(4),
                }
                w.str(&a.mode);
                w.strs(&a.runtime_options);
                match &a.boot_image {
                    None => w.u8(0),
                    Some(b) => {
                        w.u8(1);
                        w.u64(b.base);
                        w.u64(b.size);
                        let n = b.extents.len().min(u16::MAX as usize);
                        w.u16(n as u16);
                        for x in &b.extents[..n] {
                            w.str(&x.path);
                            w.u64(x.offset);
                            w.u64(x.addr);
                            w.u64(x.len);
                        }
                    }
                }
                w.u8(u8::from(a.window.is_some()));
                w.str(a.window.as_deref().unwrap_or(""));
                w.u32(a.uid);
                w.u8(u8::from(a.binder.is_some()));
                w.u64(a.binder.unwrap_or(0));
                w.str(&a.system_root);
                let n = a.mounts.len().min(u16::MAX as usize);
                w.u16(n as u16);
                for m in &a.mounts[..n] {
                    w.str(&m.guest);
                    w.str(&m.host);
                }
                w.strs(&a.properties);
                w.strs(&a.local_proxies);
                w.u8(u8::from(a.google_sign_in));
                w.u8(u8::from(a.local_network));
                a.route.write(&mut w);
                let (kind, through) = match &a.web_proxy {
                    WebProxy::Windows => (0, ""),
                    WebProxy::None => (1, ""),
                    WebProxy::Through(e) => (2, e.as_str()),
                };
                w.u8(kind);
                w.str(through);
                w.u8(u8::from(a.through));
                w.0
            }
        }
    }

    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        let (k, mut r) = header(payload)?;
        let m = match k {
            kind::STOP => Self::Stop,
            kind::LOCAL_PROXIES => Self::LocalProxies(r.strs()?),
            kind::CONNECTED => {
                let id = r.u32()?;
                let result = if r.bool()? {
                    let n = r.u16()? as usize;
                    Ok(r.take(n)?.to_vec())
                } else {
                    Err(r.u32()? as i32)
                };
                Self::Connected { id, result }
            }
            kind::STORED => Self::Stored {
                id: r.u32()?,
                reply: FileReply::decode(r.rest()).map_err(storage_error)?,
            },
            kind::WINDOW => Self::Window {
                number: r.u32()?,
                read: r.u64()?,
                write: r.u64()?,
            },
            kind::ROUTE => Self::Route(Route::read(&mut r)?),
            kind::LOCAL_ACCESS => Self::LocalNetwork(match r.u8()? {
                0 => LocalAccess::Refused,
                1 => LocalAccess::Allowed,
                2 => LocalAccess::ThroughSysd,
                v => return Err(DecodeError::UnknownKind(u16::from(v))),
            }),
            kind::IN_USE => match r.u8()? {
                v @ 0..=3 => Self::InUse {
                    camera: v & 1 != 0,
                    microphone: v & 2 != 0,
                },
                v => return Err(DecodeError::UnknownKind(u16::from(v))),
            },
            kind::ATTACH => {
                let package = r.str()?;
                let data_dir = r.str()?;
                let art_root = r.str()?;
                let entry = match r.u8()? {
                    1 => Entry::Main {
                        classpath: r.strs()?,
                        class: r.str()?,
                        args: r.strs()?,
                    },
                    2 => {
                        let has = r.bool()?;
                        let a = r.str()?;
                        Entry::Framework {
                            activity: has.then_some(a),
                            start_seq: r.u64()?,
                        }
                    }
                    3 => Entry::Exec {
                        program: r.str()?,
                        args: r.strs()?,
                    },
                    4 => Entry::System,
                    t => return Err(DecodeError::UnknownKind(u16::from(t))),
                };
                let mode = r.str()?;
                let runtime_options = r.strs()?;
                let boot_image = if r.bool()? {
                    let base = r.u64()?;
                    let size = r.u64()?;
                    let n = r.u16()? as usize;
                    if n > r.0.len() / 26 {
                        return Err(DecodeError::Truncated);
                    }
                    let mut extents = Vec::with_capacity(n);
                    for _ in 0..n {
                        extents.push(Extent {
                            path: r.str()?,
                            offset: r.u64()?,
                            addr: r.u64()?,
                            len: r.u64()?,
                        });
                    }
                    Some(BootImage {
                        base,
                        size,
                        extents,
                    })
                } else {
                    None
                };
                let has_window = r.bool()?;
                let window = r.str()?;
                let uid = r.u32()?;
                let has_binder = r.bool()?;
                let binder = r.u64()?;
                let system_root = r.str()?;
                let n = r.u16()? as usize;
                if n > r.0.len() / 4 {
                    return Err(DecodeError::Truncated);
                }
                let mut mounts = Vec::with_capacity(n);
                for _ in 0..n {
                    mounts.push(Mount {
                        guest: r.str()?,
                        host: r.str()?,
                    });
                }
                let properties = r.strs()?;
                let local_proxies = r.strs()?;
                let google_sign_in = r.bool()?;
                let local_network = r.bool()?;
                let route = Route::read(&mut r)?;
                let web_proxy = match (r.u8()?, r.str()?) {
                    (0, _) => WebProxy::Windows,
                    (1, _) => WebProxy::None,
                    (2, e) => WebProxy::Through(e),
                    (v, _) => return Err(DecodeError::UnknownKind(u16::from(v))),
                };
                let through = r.bool()?;
                Self::Attach(Box::new(Attach {
                    package,
                    data_dir,
                    art_root,
                    entry,
                    mode,
                    runtime_options,
                    boot_image,
                    window: has_window.then_some(window),
                    uid,
                    binder: has_binder.then_some(binder),
                    system_root,
                    mounts,
                    properties,
                    local_proxies,
                    google_sign_in,
                    local_network,
                    route,
                    web_proxy,
                    through,
                }))
            }
            k => return Err(DecodeError::UnknownKind(k)),
        };
        r.end()?;
        Ok(m)
    }
}

fn cut(s: &str, max: usize) -> &str {
    let mut end = s.len().min(max);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

impl FromHost {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Self::Hello { pid, version } => {
                let mut w = W::new(kind::HELLO);
                w.u32(*pid);
                w.str(version);
                w.0
            }
            Self::Running => W::new(kind::RUNNING).0,
            Self::LocalNetwork => W::new(kind::LOCAL_NETWORK).0,
            Self::Refused { message } => {
                let mut w = W::new(kind::REFUSED);
                w.str(message);
                w.0
            }
            Self::MissingFunctions { entries } => {
                let mut w = W::new(kind::MISSING);
                let n = entries.len().min(4096);
                w.u16(n as u16);
                for (name, calls) in &entries[..n] {
                    w.str(name);
                    w.u64(*calls);
                }
                w.0
            }
            Self::Connect { id, family, target } => {
                let mut w = W::new(kind::CONNECT);
                w.u32(*id);
                w.u32(*family as u32);
                w.str(target);
                w.0
            }
            Self::Through {
                id,
                family,
                host,
                port,
            } => {
                let mut w = W::new(kind::THROUGH);
                w.u32(*id);
                w.u32(*family as u32);
                w.str(host);
                w.u16(*port);
                w.0
            }
            Self::Storage { id, request } => {
                let mut w = W::new(kind::STORAGE);
                w.u32(*id);
                w.0.extend_from_slice(&request.encode());
                w.0
            }
            Self::SignIn(step) => {
                let (step, code, text) = step.parts();
                let mut w = W::new(kind::SIGN_IN);
                w.u8(step);
                w.u32(code as u32);
                w.str(cut(text, MAX_SUMMARY));
                w.0
            }
            Self::Exit { code, crash } => {
                let mut w = W::new(kind::EXIT);
                w.u32(*code as u32);
                match crash {
                    None => w.u8(0),
                    Some(c) => {
                        w.u8(c.kind.to_u8());
                        w.str(cut(&c.summary, MAX_SUMMARY));
                    }
                }
                w.0
            }
        }
    }

    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        let (k, mut r) = header(payload)?;
        let m = match k {
            kind::HELLO => Self::Hello {
                pid: r.u32()?,
                version: r.str()?,
            },
            kind::RUNNING => Self::Running,
            kind::LOCAL_NETWORK => Self::LocalNetwork,
            kind::CONNECT => Self::Connect {
                id: r.u32()?,
                family: r.u32()? as i32,
                target: r.str()?,
            },
            kind::THROUGH => Self::Through {
                id: r.u32()?,
                family: r.u32()? as i32,
                host: r.str()?,
                port: r.u16()?,
            },
            kind::STORAGE => Self::Storage {
                id: r.u32()?,
                request: FileRequest::decode(r.rest()).map_err(storage_error)?,
            },
            kind::SIGN_IN => {
                Self::SignIn(SignInStep::from_parts(r.u8()?, r.u32()? as i32, r.str()?)?)
            }
            kind::REFUSED => Self::Refused { message: r.str()? },
            kind::MISSING => {
                let n = r.u16()? as usize;
                if n > r.0.len() / 10 {
                    return Err(DecodeError::Truncated);
                }
                let mut entries = Vec::with_capacity(n);
                for _ in 0..n {
                    entries.push((r.str()?, r.u64()?));
                }
                Self::MissingFunctions { entries }
            }
            kind::EXIT => {
                let code = r.u32()? as i32;
                let crash = match r.u8()? {
                    0 => None,
                    k => Some(Crash {
                        kind: CrashKind::from_u8(k)?,
                        summary: r.str()?,
                    }),
                };
                Self::Exit { code, crash }
            }
            k => return Err(DecodeError::UnknownKind(k)),
        };
        r.end()?;
        Ok(m)
    }
}

/// Sends one message.
pub fn send<W2: Write>(w: &mut W2, payload: &[u8]) -> io::Result<()> {
    write_frame(w, payload)
}

/// Receives one [`ToHost`] message; `Ok(None)` at the end of the stream.
pub fn recv_to_host<R2: Read>(r: &mut R2) -> io::Result<Option<ToHost>> {
    match read_frame(r)? {
        None => Ok(None),
        Some(p) => ToHost::decode(&p)
            .map(Some)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e)),
    }
}

/// Receives one [`FromHost`] message; `Ok(None)` at the end of the stream.
pub fn recv_from_host<R2: Read>(r: &mut R2) -> io::Result<Option<FromHost>> {
    match read_frame(r)? {
        None => Ok(None),
        Some(p) => FromHost::decode(&p)
            .map(Some)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attach(entry: Entry, boot: bool) -> ToHost {
        let window = boot.then(|| "1a4:10000:1b0:1b4".to_string());
        ToHost::Attach(Box::new(Attach {
            package: "com.example.app".into(),
            data_dir: r"C:\d\data\com.example.app".into(),
            art_root: r"C:\p\art".into(),
            entry,
            mode: "jit".into(),
            runtime_options: vec!["-Xmx64m".into()],
            boot_image: boot.then(|| BootImage {
                base: 0x6000_0000,
                size: 0x1bc_0000,
                extents: vec![Extent {
                    path: "javalib/x86_64/boot.art".into(),
                    offset: 0,
                    addr: 0x6000_0000,
                    len: 0x4d_0000,
                }],
            }),
            window,
            uid: 10_001,
            binder: boot.then_some(0x1c8),
            system_root: if boot {
                r"C:\p\system".into()
            } else {
                String::new()
            },
            mounts: vec![Mount {
                guest: "/data/app/com.example.app".into(),
                host: r"C:\d\app\com.example.app".into(),
            }],
            properties: vec!["servicemanager.ready=true".into()],
            local_proxies: vec!["127.0.0.1:8888".into(), "[::1]:8888".into()],
            google_sign_in: boot,
            local_network: !boot,
            route: if boot {
                Route::Adapter(17)
            } else {
                Route::Gone
            },
            web_proxy: if boot {
                WebProxy::Through("127.83.0.1:3128".into())
            } else {
                WebProxy::None
            },
            through: boot,
        }))
    }

    #[test]
    fn round_trips() {
        let to = [
            ToHost::Stop,
            ToHost::Window {
                number: 3,
                read: 0x1a4,
                write: u64::MAX,
            },
            ToHost::Stored {
                id: 5,
                reply: FileReply::Error(2),
            },
            ToHost::LocalNetwork(LocalAccess::Refused),
            ToHost::LocalNetwork(LocalAccess::Allowed),
            ToHost::LocalNetwork(LocalAccess::ThroughSysd),
            ToHost::InUse {
                camera: true,
                microphone: false,
            },
            ToHost::InUse {
                camera: false,
                microphone: true,
            },
            ToHost::Route(Route::Auto),
            ToHost::Route(Route::Adapter(5)),
            ToHost::Route(Route::Gone),
            ToHost::LocalProxies(vec![]),
            ToHost::LocalProxies(vec!["127.0.0.1:3128".into()]),
            ToHost::Connected {
                id: 3,
                result: Ok(vec![1, 2, 3]),
            },
            ToHost::Connected {
                id: 4,
                result: Err(111),
            },
            attach(
                Entry::Main {
                    classpath: vec![r"C:\a\hello.dex".into(), "b.jar".into()],
                    class: "Hello".into(),
                    args: vec!["x".into()],
                },
                true,
            ),
            attach(
                Entry::Framework {
                    activity: None,
                    start_seq: 0,
                },
                false,
            ),
            attach(
                Entry::Framework {
                    activity: Some(".Main".into()),
                    start_seq: 42,
                },
                true,
            ),
            attach(Entry::System, true),
            attach(
                Entry::Exec {
                    program: r"C:\a\gles_window".into(),
                    args: vec!["100".into()],
                },
                true,
            ),
            attach(
                Entry::Exec {
                    program: "p".into(),
                    args: vec![],
                },
                false,
            ),
        ];
        for m in to {
            assert_eq!(ToHost::decode(&m.encode()).unwrap(), m);
        }
        let from = [
            FromHost::Hello {
                pid: 7,
                version: "0.1.0".into(),
            },
            FromHost::Running,
            FromHost::LocalNetwork,
            FromHost::Connect {
                id: 9,
                family: 10,
                target: "[::ffff:127.0.0.1]:8888".into(),
            },
            FromHost::Through {
                id: 10,
                family: 2,
                host: "site.example".into(),
                port: 443,
            },
            FromHost::Storage {
                id: 5,
                request: FileRequest::Stat {
                    path: "Andruna".into(),
                },
            },
            FromHost::Refused {
                message: "no".into(),
            },
            FromHost::SignIn(SignInStep::NoWebView("no runtime".into())),
            FromHost::SignIn(SignInStep::CookiesClearing),
            FromHost::SignIn(SignInStep::CookiesCleared),
            FromHost::SignIn(SignInStep::PageRequested),
            FromHost::SignIn(SignInStep::PageLoaded(403)),
            FromHost::SignIn(SignInStep::PageNotLoaded(-1)),
            FromHost::SignIn(SignInStep::Shown),
            FromHost::SignIn(SignInStep::Hidden),
            FromHost::SignIn(SignInStep::CookiesRead),
            FromHost::MissingFunctions {
                entries: vec![("lx:epoll_pwait2".into(), 3)],
            },
            FromHost::Exit {
                code: 0,
                crash: None,
            },
            FromHost::Exit {
                code: 1,
                crash: Some(Crash {
                    kind: CrashKind::UncaughtException,
                    summary: "java.lang.NullPointerException".into(),
                }),
            },
        ];
        for m in from {
            assert_eq!(FromHost::decode(&m.encode()).unwrap(), m);
        }
    }

    #[test]
    fn rejects_malformed() {
        let ok = FromHost::Running.encode();
        let mut bad = ok.clone();
        bad[0] = 0xff;
        assert!(matches!(
            FromHost::decode(&bad),
            Err(DecodeError::UnsupportedVersion(0xff))
        ));
        let mut trailing = ok.clone();
        trailing.push(0);
        assert!(FromHost::decode(&trailing).is_err());
        assert!(FromHost::decode(&ok[..4]).is_err());
        // Host and sysd kinds are not interchangeable.
        assert!(ToHost::decode(&ok).is_err());
        assert!(FromHost::decode(&ToHost::Stop.encode()).is_err());
        let full = attach(
            Entry::Main {
                classpath: vec!["a".into()],
                class: "C".into(),
                args: vec![],
            },
            true,
        )
        .encode();
        for n in HEADER_LEN..full.len() {
            assert!(ToHost::decode(&full[..n]).is_err(), "{n}");
        }
    }

    #[test]
    fn frames_over_a_pipe() {
        let (mut r, mut w) = std::io::pipe().unwrap();
        send(&mut w, &FromHost::Running.encode()).unwrap();
        drop(w);
        assert_eq!(recv_from_host(&mut r).unwrap(), Some(FromHost::Running));
        assert_eq!(recv_from_host(&mut r).unwrap(), None);
    }
}
