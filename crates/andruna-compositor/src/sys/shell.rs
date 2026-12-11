//! The shell side of a task window: its AppUserModelID (taskbar grouping,
//! jump lists, pinning), its window and taskbar icons from an `.ico` file,
//! the icon as a bitmap for the splash, and bringing a window forward.

use std::ffi::c_void;
use std::io;
use std::path::Path;

use windows::Win32::Foundation::{HWND, LPARAM, PROPERTYKEY, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits, HBITMAP,
    HGDIOBJ, ReleaseDC,
};
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantClear};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemAlloc};
use windows::Win32::System::Variant::VT_LPWSTR;
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, DestroyIcon, GetIconInfo, GetWindowTextLengthW, GetWindowTextW,
    HICON, ICON_BIG, ICON_SMALL, ICONINFO, IMAGE_ICON, IsIconic, LR_LOADFROMFILE, LoadImageW,
    SW_RESTORE, SendMessageW, SetForegroundWindow, ShowWindow, WM_SETICON,
};
use windows::core::{PCWSTR, PWSTR};

use super::gfx::Image;
use super::win::Hwnd;

/// `PKEY_AppUserModel_ID` (propkey.h).
const PKEY_APP_USER_MODEL_ID: PROPERTYKEY = PROPERTYKEY {
    fmtid: windows::core::GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
    pid: 5,
};

fn to_io(e: windows::core::Error) -> io::Error {
    io::Error::other(e)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn hwnd(h: isize) -> HWND {
    HWND(h as *mut c_void)
}

/// Initializes COM on this thread (single-threaded apartment) for the
/// property store calls; a thread already in COM keeps its apartment.
pub fn init_com() {
    // SAFETY: no pointers; a second call only counts again.
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
}

fn property_store(h: isize) -> io::Result<IPropertyStore> {
    // SAFETY: a window handle; a stale one makes the call fail.
    unsafe { SHGetPropertyStoreForWindow::<IPropertyStore>(hwnd(h)) }.map_err(to_io)
}

/// Sets the window's AppUserModelID: the taskbar groups windows with the
/// same id and matches them with the Start menu shortcut carrying it.
pub fn set_app_user_model_id(h: Hwnd, id: &str) -> io::Result<()> {
    let store = property_store(h.0)?;
    let text = wide(id);
    let mut v = PROPVARIANT::default();
    // SAFETY: a VT_LPWSTR variant owning a CoTaskMemAlloc'd copy of the
    // string, as InitPropVariantFromString makes it; PropVariantClear
    // frees it after SetValue made its own copy.
    unsafe {
        let bytes = text.len() * 2;
        let buf = CoTaskMemAlloc(bytes) as *mut u16;
        if buf.is_null() {
            return Err(io::ErrorKind::OutOfMemory.into());
        }
        std::ptr::copy_nonoverlapping(text.as_ptr(), buf, text.len());
        let inner = &mut *v.Anonymous.Anonymous;
        inner.vt = VT_LPWSTR;
        inner.Anonymous.pwszVal = PWSTR(buf);
        let r = store.SetValue(&PKEY_APP_USER_MODEL_ID, &v);
        let _ = PropVariantClear(&mut v);
        r.map_err(to_io)?;
        store.Commit().map_err(to_io)
    }
}

/// A visible top-level window of class `Andruna.Window` (a task window
/// or a starting window, of any process) whose AppUserModelID is `id`.
pub fn find_window(id: &str) -> Option<isize> {
    find_window_except(id, 0)
}

/// [`find_window`], skipping the window `except`.
pub fn find_window_except(id: &str, except: isize) -> Option<isize> {
    use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetClassNameW, IsWindowVisible};
    struct Search<'a> {
        id: &'a str,
        except: isize,
        found: Option<isize>,
    }
    unsafe extern "system" fn each(h: HWND, l: LPARAM) -> windows::core::BOOL {
        // SAFETY: `l` is the `Search` passed below, alive for the call.
        let search = unsafe { &mut *(l.0 as *mut Search<'_>) };
        let mut class = [0u16; 32];
        // SAFETY: the buffer's length is passed; IsWindowVisible takes any
        // handle.
        let (n, visible) = unsafe { (GetClassNameW(h, &mut class), IsWindowVisible(h)) };
        let name = String::from_utf16_lossy(&class[..n.max(0) as usize]);
        if name == "Andruna.Window"
            && h.0 as isize != search.except
            && visible.as_bool()
            && app_user_model_id(h.0 as isize).as_deref() == Some(search.id)
        {
            search.found = Some(h.0 as isize);
            return false.into();
        }
        true.into()
    }
    let mut search = Search {
        id,
        except,
        found: None,
    };
    // SAFETY: the callback reads `search` only during the call.
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut search as *mut Search<'_> as isize));
    }
    search.found
}

