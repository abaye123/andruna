//! Screenshots of windows, for tests and diagnostics.

use std::ffi::c_void;
use std::io;

use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};

use super::gfx::Image;
use super::win::Hwnd;
use crate::geom::Rect;

/// `PW_RENDERFULLCONTENT`: include DirectComposition content.
const PW_RENDERFULLCONTENT: u32 = 2;

struct Dib {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    w: i32,
    h: i32,
}

impl Dib {
    fn new(w: i32, h: i32) -> io::Result<Dib> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                // Top-down rows.
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        // SAFETY: valid header and out pointer; the objects are released
        // in Drop.
        unsafe {
            let dc = CreateCompatibleDC(None);
            let bmp = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)
                .map_err(io::Error::other)?;
            let old = SelectObject(dc, bmp.into());
            Ok(Dib {
                dc,
                bmp,
                old,
                bits: bits as *mut u8,
                w,
                h,
            })
        }
    }

    fn image(&self) -> Image {
        let len = (self.w * self.h * 4) as usize;
        // SAFETY: the DIB section has `w * h` 32-bit pixels and lives
        // until Drop.
        let bgra = unsafe { std::slice::from_raw_parts(self.bits, len) }.to_vec();
        Image {
            width: self.w as u32,
            height: self.h as u32,
            bgra,
        }
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        // SAFETY: objects created in `new`, released once.
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

/// The window as DWM composes it, through `PrintWindow` with full
/// content (works for occluded windows). The image is the window's outer
/// rectangle, as it is on the screen: `PrintWindow` gives a window whose
/// frame DWM mirrors ([`super::win::caption_mirrored`]) flipped as a whole.
pub fn window(h: Hwnd, width: i32, height: i32) -> io::Result<Image> {
    let _physical = super::win::PhysicalPixels::enter();
    let dib = Dib::new(width.max(1), height.max(1))?;
    // SAFETY: a valid window and memory DC.
    let ok = unsafe { PrintWindow(h.raw(), dib.dc, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)) };
    if !ok.as_bool() {
        return Err(io::Error::other("PrintWindow failed"));
    }
    let mut img = dib.image();
    if super::win::caption_mirrored(h) {
        flip(&mut img);
    }
    Ok(img)
}

/// Mirrors the rows of `img`.
fn flip(img: &mut Image) {
    for row in img.bgra.chunks_exact_mut(img.width as usize * 4) {
        let (px, _) = row.as_chunks_mut::<4>();
        px.reverse();
    }
}

/// The window's client area as DWM composes it ([`window`], cropped).
/// Works for a window of another process too: `PrintWindow` from a
/// process to a window of lower integrity is allowed (ADR 0172). Sizes
/// and picture are the window's real pixels whatever the calling thread's
/// DPI awareness ([`super::win::PhysicalPixels`]).
pub fn client(h: Hwnd) -> io::Result<Image> {
    let _physical = super::win::PhysicalPixels::enter();
    let outer = super::win::window_rect(h);
    let full = window(h, outer.width(), outer.height())?;
    let (ox, oy) = super::win::client_origin(h);
    let size = super::win::client_size(h);
    let (dx, dy) = (
        (ox - outer.left).max(0) as u32,
        (oy - outer.top).max(0) as u32,
    );
    let w = (size.width as u32).min(full.width.saturating_sub(dx));
    let ht = (size.height as u32).min(full.height.saturating_sub(dy));
    let mut bgra = Vec::with_capacity((w * ht * 4) as usize);
    for y in 0..ht {
        let start = (((y + dy) * full.width + dx) * 4) as usize;
        bgra.extend_from_slice(&full.bgra[start..start + (w * 4) as usize]);
    }
    Ok(Image {
        width: w,
        height: ht,
        bgra,
    })
}

/// A rectangle of the screen as it is displayed (the window must be
/// visible and on top).
pub fn screen(r: Rect) -> io::Result<Image> {
    let dib = Dib::new(r.width().max(1), r.height().max(1))?;
    // SAFETY: the screen DC is released after the copy.
    unsafe {
        let screen = GetDC(None);
        let res = BitBlt(
            dib.dc,
            0,
            0,
            r.width(),
            r.height(),
            Some(screen),
            r.left,
            r.top,
            SRCCOPY,
        );
        ReleaseDC(None, screen);
        res.map_err(io::Error::other)?;
    }
    Ok(dib.image())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flips_each_row() {
        let mut img = Image {
            width: 3,
            height: 2,
            bgra: (0..24).collect(),
        };
        flip(&mut img);
        assert_eq!(img.bgra[..12], [8, 9, 10, 11, 4, 5, 6, 7, 0, 1, 2, 3]);
        assert_eq!(img.bgra[12..16], [20, 21, 22, 23]);
    }
}
