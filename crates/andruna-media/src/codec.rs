//! MediaCodec: Windows' encoders ([`crate::encoder`]) and the decoders, a
//! Media Foundation transform, or a decoder in the
//! process (Opus, Vorbis, raw PCM, VP8, VP9, AV1), on a worker thread of the codec's own.
//!
//! Input is queued without waiting (the worker decodes it in order);
//! output frames and format changes wait in a queue until the guest
//! dequeues them, as from a codec's output port:
//!
//! - video: NV12 (`COLOR_FormatYUV420SemiPlanar`), the transform's buffer
//!   as it is (stride and slice height in the format, the picture in the
//!   crop keys);
//! - audio: interleaved 16-bit PCM.
//!
//! The first frame is preceded by a format change, as Android's codecs
//! report their output format before the first buffer. End of stream
//! drains the transform and ends with an empty buffer that carries the
//! end-of-stream flag.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Media::MediaFoundation::*;
use windows::core::Interface;

use crate::codecs::{self, CodecInfo, Engine};
use crate::encoder::MftEncoder;
use crate::errno;
use crate::mformat::{self as mf, Format};
use crate::mtype;
use crate::vdec::{Colors, Pic, Standard, Video, VideoDecoder};
use crate::worker::Worker;

/// MediaCodec.BUFFER_FLAG_*.
pub const FLAG_KEY_FRAME: i32 = 1;
pub const FLAG_CODEC_CONFIG: i32 = 2;
pub const FLAG_END_OF_STREAM: i32 = 4;

/// What the output port gives.
#[derive(Debug)]
pub enum Out {
    Frame {
        data: Vec<u8>,
        time_us: i64,
        flags: i32,
    },
    FormatChanged(Format),
}

#[derive(Default)]
struct Port {
    out: VecDeque<Out>,
    /// Inputs given to the worker and not yet decoded.
    pending: usize,
    error: Option<i32>,
    format: Format,
    input_format: Format,
    /// The output format was reported (before the first frame).
    announced: bool,
}

