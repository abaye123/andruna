//! MediaCodec encoders: Windows' H.264 and AAC encoders (Media Foundation
//! transforms) behind the same queues as the decoders of [`crate::codec`].
//!
//! - video: 8-bit 4:2:0 in, NV12 or I420 as the app's `color-format` says,
//!   laid out by `stride` and `slice-height`; Annex B access units out,
//!   without the parameter sets and access unit delimiters Windows puts
//!   before each key frame (Android's encoders give them once);
//! - audio: interleaved 16-bit PCM in, raw AAC-LC frames out.
//!
//! As from Android's encoders the output format comes first, with the codec
//! specific data (`csd-0`, `csd-1`), then the same data as a buffer flagged
//! `CODEC_CONFIG`, then the frames.
//!
//! What Windows' encoders do not take (44.1 and 48 kHz are the AAC
//! encoder's only rates) is refused by `configure`, never converted.

use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Variant::VARIANT;
use windows::core::{GUID, Interface};

use crate::codec::{Coder, FLAG_CODEC_CONFIG, FLAG_KEY_FRAME, Sink, mft_err, mft_sample};
use crate::codecs::{self, CodecInfo};
use crate::errno;
use crate::mformat::{self as mf, Format, Value};
use crate::mtype::{self, new_type};

/// MediaCodecInfo.CodecCapabilities.COLOR_Format*.
const COLOR_I420: i32 = 19;
const COLOR_I420_PACKED: i32 = 20;
const COLOR_NV12_PACKED: i32 = 39;
const COLOR_FLEXIBLE: i32 = 0x7f42_0888;
const COLOR_SURFACE: i32 = 0x7f00_0789;

/// The largest picture Windows' H.264 encoder takes.
pub const MAX_WIDTH: i32 = 4096;
pub const MAX_HEIGHT: i32 = 2304;
const MIN_SIDE: i32 = 32;

/// The bit rates Windows' AAC encoder takes for one or two channels.
const AAC_BIT_RATES: [u32; 4] = [96_000, 128_000, 160_000, 192_000];

/// How the app lays its pictures out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Layout {
    width: usize,
    height: usize,
    stride: usize,
    slice: usize,
    planar: bool,
}

impl Layout {
    /// The bytes of a whole picture (its last chroma row may be short).
    fn bytes(&self) -> usize {
        let rows = self.height / 2;
        let last = |stride: usize, w: usize| stride * (rows - 1) + w;
        let luma = self.stride * self.slice;
        if self.planar {
            let (cs, cw) = (self.stride / 2, self.width / 2);
            luma + cs * (self.slice / 2) + last(cs, cw)
        } else {
            luma + last(self.stride, self.width)
        }
    }

    /// The picture as NV12 without padding; `None` when `src` is short.
    fn nv12(&self, src: &[u8]) -> Option<Vec<u8>> {
        if src.len() < self.bytes() {
            return None;
        }
        let (w, h) = (self.width, self.height);
        let mut out = Vec::with_capacity(w * h * 3 / 2);
        for row in src.chunks(self.stride).take(h) {
            out.extend_from_slice(&row[..w]);
        }
        let chroma = &src[self.stride * self.slice..];
        if self.planar {
            let cs = self.stride / 2;
            let (u, v) = chroma.split_at(cs * (self.slice / 2));
            for (u, v) in u.chunks(cs).zip(v.chunks(cs)).take(h / 2) {
                for (a, b) in u[..w / 2].iter().zip(&v[..w / 2]) {
                    out.extend_from_slice(&[*a, *b]);
                }
            }
        } else {
            for row in chroma.chunks(self.stride).take(h / 2) {
                out.extend_from_slice(&row[..w]);
            }
        }
        Some(out)
    }
}

/// The Annex B access unit without parameter sets and delimiters, and the
/// parameter sets it had.
fn split_unit(unit: &[u8]) -> (Vec<u8>, Vec<Vec<u8>>) {
    let (mut frame, mut sets) = (Vec::with_capacity(unit.len()), Vec::new());
    for n in mtype::nal_units(unit) {
        match n.first().map(|b| b & 0x1f) {
            Some(7 | 8) => sets.push(n.to_vec()),
            Some(9) | None => {}
            Some(_) => {
                frame.extend_from_slice(&[0, 0, 0, 1]);
                frame.extend_from_slice(n);
            }
        }
    }
    (frame, sets)
}

