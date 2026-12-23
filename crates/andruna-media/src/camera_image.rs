//! An image file the user chose in place of a camera (ADR 0175).
//!
//! sysd reads the file the user picked (never the app), and this module
//! turns it into what a camera delivers: [`decode`] decodes it with
//! Windows Imaging Component (JPEG, PNG, BMP, GIF, and the formats the
//! installed codecs read, such as WebP and HEIC) and turns it upright by
//! its EXIF orientation; [`letterbox_nv12`] scales it into a frame size,
//! keeping its shape, centred on black; [`stream`] sends that frame at
//! the stream's rate, as a camera sends its frames, until dropped.
//!
//! The camera "Andruna image" ([`device`]) offers [`SIZES`]; a PC camera
//! whose user chose an image keeps its own sizes.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::camera::{Device, Frame, Mode, Panel, Sink, nv12_bytes};
use crate::errno;

/// The largest image file accepted.
pub const MAX_FILE_BYTES: u64 = 32 << 20;

/// The most pixels a decoded image may have.
const MAX_PIXELS: u64 = 1 << 28;

/// The sizes the camera "Andruna image" offers, largest first.
pub const SIZES: [(u32, u32); 5] = [
    (2592, 1944),
    (1920, 1080),
    (1280, 960),
    (1280, 720),
    (640, 480),
];

/// The rate of the camera "Andruna image".
pub const FPS: u32 = 30;

/// The name apps see for the image camera.
pub const NAME: &str = "Andruna image";

/// The device link of the image camera (never a Windows device path).
pub const LINK: &str = "andruna:image";

/// The camera "Andruna image": back-facing, fixed focus, no flash.
pub fn device() -> Device {
    Device {
        name: NAME.into(),
        link: LINK.into(),
        panel: Panel::Image,
        modes: SIZES
            .iter()
            .map(|&(width, height)| Mode {
                width,
                height,
                max_fps: FPS,
                min_fps: FPS,
            })
            .collect(),
        autofocus: false,
    }
}

/// A decoded image, upright: 32-bit BGRA rows, top-down, `width * 4`
/// bytes each.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

impl Image {
    /// The pixel at (`x`, `y`) as (B, G, R, A).
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * self.width + x) * 4) as usize;
        [
            self.bgra[i],
            self.bgra[i + 1],
            self.bgra[i + 2],
            self.bgra[i + 3],
        ]
    }
}

/// The part of an image the user framed for an app (ADR 0252): the image
/// turned clockwise by `turns` quarters, then a rectangle of it in units of
/// 1/[`Framing::UNIT`] of its width and height.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Framing {
    pub turns: u8,
    pub left: u32,
    pub top: u32,
    pub width: u32,
    pub height: u32,
}

impl Framing {
    pub const UNIT: u32 = 65536;

    /// Reads `<turns> <left> <top> <width> <height>`, as the manager's
    /// window writes it; `None` when it is not a part of an image.
    pub fn parse(s: &str) -> Option<Self> {
        let mut n = s.split(' ').map(|w| w.parse::<u32>().ok());
        let turns = n.next()??;
        let mut next = || n.next()?.filter(|v| *v <= Self::UNIT);
        let f = Self {
            turns: u8::try_from(turns).ok().filter(|t| *t < 4)?,
            left: next()?,
            top: next()?,
            width: next().filter(|w| *w > 0)?,
            height: next().filter(|h| *h > 0)?,
        };
        let inside = f.left + f.width <= Self::UNIT && f.top + f.height <= Self::UNIT;
        (inside && n.next().is_none()).then_some(f)
    }

    /// That part of `img`, at least a pixel.
    pub fn of(&self, img: &Image) -> Image {
        // The EXIF orientations that turn by 90, 180 and 270 degrees.
        let turned = orient(img, [1, 6, 3, 8][usize::from(self.turns & 3)]);
        let span = |at: u32, len: u32, n: u32| {
            let px = |v: u32| u64::from(v) * u64::from(n);
            let unit = u64::from(Self::UNIT);
            let from = ((px(at) / unit) as u32).min(n - 1);
            let to = (px(at + len).div_ceil(unit) as u32).clamp(from + 1, n);
            (from, to - from)
        };
        let (x, w) = span(self.left, self.width, turned.width);
        let (y, h) = span(self.top, self.height, turned.height);
        if (w, h) == (turned.width, turned.height) {
            return turned;
        }
        let mut bgra = Vec::with_capacity((w * h * 4) as usize);
        for row in y..y + h {
            let at = ((row * turned.width + x) * 4) as usize;
            bgra.extend_from_slice(&turned.bgra[at..at + (w * 4) as usize]);
        }
        Image {
            width: w,
            height: h,
            bgra,
        }
    }
}

