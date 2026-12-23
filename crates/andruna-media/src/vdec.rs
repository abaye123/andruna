//! VP8, VP9 and AV1 decoded in the process (ADR 0257), so that they work on
//! every PC: Windows has them only as extensions from its store.
//!
//! VP8 and VP9 are Rust decoders; AV1 is dav1d ported to Rust. Every picture leaves
//! as 8-bit NV12, the layout of the Media Foundation decoders: 10 and 12-bit
//! pictures are reduced to 8 bits, 4:2:2 and 4:4:4 chroma to 4:2:0, and one
//! without chroma gets a neutral plane.
//!
//! The streams come from apps and the network: a frame larger than
//! [`MAX_SIDE`] is refused before its memory is taken, and a decoder that
//! panics on a stream counts as one that failed.

use std::panic::{AssertUnwindSafe, catch_unwind};

use crate::errno;

/// The largest width and height, and the largest picture (8192x4352).
pub const MAX_SIDE: u32 = 8192;
pub const MAX_PIXELS: u32 = 8192 * 4352;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standard {
    Bt601,
    Bt709,
    Bt2020,
}

/// What a stream says about its colours; `None` where it does not.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Colors {
    pub standard: Option<Standard>,
    pub full_range: Option<bool>,
}

/// One picture: `stride` (even) bytes a row, `slice` (even) rows of luma,
/// then the chroma rows.
pub struct Pic {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub slice: u32,
    pub nv12: Vec<u8>,
    pub time_us: i64,
    pub colors: Colors,
}

