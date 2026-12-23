//! NV12 to RGBA, for decoded video drawn into a window's CPU buffer
//! (MediaCodec and MediaPlayer output to a Surface). BT.601 or BT.709,
//! limited or full range, in 16.16 fixed point.

/// The layout of an NV12 frame: the luma plane (`stride` bytes a row,
/// `slice_height` rows), then the interleaved chroma plane at half height.
#[derive(Clone, Copy, Debug)]
pub struct Nv12 {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub slice_height: u32,
    pub bt709: bool,
    pub full_range: bool,
}

/// Converts the rectangle (`x`, `y`, `w`, `h`) of the frame into RGBA
/// (bytes R, G, B, A) rows of `dst_stride` pixels. Returns false when the
/// source or destination is too small.
pub fn nv12_to_rgba(
    src: &[u8],
    l: &Nv12,
    rect: (u32, u32, u32, u32),
    dst: &mut [u8],
    dst_stride: u32,
) -> bool {
    let (x0, y0, w, h) = rect;
    let stride = l.stride as usize;
    let luma = stride * l.slice_height as usize;
    let need = luma + stride * l.slice_height.div_ceil(2) as usize;
    if src.len() < need.min(luma + stride * (y0 + h).div_ceil(2) as usize)
        || x0 + w > l.width
        || y0 + h > l.height
        || dst_stride < w
        || dst.len() < (dst_stride as usize * h.saturating_sub(1) as usize + w as usize) * 4
    {
        return false;
    }
    // Coefficients * 65536.
    let (ry, rv, gu, gv, bu) = match (l.bt709, l.full_range) {
        (false, false) => (76309, 104597, 25675, 53279, 132201),
        (true, false) => (76309, 117489, 13975, 34925, 138438),
        (false, true) => (65536, 91881, 22554, 46802, 116130),
        (true, true) => (65536, 103206, 12276, 30679, 121609),
    };
    let yoff = if l.full_range { 0 } else { 16 };
    for row in 0..h as usize {
        let sy = y0 as usize + row;
        let yrow = &src[sy * stride..];
        let crow = &src[luma + (sy / 2) * stride..];
        let drow = &mut dst[row * dst_stride as usize * 4..];
        for col in 0..w as usize {
            let sx = x0 as usize + col;
            let yv = (i32::from(yrow[sx]) - yoff) * ry;
            let c = sx & !1;
            let u = i32::from(crow[c]) - 128;
            let v = i32::from(crow[c + 1]) - 128;
            let r = (yv + rv * v + 32768) >> 16;
            let g = (yv - gu * u - gv * v + 32768) >> 16;
            let b = (yv + bu * u + 32768) >> 16;
            let d = &mut drow[col * 4..col * 4 + 4];
            d[0] = r.clamp(0, 255) as u8;
            d[1] = g.clamp(0, 255) as u8;
            d[2] = b.clamp(0, 255) as u8;
            d[3] = 255;
        }
    }
    true
}

/// A picture of a graphic buffer: RGBA or RGBX (4 bytes a pixel), BGRA, or
/// RGB 565.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rgb {
    Rgba,
    Bgra,
    Rgb565,
}

/// How a buffer's picture is stored against how it is shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Flip {
    pub horizontal: bool,
    pub vertical: bool,
    /// Turned 90 degrees clockwise to be shown, after the flips.
    pub rotate: bool,
}