/// `img` as a JPEG of at most `side` pixels a side, for showing it.
pub fn preview(img: &Image, side: u32) -> Result<Vec<u8>, i32> {
    let long = img.width.max(img.height).max(1);
    // The encoder takes even sizes.
    let scaled = |n: u32| {
        let s = if long > side {
            (u64::from(n) * u64::from(side) / u64::from(long)) as u32
        } else {
            n
        };
        (s & !1).max(2)
    };
    let (w, h) = (scaled(img.width), scaled(img.height));
    crate::camera::jpeg(&letterbox_nv12(img, w, h), w, h, 85)
}

/// Decodes an image file's bytes and turns it upright by its EXIF
/// orientation. Errors: `EFBIG` for more than [`MAX_FILE_BYTES`] bytes or
/// too many pixels, `EINVAL` for bytes no installed codec reads (not an
/// image).
pub fn decode(bytes: &[u8]) -> Result<Image, i32> {
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(errno::EFBIG);
    }
    if bytes.is_empty() {
        return Err(errno::EINVAL);
    }
    let bytes = bytes.to_vec();
    // WIC runs on a thread of its own (multithreaded apartment), as the
    // JPEG encoder does.
    std::thread::Builder::new()
        .name("andruna-camera-image".into())
        .spawn(move || {
            let _com = crate::wasapi::ComThread::init();
            wic::decode(&bytes)
        })
        .map_err(|_| errno::ENOMEM)?
        .join()
        .unwrap_or(Err(errno::EIO))
        .map(|(img, o)| {
            if (2..=8).contains(&o) {
                orient(&img, o)
            } else {
                img
            }
        })
}

/// Turns an image as stored into the image as shown, for EXIF
/// orientation `o` (1 to 8; other values leave it as stored).
pub fn orient(img: &Image, o: u16) -> Image {
    let (w, h) = (img.width, img.height);
    if !(2..=8).contains(&o) {
        return img.clone();
    }
    let (ow, oh) = if o >= 5 { (h, w) } else { (w, h) };
    let mut out = vec![0u8; img.bgra.len()];
    for y in 0..oh {
        for x in 0..ow {
            let (sx, sy) = match o {
                2 => (w - 1 - x, y),
                3 => (w - 1 - x, h - 1 - y),
                4 => (x, h - 1 - y),
                5 => (y, x),
                6 => (y, h - 1 - x),
                7 => (w - 1 - y, h - 1 - x),
                _ => (w - 1 - y, x),
            };
            let s = ((sy * w + sx) * 4) as usize;
            let d = ((y * ow + x) * 4) as usize;
            out[d..d + 4].copy_from_slice(&img.bgra[s..s + 4]);
        }
    }
    Image {
        width: ow,
        height: oh,
        bgra: out,
    }
}

/// The rectangle (`x`, `y`, `w`, `h`) the image fills in a `fw` by `fh`
/// frame: as large as fits, its shape kept, centred (on even
/// coordinates, so that chroma samples do not straddle its edge).
pub fn fit(iw: u32, ih: u32, fw: u32, fh: u32) -> (u32, u32, u32, u32) {
    if iw == 0 || ih == 0 {
        return (0, 0, 0, 0);
    }
    let (iw64, ih64, fw64, fh64) = (iw as u64, ih as u64, fw as u64, fh as u64);
    let (w, h) = if iw64 * fh64 >= ih64 * fw64 {
        // Wider than the frame: full width.
        (fw64, (ih64 * fw64 + iw64 / 2) / iw64)
    } else {
        ((iw64 * fh64 + ih64 / 2) / ih64, fh64)
    };
    let (w, h) = (w.clamp(1, fw64) as u32, h.clamp(1, fh64) as u32);
    let x = ((fw - w) / 2) & !1;
    let y = ((fh - h) / 2) & !1;
    (x, y, w, h)
}

/// BT.601 limited range, as [`crate::camera::yuv_to_rgb`] reads it.
#[inline]
fn rgb_to_yuv(r: i32, g: i32, b: i32) -> (u8, u8, u8) {
    let y = ((66 * r + 129 * g + 25 * b + 128) >> 8) + 16;
    let u = ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128;
    let v = ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128;
    (
        y.clamp(0, 255) as u8,
        u.clamp(0, 255) as u8,
        v.clamp(0, 255) as u8,
    )
}