/// The window's AppUserModelID, if one was set (any thread).
pub fn app_user_model_id(h: isize) -> Option<String> {
    let store = property_store(h).ok()?;
    // SAFETY: GetValue returns a variant owned by us, cleared below; the
    // string read from it is copied before the clear.
    unsafe {
        let mut v = store.GetValue(&PKEY_APP_USER_MODEL_ID).ok()?;
        let s = if v.Anonymous.Anonymous.vt == VT_LPWSTR {
            let p = v.Anonymous.Anonymous.Anonymous.pwszVal;
            (!p.is_null()).then(|| p.to_string().ok()).flatten()
        } else {
            None
        };
        let _ = PropVariantClear(&mut v);
        s
    }
}

/// The window's title (any thread).
pub fn window_text(h: isize) -> String {
    // SAFETY: the buffer has the length passed.
    unsafe {
        let n = GetWindowTextLengthW(hwnd(h)).max(0) as usize;
        let mut buf = vec![0u16; n + 1];
        let got = GetWindowTextW(hwnd(h), &mut buf).max(0) as usize;
        String::from_utf16_lossy(&buf[..got.min(n)])
    }
}

/// Restores the window if it is minimized and brings it to the
/// foreground. False when Windows refused the foreground change (the
/// caller lacks the right; the taskbar button flashes instead).
pub fn focus(h: Hwnd) -> bool {
    // SAFETY: a window handle; a stale one makes the calls fail.
    unsafe {
        if IsIconic(h.raw()).as_bool() {
            let _ = ShowWindow(h.raw(), SW_RESTORE);
        }
        SetForegroundWindow(h.raw()).as_bool()
    }
}

/// Lets process `pid` take the foreground. False when this process may not
/// take it itself.
pub fn allow_foreground(pid: u32) -> bool {
    // SAFETY: no memory preconditions.
    unsafe { AllowSetForegroundWindow(pid) }.is_ok()
}

/// An icon handle, destroyed on drop.
#[derive(Debug)]
pub struct Icon(HICON);

impl Drop for Icon {
    fn drop(&mut self) {
        // SAFETY: an icon this module loaded and nobody else destroys.
        unsafe {
            let _ = DestroyIcon(self.0);
        }
    }
}

/// Loads the image of `px` pixels from an `.ico` file (the nearest size
/// the file has, scaled).
pub fn load_icon(path: &Path, px: u32) -> io::Result<Icon> {
    let p = wide(&path.display().to_string());
    // SAFETY: the path lives across the call; the result is an icon handle
    // because IMAGE_ICON was asked for.
    let h = unsafe {
        LoadImageW(
            None,
            PCWSTR(p.as_ptr()),
            IMAGE_ICON,
            px as i32,
            px as i32,
            LR_LOADFROMFILE,
        )
    }
    .map_err(|e| io::Error::other(format!("{}: {e}", path.display())))?;
    Ok(Icon(HICON(h.0)))
}

