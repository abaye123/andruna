//! MediaRecorder's audio (ADR 0176): the default microphone, captured by
//! sysd after the `RECORD_AUDIO` check ([`crate::remote`]), encoded by
//! Media Foundation's sink writer into the container the app asked for.
//!
//! | Android output format | Android audio encoder | file |
//! | --- | --- | --- |
//! | `MPEG_4` | `AAC` | MPEG-4 audio (`.m4a`), AAC-LC |
//! | `THREE_GPP` | `AAC` | 3GPP, AAC-LC |
//! | `THREE_GPP`, `MPEG_4`, `DEFAULT` | `AMR_NB`, `DEFAULT` | 3GPP, AMR-NB |
//! | `AMR_NB` (`RAW_AMR`) | `AMR_NB`, `DEFAULT` | raw AMR-NB (`#!AMR`) |
//! | `AAC_ADTS` | `AAC` | ADTS AAC-LC |
//!
//! Other pairs (AMR-WB, HE-AAC, AAC-ELD, Vorbis, Opus, WebM, Ogg, ADIF,
//! MPEG-2 TS) have no Windows encoder or sink here and fail with
//! `EOPNOTSUPP`, which MediaRecorder's `prepare` reports as an
//! `IOException`. AMR-NB needs Windows' AMR-NB encoder; a Windows without
//! it fails the same way.
//!
//! Windows' AAC encoder takes 44.1 or 48 kHz, mono or stereo, at 96, 128,
//! 160 or 192 kbit/s: the capture runs at the rate the file gets (Windows'
//! audio engine converts the microphone's rate) and the requested values
//! are rounded to those ([`params`]). AMR-NB is 8 kHz mono, 12.2 kbit/s.
//!
//! The encoder's output is an elementary stream, from which
//! [`crate::recfile`] builds the file while it is recorded. Guest code takes
//! the writes ([`Recorder::take`]) and does them on the app's file
//! descriptor (ADR 0235).

use std::collections::{BTreeMap, VecDeque};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{E_NOTIMPL, S_OK, STG_E_INVALIDFUNCTION, STG_E_INVALIDPOINTER};
use windows::Win32::Media::MediaFoundation::{
    IMFSinkWriter, MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, MF_MT_AAC_PAYLOAD_TYPE,
    MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_BLOCK_ALIGNMENT,
    MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_SINK_WRITER_DISABLE_THROTTLING,
    MF_TRANSCODE_CONTAINERTYPE, MFAudioFormat_AAC, MFAudioFormat_AMR_NB, MFAudioFormat_PCM,
    MFCreateAttributes, MFCreateMFByteStreamOnStream, MFCreateMemoryBuffer, MFCreateSample,
    MFCreateSinkWriterFromURL, MFMediaType_Audio, MFTranscodeContainerType_ADTS,
    MFTranscodeContainerType_AMR,
};
use windows::Win32::System::Com::{
    ISequentialStream_Impl, IStream, IStream_Impl, LOCKTYPE, STATFLAG, STATSTG, STGC, STGM_WRITE,
    STGTY_STREAM, STREAM_SEEK, STREAM_SEEK_CUR, STREAM_SEEK_END, STREAM_SEEK_SET,
};
use windows::core::{GUID, HRESULT, PCWSTR, Ref, implement};

use crate::errno;
use crate::format::Encoding;
use crate::mformat::Format;
use crate::movie::{Movie, VideoConfig};
use crate::mtype::new_type;
use crate::recfile::{AMR_MAGIC, FileBuilder, FileWrite, Splitter};
use crate::remote::RemoteStream;
use crate::stream::{Config, Direction};

/// `MediaRecorder.OutputFormat`.
pub mod output_format {
    pub const DEFAULT: u32 = 0;
    pub const THREE_GPP: u32 = 1;
    pub const MPEG_4: u32 = 2;
    pub const AMR_NB: u32 = 3;
    pub const AMR_WB: u32 = 4;
    pub const AAC_ADIF: u32 = 5;
    pub const AAC_ADTS: u32 = 6;
    pub const MPEG_2_TS: u32 = 8;
    pub const WEBM: u32 = 9;
    pub const OGG: u32 = 11;
}

/// `MediaRecorder.AudioEncoder`.
pub mod audio_encoder {
    pub const DEFAULT: u32 = 0;
    pub const AMR_NB: u32 = 1;
    pub const AMR_WB: u32 = 2;
    pub const AAC: u32 = 3;
    pub const HE_AAC: u32 = 4;
    pub const AAC_ELD: u32 = 5;
    pub const VORBIS: u32 = 6;
    pub const OPUS: u32 = 7;
}

/// `MediaRecorder.MEDIA_RECORDER_INFO_MAX_DURATION_REACHED`.
pub const INFO_MAX_DURATION_REACHED: i32 = 800;
/// `MediaRecorder.MEDIA_RECORDER_INFO_MAX_FILESIZE_REACHED`.
pub const INFO_MAX_FILESIZE_REACHED: i32 = 801;

/// The file's container.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Container {
    Mpeg4,
    ThreeGpp,
    Adts,
    Amr,
}

/// The audio codec.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    Aac,
    AmrNb,
}