struct Shared {
    port: Mutex<Port>,
    cv: Condvar,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, Port> {
        self.port.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// One decoder or encoder.
pub struct Codec {
    pub info: &'static CodecInfo,
    worker: Worker<Option<Box<dyn Coder>>>,
    shared: Arc<Shared>,
}

/// What every decoder and encoder does on the worker thread.
pub(crate) trait Coder {
    /// Takes the format; returns the initial output format.
    fn configure(&mut self, f: &Format) -> Result<Format, i32>;
    fn input(&mut self, data: &[u8], time_us: i64, flags: i32, out: &mut Sink) -> Result<(), i32>;
    /// Gives what is left, then the end-of-stream buffer.
    fn drain(&mut self, out: &mut Sink) -> Result<(), i32>;
    fn flush(&mut self);
    /// The input format as the app sees it.
    fn input_format(&self, asked: &Format) -> Format {
        asked.clone()
    }
    /// MediaCodec.setParameters.
    fn parameters(&mut self, _p: &Format) {}
}

/// Where a decoder or encoder puts its output.
pub(crate) struct Sink {
    out: Vec<Out>,
    format: Format,
    announced: bool,
    last_time: i64,
}

impl Sink {
    pub(crate) fn format(&self) -> &Format {
        &self.format
    }

    pub(crate) fn frame(&mut self, data: Vec<u8>, time_us: i64, flags: i32) {
        if !self.announced {
            self.announced = true;
            self.out.push(Out::FormatChanged(self.format.clone()));
        }
        self.last_time = self.last_time.max(time_us);
        self.out.push(Out::Frame {
            data,
            time_us,
            flags,
        });
    }

    pub(crate) fn format_changed(&mut self, f: Format) {
        self.format = f;
        self.announced = false;
    }

    fn end(&mut self) {
        let t = self.last_time;
        if !self.announced {
            self.announced = true;
            self.out.push(Out::FormatChanged(self.format.clone()));
        }
        self.out.push(Out::Frame {
            data: Vec::new(),
            time_us: t,
            flags: FLAG_END_OF_STREAM,
        });
    }
}

impl Codec {
    /// The decoder a name or type picks. `ENOENT`: no such codec
    /// (MediaCodec throws IllegalArgumentException, NAME_NOT_FOUND);
    /// `EIO`: it is listed but cannot be made now.
    pub fn create(what: &str, by_name: bool, encoder: bool) -> Result<Codec, i32> {
        let info = codecs::find(what, by_name, encoder).ok_or(errno::ENOENT)?;
        let shared = Arc::new(Shared {
            port: Mutex::new(Port::default()),
            cv: Condvar::new(),
        });
        let worker = Worker::spawn("andruna-codec", || None)?;
        let made = worker
            .call(move |d: &mut Option<Box<dyn Coder>>| -> Result<(), i32> {
                *d = Some(make(info)?);
                Ok(())
            })
            .unwrap_or(Err(errno::EIO));
        made?;
        Ok(Codec {
            info,
            worker,
            shared,
        })
    }

    /// Configures the decoder for `f`; returns its output format.
    pub fn configure(&self, f: Format) -> Result<Format, i32> {
        let shared = self.shared.clone();
        self.worker
            .call(move |d| -> Result<Format, i32> {
                let d = d.as_mut().ok_or(errno::EINVAL)?;
                let out = d.configure(&f)?;
                let mut p = shared.lock();
                p.format = out.clone();
                p.input_format = d.input_format(&f);
                Ok(out)
            })
            .unwrap_or(Err(errno::EIO))
    }

    pub fn output_format(&self) -> Format {
        self.shared.lock().format.clone()
    }

    pub fn input_format(&self) -> Format {
        self.shared.lock().input_format.clone()
    }

    /// Queues one input buffer; returns the inputs not yet decoded.
    pub fn queue(&self, data: Vec<u8>, time_us: i64, flags: i32) -> Result<usize, i32> {
        let pending = {
            let mut p = self.shared.lock();
            if let Some(e) = p.error {
                return Err(e);
            }
            p.pending += 1;
            p.pending
        };
        let shared = self.shared.clone();
        let posted = self.worker.post(move |d| {
            let Some(d) = d.as_mut() else { return };
            let (format, announced) = {
                let p = shared.lock();
                (p.format.clone(), p.announced)
            };
            let mut sink = Sink {
                out: Vec::new(),
                format,
                announced,
                last_time: time_us,
            };
            let mut r = Ok(());
            if !data.is_empty() || flags & FLAG_END_OF_STREAM == 0 {
                r = d.input(&data, time_us, flags & !FLAG_END_OF_STREAM, &mut sink);
            }
            if r.is_ok() && flags & FLAG_END_OF_STREAM != 0 {
                r = d.drain(&mut sink);
                sink.end();
            }
            let mut p = shared.lock();
            p.pending -= 1;
            p.format = sink.format.clone();
            p.announced = sink.announced;
            p.out.extend(sink.out);
            if let Err(e) = r {
                p.error = Some(e);
            }
            shared.cv.notify_all();
        });
        if !posted {
            return Err(errno::EIO);
        }
        Ok(pending)
    }

    /// Takes the next output, waiting up to `timeout` for one.
    pub fn dequeue(&self, timeout: Duration) -> Result<Option<Out>, i32> {
        let end = Instant::now() + timeout;
        let mut p = self.shared.lock();
        loop {
            if let Some(o) = p.out.pop_front() {
                return Ok(Some(o));
            }
            if let Some(e) = p.error {
                return Err(e);
            }
            let now = Instant::now();
            if now >= end {
                return Ok(None);
            }
            p = self
                .shared
                .cv
                .wait_timeout(p, end - now)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Puts an output back at the front (the guest's buffer was too small).
    pub fn unget(&self, o: Out) {
        self.shared.lock().out.push_front(o);
    }

    /// Changes a running codec (MediaCodec.setParameters); it takes effect
    /// after the inputs already queued.
    pub fn set_parameters(&self, f: Format) {
        self.worker.post(move |d| {
            if let Some(d) = d.as_mut() {
                d.parameters(&f);
            }
        });
    }

    /// Inputs queued and not yet decoded.
    pub fn pending(&self) -> usize {
        self.shared.lock().pending
    }

    /// Outputs waiting.
    pub fn ready(&self) -> usize {
        self.shared.lock().out.len()
    }

    /// Drops every queued input and output.
    pub fn flush(&self) {
        let shared = self.shared.clone();
        let _ = self.worker.call(move |d| {
            if let Some(d) = d.as_mut() {
                d.flush();
            }
            let mut p = shared.lock();
            p.out.clear();
            p.error = None;
        });
    }
}

fn make(info: &CodecInfo) -> Result<Box<dyn Coder>, i32> {
    Ok(match info.engine {
        Engine::Mft if info.encoder => Box::new(MftEncoder::new(info)?),
        Engine::Mft => Box::new(MftDecoder::new(info)?),
        Engine::Opus => Box::new(OpusDecoder::default()),
        Engine::Vorbis => Box::new(VorbisDecoder::default()),
        Engine::Raw => Box::new(RawDecoder),
        Engine::Video(v) => Box::new(ProcessVideo::new(v)),
    })
}

fn pcm_format(rate: u32, channels: u32) -> Format {
    let mut f = Format::new();
    f.set_str(mf::MIME, "audio/raw");
    f.set_int(mf::SAMPLE_RATE, rate as i32);
    f.set_int(mf::CHANNEL_COUNT, channels as i32);
    f.set_int(mf::PCM_ENCODING, mf::ENCODING_PCM_16);
    f
}

// ---------------------------------------------------------------------
// Media Foundation transforms

struct MftDecoder {
    kind: &'static mtype::Kind,
    mft: IMFTransform,
    /// Parameter sets to put before the next input (AVC, HEVC).
    prefix: Vec<u8>,
    configured: bool,
    /// A raw AAC format still waiting for its AudioSpecificConfig.
    waiting: Option<Format>,
    float_out: bool,
    /// Bits of the transform's PCM output (converted to 16).
    pcm_bits: u32,
    streaming: bool,
}

pub(crate) fn mft_err(e: windows::core::Error) -> i32 {
    crate::log(false, format_args!("codec: {e}"));
    errno::EIO
}

/// A sample with a copy of `data`.
pub(crate) fn mft_sample(data: &[u8], time_us: i64, key: bool) -> windows::core::Result<IMFSample> {
    // SAFETY: a buffer of `data.len()` bytes is filled between Lock and
    // Unlock, then attached to a new sample.
    unsafe {
        let buf = MFCreateMemoryBuffer(data.len().max(1) as u32)?;
        let mut p = std::ptr::null_mut();
        buf.Lock(&mut p, None, None)?;
        std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
        buf.Unlock()?;
        buf.SetCurrentLength(data.len() as u32)?;
        let s = MFCreateSample()?;
        s.AddBuffer(&buf)?;
        s.SetSampleTime(time_us.saturating_mul(10))?;
        if key {
            s.SetUINT32(&MFSampleExtension_CleanPoint, 1)?;
        }
        Ok(s)
    }
}

impl MftDecoder {
    fn new(info: &CodecInfo) -> Result<MftDecoder, i32> {
        let kind = mtype::by_mime(info.mime).ok_or(errno::ENOENT)?;
        let mut mft = None;
        for a in codecs::transforms(kind) {
            // SAFETY: activation of a transform the enumeration gave.
            if let Ok(t) = unsafe { a.ActivateObject::<IMFTransform>() } {
                mft = Some(t);
                break;
            }
        }
        let mft = mft.ok_or(errno::EIO)?;
        Ok(MftDecoder {
            kind,
            mft,
            prefix: Vec::new(),
            configured: false,
            waiting: None,
            float_out: false,
            pcm_bits: 16,
            streaming: false,
        })
    }

    fn set_input(&mut self, f: &Format) -> Result<Format, i32> {
        let t = mtype::decoder_input_type(self.kind, f)?;
        // SAFETY: plain transform calls with types made here.
        unsafe {
            self.mft.SetInputType(0, &t, 0).map_err(|e| {
                crate::log(
                    false,
                    format_args!("codec: input type of {}: {e}", self.kind.mime),
                );
                errno::EINVAL
            })?;
        }
        self.configured = true;
        self.choose_output()
    }

    /// Picks NV12 or 16-bit PCM (or float, converted) among the output
    /// types; returns the output format.
    fn choose_output(&mut self) -> Result<Format, i32> {
        // SAFETY: plain transform calls.
        unsafe {
            let mut best: Option<IMFMediaType> = None;
            let mut fallback: Option<IMFMediaType> = None;
            let mut i = 0;
            while let Ok(t) = self.mft.GetOutputAvailableType(0, i) {
                i += 1;
                let sub = t.GetGUID(&MF_MT_SUBTYPE).unwrap_or_default();
                if self.kind.video {
                    if sub == MFVideoFormat_NV12 {
                        best = Some(t);
                        break;
                    }
                } else if sub == MFAudioFormat_PCM {
                    if t.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE).unwrap_or(0) == 16 {
                        best = Some(t);
                        break;
                    }
                    if fallback.is_none() {
                        fallback = Some(t);
                    }
                } else if sub == MFAudioFormat_Float && fallback.is_none() {
                    fallback = Some(t);
                }
            }
            let t = best.or(fallback).ok_or(errno::EOPNOTSUPP)?;
            self.mft.SetOutputType(0, &t, 0).map_err(mft_err)?;
            let a: IMFAttributes = t.cast().map_err(mft_err)?;
            if self.kind.video {
                let size = a.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
                let (w, h) = ((size >> 32) as u32, size as u32);
                let stride = a
                    .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                    .map(|s| (s as i32).unsigned_abs())
                    .unwrap_or(w)
                    .max(w);
                let mut f = Format::new();
                f.set_str(mf::MIME, "video/raw");
                f.set_int(mf::WIDTH, w as i32);
                f.set_int(mf::HEIGHT, h as i32);
                f.set_int(mf::STRIDE, stride as i32);
                f.set_int(mf::SLICE_HEIGHT, h as i32);
                f.set_int(mf::COLOR_FORMAT, mf::COLOR_FORMAT_NV12);
                let (mut cl, mut ct, mut cr, mut cb) = (0, 0, w as i32 - 1, h as i32 - 1);
                if let Some(ap) = mtype::blob(&a, &MF_MT_MINIMUM_DISPLAY_APERTURE)
                    && ap.len() >= 16
                {
                    let rd = |o: usize| i32::from(i16::from_le_bytes([ap[o + 2], ap[o + 3]]));
                    let (x, y, aw, ah) = (
                        rd(0),
                        rd(4),
                        i32::from_le_bytes(ap[8..12].try_into().unwrap_or([0; 4])),
                        i32::from_le_bytes(ap[12..16].try_into().unwrap_or([0; 4])),
                    );
                    if aw > 0 && ah > 0 {
                        (cl, ct, cr, cb) = (x, y, x + aw - 1, y + ah - 1);
                    }
                }
                // As Android's decoders: width and height are the picture's
                // (the crop), stride and slice height the buffer's layout.
                f.set_int(mf::WIDTH, cr - cl + 1);
                f.set_int(mf::HEIGHT, cb - ct + 1);
                f.set_int(mf::CROP_LEFT, cl);
                f.set_int(mf::CROP_TOP, ct);
                f.set_int(mf::CROP_RIGHT, cr);
                f.set_int(mf::CROP_BOTTOM, cb);
                let full = a.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE).ok()
                    == Some(MFNominalRange_0_255.0 as u32);
                let bt709 = match a.GetUINT32(&MF_MT_YUV_MATRIX).ok() {
                    Some(m) => m == MFVideoTransferMatrix_BT709.0 as u32,
                    None => h >= 720,
                };
                f.set_int(
                    mf::COLOR_STANDARD,
                    if bt709 {
                        mf::COLOR_STANDARD_BT709
                    } else {
                        mf::COLOR_STANDARD_BT601_NTSC
                    },
                );
                f.set_int(
                    mf::COLOR_RANGE,
                    if full {
                        mf::COLOR_RANGE_FULL
                    } else {
                        mf::COLOR_RANGE_LIMITED
                    },
                );
                Ok(f)
            } else {
                let sub = a.GetGUID(&MF_MT_SUBTYPE).unwrap_or_default();
                self.float_out = sub == MFAudioFormat_Float;
                self.pcm_bits = if self.float_out {
                    32
                } else {
                    a.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE).unwrap_or(16)
                };
                let rate = a.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND).unwrap_or(0);
                let ch = a.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS).unwrap_or(0);
                Ok(pcm_format(rate, ch))
            }
        }
    }

