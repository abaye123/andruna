//! `andruna-media`: audio for guest code on WASAPI (ADR 0114).
//!
//! Android's audio clients (the `AudioTrack` and `AudioRecord` natives of
//! libandroid_runtime, `libaaudio.so`, `libOpenSLES.so`, `libsoundpool.so`
//! and `ToneGenerator`) are guest code in the app process. They reach this
//! crate through a small set of host functions ([`host`], bound by
//! andruna-linker's host table, see [`register`]) that open one WASAPI
//! stream per Android stream:
//!
//! - output: shared mode on the default render endpoint; at the device
//!   rate through `IAudioClient3` with the engine's smallest period when
//!   the client asks for low latency, otherwise with Windows' sample rate
//!   conversion (`AUTOCONVERTPCM`); samples are converted to the engine's
//!   float format and channel layout here ([`format`]);
//! - input: shared mode capture on the default capture endpoint (Windows'
//!   microphone privacy settings decide whether it opens);
//! - loopback capture of the default render endpoint, for tests and
//!   measurements ([`analysis`]);
//! - compressed sounds decoded to PCM with Media Foundation ([`decode`]),
//!   for SoundPool and OpenSL ES file players;
//! - MediaExtractor ([`extractor`]), MediaCodec ([`codec`]) and
//!   MediaCodecList ([`codecs`]) on Media Foundation (ADR 0150), whose host
//!   functions are in [`host_codec`]; MediaCodec's encoders ([`encoder`])
//!   and MediaMuxer ([`mux`], [`host_mux`], ADR 0258);
//! - MediaMetadataRetriever ([`retriever`], ADR 0277) on the extractor, the
//!   codecs and what a file says of itself ([`filemeta`], also for sysd's
//!   media index);
//! - MediaRecorder's audio ([`recorder`], ADR 0176): the brokered capture
//!   encoded by Media Foundation's sink writer, host functions in
//!   [`host_recorder`].
//!
//! Each stream has its own render or capture thread (MMCSS "Pro Audio")
//! and a ring buffer between it and the guest's writer or reader
//! ([`stream`]). Guest threads never call COM: device queries run on one
//! multithreaded-apartment worker ([`devices`]), which also receives
//! Windows' endpoint notifications. Streams follow the default endpoint
//! when it changes, or report a disconnection when the client asked for
//! that (AAudio's behavior).
//!
//! Cameras (ADR 0151) follow the same pattern as capture: sysd opens the
//! PC's cameras with Media Foundation ([`camera`]) after the package's
//! `CAMERA` check and sends the frames to the app process
//! ([`camera_remote`]); guest code reaches them through [`camera_host`].
//!
//! All streams of a process share Windows' default audio session, so the
//! volume mixer shows one entry per app; [`set_session_name`] gives it the
//! app's label.

/// Defines a host function that guest code calls, with the guest
/// convention (System V on x64, AAPCS64 on arm64).
#[cfg(target_arch = "x86_64")]
macro_rules! gfn {
    ($(#[$m:meta])* $v:vis unsafe fn $name:ident($($a:ident : $t:ty),* $(,)?) $(-> $r:ty)? $body:block) => {
        $(#[$m])* $v unsafe extern "sysv64" fn $name($($a: $t),*) $(-> $r)? $body
    };
}
#[cfg(not(target_arch = "x86_64"))]
macro_rules! gfn {
    ($(#[$m:meta])* $v:vis unsafe fn $name:ident($($a:ident : $t:ty),* $(,)?) $(-> $r:ty)? $body:block) => {
        $(#[$m])* $v unsafe extern "C" fn $name($($a: $t),*) $(-> $r)? $body
    };
}

pub mod analysis;
pub mod camera;
pub mod camera_focus;
pub mod camera_host;
pub mod camera_image;
pub mod camera_remote;
pub mod capture_guard;
pub mod codec;
pub mod codecs;
pub mod decode;
pub mod devices;
pub mod extractor;
pub mod filelocation;
pub mod filemeta;
pub mod format;
pub mod host;
pub mod host_codec;
pub mod host_mux;
pub mod host_recorder;
pub mod mformat;
pub mod movie;
pub mod mtype;
pub mod mux;
pub mod oggdec;
pub mod privacy;
pub mod pump;
pub mod recfile;
pub mod recorder;
pub mod remote;
pub mod retriever;
pub mod ring;
pub mod stream;
pub mod synth;
pub mod tempo;
pub mod vdec;
mod wasapi;
pub mod worker;
pub mod yuv;

use std::sync::{Mutex, Once};

pub use devices::{Device, DeviceKind};
pub use format::Encoding;
pub use stream::{Config, Direction, Info, State, Status, Stream};

/// Errors are negative Linux errno values, as the guest side reports them.
pub mod encoder;
pub mod errno {
    pub const EPERM: i32 = -1;
    pub const EIO: i32 = -5;
    pub const EAGAIN: i32 = -11;
    pub const ENOMEM: i32 = -12;
    pub const EACCES: i32 = -13;
    pub const EBUSY: i32 = -16;
    pub const ENOENT: i32 = -2;
    pub const ENODEV: i32 = -19;
    pub const ENODATA: i32 = -61;
    pub const EFBIG: i32 = -27;
    pub const ENOSPC: i32 = -28;
    pub const EINVAL: i32 = -22;
    pub const ENOSYS: i32 = -38;
    pub const EOPNOTSUPP: i32 = -95;
    pub const ETIMEDOUT: i32 = -110;
    pub const ECANCELED: i32 = -125;
}

static SESSION: Mutex<Option<(String, Option<String>)>> = Mutex::new(None);

/// Sets the name (and optionally the icon path) the Windows volume mixer
/// shows for this process's audio session. Streams opened afterwards apply
/// it; call it before the app starts playing.
pub fn set_session_name(name: &str, icon: Option<&str>) {
    *SESSION.lock().unwrap_or_else(|e| e.into_inner()) =
        Some((name.to_string(), icon.map(str::to_string)));
}

pub(crate) fn session_name() -> Option<(String, Option<String>)> {
    SESSION.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Adds this crate's host functions to andruna-linker's table (once).
/// Call it before creating the `Linker`.
pub fn register() {
    static R: Once = Once::new();
    R.call_once(|| {
        let mut s = host::symbols();
        s.extend(host_codec::symbols());
        s.extend(camera_host::symbols());
        s.extend(host_recorder::symbols());
        s.extend(host_mux::symbols());
        andruna_linker::host::register(&s);
    });
}

/// Writes a diagnostic line on standard error (`ANDRUNA_AUDIO_TRACE`), or
/// always when `always` is set.
pub(crate) fn log(always: bool, args: std::fmt::Arguments<'_>) {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    if always || *ON.get_or_init(|| std::env::var_os("ANDRUNA_AUDIO_TRACE").is_some()) {
        eprintln!("andruna-media: {args}");
    }
}