/// A plane's samples and the samples (`B16Bytes`: bytes) from one row to the
/// next: 8 bits, or 16 of which the last number counts.
#[derive(Clone, Copy)]
enum Plane<'a> {
    B8(&'a [u8], usize),
    B16(&'a [u16], usize, u32),
    /// In the PC's byte order.
    B16Bytes(&'a [u8], usize, u32),
}

impl Plane<'_> {
    /// Copies samples 0, `step`, 2 * `step`... of a row to every
    /// `out_step`th byte of `out`. `None`: the plane is too small.
    fn row(&self, row: usize, step: usize, out: &mut [u8], out_step: usize) -> Option<()> {
        let n = out.len().div_ceil(out_step);
        let last = n.checked_sub(1)? * step;
        match *self {
            Plane::B8(p, stride) => {
                let r = p.get(row * stride..)?.get(..=last)?;
                if step == 1 && out_step == 1 {
                    out.copy_from_slice(r);
                } else {
                    for (o, s) in out.iter_mut().step_by(out_step).zip(r.iter().step_by(step)) {
                        *o = *s;
                    }
                }
            }
            Plane::B16(p, stride, bits) => {
                let r = p.get(row * stride..)?.get(..=last)?;
                let shift = bits.saturating_sub(8);
                for (o, s) in out.iter_mut().step_by(out_step).zip(r.iter().step_by(step)) {
                    *o = (s >> shift).min(255) as u8;
                }
            }
            Plane::B16Bytes(p, stride, bits) => {
                let r = p.get(row * stride..)?.get(..2 * last + 2)?;
                let shift = bits.saturating_sub(8);
                for (o, s) in out
                    .iter_mut()
                    .step_by(out_step)
                    .zip(r.chunks_exact(2).step_by(step))
                {
                    *o = (u16::from_ne_bytes([s[0], s[1]]) >> shift).min(255) as u8;
                }
            }
        }
        Some(())
    }
}

/// Makes the NV12 picture; `sub` is the chroma's subsampling (x, y).
fn nv12(
    (width, height): (u32, u32),
    y: Plane,
    chroma: Option<(Plane, Plane)>,
    sub: (bool, bool),
    time_us: i64,
    colors: Colors,
) -> Result<Pic, i32> {
    if width == 0
        || height == 0
        || width > MAX_SIDE
        || height > MAX_SIDE
        || width * height > MAX_PIXELS
    {
        return Err(errno::EINVAL);
    }
    let (w, h) = (width as usize, height as usize);
    let (stride, slice) = (w.next_multiple_of(2), h.next_multiple_of(2));
    let mut out = vec![128u8; stride * slice * 3 / 2];
    let (luma, uv) = out.split_at_mut(stride * slice);
    for (r, o) in luma.chunks_exact_mut(stride).take(h).enumerate() {
        y.row(r, 1, &mut o[..w], 1).ok_or(errno::EIO)?;
    }
    if let Some((u, v)) = chroma {
        let step = if sub.0 { 1 } else { 2 };
        for (r, o) in uv.chunks_exact_mut(stride).enumerate() {
            let r = if sub.1 { r } else { r * 2 };
            u.row(r, step, &mut o[..stride - 1], 2).ok_or(errno::EIO)?;
            v.row(r, step, &mut o[1..], 2).ok_or(errno::EIO)?;
        }
    }
    Ok(Pic {
        width,
        height,
        stride: stride as u32,
        slice: slice as u32,
        nv12: out,
        time_us,
        colors,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Video {
    Vp8,
    Vp9,
    Av1,
}

/// One decoder. After an error it must be flushed.
pub struct VideoDecoder(Inner);

enum Inner {
    Vp8(Box<vp8_decoder::Decoder>),
    Vp9(Box<vp9dec::Decoder>, Colors),
    Av1(av1::Decoder),
}

fn vp9() -> Box<vp9dec::Decoder> {
    Box::new(vp9dec::Decoder::with_limits(vp9dec::DecoderLimits {
        max_luma_samples: u64::from(MAX_PIXELS),
        max_width: MAX_SIDE,
        max_height: MAX_SIDE,
    }))
}

/// Runs a decoder's code; a panic is its failure.
fn guarded<R>(f: impl FnOnce() -> Result<R, i32>) -> Result<R, i32> {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(Err(errno::EIO))
}

impl VideoDecoder {
    /// `low_latency`: every picture leaves with its own input.
    pub fn new(v: Video, low_latency: bool) -> Result<VideoDecoder, i32> {
        guarded(|| {
            Ok(VideoDecoder(match v {
                Video::Vp8 => Inner::Vp8(Box::new(vp8_decoder::Decoder::new())),
                Video::Vp9 => Inner::Vp9(vp9(), Colors::default()),
                Video::Av1 => Inner::Av1(av1::Decoder::new(low_latency)?),
            }))
        })
    }

    /// Decodes one frame's data; the pictures that are ready go to `out`.
    pub fn decode(&mut self, data: &[u8], time_us: i64, out: &mut Vec<Pic>) -> Result<(), i32> {
        guarded(|| match &mut self.0 {
            Inner::Vp8(d) => {
                // RFC 6386, 9.1: a key frame carries its size, 14 bits each.
                if let [t, _, _, 0x9d, 0x01, 0x2a, w0, w1, h0, h1, ..] = *data
                    && t & 1 == 0
                {
                    let w = u32::from(u16::from_le_bytes([w0, w1]) & 0x3fff);
                    let h = u32::from(u16::from_le_bytes([h0, h1]) & 0x3fff);
                    if w > MAX_SIDE || h > MAX_SIDE || w * h > MAX_PIXELS {
                        return Err(errno::EINVAL);
                    }
                }
                match d.decode(data) {
                    Ok(Some(p)) => out.push(nv12(
                        (p.width, p.height),
                        Plane::B8(p.y, p.y_stride),
                        Some((Plane::B8(p.u, p.uv_stride), Plane::B8(p.v, p.uv_stride))),
                        (true, true),
                        time_us,
                        Colors {
                            standard: Some(Standard::Bt601),
                            full_range: Some(false),
                        },
                    )?),
                    Ok(None) => {}
                    // Nothing to show before the first key frame.
                    Err(vp8_decoder::DecodeError::NeedKeyframe) => {}
                    Err(_) => return Err(errno::EIO),
                }
                Ok(())
            }
            Inner::Vp9(d, colors) => {
                if let Some(c) = vp9_colors(data) {
                    *colors = c;
                }
                let frames = d.decode_frame(data).map_err(|e| {
                    crate::log(false, format_args!("codec: vp9: {e}"));
                    errno::EIO
                })?;
                for f in frames.into_iter().filter_map(|f| f.frame) {
                    let sub = (f.subsampling_x != 0, f.subsampling_y != 0);
                    let cw = if sub.0 { f.width.div_ceil(2) } else { f.width } as usize;
                    let bits = u32::from(f.bit_depth);
                    out.push(nv12(
                        (f.width, f.height),
                        vp9_plane(&f.y, f.width as usize, bits),
                        Some((vp9_plane(&f.u, cw, bits), vp9_plane(&f.v, cw, bits))),
                        sub,
                        time_us,
                        *colors,
                    )?);
                }
                Ok(())
            }
            Inner::Av1(d) => d.decode(data, time_us, out),
        })
    }

    /// The pictures still inside, at the end of the stream.
    pub fn drain(&mut self, out: &mut Vec<Pic>) -> Result<(), i32> {
        guarded(|| match &mut self.0 {
            Inner::Av1(d) => d.pictures(out, true),
            _ => Ok(()),
        })
    }

    /// Forgets the stream; the next frame is a key frame.
    pub fn flush(&mut self) {
        let _ = guarded(|| {
            match &mut self.0 {
                Inner::Vp8(d) => **d = vp8_decoder::Decoder::new(),
                Inner::Vp9(d, _) => *d = vp9(),
                Inner::Av1(d) => return d.flush(),
            }
            Ok(())
        });
    }
}

/// Whether a stream can be started at this frame; `None` for other types.
pub fn key_frame(mime: &str, data: &[u8]) -> Option<bool> {
    let first = *data.first()?;
    match mime {
        "video/x-vnd.on2.vp8" => Some(first & 1 == 0),
        "video/x-vnd.on2.vp9" => {
            // Marker, profile (3 has a reserved bit), then
            // show_existing_frame and frame_type, both 0.
            let at = if first & 0x30 == 0x30 { 5 } else { 4 };
            Some(first << at & 0xc0 == 0)
        }
        "video/av01" => {
            // A sequence header, after a temporal delimiter if there is one.
            let obu = if data.starts_with(&[0x12, 0]) {
                data.get(2)
            } else {
                Some(&first)
            };
            Some(obu.is_some_and(|b| b >> 3 & 15 == 1))
        }
        _ => None,
    }
}

fn vp9_plane(p: &vp9dec::PlaneData, stride: usize, bits: u32) -> Plane<'_> {
    match p {
        vp9dec::PlaneData::U8(v) => Plane::B8(v, stride),
        vp9dec::PlaneData::U16(v) => Plane::B16(v, stride, bits),
    }
}

/// The colours a VP9 key frame's uncompressed header names (VP9 bitstream
/// specification, 6.2 and 7.2.2); `None` for other frames.
fn vp9_colors(data: &[u8]) -> Option<Colors> {
    let mut at = 0usize;
    let mut bits = |n: usize| {
        let mut v = 0u32;
        for _ in 0..n {
            let b = data.get(at / 8)?;
            v = v << 1 | u32::from(b >> (7 - at % 8) & 1);
            at += 1;
        }
        Some(v)
    };
    if bits(2)? != 2 {
        return None;
    }
    let profile = bits(1)? | bits(1)? << 1;
    if profile == 3 {
        bits(1)?;
    }
    // show_existing_frame, frame_type (0: key), show_frame, error_resilient.
    if bits(1)? != 0 || bits(1)? != 0 {
        return None;
    }
    bits(2)?;
    if bits(24)? != 0x49_83_42 {
        return None;
    }
    if profile >= 2 {
        bits(1)?;
    }
    let space = bits(3)?;
    Some(Colors {
        standard: match space {
            1 | 3 => Some(Standard::Bt601),
            2 => Some(Standard::Bt709),
            5 => Some(Standard::Bt2020),
            _ => None,
        },
        full_range: if space == 7 {
            Some(true)
        } else {
            Some(bits(1)? != 0)
        },
    })
}

/// rav1d, dav1d ported to Rust.
mod av1 {
    use rav1d::Rav1dError;
    use rav1d::rust_api::{self as d, PixelLayout, PlanarImageComponent as Part};

    use super::{Colors, MAX_PIXELS, Pic, Plane, Standard, nv12};
    use crate::errno;

    pub struct Decoder {
        dec: d::Decoder,
        low_latency: bool,
    }

    fn open(low_latency: bool) -> Result<d::Decoder, i32> {
        let mut s = d::Settings::new();
        // No threads of its own: there a panic on a damaged stream ends the
        // process, on this thread it is caught.
        s.set_n_threads(1);
        s.set_max_frame_delay(u32::from(low_latency));
        s.set_all_layers(false);
        s.set_frame_size_limit(MAX_PIXELS);
        d::Decoder::with_settings(&s).map_err(|_| errno::ENOMEM)
    }

    fn failed(e: Rav1dError) -> i32 {
        crate::log(false, format_args!("codec: av1: {e:?}"));
        errno::EIO
    }

    impl Decoder {
        pub fn new(low_latency: bool) -> Result<Decoder, i32> {
            Ok(Decoder {
                dec: open(low_latency)?,
                low_latency,
            })
        }

        pub fn decode(&mut self, data: &[u8], time: i64, out: &mut Vec<Pic>) -> Result<(), i32> {
            if data.is_empty() {
                return Ok(());
            }
            let mut sent = self.dec.send_data(data.into(), None, Some(time), None);
            loop {
                let more = match sent {
                    Ok(()) => false,
                    Err(Rav1dError::TryAgain) => true,
                    Err(e) => return Err(failed(e)),
                };
                let had = out.len();
                self.pictures(out, false)?;
                if !more {
                    return Ok(());
                }
                sent = self.dec.send_pending_data();
                // Neither taken nor anything to take: no progress.
                if out.len() == had && matches!(sent, Err(Rav1dError::TryAgain)) {
                    return Err(errno::EIO);
                }
            }
        }

        /// Takes the pictures that are ready; all of them with `drain`.
        pub fn pictures(&mut self, out: &mut Vec<Pic>, drain: bool) -> Result<(), i32> {
            // The first call without new data starts draining and may have
            // nothing yet.
            let mut empty = if drain { 2 } else { 1 };
            loop {
                match self.dec.get_picture() {
                    Ok(p) => out.push(convert(&p)?),
                    Err(Rav1dError::TryAgain) => {
                        empty -= 1;
                        if empty == 0 {
                            return Ok(());
                        }
                    }
                    Err(e) => return Err(failed(e)),
                }
            }
        }

        /// A new decoder: rav1d's own flush keeps data it has not taken.
        pub fn flush(&mut self) -> Result<(), i32> {
            self.dec = open(self.low_latency)?;
            Ok(())
        }
    }

    fn convert(p: &d::Picture) -> Result<Pic, i32> {
        let sub = match p.pixel_layout() {
            PixelLayout::I400 | PixelLayout::I420 => (true, true),
            PixelLayout::I422 => (true, false),
            PixelLayout::I444 => (false, false),
        };
        let bits = p.bits_per_component().ok_or(errno::EIO)?.0;
        let plane = |c: Part| {
            let (bytes, stride) = (p.plane(c), p.stride(c) as usize);
            if bits > 8 {
                Plane::B16Bytes(bytes, stride, u32::from(bits))
            } else {
                Plane::B8(bytes, stride)
            }
        };
        let chroma =
            (p.pixel_layout() != PixelLayout::I400).then(|| (plane(Part::U), plane(Part::V)));
        use d::pixel::{MatrixCoefficients as M, YUVRange};
        let colors = Colors {
            standard: match p.matrix_coefficients() {
                M::BT709 => Some(Standard::Bt709),
                M::BT470BG | M::ST170M => Some(Standard::Bt601),
                M::BT2020NonConstantLuminance | M::BT2020ConstantLuminance => {
                    Some(Standard::Bt2020)
                }
                _ => None,
            },
            full_range: Some(p.color_range() == YUVRange::Full),
        };
        nv12(
            (p.width(), p.height()),
            plane(Part::Y),
            chroma,
            sub,
            p.timestamp().unwrap_or(0),
            colors,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_of_every_layout_become_nv12() {
        // 3x3, 4:2:0: the odd column and row have chroma of their own.
        let y: Vec<u8> = (0..9).collect();
        let (u, v) = ([10, 11, 12, 13], [20, 21, 22, 23]);
        let p = nv12(
            (3, 3),
            Plane::B8(&y, 3),
            Some((Plane::B8(&u, 2), Plane::B8(&v, 2))),
            (true, true),
            7,
            Colors::default(),
        )
        .unwrap();
        assert_eq!((p.stride, p.slice, p.time_us), (4, 4, 7));
        assert_eq!(p.nv12[..12], [0, 1, 2, 128, 3, 4, 5, 128, 6, 7, 8, 128]);
        assert_eq!(p.nv12[16..], [10, 20, 11, 21, 12, 22, 13, 23]);
        // 4:4:4 in 10 bits.
        let y = [0u16, 1023, 512, 4];
        let c = [400u16, 0, 0, 0];
        let p = nv12(
            (2, 2),
            Plane::B16(&y, 2, 10),
            Some((Plane::B16(&c, 2, 10), Plane::B16(&c, 2, 10))),
            (false, false),
            0,
            Colors::default(),
        )
        .unwrap();
        assert_eq!(p.nv12, [0, 255, 128, 1, 100, 100]);
        // Without chroma: gray.
        let p = nv12(
            (1, 1),
            Plane::B8(&[9], 1),
            None,
            (true, true),
            0,
            Colors::default(),
        );
        assert_eq!(p.unwrap().nv12[4..], [128, 128]);
    }

    #[test]
    fn a_plane_that_is_too_small_and_a_size_too_large_are_errors() {
        let c = Colors::default();
        for (size, plane) in [
            ((4, 2), 7),
            ((0, 2), 8),
            ((8193, 1), 9000),
            ((8192, 8192), 9),
        ] {
            let d = vec![0; plane];
            assert!(nv12(size, Plane::B8(&d, 4), None, (true, true), 0, c).is_err());
        }
    }

    #[test]
    fn key_frames_are_known_by_their_headers() {
        let k = |m: &str, d: &[u8]| key_frame(m, d);
        let (vp8, vp9, av1) = ("video/x-vnd.on2.vp8", "video/x-vnd.on2.vp9", "video/av01");
        assert_eq!(
            (k(vp8, &[0xb0]), k(vp8, &[0x51])),
            (Some(true), Some(false))
        );
        assert_eq!(
            (k(vp9, &[0x82]), k(vp9, &[0x86])),
            (Some(true), Some(false))
        );
        // An existing frame shown again; profile 3.
        assert_eq!(
            (k(vp9, &[0x88]), k(vp9, &[0xb1])),
            (Some(false), Some(true))
        );
        assert_eq!(
            (k(av1, &[0x0a]), k(av1, &[0x32])),
            (Some(true), Some(false))
        );
        assert_eq!(k(av1, &[0x12, 0, 0x0a]), Some(true));
        assert_eq!((k(av1, &[0x12, 0]), k(av1, &[])), (Some(false), None));
        assert_eq!(k("video/avc", &[0]), None);
    }

    #[test]
    fn vp9_key_frames_name_their_colours() {
        // Marker 2, profile 0, key frame, shown; sync code; BT.709, limited.
        let k = [0x82, 0x49, 0x83, 0x42, 0b0100_0000];
        assert_eq!(
            vp9_colors(&k),
            Some(Colors {
                standard: Some(Standard::Bt709),
                full_range: Some(false)
            })
        );
        assert_eq!(vp9_colors(&k[..4]), None);
        assert_eq!(vp9_colors(&[0x86, 0, 0]), None);
        assert_eq!(vp9_colors(&[]), None);
    }
}