    fn start_streaming(&mut self) {
        if !self.streaming {
            // SAFETY: plain transform messages.
            unsafe {
                let _ = self
                    .mft
                    .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
                let _ = self
                    .mft
                    .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
            }
            self.streaming = true;
        }
    }

    /// Takes every output the transform has.
    fn pull(&mut self, out: &mut Sink) -> Result<(), i32> {
        loop {
            // SAFETY: ProcessOutput with one output buffer; a sample is
            // given when the transform does not provide its own, and the
            // sample's buffer is read between Lock and Unlock only.
            unsafe {
                let info = self.mft.GetOutputStreamInfo(0).map_err(mft_err)?;
                let provides = info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0;
                let mut buf = MFT_OUTPUT_DATA_BUFFER::default();
                if !provides {
                    let b = MFCreateMemoryBuffer(info.cbSize.max(64 * 1024)).map_err(mft_err)?;
                    let s = MFCreateSample().map_err(mft_err)?;
                    s.AddBuffer(&b).map_err(mft_err)?;
                    buf.pSample = std::mem::ManuallyDrop::new(Some(s));
                }
                let mut status = 0u32;
                let r = self
                    .mft
                    .ProcessOutput(0, std::slice::from_mut(&mut buf), &mut status);
                let sample = std::mem::ManuallyDrop::take(&mut buf.pSample);
                drop(std::mem::ManuallyDrop::take(&mut buf.pEvents));
                match r {
                    Ok(()) => {
                        let Some(s) = sample else { continue };
                        let t = s.GetSampleTime().unwrap_or(0) / 10;
                        let b = s.ConvertToContiguousBuffer().map_err(mft_err)?;
                        let mut p = std::ptr::null_mut();
                        let mut len = 0u32;
                        b.Lock(&mut p, None, Some(&mut len)).map_err(mft_err)?;
                        let bytes = std::slice::from_raw_parts(p, len as usize);
                        let data = if self.float_out {
                            bytes
                                .chunks_exact(4)
                                .flat_map(|c| {
                                    let v = f32::from_le_bytes([c[0], c[1], c[2], c[3]]);
                                    ((v.clamp(-1.0, 1.0) * 32767.0).round() as i16).to_le_bytes()
                                })
                                .collect()
                        } else if self.kind.video || self.pcm_bits == 16 {
                            bytes.to_vec()
                        } else {
                            // 8 (unsigned), 24 or 32-bit PCM: the top 16 bits.
                            let n = (self.pcm_bits / 8).max(1) as usize;
                            bytes
                                .chunks_exact(n)
                                .flat_map(|c| {
                                    let v = if n == 1 {
                                        (i16::from(c[0]) - 128) << 8
                                    } else {
                                        i16::from_le_bytes([c[n - 2], c[n - 1]])
                                    };
                                    v.to_le_bytes()
                                })
                                .collect()
                        };
                        let _ = b.Unlock();
                        out.frame(data, t, 0);
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        let f = self.choose_output()?;
                        out.format_changed(f);
                    }
                    Err(e) => return Err(mft_err(e)),
                }
            }
        }
    }
}