/// The container and codec of Android's output format and audio encoder
/// (`DEFAULT` is `THREE_GPP` and `AMR_NB`, as on Android).
pub fn choose(output_format: u32, audio_encoder: u32) -> Result<(Container, Codec), i32> {
    use crate::recorder::audio_encoder as e;
    use crate::recorder::output_format as o;
    let of = if output_format == o::DEFAULT {
        o::THREE_GPP
    } else {
        output_format
    };
    let enc = if audio_encoder == e::DEFAULT {
        e::AMR_NB
    } else {
        audio_encoder
    };
    match (of, enc) {
        (o::MPEG_4, e::AAC) => Ok((Container::Mpeg4, Codec::Aac)),
        (o::THREE_GPP, e::AAC) => Ok((Container::ThreeGpp, Codec::Aac)),
        (o::THREE_GPP | o::MPEG_4, e::AMR_NB) => Ok((Container::ThreeGpp, Codec::AmrNb)),
        (o::AMR_NB, e::AMR_NB) => Ok((Container::Amr, Codec::AmrNb)),
        (o::AAC_ADTS, e::AAC) => Ok((Container::Adts, Codec::Aac)),
        _ => Err(errno::EOPNOTSUPP),
    }
}

/// What is encoded: the rate, channels and bit rate the file gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Params {
    pub rate: u32,
    pub channels: u32,
    pub bit_rate: u32,
}

/// The bit rates Windows' AAC encoder takes.
const AAC_BIT_RATES: [u32; 4] = [96_000, 128_000, 160_000, 192_000];

/// The values the file gets for the ones asked for (0: not set).
pub fn params(codec: Codec, rate: u32, channels: u32, bit_rate: u32) -> Params {
    match codec {
        Codec::Aac => Params {
            // 44.1 kHz for the rates of its family, else 48 kHz.
            rate: if rate != 0 && rate.is_multiple_of(11_025) {
                44_100
            } else {
                48_000
            },
            channels: channels.clamp(1, 2),
            bit_rate: AAC_BIT_RATES
                .iter()
                .copied()
                .find(|&b| bit_rate <= b)
                .unwrap_or(192_000),
        },
        Codec::AmrNb => Params {
            rate: 8_000,
            channels: 1,
            bit_rate: 12_200,
        },
    }
}

/// The elementary stream [`crate::recfile`] takes.
fn stream_type(c: Codec) -> GUID {
    match c {
        Codec::Aac => MFTranscodeContainerType_ADTS,
        Codec::AmrNb => MFTranscodeContainerType_AMR,
    }
}

/// What the sink wrote and the encoder has not taken yet. The sinks write
/// a frame before its header, and AMR's magic number last of all.
#[derive(Default)]
struct Tail {
    /// The bytes up to `next` that were not taken.
    ready: Vec<u8>,
    next: u64,
    /// What was written further on, by offset.
    ahead: BTreeMap<u64, Vec<u8>>,
    /// The first bytes, when they are known before the sink writes them.
    start: &'static [u8],
    /// Where the furthest write ended.
    len: u64,
    /// The sink changed bytes that may have been taken: no good file comes
    /// of it. The sink is not told, as a sink writer whose stream fails
    /// never ends its `Finalize`.
    broken: bool,
}

impl Tail {
    fn new(start: &'static [u8]) -> Tail {
        Tail {
            ready: start.to_vec(),
            next: start.len() as u64,
            start,
            ..Default::default()
        }
    }

    /// False for a write over bytes that may have been taken.
    fn write(&mut self, at: u64, b: &[u8]) -> bool {
        let end = at + b.len() as u64;
        if at < self.next {
            return self
                .start
                .get(at as usize..end as usize)
                .is_some_and(|s| s == b);
        }
        if self.ahead.insert(at, b.to_vec()).is_some() {
            return false;
        }
        self.len = self.len.max(end);
        while let Some(e) = self.ahead.first_entry()
            && *e.key() <= self.next
        {
            if *e.key() < self.next {
                return false;
            }
            let piece = e.remove();
            self.next += piece.len() as u64;
            self.ready.extend(piece);
        }
        true
    }
}

type SharedTail = Arc<Mutex<Tail>>;

fn tail(t: &SharedTail) -> std::sync::MutexGuard<'_, Tail> {
    t.lock().unwrap_or_else(|e| e.into_inner())
}

/// The stream the sink writes to: it keeps only what was not taken. A sink
/// that goes back to change something ends the recording with an error.
#[implement(IStream)]
struct TailStream {
    tail: SharedTail,
    at: Mutex<u64>,
}

impl TailStream_Impl {
    fn at(&self) -> std::sync::MutexGuard<'_, u64> {
        self.at.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl ISequentialStream_Impl for TailStream_Impl {
    fn Read(&self, _: *mut core::ffi::c_void, _: u32, read: *mut u32) -> HRESULT {
        if !read.is_null() {
            // SAFETY: the caller passes a valid out pointer or null.
            unsafe { *read = 0 };
        }
        STG_E_INVALIDFUNCTION
    }

    fn Write(&self, data: *const core::ffi::c_void, n: u32, written: *mut u32) -> HRESULT {
        let mut at = self.at();
        if n != 0 {
            if data.is_null() {
                return STG_E_INVALIDPOINTER;
            }
            // SAFETY: the caller passes `n` readable bytes.
            let b = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), n as usize) };
            let mut t = tail(&self.tail);
            if !t.write(*at, b) {
                t.broken = true;
            }
            *at += u64::from(n);
        }
        if !written.is_null() {
            // SAFETY: the caller passes a valid out pointer or null.
            unsafe { *written = n };
        }
        S_OK
    }
}