/// The AudioSpecificConfig of AAC-LC.
fn asc(rate: u32, channels: u32) -> Option<Vec<u8>> {
    let sfi = mtype::AAC_RATES.iter().position(|&r| r == rate)? as u8;
    Some(vec![
        (2 << 3) | (sfi >> 1),
        ((sfi & 1) << 7) | ((channels as u8) << 3),
    ])
}

pub(crate) struct MftEncoder {
    kind: &'static mtype::Kind,
    mft: IMFTransform,
    layout: Layout,
    /// MediaFormat.KEY_COLOR_STANDARD of the pictures, when known.
    standard: Option<i32>,
    /// A frame's length in 100 ns units.
    duration: i64,
    /// Bytes of one PCM frame, and frames a second (audio).
    block: usize,
    rate: i64,
    /// Codec specific data, until it is given to the app.
    config: Option<Vec<Vec<u8>>>,
    configured: bool,
    streaming: bool,
}

impl MftEncoder {
    pub(crate) fn new(info: &CodecInfo) -> Result<MftEncoder, i32> {
        let kind = mtype::by_mime(info.mime).ok_or(errno::ENOENT)?;
        let mft = codecs::encoders(kind)
            .into_iter()
            // SAFETY: activation of a transform the enumeration gave.
            .find_map(|a| unsafe { a.ActivateObject::<IMFTransform>() }.ok())
            .ok_or(errno::EIO)?;
        Ok(MftEncoder {
            kind,
            mft,
            layout: Layout::default(),
            standard: None,
            duration: 0,
            block: 1,
            rate: 1,
            config: Some(Vec::new()),
            configured: false,
            streaming: false,
        })
    }

    /// Sets an encoder property; whether the encoder took it.
    fn property(&self, key: &GUID, v: u32) -> bool {
        let Ok(api) = self.mft.cast::<ICodecAPI>() else {
            return false;
        };
        // SAFETY: a property of the encoder with a VT_UI4 value.
        let r = unsafe { api.SetValue(key, &VARIANT::from(v)) };
        if let Err(e) = &r {
            crate::log(false, format_args!("encoder: property {key:?}: {e}"));
        }
        r.is_ok()
    }