/// The image of an `.ico` file's bytes nearest to `px` pixels: the
/// smallest one at least that big, else the biggest. Its offset and length
/// in `ico`; `None` when the bytes are not an icon file.
pub fn ico_entry(ico: &[u8], px: u32) -> Option<(usize, usize)> {
    let u16_at = |at: usize| Some(u16::from_le_bytes(ico.get(at..at + 2)?.try_into().ok()?));
    let u32_at = |at: usize| Some(u32::from_le_bytes(ico.get(at..at + 4)?.try_into().ok()?));
    // ICONDIR: reserved 0, type 1 (icon), count.
    if u16_at(0)? != 0 || u16_at(2)? != 1 {
        return None;
    }
    let count = usize::from(u16_at(4)?);
    let mut best: Option<(u32, usize, usize)> = None;
    for i in 0..count {
        // ICONDIRENTRY: width, height (0 is 256), colors, reserved,
        // planes, bit count, bytes in resource, image offset.
        let e = 6 + 16 * i;
        let width = match *ico.get(e)? {
            0 => 256,
            w => u32::from(w),
        };
        let len = u32_at(e + 8)? as usize;
        let offset = u32_at(e + 12)? as usize;
        if len == 0 || offset.checked_add(len)? > ico.len() {
            continue;
        }
        let better = match best {
            None => true,
            Some((b, _, _)) => {
                if b >= px {
                    width >= px && width < b
                } else {
                    width > b
                }
            }
        };
        if better {
            best = Some((width, offset, len));
        }
    }
    best.map(|(_, o, l)| (o, l))
}

/// [`load_icon`] from an `.ico` file's bytes (sysd sends them to an app
/// that draws its own window, whose process cannot read the file).
pub fn load_icon_bytes(ico: &[u8], px: u32) -> io::Result<Icon> {
    use windows::Win32::UI::WindowsAndMessaging::{CreateIconFromResourceEx, LR_DEFAULTCOLOR};
    let (offset, len) =
        ico_entry(ico, px).ok_or_else(|| io::Error::other("the bytes are not an icon file"))?;
    // SAFETY: a slice of the caller's bytes; the function copies what it
    // needs and returns an icon handle owned by the caller.
    let h = unsafe {
        CreateIconFromResourceEx(
            &ico[offset..offset + len],
            true,
            0x0003_0000,
            px as i32,
            px as i32,
            LR_DEFAULTCOLOR,
        )
    }
    .map_err(to_io)?;
    Ok(Icon(h))
}

/// Sets the window's small (caption, Alt+Tab) and big (taskbar) icons.
/// The window keeps using them: they must outlive it.
pub fn set_window_icons(h: Hwnd, small: &Icon, big: &Icon) {
    // SAFETY: icon handles that outlive the window (the caller's promise).
    unsafe {
        SendMessageW(
            h.raw(),
            WM_SETICON,
            Some(WPARAM(ICON_SMALL as usize)),
            Some(LPARAM(small.0.0 as isize)),
        );
        SendMessageW(
            h.raw(),
            WM_SETICON,
            Some(WPARAM(ICON_BIG as usize)),
            Some(LPARAM(big.0.0 as isize)),
        );
    }
}

/// The icon of `px` pixels from an `.ico` file as a premultiplied BGRA
/// bitmap (the splash).
pub fn icon_image(path: &Path, px: u32) -> io::Result<Image> {
    icon_bitmap(&load_icon(path, px)?, px)
}

/// [`icon_image`] from an `.ico` file's bytes.
pub fn icon_image_bytes(ico: &[u8], px: u32) -> io::Result<Image> {
    icon_bitmap(&load_icon_bytes(ico, px)?, px)
}

fn icon_bitmap(icon: &Icon, px: u32) -> io::Result<Image> {
    let mut info = ICONINFO::default();
    // SAFETY: `info` is a valid out pointer; the bitmaps it returns are
    // ours and deleted below.
    unsafe { GetIconInfo(icon.0, &mut info) }.map_err(to_io)?;
    let color = info.hbmColor;
    let mask = info.hbmMask;
    let r = if color.is_invalid() {
        Err(io::Error::other("a monochrome icon"))
    } else {
        bitmap_bgra(color, px)
    };
    // SAFETY: the bitmaps GetIconInfo created, not used after this.
    unsafe {
        if !color.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(color.0));
        }
        if !mask.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(mask.0));
        }
    }
    let mut bgra = r?;
    // Icons without an alpha channel (all zero) are opaque.
    let opaque = bgra.chunks_exact(4).all(|p| p[3] == 0);
    for p in bgra.chunks_exact_mut(4) {
        if opaque {
            p[3] = 255;
        } else {
            let a = u32::from(p[3]);
            for c in &mut p[..3] {
                *c = ((u32::from(*c) * a + 127) / 255) as u8;
            }
        }
    }
    Ok(Image {
        width: px,
        height: px,
        bgra,
    })
}