impl IStream_Impl for TailStream_Impl {
    fn Seek(&self, by: i64, from: STREAM_SEEK, new: *mut u64) -> windows::core::Result<()> {
        let mut at = self.at();
        let base = match from {
            STREAM_SEEK_SET => 0,
            STREAM_SEEK_CUR => *at,
            STREAM_SEEK_END => tail(&self.tail).len,
            _ => return Err(STG_E_INVALIDFUNCTION.into()),
        };
        *at = base
            .checked_add_signed(by)
            .ok_or(windows::core::Error::from(STG_E_INVALIDFUNCTION))?;
        if !new.is_null() {
            // SAFETY: the caller passes a valid out pointer or null.
            unsafe { *new = *at };
        }
        Ok(())
    }
    fn SetSize(&self, _: u64) -> windows::core::Result<()> {
        // The sink's hint of the size to come.
        Ok(())
    }
    fn CopyTo(
        &self,
        _: Ref<IStream>,
        _: u64,
        _: *mut u64,
        _: *mut u64,
    ) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn Commit(&self, _: &STGC) -> windows::core::Result<()> {
        Ok(())
    }
    fn Revert(&self) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn Stat(&self, st: *mut STATSTG, _: &STATFLAG) -> windows::core::Result<()> {
        if st.is_null() {
            return Err(STG_E_INVALIDPOINTER.into());
        }
        let s = STATSTG {
            r#type: STGTY_STREAM.0 as u32,
            cbSize: tail(&self.tail).len,
            grfMode: STGM_WRITE,
            ..Default::default()
        };
        // SAFETY: the caller passes room for a STATSTG.
        unsafe { st.write(s) };
        Ok(())
    }
    fn Clone(&self) -> windows::core::Result<IStream> {
        Err(E_NOTIMPL.into())
    }
}

/// Where encoded sound goes.
enum Output {
    /// A file of its own.
    File(FileBuilder),
    /// Frame by frame into a video's file ([`Movie`]).
    Frames(Splitter, Vec<Vec<u8>>),
}

/// A sink writer encoding PCM, and the file built from its output. Media
/// Foundation must be started on the thread that makes and uses it.
pub struct Encoder {
    writer: IMFSinkWriter,
    tail: SharedTail,
    out: Output,
    index: u32,
    params: Params,
    frames: u64,
}

impl Encoder {
    /// Errors: `EOPNOTSUPP` when this Windows has no encoder or sink for
    /// the pair.
    pub fn new(container: Container, codec: Codec, p: Params) -> Result<Encoder, i32> {
        let file = FileBuilder::new(container, codec, p);
        Self::with_output(container, codec, p, Output::File(file))
    }

    /// One whose frames are taken with [`Self::take_frames`].
    pub fn frames_only(codec: Codec, p: Params) -> Result<Encoder, i32> {
        let out = Output::Frames(Splitter::new(codec), vec![]);
        Self::with_output(Container::Mpeg4, codec, p, out)
    }