/// The image scaled into a `fw` by `fh` NV12 frame ([`fit`]), black
/// around it. Each frame pixel averages the image pixels it covers (or
/// takes the nearest one when the image is smaller); transparent pixels
/// are drawn over black.
pub fn letterbox_nv12(img: &Image, fw: u32, fh: u32) -> Vec<u8> {
    let (fwu, fhu) = (fw as usize, fh as usize);
    let mut out = vec![0u8; nv12_bytes(fw, fh)];
    out[..fwu * fhu].fill(16);
    out[fwu * fhu..].fill(128);
    let (x0, y0, w, h) = fit(img.width, img.height, fw, fh);
    if w == 0 || h == 0 {
        return out;
    }
    // RGB of each frame pixel inside the rectangle.
    let mut rgb = vec![0i32; w as usize * h as usize * 3];
    let span = |d: u32, n: u32, src: u32| -> (u32, u32) {
        let a = (d as u64 * src as u64 / n as u64) as u32;
        let b = (((d as u64 + 1) * src as u64).div_ceil(n as u64) as u32).max(a + 1);
        (a.min(src - 1), b.min(src))
    };
    for y in 0..h {
        let (sy0, sy1) = span(y, h, img.height);
        for x in 0..w {
            let (sx0, sx1) = span(x, w, img.width);
            let (mut r, mut g, mut b, mut n) = (0u64, 0u64, 0u64, 0u64);
            for sy in sy0..sy1 {
                for sx in sx0..sx1 {
                    let [pb, pg, pr, pa] = img.pixel(sx, sy);
                    let a = u64::from(pa);
                    r += u64::from(pr) * a / 255;
                    g += u64::from(pg) * a / 255;
                    b += u64::from(pb) * a / 255;
                    n += 1;
                }
            }
            let i = (y as usize * w as usize + x as usize) * 3;
            rgb[i] = (r / n) as i32;
            rgb[i + 1] = (g / n) as i32;
            rgb[i + 2] = (b / n) as i32;
        }
    }
    let at = |x: u32, y: u32| -> (i32, i32, i32) {
        let i = (y as usize * w as usize + x as usize) * 3;
        (rgb[i], rgb[i + 1], rgb[i + 2])
    };
    for y in 0..h {
        for x in 0..w {
            let (r, g, b) = at(x, y);
            out[(y0 + y) as usize * fwu + (x0 + x) as usize] = rgb_to_yuv(r, g, b).0;
        }
    }
    // Chroma: one sample for each 2x2 block, the mean of the block's
    // pixels inside the rectangle (black outside it).
    let uv = fwu * fhu;
    for cy in 0..fh / 2 {
        for cx in 0..fw / 2 {
            let (mut r, mut g, mut b) = (0i32, 0i32, 0i32);
            for (px, py) in [
                (cx * 2, cy * 2),
                (cx * 2 + 1, cy * 2),
                (cx * 2, cy * 2 + 1),
                (cx * 2 + 1, cy * 2 + 1),
            ] {
                if px >= x0 && px < x0 + w && py >= y0 && py < y0 + h {
                    let (pr, pg, pb) = at(px - x0, py - y0);
                    r += pr;
                    g += pg;
                    b += pb;
                }
            }
            let (_, u, v) = rgb_to_yuv(r / 4, g / 4, b / 4);
            let i = uv + cy as usize * fwu + cx as usize * 2;
            out[i] = u;
            out[i + 1] = v;
        }
    }
    out
}