fn bitmap_bgra(bm: HBITMAP, px: u32) -> io::Result<Vec<u8>> {
    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: px as i32,
            // Top-down rows.
            biHeight: -(px as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut out = vec![0u8; (px * px * 4) as usize];
    // SAFETY: the screen DC is released below; `out` holds `px` rows of
    // `px` 32-bit pixels, the format `bmi` asks for.
    unsafe {
        let dc = GetDC(None);
        let n = GetDIBits(
            dc,
            bm,
            0,
            px,
            Some(out.as_mut_ptr() as *mut c_void),
            &mut bmi,
            DIB_RGB_COLORS,
        );
        ReleaseDC(None, dc);
        if n != px as i32 {
            return Err(io::Error::other("cannot read the icon's pixels"));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An `.ico` file with one 32-bit image per size, each filled with
    /// `bgra`.
    fn ico(sizes: &[u32], bgra: [u8; 4]) -> Vec<u8> {
        let mut images = Vec::new();
        for &px in sizes {
            let mut img = Vec::new();
            img.extend_from_slice(&40u32.to_le_bytes());
            img.extend_from_slice(&(px as i32).to_le_bytes());
            img.extend_from_slice(&(2 * px as i32).to_le_bytes());
            img.extend_from_slice(&1u16.to_le_bytes());
            img.extend_from_slice(&32u16.to_le_bytes());
            img.extend_from_slice(&[0u8; 24]);
            for _ in 0..px * px {
                img.extend_from_slice(&bgra);
            }
            let mask_row = px.div_ceil(32) * 4;
            img.extend(std::iter::repeat_n(0u8, (mask_row * px) as usize));
            images.push((px, img));
        }
        let mut out = Vec::new();
        out.extend_from_slice(&[0, 0, 1, 0]);
        out.extend_from_slice(&(images.len() as u16).to_le_bytes());
        let mut offset = 6 + 16 * images.len();
        for (px, img) in &images {
            let w = if *px >= 256 { 0 } else { *px as u8 };
            out.extend_from_slice(&[w, w, 0, 0]);
            out.extend_from_slice(&1u16.to_le_bytes());
            out.extend_from_slice(&32u16.to_le_bytes());
            out.extend_from_slice(&(img.len() as u32).to_le_bytes());
            out.extend_from_slice(&(offset as u32).to_le_bytes());
            offset += img.len();
        }
        for (_, img) in &images {
            out.extend_from_slice(img);
        }
        out
    }

    #[test]
    fn the_nearest_icon_image_at_least_as_big_is_chosen() {
        let f = ico(&[16, 48, 32], [0, 0, 255, 255]);
        let size_at = |px| {
            let (o, _) = ico_entry(&f, px).unwrap();
            u32::from_le_bytes(f[o + 4..o + 8].try_into().unwrap())
        };
        assert_eq!(size_at(16), 16);
        assert_eq!(size_at(20), 32);
        assert_eq!(size_at(32), 32);
        assert_eq!(size_at(40), 48);
        // Bigger than any: the biggest.
        assert_eq!(size_at(256), 48);
    }

    #[test]
    fn bytes_that_are_not_an_icon_file_are_refused() {
        assert_eq!(ico_entry(b"", 16), None);
        assert_eq!(ico_entry(b"\x89PNG\r\n\x1a\n", 16), None);
        // An entry pointing past the end is skipped.
        let mut f = ico(&[16], [0, 0, 0, 255]);
        f.truncate(f.len() - 10);
        assert_eq!(ico_entry(&f, 16), None);
        assert!(load_icon_bytes(b"nope", 16).is_err());
    }

    #[test]
    fn an_icon_loads_from_bytes_with_its_pixels() {
        let f = ico(&[32], [0x30, 0x60, 0x90, 0xFF]);
        let img = icon_image_bytes(&f, 32).unwrap();
        assert_eq!((img.width, img.height), (32, 32));
        assert_eq!(&img.bgra[..4], &[0x30, 0x60, 0x90, 0xFF]);
    }
}