    fn configure_video(&mut self, f: &Format) -> Result<Format, i32> {
        let positive = |k: &str| f.int(k).filter(|v| *v > 0).ok_or(errno::EINVAL);
        let (w, h) = (positive(mf::WIDTH)?, positive(mf::HEIGHT)?);
        let bit_rate = positive(mf::BIT_RATE)?;
        let fps = match f.get(mf::FRAME_RATE) {
            Some(Value::Float(x)) => f64::from(*x),
            _ => f64::from(f.int(mf::FRAME_RATE).unwrap_or(0)),
        };
        let gop = match f.get(mf::I_FRAME_INTERVAL).ok_or(errno::EINVAL)? {
            Value::Float(x) => f64::from(*x),
            _ => f64::from(f.int(mf::I_FRAME_INTERVAL).ok_or(errno::EINVAL)?),
        };
        // Android needs a frame rate; NaN fails here too.
        if !(fps > 0.0 && fps <= 240.0) {
            return Err(errno::EINVAL);
        }
        if w % 2 != 0
            || h % 2 != 0
            || !(MIN_SIDE..=MAX_WIDTH).contains(&w)
            || !(MIN_SIDE..=MAX_HEIGHT).contains(&h)
        {
            return Err(errno::EOPNOTSUPP);
        }
        let color = f.int(mf::COLOR_FORMAT).ok_or(errno::EINVAL)?;
        let planar = match color {
            COLOR_I420 | COLOR_I420_PACKED => true,
            mf::COLOR_FORMAT_NV12 | COLOR_NV12_PACKED | COLOR_FLEXIBLE | COLOR_SURFACE => false,
            _ => return Err(errno::EOPNOTSUPP),
        };
        let stride = f.int(mf::STRIDE).unwrap_or(0).max(w);
        let slice = f.int(mf::SLICE_HEIGHT).unwrap_or(0).max(h);
        if stride > 2 * MAX_WIDTH || slice > 2 * MAX_WIDTH || stride % 2 != 0 || slice % 2 != 0 {
            return Err(errno::EINVAL);
        }
        self.layout = Layout {
            width: w as usize,
            height: h as usize,
            stride: stride as usize,
            slice: slice as usize,
            planar,
        };
        self.duration = (1e7 / fps) as i64;
        let size = ((w as u64) << 32) | h as u64;
        let rate = (((fps * 1000.0).round() as u64) << 32) | 1000;
        // MediaCodecInfo's AVCProfileBaseline, Main, High and the
        // constrained ones; Baseline when none is asked for, as Android's.
        let profile = match f.int(mf::PROFILE) {
            Some(0x02) => eAVEncH264VProfile_Main,
            Some(0x08 | 0x80000) => eAVEncH264VProfile_High,
            _ => eAVEncH264VProfile_Base,
        };
        let full = f.int(mf::COLOR_RANGE) == Some(mf::COLOR_RANGE_FULL);
        // Pictures of a Surface are RGB: the colours a decoder assumes of
        // this size when the stream does not say.
        let standard = f.int(mf::COLOR_STANDARD).or_else(|| {
            (color == COLOR_SURFACE).then_some(if h >= 720 {
                mf::COLOR_STANDARD_BT709
            } else {
                mf::COLOR_STANDARD_BT601_NTSC
            })
        });
        self.standard = standard;
        let common = |t: &IMFMediaType| -> windows::core::Result<()> {
            // SAFETY: attribute writes on a type made here.
            unsafe {
                t.SetUINT64(&MF_MT_FRAME_SIZE, size)?;
                t.SetUINT64(&MF_MT_FRAME_RATE, rate)?;
                t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1 << 32) | 1)?;
                t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
                if let Some(s) = standard {
                    let m = if s == mf::COLOR_STANDARD_BT709 {
                        MFVideoTransferMatrix_BT709
                    } else {
                        MFVideoTransferMatrix_BT601
                    };
                    t.SetUINT32(&MF_MT_YUV_MATRIX, m.0 as u32)?;
                }
                let r = if full {
                    MFNominalRange_0_255
                } else {
                    MFNominalRange_16_235
                };
                t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, r.0 as u32)
            }
        };
        // 0: constant bit rate, 1: peak constrained, 2: unconstrained;
        // BITRATE_MODE_CQ (0) and _VBR (1) are the unconstrained one.
        let mode = if f.int(mf::BITRATE_MODE) == Some(2) {
            0
        } else {
            2
        };
        self.property(&CODECAPI_AVEncCommonRateControlMode, mode);
        self.property(&CODECAPI_AVEncCommonMeanBitRate, bit_rate as u32);
        let frames = if gop < 0.0 {
            u32::MAX // only the first
        } else {
            (gop * fps).round().clamp(1.0, 1e6) as u32
        };
        self.property(&CODECAPI_AVEncMPVGOPSize, frames);
        // Frames come out in the order they went in.
        self.property(&CODECAPI_AVEncMPVDefaultBPictureCount, 0);
        // SAFETY: plain transform calls with types made here.
        unsafe {
            let out = new_type(&MFMediaType_Video, &self.kind.subtype).map_err(mft_err)?;
            common(&out).map_err(mft_err)?;
            out.SetUINT32(&MF_MT_AVG_BITRATE, bit_rate as u32)
                .map_err(mft_err)?;
            out.SetUINT32(&MF_MT_MPEG2_PROFILE, profile.0 as u32)
                .map_err(mft_err)?;
            self.mft.SetOutputType(0, &out, 0).map_err(refused)?;
            let inp = new_type(&MFMediaType_Video, &MFVideoFormat_NV12).map_err(mft_err)?;
            common(&inp).map_err(mft_err)?;
            self.mft.SetInputType(0, &inp, 0).map_err(refused)?;
        }
        let mut o = Format::new();
        o.set_str(mf::MIME, self.kind.mime);
        for (k, v) in [
            (mf::WIDTH, w),
            (mf::HEIGHT, h),
            (mf::BIT_RATE, bit_rate),
            (mf::FRAME_RATE, fps.round() as i32),
            (mf::MAX_INPUT_SIZE, w * h * 3 / 2),
        ] {
            o.set_int(k, v);
        }
        if let Some(s) = standard {
            o.set_int(mf::COLOR_STANDARD, s);
        }
        for k in [mf::COLOR_RANGE, mf::COLOR_TRANSFER, mf::PROFILE, mf::LEVEL] {
            if let Some(v) = f.int(k) {
                o.set_int(k, v);
            }
        }
        Ok(o)
    }

    fn configure_audio(&mut self, f: &Format) -> Result<Format, i32> {
        let rate = f.int(mf::SAMPLE_RATE).ok_or(errno::EINVAL)?;
        let ch = f.int(mf::CHANNEL_COUNT).ok_or(errno::EINVAL)?;
        let asked = f.int(mf::BIT_RATE).filter(|v| *v > 0);
        let asked = asked.ok_or(errno::EINVAL)?;
        if !matches!(rate, 44_100 | 48_000)
            || !matches!(ch, 1 | 2)
            // AAC-LC, or not said.
            || !matches!(f.int(mf::AAC_PROFILE), None | Some(0 | 2))
            || !matches!(f.int(mf::PCM_ENCODING), None | Some(mf::ENCODING_PCM_16))
        {
            return Err(errno::EOPNOTSUPP);
        }
        let (rate, ch) = (rate as u32, ch as u32);
        let bit_rate = nearest_bit_rate(asked as u32);
        let common = |t: &IMFMediaType| -> windows::core::Result<()> {
            // SAFETY: attribute writes on a type made here.
            unsafe {
                t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
                t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate)?;
                t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, ch)
            }
        };
        // SAFETY: plain transform calls with types made here.
        unsafe {
            let inp = new_type(&MFMediaType_Audio, &MFAudioFormat_PCM).map_err(mft_err)?;
            common(&inp).map_err(mft_err)?;
            inp.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 2 * ch)
                .map_err(mft_err)?;
            inp.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 2 * ch * rate)
                .map_err(mft_err)?;
            self.mft.SetInputType(0, &inp, 0).map_err(refused)?;
            let out = new_type(&MFMediaType_Audio, &self.kind.subtype).map_err(mft_err)?;
            common(&out).map_err(mft_err)?;
            out.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bit_rate / 8)
                .map_err(mft_err)?;
            out.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0).map_err(mft_err)?;
            self.mft.SetOutputType(0, &out, 0).map_err(refused)?;
        }
        self.block = 2 * ch as usize;
        self.rate = i64::from(rate);
        let config = asc(rate, ch).ok_or(errno::EOPNOTSUPP)?;
        self.config = Some(vec![config.clone()]);
        let mut o = Format::new();
        o.set_str(mf::MIME, self.kind.mime);
        o.set_int(mf::SAMPLE_RATE, rate as i32);
        o.set_int(mf::CHANNEL_COUNT, ch as i32);
        o.set_int(mf::BIT_RATE, bit_rate as i32);
        o.set_int(mf::AAC_PROFILE, 2);
        o.set_bytes("csd-0", config);
        Ok(o)
    }

    /// The parameter sets Windows says the stream has.
    fn sequence_header(&self) -> Vec<Vec<u8>> {
        // SAFETY: a plain transform call.
        let t = unsafe { self.mft.GetOutputCurrentType(0) };
        t.ok()
            .and_then(|t| t.cast::<IMFAttributes>().ok())
            .and_then(|a| mtype::blob(&a, &MF_MT_MPEG_SEQUENCE_HEADER))
            .map(|b| mtype::parameter_sets(&b, false))
            .unwrap_or_default()
    }

    /// Gives one encoded frame, the codec specific data before the first.
    fn give(&mut self, data: &[u8], time_us: i64, key: bool, out: &mut Sink) -> Result<(), i32> {
        if !self.kind.video {
            if let Some(c) = self.config.take() {
                out.frame(c.concat(), time_us, FLAG_CODEC_CONFIG);
            }
            out.frame(data.to_vec(), time_us, FLAG_KEY_FRAME);
            return Ok(());
        }
        let (frame, mut sets) = split_unit(data);
        if self.config.is_some() {
            if sets.is_empty() {
                sets = self.sequence_header();
            }
            let of = |kind: u8| -> Vec<u8> {
                sets.iter()
                    .filter(|s| s.first().is_some_and(|b| b & 0x1f == kind))
                    .flat_map(|s| [&[0, 0, 0, 1], &s[..]].concat())
                    .collect()
            };
            let (sps, pps) = (of(7), of(8));
            if sps.is_empty() || pps.is_empty() {
                crate::log(true, format_args!("encoder: a stream without SPS or PPS"));
                return Err(errno::EIO);
            }
            self.config = None;
            let mut f = out.format().clone();
            f.set_bytes("csd-0", sps.clone());
            f.set_bytes("csd-1", pps.clone());
            out.format_changed(f);
            out.frame([sps, pps].concat(), time_us, FLAG_CODEC_CONFIG);
        }
        if !frame.is_empty() {
            out.frame(frame, time_us, if key { FLAG_KEY_FRAME } else { 0 });
        }
        Ok(())
    }

    /// Takes every output the encoder has.
    fn pull(&mut self, out: &mut Sink) -> Result<(), i32> {
        loop {
            // SAFETY: ProcessOutput with one output buffer; a sample is
            // given when the transform does not provide its own, and the
            // sample's buffer is read between Lock and Unlock only.
            let got = unsafe {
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
                    Ok(()) => {}
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                    Err(e) => return Err(mft_err(e)),
                }
                let Some(s) = sample else { continue };
                let time = s.GetSampleTime().unwrap_or(0);
                let key = s.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
                let b = s.ConvertToContiguousBuffer().map_err(mft_err)?;
                let mut p = std::ptr::null_mut();
                let mut len = 0u32;
                b.Lock(&mut p, None, Some(&mut len)).map_err(mft_err)?;
                let data = if p.is_null() || len == 0 {
                    Vec::new()
                } else {
                    std::slice::from_raw_parts(p, len as usize).to_vec()
                };
                let _ = b.Unlock();
                (data, time.div_euclid(10), key)
            };
            if !got.0.is_empty() {
                self.give(&got.0, got.1, got.2, out)?;
            }
        }
    }
}

