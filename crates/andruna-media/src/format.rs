//! Sample formats: Android's PCM encodings to and from the engine's
//! 32-bit float, with channel mapping and gain.
//!
//! Channel order is the same on both sides: Android's canonical channel
//! masks and Windows' speaker positions both list front left, front
//! right, front center, low frequency, back left, back right, then the
//! rest.

/// An Android PCM encoding (the values of the host interface,
/// `aosp/guest/media/andruna_audio.h`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Encoding {
    /// Signed 16-bit (`ENCODING_PCM_16BIT`).
    Pcm16 = 1,
    /// 32-bit float (`ENCODING_PCM_FLOAT`).
    Float = 2,
    /// Unsigned 8-bit (`ENCODING_PCM_8BIT`).
    Pcm8 = 3,
    /// Signed 24-bit, packed in 3 bytes (`ENCODING_PCM_24BIT_PACKED`).
    Pcm24 = 4,
    /// Signed 32-bit (`ENCODING_PCM_32BIT`).
    Pcm32 = 5,
}

impl Encoding {
    pub fn from_u32(v: u32) -> Option<Encoding> {
        Some(match v {
            1 => Encoding::Pcm16,
            2 => Encoding::Float,
            3 => Encoding::Pcm8,
            4 => Encoding::Pcm24,
            5 => Encoding::Pcm32,
            _ => return None,
        })
    }

    /// Bytes per sample.
    pub fn bytes(self) -> usize {
        match self {
            Encoding::Pcm8 => 1,
            Encoding::Pcm16 => 2,
            Encoding::Pcm24 => 3,
            Encoding::Float | Encoding::Pcm32 => 4,
        }
    }

    /// Fills `b` with silence.
    pub fn silence(self, b: &mut [u8]) {
        b.fill(if self == Encoding::Pcm8 { 0x80 } else { 0 });
    }

    /// Sample `i` of `b`, full scale at 1.
    pub(crate) fn get(self, b: &[u8], i: usize) -> f32 {
        match self {
            Encoding::Pcm16 => {
                f32::from(i16::from_le_bytes([b[2 * i], b[2 * i + 1]])) * (1.0 / 32768.0)
            }
            Encoding::Float => {
                let v = f32::from_le_bytes([b[4 * i], b[4 * i + 1], b[4 * i + 2], b[4 * i + 3]]);
                if v.is_finite() { v } else { 0.0 }
            }
            Encoding::Pcm8 => (f32::from(b[i]) - 128.0) * (1.0 / 128.0),
            Encoding::Pcm24 => {
                let v = i32::from_le_bytes([0, b[3 * i], b[3 * i + 1], b[3 * i + 2]]) >> 8;
                v as f32 * (1.0 / 8_388_608.0)
            }
            Encoding::Pcm32 => {
                let v = i32::from_le_bytes([b[4 * i], b[4 * i + 1], b[4 * i + 2], b[4 * i + 3]]);
                (f64::from(v) * (1.0 / 2_147_483_648.0)) as f32
            }
        }
    }

    fn put(self, b: &mut [u8], i: usize, v: f32) {
        let v = v.clamp(-1.0, 1.0);
        match self {
            Encoding::Pcm16 => {
                let s = (v * 32767.0).round() as i16;
                b[2 * i..2 * i + 2].copy_from_slice(&s.to_le_bytes());
            }
            Encoding::Float => b[4 * i..4 * i + 4].copy_from_slice(&v.to_le_bytes()),
            Encoding::Pcm8 => b[i] = ((v * 127.0).round() + 128.0) as u8,
            Encoding::Pcm24 => {
                let s = (v * 8_388_607.0).round() as i32;
                b[3 * i..3 * i + 3].copy_from_slice(&s.to_le_bytes()[..3]);
            }
            Encoding::Pcm32 => {
                let s = (f64::from(v) * 2_147_483_647.0).round() as i32;
                b[4 * i..4 * i + 4].copy_from_slice(&s.to_le_bytes());
            }
        }
    }
}

