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
//! The file is written to memory and handed to guest code at `stop`,
//! which writes it to the app's file descriptor.

use std::collections::VecDeque;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Media::MediaFoundation::{
    IMFByteStream, IMFSinkWriter, MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, MF_MT_AAC_PAYLOAD_TYPE,
    MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_BLOCK_ALIGNMENT,
    MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_SINK_WRITER_DISABLE_THROTTLING,
    MF_TRANSCODE_CONTAINERTYPE, MFAudioFormat_AAC, MFAudioFormat_AMR_NB, MFAudioFormat_PCM,
    MFCreateAttributes, MFCreateMFByteStreamOnStream, MFCreateMemoryBuffer, MFCreateSample,
    MFCreateSinkWriterFromURL, MFMediaType_Audio, MFTranscodeContainerType_3GP,
    MFTranscodeContainerType_ADTS, MFTranscodeContainerType_AMR, MFTranscodeContainerType_MPEG4,
};
use windows::Win32::System::Com::{IStream, STREAM_SEEK_SET};
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::core::{GUID, PCWSTR};

use crate::errno;
use crate::format::Encoding;
use crate::mtype::new_type;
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

fn container_type(c: Container) -> GUID {
    match c {
        Container::Mpeg4 => MFTranscodeContainerType_MPEG4,
        Container::ThreeGpp => MFTranscodeContainerType_3GP,
        Container::Adts => MFTranscodeContainerType_ADTS,
        Container::Amr => MFTranscodeContainerType_AMR,
    }
}

/// A sink writer encoding PCM into a file in memory. Media Foundation must
/// be started on the thread that makes and uses it.
pub struct Encoder {
    writer: IMFSinkWriter,
    memory: IStream,
    bytes: IMFByteStream,
    index: u32,
    params: Params,
    frames: u64,
}

impl Encoder {
    /// Errors: `EOPNOTSUPP` when this Windows has no encoder or sink for
    /// the pair.
    pub fn new(container: Container, codec: Codec, p: Params) -> Result<Encoder, i32> {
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
            let memory = SHCreateMemStream(None).ok_or(errno::ENOMEM)?;
            let bytes = MFCreateMFByteStreamOnStream(&memory).map_err(fail)?;
            let mut attrs = None;
            MFCreateAttributes(&mut attrs, 2).map_err(fail)?;
            let attrs = attrs.ok_or(errno::ENOMEM)?;
            attrs
                .SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &container_type(container))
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
                memory,
                bytes,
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

    /// The bytes the file has so far (the container's index, written at
    /// the end, not counted).
    pub fn written_bytes(&self) -> u64 {
        // SAFETY: a query of the byte stream the sink writes.
        unsafe { self.bytes.GetLength() }.unwrap_or(0)
    }

    /// Ends the file and returns it. `ENODATA` when nothing was encoded
    /// (Android's `stop` then fails too).
    pub fn finish(self) -> Result<Vec<u8>, i32> {
        if self.frames == 0 {
            return Err(errno::ENODATA);
        }
        let io = |e: windows::core::Error| {
            crate::log(true, format_args!("recorder: finish: {e}"));
            errno::EIO
        };
        // SAFETY: Media Foundation and stream calls on objects of this
        // thread; reads go into `buf` within its length.
        unsafe {
            self.writer.Finalize().map_err(io)?;
            self.memory.Seek(0, STREAM_SEEK_SET, None).map_err(io)?;
            let mut out = Vec::new();
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                let mut n = 0u32;
                self.memory
                    .Read(buf.as_mut_ptr().cast(), buf.len() as u32, Some(&mut n))
                    .ok()
                    .map_err(io)?;
                if n == 0 {
                    break;
                }
                out.extend_from_slice(&buf[..n as usize]);
            }
            Ok(out)
        }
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
}

enum Cmd {
    Start(Sender<i32>),
    Pause(Sender<i32>),
    Stop(Sender<Result<Vec<u8>, i32>>),
}

#[derive(Default)]
struct State {
    peak: i32,
    events: VecDeque<i32>,
    closed: bool,
}

struct Shared {
    m: Mutex<State>,
    cv: Condvar,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.m.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn event(&self, e: i32) {
        self.lock().events.push_back(e);
        self.cv.notify_all();
    }
}