/// Sends one frame of an image at a steady rate, until dropped.
pub struct ImageStream {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for ImageStream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Streams `img` at `want`'s size: the frame is made once, then sent at
/// `want.max_fps` (1 to [`FPS`]; 0 is [`FPS`]), each time with the current
/// CLOCK_MONOTONIC time. Returns the stream and the mode it runs at.
pub fn stream(img: &Image, want: Mode, mut sink: Sink) -> Result<(ImageStream, Mode), i32> {
    if want.width == 0
        || want.height == 0
        || !want.width.is_multiple_of(2)
        || !want.height.is_multiple_of(2)
    {
        return Err(errno::EINVAL);
    }
    let fps = if want.max_fps == 0 {
        FPS
    } else {
        want.max_fps.min(FPS)
    };
    let mode = Mode {
        width: want.width,
        height: want.height,
        max_fps: fps,
        min_fps: fps,
    };
    let frame = letterbox_nv12(img, mode.width, mode.height);
    let stop = Arc::new(AtomicBool::new(false));
    let s2 = stop.clone();
    let period = Duration::from_nanos(1_000_000_000 / u64::from(fps));
    let thread = std::thread::Builder::new()
        .name("andruna-camera-image".into())
        .spawn(move || {
            let mut next = Instant::now();
            while !s2.load(Ordering::SeqCst) {
                sink(&Frame {
                    width: mode.width,
                    height: mode.height,
                    data: &frame,
                    time_ns: andruna_lx::time::monotonic_ns() as i64,
                    focus: 0,
                });
                next += period;
                let now = Instant::now();
                if next > now {
                    std::thread::sleep(next - now);
                } else {
                    // Behind (the machine was busy): do not send a burst.
                    next = now;
                }
            }
        })
        .map_err(|_| errno::ENOMEM)?;
    Ok((
        ImageStream {
            stop,
            thread: Some(thread),
        },
        mode,
    ))
}

/// Windows Imaging Component calls.
mod wic {
    use windows::Win32::Graphics::Imaging::{
        CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, IWICBitmapFrameDecode,
        IWICImagingFactory, WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom,
        WICDecodeMetadataCacheOnDemand,
    };
    use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantToUInt32};
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    use windows::Win32::UI::Shell::SHCreateMemStream;
    use windows::core::{PCWSTR, w};

    use super::{Image, MAX_PIXELS};
    use crate::errno;