impl Coder for MftDecoder {
    fn configure(&mut self, f: &Format) -> Result<Format, i32> {
        if matches!(self.kind.mime, "video/avc" | "video/hevc") {
            self.prefix.clear();
            for k in ["csd-0", "csd-1", "csd-2"] {
                if let Some(c) = f.bytes(k) {
                    self.prefix.extend_from_slice(c);
                }
            }
        }
        if self.kind.mime == "audio/mp4a-latm"
            && f.bytes("csd-0").is_none()
            && f.int(mf::IS_ADTS) != Some(1)
        {
            // Raw AAC whose config comes as a codec-config buffer.
            self.waiting = Some(f.clone());
            let rate = f.int(mf::SAMPLE_RATE).unwrap_or(44_100) as u32;
            let ch = f.int(mf::CHANNEL_COUNT).unwrap_or(2) as u32;
            return Ok(pcm_format(rate, ch));
        }
        if !self.kind.video && self.kind.mime == "audio/mpeg" {
            // The MP3 decoder wants MPEGLAYER3WAVEFORMAT's fields.
            let mut g = f.clone();
            if g.bytes("csd-0").is_none() {
                let mut ud = Vec::new();
                ud.extend_from_slice(&1u16.to_le_bytes()); // MPEGLAYER3_ID_MPEG
                ud.extend_from_slice(&2u32.to_le_bytes()); // MPEGLAYER3_FLAG_PADDING_OFF
                ud.extend_from_slice(&417u16.to_le_bytes()); // block size
                ud.extend_from_slice(&1u16.to_le_bytes()); // frames per block
                ud.extend_from_slice(&1393u16.to_le_bytes()); // codec delay
                g.set_bytes("csd-0", ud);
            }
            return self.set_input(&g);
        }
        self.set_input(f)
    }