    fn with_output(
        container: Container,
        codec: Codec,
        p: Params,
        output: Output,
    ) -> Result<Encoder, i32> {
        let fail = |e: windows::core::Error| {
            crate::log(
                true,
                format_args!("recorder: no {codec:?} in {container:?}: {e}"),
            );
            errno::EOPNOTSUPP
        };
        // SAFETY: Media Foundation calls with valid arguments on a thread
        // where it is started; the objects are owned by the Encoder.
        unsafe {
            let tail = Arc::new(Mutex::new(Tail::new(match codec {
                Codec::Aac => b"",
                Codec::AmrNb => AMR_MAGIC,
            })));
            let stream: IStream = TailStream {
                tail: tail.clone(),
                at: Mutex::new(0),
            }
            .into();
            let bytes = MFCreateMFByteStreamOnStream(&stream).map_err(fail)?;
            let mut attrs = None;
            MFCreateAttributes(&mut attrs, 2).map_err(fail)?;
            let attrs = attrs.ok_or(errno::ENOMEM)?;
            attrs
                .SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &stream_type(codec))
                .map_err(fail)?;
            attrs
                .SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)
                .map_err(fail)?;
            let writer = MFCreateSinkWriterFromURL(PCWSTR::null(), &bytes, &attrs).map_err(fail)?;
            let out = match codec {
                Codec::Aac => {
                    let t = new_type(&MFMediaType_Audio, &MFAudioFormat_AAC).map_err(fail)?;
                    t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)
                        .map_err(fail)?;
                    t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, p.rate)
                        .map_err(fail)?;
                    t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, p.channels)
                        .map_err(fail)?;
                    t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, p.bit_rate / 8)
                        .map_err(fail)?;
                    // Raw AAC frames; AAC-LC (level 2).
                    t.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0).map_err(fail)?;
                    t.SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29)
                        .map_err(fail)?;
                    t
                }
                Codec::AmrNb => {
                    let t = new_type(&MFMediaType_Audio, &MFAudioFormat_AMR_NB).map_err(fail)?;
                    t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, p.rate)
                        .map_err(fail)?;
                    t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 1).map_err(fail)?;
                    t
                }
            };
            let index = writer.AddStream(&out).map_err(fail)?;
            let inp = new_type(&MFMediaType_Audio, &MFAudioFormat_PCM).map_err(fail)?;
            inp.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)
                .map_err(fail)?;
            inp.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, p.rate)
                .map_err(fail)?;
            inp.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, p.channels)
                .map_err(fail)?;
            inp.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 2 * p.channels)
                .map_err(fail)?;
            inp.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 2 * p.channels * p.rate)
                .map_err(fail)?;
            writer.SetInputMediaType(index, &inp, None).map_err(fail)?;
            writer.BeginWriting().map_err(fail)?;
            Ok(Encoder {
                writer,
                tail,
                out: output,
                index,
                params: p,
                frames: 0,
            })
        }
    }

    pub fn params(&self) -> Params {
        self.params
    }

    /// Encodes interleaved 16-bit frames (whole frames only).
    pub fn write(&mut self, pcm: &[i16]) -> Result<(), i32> {
        let ch = self.params.channels as usize;
        let frames = pcm.len() / ch;
        if frames == 0 {
            return Ok(());
        }
        let n = frames * ch * 2;
        let rate = i64::from(self.params.rate);
        let io = |e: windows::core::Error| {
            crate::log(true, format_args!("recorder: write: {e}"));
            errno::EIO
        };
        // SAFETY: the buffer is written between Lock and Unlock within its
        // `n` bytes; the sample and buffer are valid Media Foundation
        // objects of this thread.
        unsafe {
            let b = MFCreateMemoryBuffer(n as u32).map_err(io)?;
            let mut p = std::ptr::null_mut();
            b.Lock(&mut p, None, None).map_err(io)?;
            let d = std::slice::from_raw_parts_mut(p, n);
            for (k, v) in pcm[..frames * ch].iter().enumerate() {
                d[k * 2..k * 2 + 2].copy_from_slice(&v.to_le_bytes());
            }
            b.Unlock().map_err(io)?;
            b.SetCurrentLength(n as u32).map_err(io)?;
            let s = MFCreateSample().map_err(io)?;
            s.AddBuffer(&b).map_err(io)?;
            s.SetSampleTime(self.frames as i64 * 10_000_000 / rate)
                .map_err(io)?;
            s.SetSampleDuration(frames as i64 * 10_000_000 / rate)
                .map_err(io)?;
            self.writer.WriteSample(self.index, &s).map_err(io)?;
        }
        self.frames += frames as u64;
        self.collect()
    }

    /// Gives the file what the encoder has ready.
    fn collect(&mut self) -> Result<(), i32> {
        let b = {
            let mut t = tail(&self.tail);
            if t.broken {
                return Err(errno::EIO);
            }
            std::mem::take(&mut t.ready)
        };
        match &mut self.out {
            Output::File(f) => f.push(&b),
            Output::Frames(s, frames) => {
                frames.extend(s.push(&b)?);
                Ok(())
            }
        }
    }

    /// The frames encoded since the last call.
    pub fn take_frames(&mut self) -> Vec<Vec<u8>> {
        match &mut self.out {
            Output::File(_) => vec![],
            Output::Frames(_, frames) => std::mem::take(frames),
        }
    }

    /// The writes the file needs now, in their order.
    pub fn take(&mut self) -> Vec<FileWrite> {
        match &mut self.out {
            Output::File(f) => f.take(),
            Output::Frames(..) => vec![],
        }
    }

    /// Puts all that is encoded into the file, for a pause of unknown
    /// length.
    pub fn flush(&mut self) -> Result<(), i32> {
        self.collect()?;
        if let Output::File(f) = &mut self.out {
            f.flush();
        }
        Ok(())
    }

    /// Frames encoded so far.
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// The milliseconds encoded so far.
    pub fn duration_ms(&self) -> u64 {
        self.frames * 1000 / u64::from(self.params.rate.max(1))
    }

    /// The bytes the file has when it ends now, its index included.
    pub fn file_bytes(&self) -> u64 {
        match &self.out {
            Output::File(f) => f.size_if_ended() + f.bytes_to_come(self.frames),
            Output::Frames(..) => 0,
        }
    }

    /// Ends the file; returns its last writes and its length. `ENODATA`
    /// when nothing was encoded (Android's `stop` then fails too).
    pub fn finish(mut self) -> Result<(Vec<FileWrite>, u64), i32> {
        self.end()?;
        let Output::File(f) = &mut self.out else {
            return Err(errno::EINVAL);
        };
        f.finish();
        if f.is_empty() {
            return Err(errno::ENODATA);
        }
        Ok((f.take(), f.len()))
    }

    /// Encodes what is left. `ENODATA` when there was nothing.
    fn end(&mut self) -> Result<(), i32> {
        if self.frames == 0 {
            return Err(errno::ENODATA);
        }
        let io = |e: windows::core::Error| {
            crate::log(true, format_args!("recorder: finish: {e}"));
            errno::EIO
        };
        // SAFETY: a Media Foundation call on an object of this thread.
        unsafe { self.writer.Finalize() }.map_err(io)?;
        self.collect()?;
        if !tail(&self.tail).ahead.is_empty() {
            crate::log(true, format_args!("recorder: the encoder left a hole"));
            return Err(errno::EIO);
        }
        Ok(())
    }
}

/// Where the recorder's PCM comes from: sysd's capture in production.
pub trait Source: Send {
    fn start(&self) -> i32;
    fn stop(&self);
    /// Whole frames into `dst`, waiting up to `timeout`; `ENODEV` once the
    /// device is gone.
    fn read(&self, dst: &mut [u8], timeout: Duration) -> Result<usize, i32>;
}

impl Source for RemoteStream {
    fn start(&self) -> i32 {
        RemoteStream::start(self)
    }
    fn stop(&self) {
        RemoteStream::stop(self)
    }
    fn read(&self, dst: &mut [u8], timeout: Duration) -> Result<usize, i32> {
        RemoteStream::read(self, dst, Some(timeout))
    }
}

/// What the app asked for (`MediaRecorder`'s setters).
#[derive(Clone, Copy, Debug, Default)]
pub struct RecorderConfig {
    pub output_format: u32,
    pub audio_encoder: u32,
    /// 0: not set.
    pub sample_rate: u32,
    pub channels: u32,
    pub bit_rate: u32,
    /// 0 or less: no limit.
    pub max_duration_ms: i64,
    pub max_file_bytes: i64,
    /// The file has a video track ([`Recorder::video`]).
    pub video: Option<VideoConfig>,
    /// A video without sound.
    pub silent: bool,
}

enum Cmd {
    Start(Sender<i32>),
    Pause(Sender<i32>),
    Stop(Sender<Result<u64, i32>>),
}

#[derive(Default)]
struct State {
    peak: i32,
    events: VecDeque<i32>,
    /// The file's writes guest code has not taken yet.
    writes: VecDeque<FileWrite>,
    closed: bool,
}