/// Converts `frames` frames of `src` (`enc`, `cin` channels) to float
/// frames of `cout` channels in `dst`, with a gain (left, right) going
/// linearly from `gain` at the first frame to `gain_end` after the last
/// (a ramp, so that a volume change does not click).
///
/// Mono goes to both front channels (as Android plays it on a stereo
/// device); more channels than the device has are folded into the front
/// pair; channels the source lacks are silent.
#[allow(clippy::too_many_arguments)]
pub fn render(
    enc: Encoding,
    src: &[u8],
    cin: usize,
    dst: &mut [f32],
    cout: usize,
    frames: usize,
    gain: [f32; 2],
    gain_end: [f32; 2],
) {
    let side = std::f32::consts::FRAC_1_SQRT_2;
    let step = if frames == 0 {
        [0.0, 0.0]
    } else {
        [
            (gain_end[0] - gain[0]) / frames as f32,
            (gain_end[1] - gain[1]) / frames as f32,
        ]
    };
    let mut tmp = [0f32; 8];
    for f in 0..frames {
        let n = cin.min(8);
        for (c, t) in tmp.iter_mut().enumerate().take(n) {
            *t = enc.get(src, f * cin + c);
        }
        let out = &mut dst[f * cout..(f + 1) * cout];
        out.fill(0.0);
        if cin == 1 {
            out[0] = tmp[0];
            if cout >= 2 {
                out[1] = tmp[0];
            }
        } else if cout >= cin {
            out[..cin].copy_from_slice(&tmp[..cin]);
        } else if cout == 1 {
            out[0] = 0.5 * (tmp[0] + tmp[1]);
        } else {
            // Fold into the device's channels: the shared ones as they
            // are, the center and the back/side pairs into the front pair.
            out[..cout].copy_from_slice(&tmp[..cout]);
            for (c, &t) in tmp.iter().enumerate().take(n).skip(cout) {
                match c {
                    2 => {
                        out[0] += side * t;
                        out[1] += side * t;
                    }
                    3 => {} // low frequency effects: dropped in a fold-down
                    c if c % 2 == 0 => out[0] += side * t,
                    _ => out[1] += side * t,
                }
            }
        }
        let gain = [gain[0] + step[0] * f as f32, gain[1] + step[1] * f as f32];
        if cout >= 2 {
            out[0] *= gain[0];
            out[1] *= gain[1];
            let g = gain[0].max(gain[1]);
            for v in &mut out[2..] {
                *v *= g;
            }
        } else {
            out[0] *= gain[0].max(gain[1]);
        }
    }
}

/// Converts `frames` float frames of `cin` channels to `enc` frames of
/// `cout` channels in `dst` (capture). Mono takes the mean of the front
/// pair; a channel the source lacks repeats the last one it has.
pub fn capture(src: &[f32], cin: usize, enc: Encoding, dst: &mut [u8], cout: usize, frames: usize) {
    for f in 0..frames {
        let i = &src[f * cin..(f + 1) * cin];
        for c in 0..cout {
            let v = if cout == 1 && cin >= 2 {
                0.5 * (i[0] + i[1])
            } else {
                i[c.min(cin - 1)]
            };
            enc.put(dst, f * cout + c, v);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcm16_round_trip_and_mono_to_stereo() {
        let s: Vec<u8> = [0i16, 16384, -32768, 32767]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        let mut out = vec![0f32; 8];
        render(
            Encoding::Pcm16,
            &s,
            1,
            &mut out,
            2,
            4,
            [1.0, 0.5],
            [1.0, 0.5],
        );
        assert_eq!(out[2], 0.5);
        assert_eq!(out[3], 0.25);
        assert_eq!(out[4], -1.0);
        let mut back = vec![0u8; 8];
        let mono: Vec<f32> = out.chunks(2).map(|c| c[0]).collect();
        capture(&mono, 1, Encoding::Pcm16, &mut back, 1, 4);
        assert_eq!(&back[2..4], &16384i16.to_le_bytes());
    }

    #[test]
    fn encodings() {
        for e in [
            Encoding::Pcm8,
            Encoding::Pcm16,
            Encoding::Pcm24,
            Encoding::Pcm32,
            Encoding::Float,
        ] {
            let mut b = vec![0u8; e.bytes() * 3];
            capture(&[0.5, -0.25, 0.0], 1, e, &mut b, 1, 3);
            let mut f = vec![0f32; 3];
            render(e, &b, 1, &mut f, 1, 3, [1.0, 1.0], [1.0, 1.0]);
            for (a, w) in f.iter().zip([0.5, -0.25, 0.0]) {
                assert!((a - w).abs() < 0.01, "{e:?}: {a} != {w}");
            }
        }
    }

    #[test]
    fn silence_has_no_sound() {
        for e in [
            Encoding::Pcm8,
            Encoding::Pcm16,
            Encoding::Pcm24,
            Encoding::Pcm32,
            Encoding::Float,
        ] {
            let mut b = vec![0x55u8; e.bytes() * 2];
            e.silence(&mut b);
            let mut f = [1f32; 2];
            render(e, &b, 1, &mut f, 1, 2, [1.0, 1.0], [1.0, 1.0]);
            assert_eq!(f, [0.0, 0.0], "{e:?}");
        }
    }

    #[test]
    fn gain_ramps_across_the_frames() {
        let src: Vec<u8> = [0.5f32; 4].iter().flat_map(|v| v.to_le_bytes()).collect();
        let mut out = [0f32; 4];
        render(
            Encoding::Float,
            &src,
            1,
            &mut out,
            1,
            4,
            [1.0, 1.0],
            [0.0, 0.0],
        );
        assert_eq!(out, [0.5, 0.375, 0.25, 0.125]);
    }

    #[test]
    fn surround_folds_into_stereo() {
        // 5.1: FL FR FC LFE BL BR.
        let src: Vec<u8> = [0.1f32, 0.2, 0.3, 0.9, 0.4, 0.5]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        let mut out = [0f32; 2];
        render(
            Encoding::Float,
            &src,
            6,
            &mut out,
            2,
            1,
            [1.0, 1.0],
            [1.0, 1.0],
        );
        let k = std::f32::consts::FRAC_1_SQRT_2;
        assert!((out[0] - (0.1 + k * 0.3 + k * 0.4)).abs() < 1e-6);
        assert!((out[1] - (0.2 + k * 0.3 + k * 0.5)).abs() < 1e-6);
    }
}