    fn input(&mut self, data: &[u8], time_us: i64, flags: i32, out: &mut Sink) -> Result<(), i32> {
        if flags & FLAG_CODEC_CONFIG != 0 {
            if let Some(mut f) = self.waiting.take() {
                f.set_bytes("csd-0", data.to_vec());
                let fmt = self.set_input(&f)?;
                out.format_changed(fmt);
                return Ok(());
            }
            if matches!(self.kind.mime, "video/avc" | "video/hevc") {
                self.prefix.extend_from_slice(data);
            }
            return Ok(());
        }
        if !self.configured {
            return Err(errno::EINVAL);
        }
        self.start_streaming();
        let owned;
        let data = if self.prefix.is_empty() {
            data
        } else {
            let mut v = std::mem::take(&mut self.prefix);
            v.extend_from_slice(data);
            owned = v;
            &owned[..]
        };
        let s = mft_sample(data, time_us, flags & FLAG_KEY_FRAME != 0).map_err(mft_err)?;
        loop {
            // SAFETY: a plain transform call with a sample made here.
            match unsafe { self.mft.ProcessInput(0, &s, 0) } {
                Ok(()) => break,
                Err(e) if e.code() == MF_E_NOTACCEPTING => self.pull(out)?,
                Err(e) => return Err(mft_err(e)),
            }
        }
        self.pull(out)
    }