fn refused(e: windows::core::Error) -> i32 {
    crate::log(false, format_args!("encoder: the format is refused: {e}"));
    errno::EOPNOTSUPP
}

/// The encoder's rate nearest to the one asked for.
fn nearest_bit_rate(asked: u32) -> u32 {
    AAC_BIT_RATES
        .into_iter()
        .min_by_key(|r| r.abs_diff(asked))
        .unwrap_or(AAC_BIT_RATES[1])
}

impl Coder for MftEncoder {
    fn configure(&mut self, f: &Format) -> Result<Format, i32> {
        let o = if self.kind.video {
            self.configure_video(f)
        } else {
            self.configure_audio(f)
        }?;
        self.configured = true;
        Ok(o)
    }

    fn input_format(&self, asked: &Format) -> Format {
        let mut f = asked.clone();
        if self.kind.video {
            f.set_int(mf::STRIDE, self.layout.stride as i32);
            f.set_int(mf::SLICE_HEIGHT, self.layout.slice as i32);
            if let Some(s) = self.standard {
                f.set_int(mf::COLOR_STANDARD, s);
            }
            if f.int(mf::COLOR_FORMAT) == Some(COLOR_FLEXIBLE) {
                f.set_int(mf::COLOR_FORMAT, mf::COLOR_FORMAT_NV12);
            }
        }
        f
    }