    /// Decodes the first frame to BGRA, with its EXIF orientation (1 when
    /// it has none). Runs on a thread with COM initialized.
    pub fn decode(bytes: &[u8]) -> Result<(Image, u16), i32> {
        // SAFETY: COM calls on interfaces this function holds; the pixel
        // buffer has the size the stride and height give.
        unsafe {
            let f: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                    .map_err(|_| errno::EIO)?;
            let stream = SHCreateMemStream(Some(bytes)).ok_or(errno::ENOMEM)?;
            // No codec for these bytes: not an image.
            let dec = f
                .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
                .map_err(|_| errno::EINVAL)?;
            let frame = dec.GetFrame(0).map_err(|_| errno::EINVAL)?;
            let orientation = orientation(&frame);
            let conv = f.CreateFormatConverter().map_err(|_| errno::EIO)?;
            conv.Initialize(
                &frame,
                &GUID_WICPixelFormat32bppBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .map_err(|_| errno::EINVAL)?;
            let (mut w, mut h) = (0u32, 0u32);
            conv.GetSize(&mut w, &mut h).map_err(|_| errno::EINVAL)?;
            if w == 0 || h == 0 {
                return Err(errno::EINVAL);
            }
            if u64::from(w) * u64::from(h) > MAX_PIXELS {
                return Err(errno::EFBIG);
            }
            let stride = w * 4;
            let mut px = vec![0u8; stride as usize * h as usize];
            conv.CopyPixels(std::ptr::null(), stride, &mut px)
                .map_err(|_| errno::EINVAL)?;
            Ok((
                Image {
                    width: w,
                    height: h,
                    bgra: px,
                },
                orientation,
            ))
        }
    }

    /// The frame's EXIF orientation (1 when it has none or it is not
    /// readable).
    fn orientation(frame: &IWICBitmapFrameDecode) -> u16 {
        // SAFETY: COM calls on a live frame; each PROPVARIANT is owned and
        // dropped (cleared) by its Drop.
        unsafe {
            let Ok(reader) = frame.GetMetadataQueryReader() else {
                return 1;
            };
            let names: [PCWSTR; 3] = [
                w!("System.Photo.Orientation"),
                w!("/app1/ifd/{ushort=274}"),
                w!("/ifd/{ushort=274}"),
            ];
            for name in names {
                let mut v = PROPVARIANT::default();
                if reader.GetMetadataByName(name, &mut v).is_ok()
                    && let Ok(o) = PropVariantToUInt32(&v)
                    && (1..=8).contains(&o)
                {
                    return o as u16;
                }
            }
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `w` by `h` image whose pixel (x, y) has B = x, G = y, R = 200.
    fn coords(w: u32, h: u32) -> Image {
        let mut bgra = Vec::new();
        for y in 0..h {
            for x in 0..w {
                bgra.extend_from_slice(&[x as u8, y as u8, 200, 255]);
            }
        }
        Image {
            width: w,
            height: h,
            bgra,
        }
    }

    /// A 24-bit bottom-up BMP file of the image.
    fn bmp(img: &Image) -> Vec<u8> {
        let row = (img.width * 3).div_ceil(4) * 4;
        let size = 54 + row * img.height;
        let mut v = Vec::new();
        v.extend_from_slice(b"BM");
        for x in [size, 0, 54, 40, img.width, img.height] {
            v.extend_from_slice(&x.to_le_bytes());
        }
        v.extend_from_slice(&1u16.to_le_bytes());
        v.extend_from_slice(&24u16.to_le_bytes());
        for x in [0u32, row * img.height, 2835, 2835, 0, 0] {
            v.extend_from_slice(&x.to_le_bytes());
        }
        for y in (0..img.height).rev() {
            let start = v.len();
            for x in 0..img.width {
                let [b, g, r, _] = img.pixel(x, y);
                v.extend_from_slice(&[b, g, r]);
            }
            v.resize(start + row as usize, 0);
        }
        v
    }

    /// A JPEG (made by WIC from a grey ramp) with an EXIF block that gives
    /// orientation `o`.
    fn jpeg_with_orientation(w: u32, h: u32, o: u16) -> Vec<u8> {
        let mut nv12 = vec![128u8; nv12_bytes(w, h)];
        for (i, p) in nv12[..(w * h) as usize].iter_mut().enumerate() {
            *p = if (i as u32 % w) < w / 2 { 40 } else { 220 };
        }
        let j = crate::camera::jpeg(&nv12, w, h, 95).expect("WIC encodes JPEG");
        // TIFF, little endian: IFD0 at 8 with one entry, Orientation
        // (274), SHORT, count 1.
        let mut tiff = b"II*\0".to_vec();
        tiff.extend_from_slice(&8u32.to_le_bytes());
        tiff.extend_from_slice(&1u16.to_le_bytes());
        tiff.extend_from_slice(&274u16.to_le_bytes());
        tiff.extend_from_slice(&3u16.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&o.to_le_bytes());
        tiff.extend_from_slice(&0u16.to_le_bytes());
        tiff.extend_from_slice(&0u32.to_le_bytes());
        let mut app1 = vec![0xff, 0xe1];
        app1.extend_from_slice(&((2 + 6 + tiff.len()) as u16).to_be_bytes());
        app1.extend_from_slice(b"Exif\0\0");
        app1.extend_from_slice(&tiff);
        // After SOI and the JFIF block, when there is one.
        let mut at = 2;
        if j[2..4] == [0xff, 0xe0] {
            at = 4 + u16::from_be_bytes([j[4], j[5]]) as usize;
        }
        let mut out = j[..at].to_vec();
        out.extend_from_slice(&app1);
        out.extend_from_slice(&j[at..]);
        out
    }

    #[test]
    fn every_exif_orientation_turns_the_image_upright() {
        // Stored 3 by 2; what each orientation shows at its top left, top
        // right and bottom left, as (x, y) of the stored image.
        let img = coords(3, 2);
        let at = |i: &Image, x: u32, y: u32| {
            let [b, g, _, _] = i.pixel(x, y);
            (b as u32, g as u32)
        };
        // (orientation, size shown, the stored (x, y) at three corners)
        type Case = (u16, (u32, u32), [(u32, u32); 3]);
        let cases: [Case; 8] = [
            (1, (3, 2), [(0, 0), (2, 0), (0, 1)]),
            (2, (3, 2), [(2, 0), (0, 0), (2, 1)]),
            (3, (3, 2), [(2, 1), (0, 1), (2, 0)]),
            (4, (3, 2), [(0, 1), (2, 1), (0, 0)]),
            (5, (2, 3), [(0, 0), (0, 1), (2, 0)]),
            (6, (2, 3), [(0, 1), (0, 0), (2, 1)]),
            (7, (2, 3), [(2, 1), (2, 0), (0, 1)]),
            (8, (2, 3), [(2, 0), (2, 1), (0, 0)]),
        ];
        for (o, (w, h), [tl, tr, bl]) in cases {
            let r = orient(&img, o);
            assert_eq!((r.width, r.height), (w, h), "orientation {o}");
            assert_eq!(at(&r, 0, 0), tl, "orientation {o} top left");
            assert_eq!(at(&r, w - 1, 0), tr, "orientation {o} top right");
            assert_eq!(at(&r, 0, h - 1), bl, "orientation {o} bottom left");
        }
        assert_eq!(orient(&img, 0), img);
        assert_eq!(orient(&img, 9), img);
    }

    #[test]
    fn a_jpeg_is_read_upright_by_its_exif_orientation() {
        // Stored 64 by 32, dark on the left; orientation 6 shows it turned
        // a quarter clockwise: 32 by 64, dark on top.
        let j = jpeg_with_orientation(64, 32, 6);
        let img = decode(&j).expect("decodes");
        assert_eq!((img.width, img.height), (32, 64));
        let luma = |p: [u8; 4]| (u32::from(p[0]) + u32::from(p[1]) + u32::from(p[2])) / 3;
        assert!(luma(img.pixel(16, 4)) < 80, "{:?}", img.pixel(16, 4));
        assert!(luma(img.pixel(16, 60)) > 180, "{:?}", img.pixel(16, 60));
        // Orientation 1: as stored.
        let img = decode(&jpeg_with_orientation(64, 32, 1)).expect("decodes");
        assert_eq!((img.width, img.height), (64, 32));
    }

    #[test]
    fn a_bmp_decodes_to_its_pixels() {
        let img = coords(5, 3);
        let back = decode(&bmp(&img)).expect("decodes");
        assert_eq!(back, img);
    }

    #[test]
    fn a_framing_is_a_part_of_the_image() {
        let whole = Framing::parse("0 0 0 65536 65536").unwrap();
        for bad in [
            "",
            "0 0 0 65536",
            "4 0 0 65536 65536",
            "0 1 0 65536 65536",
            "0 0 0 0 65536",
            "0 0 0 65536 65536 1",
            "0 -1 0 9 9",
            "0 0 0 4294967295 4294967295",
            "0 0  0 65536 65536",
        ] {
            assert_eq!(Framing::parse(bad), None, "{bad:?}");
        }
        let img = coords(8, 4);
        assert_eq!(whole.of(&img), img);
        // The right half, the lower half.
        let part = Framing::parse("0 32768 32768 32768 32768")
            .unwrap()
            .of(&img);
        assert_eq!((part.width, part.height), (4, 2));
        assert_eq!(part.pixel(0, 0), img.pixel(4, 2));
        assert_eq!(part.pixel(3, 1), img.pixel(7, 3));
        // Turned a quarter clockwise, the top is what was at the left.
        let top = Framing::parse("1 0 0 65536 16384").unwrap().of(&img);
        assert_eq!((top.width, top.height), (4, 2));
        assert_eq!(top.pixel(0, 0), img.pixel(0, 3));
        assert_eq!(top.pixel(3, 0), img.pixel(0, 0));
        // However small, there is a pixel, also at the far corner.
        let one = Framing::parse("2 65535 65535 1 1").unwrap().of(&img);
        assert_eq!((one.width, one.height), (1, 1));
        assert_eq!(one.pixel(0, 0), img.pixel(0, 0));
    }

    #[test]
    fn a_preview_has_the_images_shape() {
        let shown = decode(&preview(&coords(200, 101), 100).unwrap()).unwrap();
        assert_eq!((shown.width, shown.height), (100, 50));
        let shown = decode(&preview(&coords(7, 1), 100).unwrap()).unwrap();
        assert_eq!((shown.width, shown.height), (6, 2));
    }

    #[test]
    fn what_is_not_an_image_is_refused() {
        assert_eq!(decode(b"%PDF-1.7 not an image").err(), Some(errno::EINVAL));
        let big = vec![0u8; MAX_FILE_BYTES as usize + 1];
        assert_eq!(decode(&big).err(), Some(errno::EFBIG));
    }

    #[test]
    fn the_image_keeps_its_shape_centred_on_black() {
        // Wider than the frame: full width, bands above and below.
        assert_eq!(fit(400, 100, 640, 480), (0, 160, 640, 160));
        // Taller: full height, bands left and right.
        assert_eq!(fit(100, 200, 640, 480), (200, 0, 240, 480));
        // The same shape: the whole frame.
        assert_eq!(fit(1280, 960, 640, 480), (0, 0, 640, 480));
        // A document photo, portrait, into a landscape frame.
        let (x, y, w, h) = fit(3024, 4032, 1920, 1080);
        assert_eq!((y, h), (0, 1080));
        assert_eq!(w, 810);
        // Centred on an even column.
        assert_eq!(x, 554);
    }

    #[test]
    fn the_nv12_frame_shows_the_image_and_black_around_it() {
        // A white square, left half red, into a 64 by 32 frame: a 32 by 32
        // image centred, black bands of 16 pixels each side.
        let mut img = Image {
            width: 8,
            height: 8,
            bgra: vec![255; 8 * 8 * 4],
        };
        for y in 0..8 {
            for x in 0..4 {
                let i = ((y * 8 + x) * 4) as usize;
                img.bgra[i..i + 4].copy_from_slice(&[0, 0, 255, 255]);
            }
        }
        let f = letterbox_nv12(&img, 64, 32);
        assert_eq!(f.len(), nv12_bytes(64, 32));
        let bgr = crate::camera::nv12_to_bgr(&f, 64, 32);
        let px = |x: usize, y: usize| {
            let i = (y * 64 + x) * 3;
            (bgr[i + 2], bgr[i + 1], bgr[i])
        };
        // Black bands.
        for (x, y) in [(0, 0), (15, 16), (48, 31), (63, 0)] {
            assert_eq!(px(x, y), (0, 0, 0), "({x}, {y})");
        }
        // Red, then white.
        let (r, g, b) = px(20, 10);
        assert!(r > 240 && g < 15 && b < 15, "red: {r} {g} {b}");
        let (r, g, b) = px(40, 20);
        assert!(r > 245 && g > 245 && b > 245, "white: {r} {g} {b}");
        // The luma of a grey image is the same everywhere inside.
        let grey = Image {
            width: 3,
            height: 3,
            bgra: [128u8, 128, 128, 255].repeat(9),
        };
        let f = letterbox_nv12(&grey, 640, 480);
        let y0 = f[240 * 640 + 320];
        assert!(f[80 * 640..400 * 640].iter().all(|&y| y == y0 || y == 16));
        assert!((y0 as i32 - 126).abs() <= 2, "{y0}");
    }

    #[test]
    fn transparent_pixels_are_drawn_over_black() {
        let img = Image {
            width: 2,
            height: 2,
            bgra: [255u8, 255, 255, 0].repeat(4),
        };
        let f = letterbox_nv12(&img, 4, 4);
        assert!(f[..16].iter().all(|&y| y == 16));
    }

    #[test]
    fn the_stream_sends_the_frame_at_its_rate() {
        let img = coords(16, 12);
        let (tx, rx) = std::sync::mpsc::channel();
        let (s, mode) = stream(
            &img,
            Mode {
                width: 640,
                height: 480,
                max_fps: 20,
                min_fps: 0,
            },
            Box::new(move |f: &Frame<'_>| {
                let _ = tx.send((f.time_ns, f.data.to_vec(), f.width, f.height));
            }),
        )
        .expect("streams");
        assert_eq!(mode.max_fps, 20);
        let expected = letterbox_nv12(&img, 640, 480);
        let mut times = Vec::new();
        for _ in 0..6 {
            let (t, data, w, h) = rx.recv_timeout(Duration::from_secs(5)).expect("a frame");
            assert_eq!((w, h), (640, 480));
            assert!(data == expected);
            times.push(t);
        }
        drop(s);
        assert!(times.windows(2).all(|p| p[1] > p[0]));
        // Five periods of 50 ms; allow for a busy machine.
        let span_ms = (times[5] - times[0]) / 1_000_000;
        assert!((200..=1000).contains(&span_ms), "{span_ms} ms");
        assert!(
            stream(
                &img,
                Mode {
                    width: 641,
                    height: 480,
                    max_fps: 30,
                    min_fps: 0,
                },
                Box::new(|_: &Frame<'_>| {}),
            )
            .is_err()
        );
    }

    #[test]
    fn the_image_camera_offers_the_decided_sizes() {
        let d = device();
        assert_eq!(d.name, "Andruna image");
        assert_eq!(d.panel, Panel::Image);
        let sizes: Vec<(u32, u32)> = d.modes.iter().map(|m| (m.width, m.height)).collect();
        assert_eq!(
            sizes,
            vec![
                (2592, 1944),
                (1920, 1080),
                (1280, 960),
                (1280, 720),
                (640, 480)
            ]
        );
        assert!(d.modes.iter().all(|m| m.max_fps == 30));
    }
}