    fn drain(&mut self, out: &mut Sink) -> Result<(), i32> {
        if !self.configured || !self.streaming {
            return Ok(());
        }
        // SAFETY: a plain transform message.
        unsafe {
            self.mft
                .ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)
                .map_err(mft_err)?;
        }
        self.pull(out)
    }

    fn flush(&mut self) {
        if self.configured {
            // SAFETY: a plain transform message.
            unsafe {
                let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            }
        }
    }
}

impl Drop for MftDecoder {
    fn drop(&mut self) {
        if self.streaming {
            // SAFETY: plain transform messages before release.
            unsafe {
                let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
                let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            }
        }
    }
}

// ---------------------------------------------------------------------
// In the process

/// Opus (RFC 7845 mapping family 0) with libopus (ADR 0126).
#[derive(Default)]
struct OpusDecoder {
    dec: Option<crate::oggdec::OpusDecoder>,
    channels: usize,
    skip: usize,
    pre_skip: usize,
    gain: f32,
}

impl Coder for OpusDecoder {
    fn configure(&mut self, f: &Format) -> Result<Format, i32> {
        let head = f.bytes("csd-0").ok_or(errno::EINVAL)?;
        if head.len() < 19 || !head.starts_with(b"OpusHead") {
            return Err(errno::EINVAL);
        }
        let channels = usize::from(head[9]);
        if head[18] != 0 || channels == 0 || channels > 2 {
            return Err(errno::EOPNOTSUPP);
        }
        let mut pre_skip = usize::from(u16::from_le_bytes([head[10], head[11]]));
        if let Some(d) = f.bytes("csd-1").filter(|d| d.len() == 8) {
            let ns = u64::from_le_bytes(d.try_into().unwrap_or([0; 8]));
            pre_skip = (ns * 48_000 / 1_000_000_000) as usize;
        }
        let gain_q8 = i16::from_le_bytes([head[16], head[17]]);
        self.gain = 10f32.powf(f32::from(gain_q8) / 256.0 / 20.0);
        self.dec = Some(crate::oggdec::OpusDecoder::new(channels as i32)?);
        self.channels = channels;
        self.pre_skip = pre_skip;
        self.skip = pre_skip;
        Ok(pcm_format(48_000, channels as u32))
    }

    fn input(&mut self, data: &[u8], time_us: i64, flags: i32, out: &mut Sink) -> Result<(), i32> {
        if flags & FLAG_CODEC_CONFIG != 0 || data.is_empty() {
            return Ok(());
        }
        let ch = self.channels;
        let dec = self.dec.as_mut().ok_or(errno::EINVAL)?;
        let mut buf = vec![0i16; 5760 * ch];
        let n = dec.decode(data, &mut buf, ch)?;
        let drop = self.skip.min(n);
        self.skip -= drop;
        let mut pcm: Vec<i16> = buf[drop * ch..n * ch].to_vec();
        if (self.gain - 1.0).abs() > f32::EPSILON {
            for s in &mut pcm {
                *s = (f32::from(*s) * self.gain).round().clamp(-32768.0, 32767.0) as i16;
            }
        }
        if !pcm.is_empty() {
            let t = time_us + (drop as i64 * 1_000_000 / 48_000);
            out.frame(pcm.iter().flat_map(|s| s.to_le_bytes()).collect(), t, 0);
        }
        Ok(())
    }