    fn input(&mut self, data: &[u8], time_us: i64, _flags: i32, out: &mut Sink) -> Result<(), i32> {
        if !self.configured {
            return Err(errno::EINVAL);
        }
        if data.is_empty() {
            return Ok(());
        }
        let picture;
        let (data, duration) = if self.kind.video {
            picture = self.layout.nv12(data).ok_or(errno::EINVAL)?;
            (&picture[..], self.duration)
        } else {
            // Whole PCM frames only.
            let n = data.len() / self.block;
            let d = n as i64 * 10_000_000 / self.rate;
            (&data[..n * self.block], d)
        };
        if data.is_empty() {
            return Ok(());
        }
        if !self.streaming {
            // SAFETY: plain transform messages.
            unsafe {
                for m in [
                    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
                    MFT_MESSAGE_NOTIFY_START_OF_STREAM,
                ] {
                    let _ = self.mft.ProcessMessage(m, 0);
                }
            }
            self.streaming = true;
        }
        let s = mft_sample(data, time_us, false).map_err(mft_err)?;
        // SAFETY: a plain call on a sample made here.
        unsafe { s.SetSampleDuration(duration) }.map_err(mft_err)?;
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
        if !self.streaming {
            return Ok(());
        }
        // SAFETY: a plain transform message.
        unsafe { self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0) }.map_err(mft_err)?;
        self.pull(out)
    }

    fn flush(&mut self) {
        if self.streaming {
            // SAFETY: a plain transform message.
            let _ = unsafe { self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0) };
        }
    }

    fn parameters(&mut self, p: &Format) {
        if !self.kind.video {
            return;
        }
        if p.get(mf::REQUEST_SYNC).is_some() {
            self.property(&CODECAPI_AVEncVideoForceKeyFrame, 1);
        }
        if let Some(b) = p.int(mf::VIDEO_BITRATE).filter(|b| *b > 0) {
            self.property(&CODECAPI_AVEncCommonMeanBitRate, b as u32);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts_become_packed_nv12() {
        // 4x4 in rows of 6 with 6 rows.
        let mut l = Layout {
            width: 4,
            height: 4,
            stride: 6,
            slice: 6,
            planar: false,
        };
        let mut src = vec![0xeeu8; 6 * 6 + 6 + 4];
        for y in 0..4 {
            for x in 0..4 {
                src[y * 6 + x] = (y * 4 + x) as u8;
            }
        }
        src[36..40].copy_from_slice(&[100, 200, 101, 201]);
        src[42..46].copy_from_slice(&[102, 202, 103, 203]);
        let want: Vec<u8> = (0..16)
            .chain([100, 200, 101, 201, 102, 202, 103, 203])
            .collect();
        assert_eq!(l.nv12(&src), Some(want.clone()));
        assert_eq!(l.nv12(&src[..45]), None);
        // The same picture as I420: U plane, then V plane, rows of 3.
        l.planar = true;
        let mut p = src[..36].to_vec();
        p.extend([100, 101, 0xee, 102, 103, 0xee, 0xee, 0xee, 0xee]);
        p.extend([200, 201, 0xee, 202, 203]);
        assert_eq!(l.nv12(&p), Some(want));
        assert_eq!(l.nv12(&p[..p.len() - 1]), None);
    }

    #[test]
    fn parameter_sets_leave_the_frames() {
        let unit = [
            0, 0, 0, 1, 9, 0x10, 0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 2, 0, 0, 1, 0x65, 3, 4,
        ];
        let (frame, sets) = split_unit(&unit);
        assert_eq!(frame, [0, 0, 0, 1, 0x65, 3, 4]);
        assert_eq!(sets, [vec![0x67, 1], vec![0x68, 2]]);
    }

    #[test]
    fn aac_values() {
        assert_eq!(asc(48_000, 2), Some(vec![0x11, 0x90]));
        assert_eq!(asc(44_100, 1), Some(vec![0x12, 0x08]));
        assert_eq!(nearest_bit_rate(64_000), 96_000);
        assert_eq!(nearest_bit_rate(128_000), 128_000);
        assert_eq!(nearest_bit_rate(1_000_000), 192_000);
    }
}