/// One MediaRecorder's recording: a thread of its own owns the encoder.
pub struct Recorder {
    tx: Mutex<Option<Sender<Cmd>>>,
    sh: Arc<Shared>,
    thread: Mutex<Option<JoinHandle<()>>>,
    output: Mutex<Option<Vec<u8>>>,
    params: Params,
}

impl Recorder {
    /// Opens the capture through sysd (`EACCES` without `RECORD_AUDIO` or
    /// with Windows' microphone setting off, `ENODEV` without a
    /// microphone) and the encoder (`EOPNOTSUPP`).
    pub fn prepare(cfg: &RecorderConfig) -> Result<Recorder, i32> {
        let (container, codec) = choose(cfg.output_format, cfg.audio_encoder)?;
        let p = params(codec, cfg.sample_rate, cfg.channels, cfg.bit_rate);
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

    /// A recorder on any source (tests use a generated tone).
    pub fn with_source(
        src: Box<dyn Source>,
        container: Container,
        codec: Codec,
        p: Params,
        cfg: &RecorderConfig,
    ) -> Result<Recorder, i32> {
        let sh = Arc::new(Shared {
            m: Mutex::new(State::default()),
            cv: Condvar::new(),
        });
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let limits = (cfg.max_duration_ms, cfg.max_file_bytes);
        let sh2 = sh.clone();
        let thread = std::thread::Builder::new()
            .name("andruna-recorder".into())
            .spawn(move || run(src, container, codec, p, limits, rx, sh2, ready_tx))
            .map_err(|_| errno::ENOMEM)?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Recorder {
                tx: Mutex::new(Some(tx)),
                sh,
                thread: Mutex::new(Some(thread)),
                output: Mutex::new(None),
                params: p,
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
        self.send(Cmd::Start).unwrap_or(errno::EINVAL)
    }

    /// Pauses: the time paused is not in the file.
    pub fn pause(&self) -> i32 {
        self.send(Cmd::Pause).unwrap_or(errno::EINVAL)
    }

    /// Ends the recording; returns the file's length (`ENODATA`: nothing
    /// was recorded).
    pub fn stop(&self) -> Result<u64, i32> {
        let r = self.send(Cmd::Stop).unwrap_or(Err(errno::EINVAL));
        *self.tx.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.join();
        let v = r?;
        let n = v.len() as u64;
        *self.output.lock().unwrap_or_else(|e| e.into_inner()) = Some(v);
        Ok(n)
    }

    /// Copies the finished file from `offset` into `dst`; returns the
    /// bytes copied.
    pub fn read_output(&self, offset: u64, dst: &mut [u8]) -> usize {
        let o = self.output.lock().unwrap_or_else(|e| e.into_inner());
        let Some(v) = o.as_ref() else {
            return 0;
        };
        let start = (offset as usize).min(v.len());
        let n = dst.len().min(v.len() - start);
        dst[..n].copy_from_slice(&v[start..start + n]);
        n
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
    rx: Receiver<Cmd>,
    sh: Arc<Shared>,
    ready: Sender<Result<(), i32>>,
) {
    let mf = crate::worker::MfThread::init();
    if !mf.ok() {
        let _ = ready.send(Err(errno::EIO));
        return;
    }
    let mut enc = match Encoder::new(container, codec, p) {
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
                let _ = r.send(0);
                continue;
            }
            Some(Cmd::Stop(r)) => {
                src.stop();
                let out = enc.take().map_or(Err(errno::EINVAL), Encoder::finish);
                let _ = r.send(out);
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
        let info = if max_ms > 0 && e.duration_ms() >= max_ms as u64 {
            INFO_MAX_DURATION_REACHED
        } else if max_bytes > 0 && e.written_bytes() >= max_bytes as u64 {
            INFO_MAX_FILESIZE_REACHED
        } else {
            0
        };
        if info != 0 {
            src.stop();
            running = false;
            ended = true;
            sh.event(info);
        }
    }
    drop(enc);
    drop(mf);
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
        let mut v = vec![0u8; n as usize + 10];
        assert_eq!(r.read_output(0, &mut v), n as usize);
        v.truncate(n as usize);
        Ok(v)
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