    fn drain(&mut self, _: &mut Sink) -> Result<(), i32> {
        Ok(())
    }

    fn flush(&mut self) {
        if self.channels > 0 {
            self.dec = crate::oggdec::OpusDecoder::new(self.channels as i32).ok();
        }
    }
}

/// Vorbis with lewton (ADR 0126): csd-0 the identification header, csd-1
/// the setup header.
#[derive(Default)]
struct VorbisDecoder {
    ident: Option<lewton::header::IdentHeader>,
    setup: Option<lewton::header::SetupHeader>,
    pwr: Option<lewton::audio::PreviousWindowRight>,
}

impl Coder for VorbisDecoder {
    fn configure(&mut self, f: &Format) -> Result<Format, i32> {
        let bad = |_| errno::EINVAL;
        let ident = lewton::header::read_header_ident(f.bytes("csd-0").ok_or(errno::EINVAL)?)
            .map_err(bad)?;
        let setup = lewton::header::read_header_setup(
            f.bytes("csd-1").ok_or(errno::EINVAL)?,
            ident.audio_channels,
            (ident.blocksize_0, ident.blocksize_1),
        )
        .map_err(bad)?;
        let out = pcm_format(ident.audio_sample_rate, u32::from(ident.audio_channels));
        self.ident = Some(ident);
        self.setup = Some(setup);
        self.pwr = Some(lewton::audio::PreviousWindowRight::new());
        Ok(out)
    }

    fn input(&mut self, data: &[u8], time_us: i64, flags: i32, out: &mut Sink) -> Result<(), i32> {
        if flags & FLAG_CODEC_CONFIG != 0 || data.is_empty() {
            return Ok(());
        }
        let (Some(i), Some(s), Some(p)) = (&self.ident, &self.setup, &mut self.pwr) else {
            return Err(errno::EINVAL);
        };
        let chans = lewton::audio::read_audio_packet(i, s, data, p).map_err(|_| errno::EINVAL)?;
        let n = chans.first().map_or(0, Vec::len);
        if n == 0 {
            return Ok(());
        }
        let mut v = Vec::with_capacity(n * chans.len() * 2);
        for k in 0..n {
            for c in &chans {
                v.extend_from_slice(&c[k].to_le_bytes());
            }
        }
        out.frame(v, time_us, 0);
        Ok(())
    }

    fn drain(&mut self, _: &mut Sink) -> Result<(), i32> {
        Ok(())
    }

    fn flush(&mut self) {
        self.pwr = Some(lewton::audio::PreviousWindowRight::new());
    }
}

/// VP8, VP9 and AV1 (ADR 0257).
struct ProcessVideo {
    video: Video,
    dec: Option<VideoDecoder>,
    /// The app's format: what the stream does not say about its colours.
    given: Format,
    /// AV1's configuration OBUs, put before the next input.
    prefix: Vec<u8>,
}

impl ProcessVideo {
    fn new(video: Video) -> ProcessVideo {
        ProcessVideo {
            video,
            dec: None,
            given: Format::new(),
            prefix: Vec::new(),
        }
    }

    /// The OBUs of an `av1C` record (AV1 in ISO base media files, 2.3.3).
    /// The other formats' configuration says nothing their frames do not.
    fn config(&mut self, csd: &[u8]) {
        if self.video == Video::Av1 && csd.len() > 4 && csd[0] == 0x81 {
            self.prefix = csd[4..].to_vec();
        }
    }