/// Converts a `w` x `h` picture with rows of `stride` bytes into the NV12
/// frame `l`, scaled to its size (nearest pixel) when they differ. False
/// when a buffer is too small.
pub fn rgb_to_nv12(
    src: &[u8],
    (w, h, stride): (usize, usize, usize),
    format: Rgb,
    flip: Flip,
    dst: &mut [u8],
    l: &Nv12,
) -> bool {
    let bytes = if format == Rgb::Rgb565 { 2 } else { 4 };
    let (dw, dh) = (l.width as usize, l.height as usize);
    let (ds, slice) = (l.stride as usize, l.slice_height as usize);
    if [w, h, dw, dh].contains(&0)
        || dw % 2 + dh % 2 + ds % 2 != 0
        || ds < dw
        || slice < dh
        || stride < w * bytes
        || src.len() < stride * (h - 1) + w * bytes
        || dst.len() < ds * (slice + dh / 2)
    {
        return false;
    }
    // Coefficients * 65536: luma of R, G, B, then the chroma scales
    // 0.5 / (1 - kb) and 0.5 / (1 - kr) over the range.
    let (kr, kb) = if l.bt709 {
        (0.2126, 0.0722)
    } else {
        (0.299, 0.114)
    };
    let (yr, cr) = if l.full_range {
        (1.0, 1.0)
    } else {
        (219.0 / 255.0, 224.0 / 255.0)
    };
    let fixed = |x: f64| (x * 65536.0).round() as i32;
    let kg = 1.0 - kr - kb;
    let (ry, by) = (fixed(kr * yr), fixed(kb * yr));
    let gy = fixed(yr) - ry - by; // white is exactly white
    let (us, vs) = (0.5 / (1.0 - kb) * cr, 0.5 / (1.0 - kr) * cr);
    let (ru, gu) = (fixed(-kr * us), fixed(-kg * us));
    let bu = -ru - gu; // gray has no colour
    let (gv, bv) = (fixed(-kg * vs), fixed(-kb * vs));
    let rv = -gv - bv;
    let yoff = if l.full_range { 0 } else { 16 };

    // Where the shown picture's columns and rows are in the buffer.
    let (sw, sh) = if flip.rotate { (h, w) } else { (w, h) };
    let map = |n: usize, to: usize, from: usize, back: bool| -> Vec<usize> {
        (0..n)
            .map(|i| {
                let at = (2 * i + 1) * from / (2 * to);
                if back { from - 1 - at } else { at }
            })
            .collect()
    };
    // Shown column x is buffer row (from the bottom) when turned.
    let (cols, rows) = if flip.rotate {
        (
            map(dw, dw, sw, !flip.vertical),
            map(dh, dh, sh, flip.horizontal),
        )
    } else {
        (
            map(dw, dw, sw, flip.horizontal),
            map(dh, dh, sh, flip.vertical),
        )
    };
    let pixel = |x: usize, y: usize| -> [i32; 3] {
        let (sx, sy) = if flip.rotate {
            (rows[y], cols[x])
        } else {
            (cols[x], rows[y])
        };
        let p = &src[sy * stride + sx * bytes..];
        match format {
            Rgb::Rgba => [p[0].into(), p[1].into(), p[2].into()],
            Rgb::Bgra => [p[2].into(), p[1].into(), p[0].into()],
            Rgb::Rgb565 => {
                let v = i32::from(u16::from_le_bytes([p[0], p[1]]));
                let (r, g, b) = (v >> 11, v >> 5 & 63, v & 31);
                [r << 3 | r >> 2, g << 2 | g >> 4, b << 3 | b >> 2]
            }
        }
    };
    let (luma, chroma) = dst.split_at_mut(ds * slice);
    for y in (0..dh).step_by(2) {
        let (top, rest) = luma[y * ds..].split_at_mut(ds);
        let crow = &mut chroma[y / 2 * ds..][..dw];
        for x in (0..dw).step_by(2) {
            let mut sum = [0i32; 3];
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let [r, g, b] = pixel(x + dx, y + dy);
                let v = ((ry * r + gy * g + by * b + 32768) >> 16) + yoff;
                let row = if dy == 0 { &mut *top } else { &mut *rest };
                row[x + dx] = v as u8;
                sum[0] += r;
                sum[1] += g;
                sum[2] += b;
            }
            let [r, g, b] = sum;
            let c = |r_: i32, g_: i32, b_: i32| {
                (((r_ * r + g_ * g + b_ * b + (1 << 17)) >> 18) + 128).clamp(0, 255) as u8
            };
            crow[x] = c(ru, gu, bu);
            crow[x + 1] = c(rv, gv, bv);
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(w: u32, h: u32, bt709: bool, full_range: bool) -> Nv12 {
        Nv12 {
            width: w,
            height: h,
            stride: w + 2,
            slice_height: h + 2,
            bt709,
            full_range,
        }
    }

    #[test]
    fn colours_survive_both_ways() {
        let colours: [[u8; 3]; 7] = [
            [0, 0, 0],
            [255, 255, 255],
            [128, 128, 128],
            [255, 0, 0],
            [0, 255, 0],
            [0, 0, 255],
            [200, 120, 40],
        ];
        for (bt709, full) in [(false, false), (true, false), (false, true), (true, true)] {
            let l = frame(4, 2, bt709, full);
            for c in colours {
                let px = [c[0], c[1], c[2], 9];
                let src: Vec<u8> = px.repeat(8);
                let mut nv = vec![0; 6 * 6];
                assert!(rgb_to_nv12(
                    &src,
                    (4, 2, 16),
                    Rgb::Rgba,
                    Flip::default(),
                    &mut nv,
                    &l
                ));
                if c[0] == c[1] && c[1] == c[2] {
                    assert_eq!(nv[6 * 4..][..4], [128; 4], "gray has no colour");
                }
                let mut back = vec![0; 32];
                assert!(nv12_to_rgba(&nv, &l, (0, 0, 4, 2), &mut back, 4));
                for k in 0..3 {
                    let d = i32::from(back[k]) - i32::from(c[k]);
                    assert!(d.abs() <= 3, "{c:?} {bt709} {full}: {:?}", &back[..4]);
                }
            }
        }
    }

    #[test]
    fn pictures_are_turned_upright_and_scaled() {
        // Luma of a 4x4 picture whose blocks are 0 (black) or 1 (white):
        // white top left.
        let l = frame(4, 4, false, true);
        let picture = |white: (usize, usize)| -> Vec<u8> {
            (0..64)
                .map(|i| {
                    let (x, y) = (i / 4 % 4 / 2, i / 16 / 2);
                    if (x, y) == white { 255 } else { 0 }
                })
                .collect()
        };
        let corner = |src: &[u8], size, flip| {
            let mut nv = vec![0; 6 * 8];
            assert!(rgb_to_nv12(src, size, Rgb::Bgra, flip, &mut nv, &l));
            let at = |x: usize, y: usize| nv[y * 6 + x] > 128;
            let lit: Vec<_> = [(0, 0), (3, 0), (0, 3), (3, 3)]
                .into_iter()
                .filter(|p| at(p.0, p.1))
                .collect();
            assert_eq!(lit.len(), 1);
            lit[0]
        };
        let src = picture((0, 0));
        let size = (4, 4, 16);
        let flip = |horizontal, vertical, rotate| Flip {
            horizontal,
            vertical,
            rotate,
        };
        assert_eq!(corner(&src, size, flip(false, false, false)), (0, 0));
        assert_eq!(corner(&src, size, flip(false, true, false)), (0, 3));
        assert_eq!(corner(&src, size, flip(true, false, false)), (3, 0));
        // Clockwise: the top left goes to the top right.
        assert_eq!(corner(&src, size, flip(false, false, true)), (3, 0));
        // Turned back: both flips and the turn.
        assert_eq!(corner(&src, size, flip(true, true, true)), (0, 3));
        // From a 2x2 picture.
        let small: Vec<u8> = [[0; 4], [255; 4], [0; 4], [0; 4]].concat();
        assert_eq!(corner(&small, (2, 2, 8), flip(false, false, false)), (3, 0));
    }

    #[test]
    fn rgb565_and_short_buffers() {
        let l = frame(2, 2, false, true);
        let src = [0xffu8, 0xff].repeat(4);
        let mut nv = vec![0; 4 * 5];
        assert!(rgb_to_nv12(
            &src,
            (2, 2, 4),
            Rgb::Rgb565,
            Flip::default(),
            &mut nv,
            &l
        ));
        assert_eq!(nv[..2], [255, 255]);
        let f = Flip::default();
        assert!(!rgb_to_nv12(
            &src[1..],
            (2, 2, 4),
            Rgb::Rgb565,
            f,
            &mut nv,
            &l
        ));
        assert!(!rgb_to_nv12(&src, (2, 2, 4), Rgb::Rgba, f, &mut nv, &l));
        assert!(!rgb_to_nv12(
            &src,
            (2, 2, 4),
            Rgb::Rgb565,
            f,
            &mut nv[..19],
            &l
        ));
        assert!(!rgb_to_nv12(&src, (0, 2, 4), Rgb::Rgb565, f, &mut nv, &l));
    }

    #[test]
    fn grays_and_colors() {
        // 4x2: luma 16 (black), 235 (white); chroma neutral, then red-ish.
        let l = Nv12 {
            width: 4,
            height: 2,
            stride: 4,
            slice_height: 2,
            bt709: false,
            full_range: false,
        };
        let mut src = vec![16, 16, 235, 235, 16, 16, 235, 235];
        src.extend_from_slice(&[128, 128, 90, 240]);
        let mut dst = vec![0u8; 4 * 2 * 4];
        assert!(nv12_to_rgba(&src, &l, (0, 0, 4, 2), &mut dst, 4));
        assert_eq!(&dst[0..4], &[0, 0, 0, 255]);
        assert_eq!(&dst[4 * 4..4 * 4 + 4], &[0, 0, 0, 255]);
        // White over neutral chroma is white.
        let mut white = vec![235u8; 8];
        white.extend_from_slice(&[128, 128, 128, 128]);
        assert!(nv12_to_rgba(&white, &l, (0, 0, 4, 2), &mut dst, 4));
        assert_eq!(&dst[0..4], &[255, 255, 255, 255]);
        // V high: red dominates.
        let px = &{
            let mut d = vec![0u8; 32];
            nv12_to_rgba(&src, &l, (0, 0, 4, 2), &mut d, 4);
            d
        }[2 * 4..2 * 4 + 4];
        assert!(px[0] > px[1] && px[0] > px[2], "{px:?}");
        assert!(!nv12_to_rgba(&src[..6], &l, (0, 0, 4, 2), &mut dst, 4));
    }
}