pub(crate) struct Shared {
    m: Mutex<State>,
    cv: Condvar,
}

impl Shared {
    pub(crate) fn new() -> Shared {
        Shared {
            m: Mutex::new(State::default()),
            cv: Condvar::new(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.m.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn write(&self, w: Vec<FileWrite>) {
        self.lock().writes.extend(w);
    }

    pub(crate) fn event(&self, e: i32) {
        self.lock().events.push_back(e);
        self.cv.notify_all();
    }
}

/// One MediaRecorder's recording: a thread of its own owns the sound's
/// encoder. Pictures come encoded.
pub struct Recorder {
    tx: Mutex<Option<Sender<Cmd>>>,
    sh: Arc<Shared>,
    thread: Mutex<Option<JoinHandle<()>>>,
    params: Params,
    movie: Option<Arc<Movie>>,
    silent: bool,
}

impl Recorder {
    /// Opens the capture through sysd (`EACCES` without `RECORD_AUDIO` or
    /// with Windows' microphone setting off, `ENODEV` without a
    /// microphone) and the encoder (`EOPNOTSUPP`).
    pub fn prepare(cfg: &RecorderConfig) -> Result<Recorder, i32> {
        let (container, codec) = choose(cfg.output_format, cfg.audio_encoder)?;
        let p = params(codec, cfg.sample_rate, cfg.channels, cfg.bit_rate);
        if cfg.silent {
            return Self::silent(container, p, cfg);
        }
        let capture = RemoteStream::open(&Config {
            direction: Direction::Input,
            rate: p.rate,
            channels: p.channels,
            encoding: Encoding::Pcm16,
            capacity_frames: p.rate / 2,
            low_latency: false,
            disconnect_on_change: false,
        })?;
        Self::with_source(Box::new(capture), container, codec, p, cfg)
    }

    /// A video without sound: nothing is captured.
    fn silent(container: Container, p: Params, cfg: &RecorderConfig) -> Result<Recorder, i32> {
        let sh = Arc::new(Shared::new());
        let v = cfg.video.ok_or(errno::EINVAL)?;
        let limits = (cfg.max_duration_ms, cfg.max_file_bytes);
        Ok(Recorder {
            tx: Mutex::new(None),
            movie: Some(Arc::new(Movie::new(
                container,
                v,
                None,
                limits,
                sh.clone(),
            )?)),
            sh,
            thread: Mutex::new(None),
            params: p,
            silent: true,
        })
    }

    /// A recorder on any source (tests use a generated tone).
    pub fn with_source(
        src: Box<dyn Source>,
        container: Container,
        codec: Codec,
        p: Params,
        cfg: &RecorderConfig,
    ) -> Result<Recorder, i32> {
        let sh = Arc::new(Shared::new());
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let limits = (cfg.max_duration_ms, cfg.max_file_bytes);
        let movie = match cfg.video {
            Some(v) => {
                let sound = Some((codec, p));
                Some(Arc::new(Movie::new(
                    container,
                    v,
                    sound,
                    limits,
                    sh.clone(),
                )?))
            }
            None => None,
        };
        let (sh2, movie2) = (sh.clone(), movie.clone());
        let thread = std::thread::Builder::new()
            .name("andruna-recorder".into())
            .spawn(move || run(src, container, codec, p, limits, movie2, rx, sh2, ready_tx))
            .map_err(|_| errno::ENOMEM)?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Recorder {
                tx: Mutex::new(Some(tx)),
                sh,
                thread: Mutex::new(Some(thread)),
                params: p,
                movie,
                silent: false,
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = thread.join();
                Err(errno::EIO)
            }
        }
    }

    pub fn params(&self) -> Params {
        self.params
    }

    fn send<R>(&self, make: impl FnOnce(Sender<R>) -> Cmd) -> Option<R> {
        let (rtx, rrx) = mpsc::channel();
        let tx = self.tx.lock().unwrap_or_else(|e| e.into_inner());
        tx.as_ref()?.send(make(rtx)).ok()?;
        drop(tx);
        rrx.recv().ok()
    }

    /// Starts (or resumes) the capture.
    pub fn start(&self) -> i32 {
        if self.silent {
            return 0;
        }
        self.send(Cmd::Start).unwrap_or(errno::EINVAL)
    }

    /// Pauses: the time paused is not in the file.
    pub fn pause(&self) -> i32 {
        if let Some(m) = &self.movie {
            m.flush();
        }
        if self.silent {
            return 0;
        }
        self.send(Cmd::Pause).unwrap_or(errno::EINVAL)
    }

    /// Ends the recording; returns the file's length (`ENODATA`: nothing
    /// was recorded). The file is whole once the writes left are done
    /// ([`Self::take`]).
    pub fn stop(&self) -> Result<u64, i32> {
        let mut r = if self.silent {
            Ok(0)
        } else {
            self.send(Cmd::Stop).unwrap_or(Err(errno::EINVAL))
        };
        if let Some(m) = &self.movie {
            // The file ends well also when the sound did not.
            let whole = m.finish();
            r = r.and(whole);
        }
        *self.tx.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.join();
        r
    }

    /// The encoder's output format, before its first picture.
    pub fn video_format(&self, f: Format) -> Result<(), i32> {
        self.movie.as_ref().ok_or(errno::EINVAL)?.video_format(f)
    }

    /// An encoded picture; its time counts from the start of the recording
    /// without the pauses.
    pub fn video(&self, data: &[u8], time_us: i64, flags: i32) -> Result<(), i32> {
        let m = self.movie.as_ref().ok_or(errno::EINVAL)?;
        m.video(data, time_us, flags)
    }

    /// The next bytes for the app's file: copies them into `dst` and
    /// returns how many and their offset. `(0, 0)`: none now. The writes
    /// must be done in the order they are taken.
    pub fn take(&self, dst: &mut [u8]) -> (usize, u64) {
        let mut s = self.sh.lock();
        let Some(w) = s.writes.front_mut() else {
            return (0, 0);
        };
        let n = dst.len().min(w.data.len());
        dst[..n].copy_from_slice(&w.data[..n]);
        let offset = w.offset;
        if n == w.data.len() {
            s.writes.pop_front();
        } else {
            w.data.drain(..n);
            w.offset += n as u64;
        }
        (n, offset)
    }

    /// The largest sample magnitude since the last call (0 to 32767).
    pub fn max_amplitude(&self) -> i32 {
        std::mem::take(&mut self.sh.lock().peak)
    }

    /// The next event (an `INFO_*` value, or a negative errno when the
    /// capture failed), waiting up to `timeout`; 0 when none came or the
    /// recorder was closed.
    pub fn next_event(&self, timeout: Duration) -> i32 {
        let deadline = Instant::now() + timeout;
        let mut s = self.sh.lock();
        loop {
            if let Some(e) = s.events.pop_front() {
                return e;
            }
            let now = Instant::now();
            if s.closed || now >= deadline {
                return 0;
            }
            s = self
                .sh
                .cv
                .wait_timeout(s, deadline - now)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    fn join(&self) {
        let mut t = self.thread.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = t.take() {
            let _ = t.join();
        }
    }

    /// Ends the thread without a file; waiting event readers return.
    pub fn close(&self) {
        *self.tx.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.join();
        self.sh.lock().closed = true;
        self.sh.cv.notify_all();
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.close();
    }
}

#[allow(clippy::too_many_arguments)]
fn run(
    src: Box<dyn Source>,
    container: Container,
    codec: Codec,
    p: Params,
    (max_ms, max_bytes): (i64, i64),
    movie: Option<Arc<Movie>>,
    rx: Receiver<Cmd>,
    sh: Arc<Shared>,
    ready: Sender<Result<(), i32>>,
) {
    let mf = crate::worker::MfThread::init();
    if !mf.ok() {
        let _ = ready.send(Err(errno::EIO));
        return;
    }
    let made = match movie {
        Some(_) => Encoder::frames_only(codec, p),
        None => Encoder::new(container, codec, p),
    };
    let mut enc = match made {
        Ok(e) => Some(e),
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let _ = ready.send(Ok(()));
    let ch = p.channels as usize;
    // 20 ms of frames per read.
    let mut buf = vec![0u8; (p.rate as usize / 50).max(1) * ch * 2];
    let mut running = false;
    // A limit was reached or the capture failed: no more frames.
    let mut ended = false;
    loop {
        let cmd = if running {
            match rx.try_recv() {
                Ok(c) => Some(c),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(c) => Some(c),
                Err(_) => break,
            }
        };
        match cmd {
            Some(Cmd::Start(r)) => {
                let e = if ended { 0 } else { src.start() };
                running = e == 0 && !ended;
                let _ = r.send(e);
                continue;
            }
            Some(Cmd::Pause(r)) => {
                src.stop();
                running = false;
                flush(enc.as_mut(), &sh, movie.as_deref());
                let _ = r.send(0);
                continue;
            }
            Some(Cmd::Stop(r)) => {
                src.stop();
                if let Some(m) = &movie {
                    let ended = enc.as_mut().map_or(Err(errno::EINVAL), |e| {
                        let ended = e.end();
                        m.sound(e.take_frames());
                        ended
                    });
                    let _ = r.send(ended.map(|()| 0));
                    break;
                }
                let out = enc.take().map_or(Err(errno::EINVAL), Encoder::finish);
                let _ = r.send(out.map(|(w, len)| {
                    sh.write(w);
                    len
                }));
                break;
            }
            None => {}
        }
        let Some(e) = enc.as_mut() else {
            break;
        };
        let n = match src.read(&mut buf, Duration::from_millis(20)) {
            Ok(n) => n,
            Err(err) => {
                // The microphone went away: MediaRecorder's error event.
                src.stop();
                running = false;
                ended = true;
                flush(Some(e), &sh, movie.as_deref());
                sh.event(err);
                continue;
            }
        };
        if n == 0 {
            continue;
        }
        let pcm: Vec<i16> = buf[..n * ch * 2]
            .chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]))
            .collect();
        let peak = pcm
            .iter()
            .map(|v| i32::from(*v).abs().min(32_767))
            .max()
            .unwrap_or(0);
        {
            let mut s = sh.lock();
            s.peak = s.peak.max(peak);
        }
        if let Err(err) = e.write(&pcm) {
            src.stop();
            running = false;
            ended = true;
            sh.event(err);
            continue;
        }
        if let Some(m) = &movie {
            // It knows the limits: they are the whole file's.
            m.sound(e.take_frames());
            continue;
        }
        sh.write(e.take());
        let info = if max_ms > 0 && e.duration_ms() >= max_ms as u64 {
            INFO_MAX_DURATION_REACHED
        } else if max_bytes > 0 && e.file_bytes() >= max_bytes as u64 {
            INFO_MAX_FILESIZE_REACHED
        } else {
            0
        };
        if info != 0 {
            src.stop();
            running = false;
            ended = true;
            flush(Some(e), &sh, None);
            sh.event(info);
        }
    }
    drop(enc);
    drop(mf);
}

/// Puts what is encoded so far into the file while nothing is recorded.
/// An error comes back from the next write or the end.
fn flush(e: Option<&mut Encoder>, sh: &Shared, movie: Option<&Movie>) {
    if let Some(e) = e {
        let _ = e.flush();
        match movie {
            Some(m) => {
                m.sound(e.take_frames());
                m.flush();
            }
            None => sh.write(e.take()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    /// A tone at about twice real time.
    struct Tone {
        rate: u32,
        channels: u32,
        hz: f64,
        on: AtomicBool,
        next: AtomicU64,
    }

    impl Tone {
        fn new(p: Params, hz: f64) -> Box<Tone> {
            Box::new(Tone {
                rate: p.rate,
                channels: p.channels,
                hz,
                on: AtomicBool::new(false),
                next: AtomicU64::new(0),
            })
        }
    }

    impl Source for Tone {
        fn start(&self) -> i32 {
            self.on.store(true, Ordering::SeqCst);
            0
        }
        fn stop(&self) {
            self.on.store(false, Ordering::SeqCst);
        }
        fn read(&self, dst: &mut [u8], timeout: Duration) -> Result<usize, i32> {
            if !self.on.load(Ordering::SeqCst) {
                return Ok(0);
            }
            std::thread::sleep(timeout / 2);
            let ch = self.channels as usize;
            let frames = dst.len() / (2 * ch);
            let first = self.next.fetch_add(frames as u64, Ordering::SeqCst);
            for f in 0..frames {
                let t = (first + f as u64) as f64 / f64::from(self.rate);
                let v = (0.5 * (2.0 * std::f64::consts::PI * self.hz * t).sin() * 32767.0) as i16;
                for c in 0..ch {
                    let k = (f * ch + c) * 2;
                    dst[k..k + 2].copy_from_slice(&v.to_le_bytes());
                }
            }
            Ok(frames)
        }
    }

    fn record(container: Container, codec: Codec, p: Params, ms: u64) -> Result<Vec<u8>, i32> {
        let cfg = RecorderConfig::default();
        let r = Recorder::with_source(Tone::new(p, 1000.0), container, codec, p, &cfg)?;
        assert_eq!(r.start(), 0);
        std::thread::sleep(Duration::from_millis(ms / 4));
        // Paused time is not recorded; resuming continues the file.
        assert_eq!(r.pause(), 0);
        assert!(r.max_amplitude() > 8_000, "the tone's peak is about 16 383");
        assert_eq!(r.start(), 0);
        std::thread::sleep(Duration::from_millis(ms / 4));
        let n = r.stop()?;
        let mut v = vec![];
        write_out(&r, &mut v);
        assert_eq!(v.len() as u64, n);
        Ok(v)
    }

    /// Does the writes there are on `file`, as the guest does.
    fn write_out(r: &Recorder, file: &mut Vec<u8>) {
        // Smaller than a write, so that they are taken in parts.
        let mut buf = [0u8; 1000];
        loop {
            let (n, offset) = r.take(&mut buf);
            if n == 0 {
                return;
            }
            let end = offset as usize + n;
            assert!(offset as usize <= file.len(), "no hole");
            if file.len() < end {
                file.resize(end, 0);
            }
            file[offset as usize..end].copy_from_slice(&buf[..n]);
        }
    }

    fn decoded_tone(file: Vec<u8>) -> (u32, u32, f64) {
        let pcm = crate::decode::decode(file, 0).unwrap();
        let ch = pcm.channels as usize;
        let mono: Vec<f32> = pcm
            .samples
            .chunks_exact(ch)
            .map(|f| f32::from(f[0]) / 32768.0)
            .collect();
        let hz = crate::analysis::frequency(&mono, pcm.rate).unwrap_or(0.0);
        (pcm.rate, pcm.channels, hz)
    }

    #[test]
    fn the_sinks_writes_come_out_in_order() {
        let mut t = Tail::new(b"#!");
        // A frame before its header, then the start, which is known.
        assert!(t.write(4, b"ef"));
        assert_eq!((t.ready.as_slice(), t.len), (&b"#!"[..], 6));
        assert!(t.write(2, b"cd"));
        assert!(t.write(0, b"#!"));
        assert_eq!(t.ready, b"#!cdef");
        assert!(t.ahead.is_empty());
        // Changing what may have been taken is refused.
        assert!(!t.write(0, b"??"));
        assert!(!t.write(3, b"x"));
        assert!(!t.write(5, b"xyz"));
    }

    #[test]
    fn android_pairs_map_to_containers() {
        use super::audio_encoder as e;
        use super::output_format as o;
        assert_eq!(
            choose(o::MPEG_4, e::AAC),
            Ok((Container::Mpeg4, Codec::Aac))
        );
        assert_eq!(
            choose(o::DEFAULT, e::DEFAULT),
            Ok((Container::ThreeGpp, Codec::AmrNb))
        );
        assert_eq!(
            choose(o::AMR_NB, e::AMR_NB),
            Ok((Container::Amr, Codec::AmrNb))
        );
        assert_eq!(
            choose(o::AAC_ADTS, e::AAC),
            Ok((Container::Adts, Codec::Aac))
        );
        for (of, enc) in [
            (o::MPEG_4, e::HE_AAC),
            (o::MPEG_4, e::AAC_ELD),
            (o::AMR_WB, e::AMR_WB),
            (o::THREE_GPP, e::AMR_WB),
            (o::OGG, e::OPUS),
            (o::WEBM, e::VORBIS),
            (o::AAC_ADIF, e::AAC),
            (o::MPEG_2_TS, e::AAC),
            (o::AAC_ADTS, e::AMR_NB),
        ] {
            assert_eq!(choose(of, enc), Err(errno::EOPNOTSUPP), "{of} {enc}");
        }
    }

    #[test]
    fn requested_values_round_to_what_windows_encodes() {
        assert_eq!(
            params(Codec::Aac, 16_000, 1, 64_000),
            Params {
                rate: 48_000,
                channels: 1,
                bit_rate: 96_000,
            }
        );
        assert_eq!(params(Codec::Aac, 22_050, 2, 128_000).rate, 44_100);
        assert_eq!(params(Codec::Aac, 0, 0, 0).channels, 1);
        assert_eq!(params(Codec::Aac, 48_000, 6, 320_000).bit_rate, 192_000);
        assert_eq!(params(Codec::AmrNb, 44_100, 2, 0).rate, 8_000);
    }

    #[test]
    fn aac_in_mpeg4_holds_the_tone() {
        let p = params(Codec::Aac, 44_100, 1, 128_000);
        let f = record(Container::Mpeg4, Codec::Aac, p, 1600).unwrap();
        assert_eq!(&f[4..8], b"ftyp", "an MPEG-4 file");
        let (rate, channels, hz) = decoded_tone(f);
        assert_eq!((rate, channels), (44_100, 1));
        assert!((hz - 1000.0).abs() < 10.0, "{hz} Hz");
    }

    /// The process ends without `stop`: what was written until then plays.
    #[test]
    fn a_recording_never_stopped_is_playable() {
        for container in [Container::Mpeg4, Container::ThreeGpp, Container::Adts] {
            let p = params(Codec::Aac, 44_100, 1, 128_000);
            let cfg = RecorderConfig::default();
            let src = Tone::new(p, 1000.0);
            let r = Recorder::with_source(src, container, Codec::Aac, p, &cfg).unwrap();
            assert_eq!(r.start(), 0);
            let mut file = vec![];
            let began = Instant::now();
            // Over two seconds of sound, so more than one fragment.
            while file.len() < 40_000 {
                assert!(began.elapsed() < Duration::from_secs(30), "{container:?}");
                std::thread::sleep(Duration::from_millis(50));
                write_out(&r, &mut file);
            }
            r.close();
            let pcm = crate::decode::decode(file.clone(), 0).unwrap();
            let seconds = pcm.samples.len() as f64 / 44_100.0;
            let written = file.len() as f64 / 16_000.0;
            assert!(
                (seconds - written).abs() < 0.3 * written,
                "{container:?}: {seconds} s of sound in {written} s of bytes"
            );
            let (rate, channels, hz) = decoded_tone(file);
            assert_eq!((rate, channels), (44_100, 1));
            assert!((hz - 1000.0).abs() < 10.0, "{container:?}: {hz} Hz");
        }
    }

    #[test]
    fn a_file_size_limit_holds_for_the_whole_file() {
        let p = params(Codec::Aac, 48_000, 1, 96_000);
        let cfg = RecorderConfig {
            max_file_bytes: 20_000,
            ..Default::default()
        };
        let src = Tone::new(p, 440.0);
        let r = Recorder::with_source(src, Container::Mpeg4, Codec::Aac, p, &cfg).unwrap();
        assert_eq!(r.start(), 0);
        assert_eq!(
            r.next_event(Duration::from_secs(20)),
            INFO_MAX_FILESIZE_REACHED
        );
        let n = r.stop().unwrap();
        assert!((15_000..24_000).contains(&n), "{n} bytes");
    }

    #[test]
    fn aac_adts_and_stereo() {
        let p = params(Codec::Aac, 48_000, 2, 96_000);
        let f = record(Container::Adts, Codec::Aac, p, 1200).unwrap();
        assert_eq!((f[0], f[1] & 0xf6), (0xff, 0xf0), "an ADTS frame header");
        let (rate, channels, hz) = decoded_tone(f);
        assert_eq!((rate, channels), (48_000, 2));
        assert!((hz - 1000.0).abs() < 10.0, "{hz} Hz");
    }

    #[test]
    fn amr_nb_when_windows_has_the_encoder() {
        let p = params(Codec::AmrNb, 0, 0, 0);
        for (container, magic) in [
            (Container::ThreeGpp, &b"ftyp"[..]),
            (Container::Amr, &b"#!AMR"[..]),
        ] {
            match record(container, Codec::AmrNb, p, 1200) {
                Ok(f) => {
                    let at = if container == Container::Amr { 0 } else { 4 };
                    assert_eq!(&f[at..at + magic.len()], magic);
                    println!("{container:?}: {} bytes of AMR-NB", f.len());
                }
                // A Windows without the AMR-NB encoder: prepare fails as
                // MediaRecorder reports it, never a file of something else.
                Err(e) => {
                    assert_eq!(e, errno::EOPNOTSUPP);
                    println!("{container:?}: no AMR-NB encoder on this Windows");
                }
            }
        }
    }

    #[test]
    fn limits_and_an_empty_recording() {
        let p = params(Codec::Aac, 48_000, 1, 0);
        let cfg = RecorderConfig {
            max_duration_ms: 300,
            ..Default::default()
        };
        let src = Tone::new(p, 440.0);
        let r = Recorder::with_source(src, Container::Mpeg4, Codec::Aac, p, &cfg);
        let r = r.unwrap();
        assert_eq!(r.start(), 0);
        assert_eq!(
            r.next_event(Duration::from_secs(10)),
            INFO_MAX_DURATION_REACHED
        );
        let n = r.stop().expect("the file up to the limit");
        assert!(n > 0);

        let none = RecorderConfig::default();
        let r = Recorder::with_source(Tone::new(p, 440.0), Container::Mpeg4, Codec::Aac, p, &none);
        let r = r.unwrap();
        // Stopped before any frame: Android's stop fails too.
        assert_eq!(r.stop(), Err(errno::ENODATA));
        assert_eq!(r.next_event(Duration::from_millis(10)), 0);
    }
}