    /// The output format of pictures of `width` x `height`.
    fn format(&self, width: u32, height: u32, colors: Colors) -> Format {
        let mut f = Format::new();
        let (w, h) = (width as i32, height as i32);
        f.set_str(mf::MIME, "video/raw");
        f.set_int(mf::WIDTH, w);
        f.set_int(mf::HEIGHT, h);
        f.set_int(mf::STRIDE, width.next_multiple_of(2) as i32);
        f.set_int(mf::SLICE_HEIGHT, height.next_multiple_of(2) as i32);
        f.set_int(mf::COLOR_FORMAT, mf::COLOR_FORMAT_NV12);
        f.set_int(mf::CROP_LEFT, 0);
        f.set_int(mf::CROP_TOP, 0);
        f.set_int(mf::CROP_RIGHT, w - 1);
        f.set_int(mf::CROP_BOTTOM, h - 1);
        let standard = match colors.standard {
            Some(Standard::Bt709) => mf::COLOR_STANDARD_BT709,
            Some(Standard::Bt601) => mf::COLOR_STANDARD_BT601_NTSC,
            Some(Standard::Bt2020) => mf::COLOR_STANDARD_BT2020,
            None => match self.given.int(mf::COLOR_STANDARD).filter(|&s| s > 0) {
                Some(s) => s,
                None if h >= 720 => mf::COLOR_STANDARD_BT709,
                None => mf::COLOR_STANDARD_BT601_NTSC,
            },
        };
        f.set_int(mf::COLOR_STANDARD, standard);
        let range = match colors.full_range {
            Some(true) => mf::COLOR_RANGE_FULL,
            Some(false) => mf::COLOR_RANGE_LIMITED,
            None => self
                .given
                .int(mf::COLOR_RANGE)
                .filter(|&r| r > 0)
                .unwrap_or(mf::COLOR_RANGE_LIMITED),
        };
        f.set_int(mf::COLOR_RANGE, range);
        f
    }

    fn give(&self, pics: Vec<Pic>, out: &mut Sink) {
        for p in pics {
            let f = self.format(p.width, p.height, p.colors);
            if f != out.format {
                out.format_changed(f);
            }
            out.frame(p.nv12, p.time_us, 0);
        }
    }
}

impl Coder for ProcessVideo {
    fn configure(&mut self, f: &Format) -> Result<Format, i32> {
        let side = |k| {
            f.int(k)
                .and_then(|v| u32::try_from(v).ok())
                .filter(|v| (1..=crate::vdec::MAX_SIDE).contains(v))
                .ok_or(errno::EINVAL)
        };
        let (w, h) = (side(mf::WIDTH)?, side(mf::HEIGHT)?);
        let low_latency = f.int("low-latency") == Some(1);
        self.dec = Some(VideoDecoder::new(self.video, low_latency)?);
        self.given = f.clone();
        self.prefix.clear();
        if let Some(c) = f.bytes("csd-0") {
            self.config(c);
        }
        Ok(self.format(w, h, Colors::default()))
    }

    fn input(&mut self, data: &[u8], time_us: i64, flags: i32, out: &mut Sink) -> Result<(), i32> {
        if flags & FLAG_CODEC_CONFIG != 0 {
            self.config(data);
            return Ok(());
        }
        let dec = self.dec.as_mut().ok_or(errno::EINVAL)?;
        let mut pics = Vec::new();
        let r = if self.prefix.is_empty() {
            dec.decode(data, time_us, &mut pics)
        } else {
            let mut v = std::mem::take(&mut self.prefix);
            v.extend_from_slice(data);
            dec.decode(&v, time_us, &mut pics)
        };
        self.give(pics, out);
        r
    }

    fn drain(&mut self, out: &mut Sink) -> Result<(), i32> {
        let mut pics = Vec::new();
        let r = match &mut self.dec {
            Some(d) => d.drain(&mut pics),
            None => Ok(()),
        };
        self.give(pics, out);
        r
    }

    fn flush(&mut self) {
        if let Some(d) = &mut self.dec {
            d.flush();
        }
    }
}

/// `audio/raw`: the samples as they come.
#[derive(Default)]
struct RawDecoder;

impl Coder for RawDecoder {
    fn configure(&mut self, f: &Format) -> Result<Format, i32> {
        let mut out = Format::new();
        out.set_str(mf::MIME, "audio/raw");
        for k in [mf::SAMPLE_RATE, mf::CHANNEL_COUNT] {
            out.set_int(k, f.int(k).ok_or(errno::EINVAL)?);
        }
        out.set_int(
            mf::PCM_ENCODING,
            f.int(mf::PCM_ENCODING).unwrap_or(mf::ENCODING_PCM_16),
        );
        Ok(out)
    }

    fn input(&mut self, data: &[u8], time_us: i64, flags: i32, out: &mut Sink) -> Result<(), i32> {
        if flags & FLAG_CODEC_CONFIG == 0 && !data.is_empty() {
            out.frame(data.to_vec(), time_us, 0);
        }
        Ok(())
    }

    fn drain(&mut self, _: &mut Sink) -> Result<(), i32> {
        Ok(())
    }

    fn flush(&mut self) {}
}
