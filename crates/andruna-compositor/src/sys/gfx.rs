//! Direct3D, Direct2D and DirectComposition objects of the compositor:
//! one device set per compositor thread, one visual tree per window.
//!
//! The tree of a window:
//!
//! ```text
//! root
//!  ├─ content   offset and scale of the app's area (letterbox, size compat)
//!  │   └─ one visual per Android surface, in z order, each showing a
//!  │      composition surface the app process presents to; below an
//!  │      opaque surface and its children, its backing (ADR 0120)
//!  ├─ splash    the app icon on the app's background until the first frame
//!  ├─ caption   back button and title, drawn with Direct2D
//!  └─ bar       the bottom bar (ADR 0145): back button and location
//!               indicator, drawn with Direct2D
//! ```

use std::io;

use windows::Win32::Foundation::{HANDLE, HMODULE, POINT};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
    ID3D11Multithread,
};
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::core::{IUnknown, Interface, w};
use windows_numerics::Matrix3x2;

use super::shm::Handle;
use super::win::Hwnd;
use crate::geom::{Rect, Size};

fn to_io(e: windows::core::Error) -> io::Error {
    io::Error::other(e)
}

/// A color as 0xRRGGBB.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb(pub u32);

impl Rgb {
    fn f(self, alpha: f32) -> D2D1_COLOR_F {
        let c = |s: u32| ((self.0 >> s) & 0xFF) as f32 / 255.0;
        D2D1_COLOR_F {
            r: c(16) * alpha,
            g: c(8) * alpha,
            b: c(0) * alpha,
            a: alpha,
        }
    }

    /// Relative luminance (sRGB, approximate), 0..1.
    pub fn luminance(self) -> f32 {
        let c = |s: u32| {
            let v = ((self.0 >> s) & 0xFF) as f32 / 255.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * c(16) + 0.7152 * c(8) + 0.0722 * c(0)
    }

    /// The WCAG 2 contrast ratio of two colors, 1..21.
    pub fn contrast(self, other: Rgb) -> f32 {
        let (a, b) = (self.luminance(), other.luminance());
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    /// Text and glyphs on this background: white or black, whichever has
    /// the higher contrast with it (WCAG 2; white on a tie).
    pub fn foreground(self) -> Rgb {
        let (white, black) = (Rgb(0xFF_FFFF), Rgb(0));
        if self.contrast(white) >= self.contrast(black) {
            white
        } else {
            black
        }
    }
}

/// An image in premultiplied BGRA, rows of `width * 4` bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// The device objects of a compositor thread.
pub struct Gfx {
    pub d3d: ID3D11Device,
    _d2d: ID2D1Device,
    dcomp: IDCompositionDesktopDevice,
    dwrite: IDWriteFactory,
    pub warp: bool,
    /// The content of opaque surfaces' backings.
    black: std::cell::OnceCell<IDCompositionSurface>,
    /// The device's lock, held across each drawing and commit when the
    /// device is shared with another user (ANGLE in an app process).
    shared: Option<ID3D11Multithread>,
}

/// Holds a shared device's lock until dropped.
struct DeviceLock<'a>(Option<&'a ID3D11Multithread>);

impl Drop for DeviceLock<'_> {
    fn drop(&mut self) {
        if let Some(m) = self.0 {
            // SAFETY: pairs the `Enter` of `Gfx::lock` on this thread.
            unsafe { m.Leave() }
        }
    }
}

/// DirectComposition frees what a batch refers to only when a later batch is
/// committed: without this the composition device, the composition objects
/// and, when it is not shared, the Direct3D device stay for the life of the
/// process.
impl Drop for Gfx {
    fn drop(&mut self) {
        drop(self.black.take());
        let _ = self.commit();
    }
}

impl Gfx {
    /// Creates the devices on the default adapter (WARP when there is no
    /// hardware device, as on some CI machines).
    pub fn new() -> io::Result<Gfx> {
        Gfx::on(None)
    }

    /// Creates the devices on `shared` (a device with BGRA support another
    /// user of this process draws with too, and whether it is WARP), or on
    /// a device of their own when there is none or it was removed. On a
    /// shared device, multithread protection is turned on and the device's
    /// lock is held across each Direct2D drawing and each commit, so the
    /// other user's calls on the immediate context do not interleave with
    /// Direct2D's (ADR 0172).
    pub fn on(shared: Option<(ID3D11Device, bool)>) -> io::Result<Gfx> {
        // SAFETY: a COM call on a live device.
        let shared = shared.filter(|(d, _)| unsafe { d.GetDeviceRemovedReason() }.is_ok());
        let lock = match &shared {
            Some((d, _)) => {
                let mt: ID3D11Multithread = d.cast().map_err(to_io)?;
                // SAFETY: a COM call; protection only adds locking.
                unsafe {
                    let _ = mt.SetMultithreadProtected(true);
                }
                Some(mt)
            }
            None => None,
        };
        let (d3d, warp) = match shared {
            Some(s) => s,
            None => create_d3d()?,
        };
        // SAFETY: COM calls on freshly created objects with valid
        // arguments.
        unsafe {
            let dxgi: IDXGIDevice = d3d.cast().map_err(to_io)?;
            let factory: ID2D1Factory1 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).map_err(to_io)?;
            let d2d = factory.CreateDevice(&dxgi).map_err(to_io)?;
            let dcomp: IDCompositionDesktopDevice =
                DCompositionCreateDevice2(&d2d).map_err(to_io)?;
            let dwrite: IDWriteFactory =
                DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).map_err(to_io)?;
            Ok(Gfx {
                d3d,
                _d2d: d2d.cast().map_err(to_io)?,
                dcomp,
                dwrite,
                warp,
                black: std::cell::OnceCell::new(),
                shared: lock,
            })
        }
    }

    /// Whether the device is shared with another user of the process.
    pub fn shared(&self) -> bool {
        self.shared.is_some()
    }

    /// Takes the shared device's lock (recursive), if the device is shared.
    fn lock(&self) -> DeviceLock<'_> {
        if let Some(m) = &self.shared {
            // SAFETY: a COM call; `DeviceLock` leaves on this thread.
            unsafe { m.Enter() }
        }
        DeviceLock(self.shared.as_ref())
    }

    /// Applies all changes made since the last commit.
    pub fn commit(&self) -> io::Result<()> {
        let _lock = self.lock();
        // SAFETY: a COM call without arguments.
        unsafe { self.dcomp.Commit() }.map_err(to_io)
    }

    /// The compositor's frame statistics (last frame time and the refresh
    /// period, in performance counter units).
    pub fn frame_statistics(&self) -> Option<(i64, i64, i64)> {
        // SAFETY: a COM call returning a struct.
        let s = unsafe { self.dcomp.GetFrameStatistics() }.ok()?;
        let period = if s.currentCompositionRate.Numerator == 0 {
            0
        } else {
            s.timeFrequency * s.currentCompositionRate.Denominator as i64
                / s.currentCompositionRate.Numerator as i64
        };
        Some((s.lastFrameTime, s.nextEstimatedFrameTime, period))
    }

    /// A target on a capture host window, for [`WindowTree::show_in`].
    pub fn capture_target(&self, hwnd: Hwnd) -> io::Result<CaptureTarget> {
        // SAFETY: a COM call with a window of this thread.
        let target = unsafe { self.dcomp.CreateTargetForHwnd(hwnd.raw(), true) }.map_err(to_io)?;
        Ok(CaptureTarget { target })
    }

    pub fn create_tree(&self, hwnd: Hwnd) -> io::Result<WindowTree> {
        // SAFETY: COM calls with valid arguments; `hwnd` belongs to this
        // thread.
        unsafe {
            let target = self
                .dcomp
                // Not topmost: child windows of the task window (an app's
                // WebViews, ADR 0116) show above the composed content.
                .CreateTargetForHwnd(hwnd.raw(), false)
                .map_err(to_io)?;
            let root = self.dcomp.CreateVisual().map_err(to_io)?;
            let content = self.dcomp.CreateVisual().map_err(to_io)?;
            let caption = self.dcomp.CreateVisual().map_err(to_io)?;
            let bar = self.dcomp.CreateVisual().map_err(to_io)?;
            // With no reference visual, `insertabove == false` puts the
            // new visual on top of its siblings.
            root.AddVisual(&content, false, None).map_err(to_io)?;
            root.AddVisual(&caption, false, None).map_err(to_io)?;
            root.AddVisual(&bar, false, None).map_err(to_io)?;
            target.SetRoot(&root).map_err(to_io)?;
            let clip = self.dcomp.CreateRectangleClip().map_err(to_io)?;
            content.SetClip(&clip).map_err(to_io)?;
            Ok(WindowTree {
                target,
                root,
                content,
                clip,
                caption,
                caption_surface: None,
                bar,
                bar_surface: None,
                splash: None,
            })
        }
    }

    fn surface(&self, size: Size) -> io::Result<IDCompositionSurface> {
        let _lock = self.lock();
        // SAFETY: a COM call with valid arguments.
        unsafe {
            self.dcomp.CreateSurface(
                size.width.max(1) as u32,
                size.height.max(1) as u32,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_ALPHA_MODE_PREMULTIPLIED,
            )
        }
        .map_err(to_io)
    }

    /// Draws into a composition surface with Direct2D.
    fn draw(
        &self,
        surface: &IDCompositionSurface,
        f: impl FnOnce(&ID2D1DeviceContext) -> windows::core::Result<()>,
    ) -> io::Result<()> {
        let mut offset = POINT::default();
        let _lock = self.lock();
        // SAFETY: BeginDraw/EndDraw bracket the drawing; the context is
        // used only between them. `offset` is a valid out pointer.
        unsafe {
            let dc: ID2D1DeviceContext = surface.BeginDraw(None, &mut offset).map_err(to_io)?;
            dc.SetTransform(&Matrix3x2::translation(offset.x as f32, offset.y as f32));
            let r = f(&dc);
            surface.EndDraw().map_err(to_io)?;
            r.map_err(to_io)
        }
    }

    fn text_format(
        &self,
        family: windows::core::PCWSTR,
        size: f32,
    ) -> io::Result<IDWriteTextFormat> {
        // SAFETY: COM calls with valid strings.
        unsafe {
            let f = self
                .dwrite
                .CreateTextFormat(
                    family,
                    None,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!(""),
                )
                .map_err(to_io)?;
            let _ = f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            Ok(f)
        }
    }

    /// A composition surface of `size` for a chrome visual, reused while
    /// the size stays.
    fn chrome_surface(
        &self,
        visual: &IDCompositionVisual2,
        slot: &mut Option<(IDCompositionSurface, Size)>,
        size: Size,
    ) -> io::Result<IDCompositionSurface> {
        if let Some((s, sz)) = slot
            && *sz == size
        {
            return Ok(s.clone());
        }
        let s = self.surface(size)?;
        // SAFETY: COM call with a valid surface.
        unsafe { visual.SetContent(&s) }.map_err(to_io)?;
        *slot = Some((s.clone(), size));
        Ok(s)
    }

    /// Draws the caption: the background (the app's color, or nothing so
    /// the backdrop shows), the back button (and the location indicator
    /// when there is no bottom bar) and the title. `buttons` is where DWM's
    /// caption buttons are; the background stops there so they stay
    /// visible.
    pub fn draw_caption(&self, tree: &mut WindowTree, c: &Caption) -> io::Result<()> {
        let size = Size::new(c.width.max(1), c.height.max(1));
        let surface = self.chrome_surface(&tree.caption, &mut tree.caption_surface, size)?;
        let scale = c.dpi as f32 / 96.0;
        let glyph = self.glyph_format(scale)?;
        let title_format = self.text_format(w!("Segoe UI Variable Text"), 12.0 * scale)?;
        let title: Vec<u16> = c.title.encode_utf16().collect();
        if c.rtl {
            // SAFETY: a COM call without pointers. The title starts at the
            // right.
            let _ =
                unsafe { title_format.SetReadingDirection(DWRITE_READING_DIRECTION_RIGHT_TO_LEFT) };
        }
        let (title_left, title_right) = c.title_span(scale);
        self.draw(&surface, |dc| {
            // SAFETY: drawing calls on a context inside BeginDraw/EndDraw.
            unsafe {
                dc.Clear(Some(&D2D1_COLOR_F::default()));
                if let Some(bg) = c.background {
                    let b = dc.CreateSolidColorBrush(&bg.f(1.0), None)?;
                    let (left, right) = if c.rtl {
                        (c.buttons.1.max(0), c.width)
                    } else {
                        (0, c.buttons.0.min(c.width))
                    };
                    dc.FillRectangle(
                        &D2D_RECT_F {
                            left: left as f32,
                            top: 0.0,
                            right: right as f32,
                            bottom: c.height as f32,
                        },
                        &b,
                    );
                }
                for g in &c.glyphs {
                    draw_glyph(dc, &glyph, g, c.foreground, 0)?;
                }
                let fg = dc.CreateSolidColorBrush(&c.foreground.f(1.0), None)?;
                let title_rect = D2D_RECT_F {
                    left: title_left,
                    top: 0.0,
                    right: title_right,
                    bottom: c.height as f32,
                };
                dc.DrawText(
                    &title,
                    &title_format,
                    &title_rect,
                    &fg,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }
            Ok(())
        })
    }

    /// Draws the bottom bar (ADR 0145), or removes it (`None`). Its
    /// background is the caption's: the app's color, or nothing so the
    /// window's backdrop shows; a hairline separates it from the app.
    pub fn draw_bar(&self, tree: &mut WindowTree, bar: Option<&Bar>) -> io::Result<()> {
        let Some(b) = bar else {
            if tree.bar_surface.take().is_some() {
                // SAFETY: COM call without content.
                unsafe { tree.bar.SetContent(None::<&IUnknown>) }.map_err(to_io)?;
            }
            return Ok(());
        };
        let size = Size::new(b.width.max(1), b.height.max(1));
        let surface = self.chrome_surface(&tree.bar, &mut tree.bar_surface, size)?;
        // SAFETY: COM call with a valid offset.
        unsafe { tree.bar.SetOffsetY2(b.top as f32) }.map_err(to_io)?;
        let scale = b.dpi as f32 / 96.0;
        let glyph = self.glyph_format(scale)?;
        self.draw(&surface, |dc| {
            // SAFETY: drawing calls on a context inside BeginDraw/EndDraw.
            unsafe {
                dc.Clear(Some(&D2D1_COLOR_F::default()));
                if let Some(bg) = b.background {
                    let brush = dc.CreateSolidColorBrush(&bg.f(1.0), None)?;
                    dc.FillRectangle(
                        &D2D_RECT_F {
                            left: 0.0,
                            top: 0.0,
                            right: b.width as f32,
                            bottom: b.height as f32,
                        },
                        &brush,
                    );
                }
                let line = dc.CreateSolidColorBrush(&b.foreground.f(0.1), None)?;
                dc.FillRectangle(
                    &D2D_RECT_F {
                        left: 0.0,
                        top: 0.0,
                        right: b.width as f32,
                        bottom: scale.round().max(1.0),
                    },
                    &line,
                );
                for g in &b.glyphs {
                    draw_glyph(dc, &glyph, g, b.foreground, b.top)?;
                }
            }
            Ok(())
        })
    }

    /// The icon font of the chrome's buttons at a scale.
    fn glyph_format(&self, scale: f32) -> io::Result<IDWriteTextFormat> {
        let f = self.text_format(w!("Segoe Fluent Icons"), 10.0 * scale)?;
        // SAFETY: a COM call on a valid object.
        unsafe {
            let _ = f.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
        }
        Ok(f)
    }

    /// Shows the splash: the app's icon centered on its background color,
    /// on a disc of `icon_background` when given (the icon then fills two
    /// thirds of it, as on Android), covering the content area.
    pub fn show_splash(
        &self,
        tree: &mut WindowTree,
        area: Rect,
        background: Rgb,
        icon_background: Option<Rgb>,
        icon: Option<&Image>,
        icon_px: i32,
    ) -> io::Result<()> {
        // SAFETY: COM calls with valid arguments.
        unsafe {
            let (visual, effect) = match &tree.splash {
                Some((v, e, _)) => (v.clone(), e.clone()),
                None => {
                    let v = self.dcomp.CreateVisual().map_err(to_io)?;
                    let e = self.dcomp.CreateEffectGroup().map_err(to_io)?;
                    v.SetEffect(&e).map_err(to_io)?;
                    tree.root
                        .AddVisual(&v, false, &tree.caption)
                        .map_err(to_io)?;
                    (v, e)
                }
            };
            let surface = self.surface(area.size())?;
            let bitmap = |dc: &ID2D1DeviceContext| -> windows::core::Result<Option<ID2D1Bitmap1>> {
                let Some(i) = icon else { return Ok(None) };
                let props = D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                    },
                    dpiX: 96.0,
                    dpiY: 96.0,
                    ..Default::default()
                };
                dc.CreateBitmap(
                    D2D_SIZE_U {
                        width: i.width,
                        height: i.height,
                    },
                    Some(i.bgra.as_ptr() as *const _),
                    i.width * 4,
                    &props,
                )
                .map(Some)
            };
            self.draw(&surface, |dc| {
                dc.Clear(Some(&background.f(1.0)));
                let disc = Rect::new(0, 0, area.width(), area.height())
                    .center(Size::new(icon_px, icon_px));
                let mut icon_px = icon_px;
                if let Some(c) = icon_background {
                    let brush = dc.CreateSolidColorBrush(&c.f(1.0), None)?;
                    let radius = icon_px as f32 / 2.0;
                    dc.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: windows_numerics::Vector2 {
                                X: disc.left as f32 + radius,
                                Y: disc.top as f32 + radius,
                            },
                            radiusX: radius,
                            radiusY: radius,
                        },
                        &brush,
                    );
                    icon_px = icon_px * 2 / 3;
                }
                if let Some(b) = bitmap(dc)? {
                    let r = Rect::new(0, 0, area.width(), area.height())
                        .center(Size::new(icon_px, icon_px));
                    dc.DrawBitmap(
                        &b,
                        Some(&D2D_RECT_F {
                            left: r.left as f32,
                            top: r.top as f32,
                            right: r.right as f32,
                            bottom: r.bottom as f32,
                        }),
                        1.0,
                        D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                        None,
                        None,
                    );
                }
                Ok(())
            })?;
            visual.SetContent(&surface).map_err(to_io)?;
            visual.SetOffsetX2(area.left as f32).map_err(to_io)?;
            visual.SetOffsetY2(area.top as f32).map_err(to_io)?;
            effect.SetOpacity2(1.0).map_err(to_io)?;
            tree.splash = Some((visual, effect, false));
        }
        Ok(())
    }

    /// Fades the splash out over `ms` milliseconds.
    pub fn fade_splash(&self, tree: &mut WindowTree, ms: u32) -> io::Result<()> {
        let Some((_, effect, fading)) = &mut tree.splash else {
            return Ok(());
        };
        if *fading {
            return Ok(());
        }
        *fading = true;
        let secs = ms as f64 / 1000.0;
        // SAFETY: COM calls with valid arguments.
        unsafe {
            let a = self.dcomp.CreateAnimation().map_err(to_io)?;
            a.AddCubic(0.0, 1.0, (-1.0 / secs) as f32, 0.0, 0.0)
                .map_err(to_io)?;
            a.End(secs, 0.0).map_err(to_io)?;
            effect.SetOpacity(&a).map_err(to_io)?;
        }
        Ok(())
    }

    /// Removes the splash visual (after its fade).
    pub fn remove_splash(&self, tree: &mut WindowTree) {
        if let Some((v, _, _)) = tree.splash.take() {
            // SAFETY: the visual is a child of the root.
            unsafe {
                let _ = tree.root.RemoveVisual(&v);
            }
        }
    }
}

/// A Direct3D 11 device on the default adapter (WARP if none); the bool
/// is true for WARP.
pub fn create_d3d() -> io::Result<(ID3D11Device, bool)> {
    let mut last = None;
    for (driver, warp) in [
        (D3D_DRIVER_TYPE_HARDWARE, false),
        (D3D_DRIVER_TYPE_WARP, true),
    ] {
        let mut d = None;
        // SAFETY: valid out pointer; no adapter or software module.
        let r = unsafe {
            D3D11CreateDevice(
                None,
                driver,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut d),
                None,
                None,
            )
        };
        match (r, d) {
            (Ok(()), Some(d)) => return Ok((d, warp)),
            (Err(e), _) => last = Some(e),
            _ => {}
        }
    }
    Err(last.map_or_else(|| io::Error::other("no Direct3D 11 device"), to_io))
}

/// What the caption shows.
#[derive(Clone, Debug, PartialEq)]
pub struct Caption {
    pub width: i32,
    pub height: i32,
    pub dpi: u32,
    pub background: Option<Rgb>,
    pub foreground: Rgb,
    pub title: String,
    /// The buttons (back, report, and the location indicator without a
    /// bottom bar), in client coordinates.
    pub glyphs: Vec<Glyph>,
    /// Where DWM's caption buttons start and end.
    pub buttons: (i32, i32),
    /// Mirrored: DWM's buttons at the left, the title from the right.
    pub rtl: bool,
}

impl Caption {
    /// Where the title may be: between the back button, and the report
    /// button, the location indicator or DWM's buttons.
    fn title_span(&self, scale: f32) -> (f32, f32) {
        let gap = 8.0 * scale;
        let is_back = |g: &Glyph| matches!(g.glyph, GLYPH_BACK | GLYPH_BACK_RTL);
        let back = self.glyphs.iter().find(|g| is_back(g));
        // The others stand beside DWM's buttons.
        let others = || {
            self.glyphs
                .iter()
                .filter(move |g| !is_back(g))
                .map(|g| g.rect)
        };
        if self.rtl {
            let left = others().fold(self.buttons.1, |x, r| x.max(r.right));
            let right = back.map_or(self.width, |g| g.rect.left);
            (left as f32 + 8.0, right as f32 - gap)
        } else {
            let left = back.map_or(0, |g| g.rect.right);
            let right = others().fold(self.buttons.0, |x, r| x.min(r.left));
            (left as f32 + gap, (right - 8).max(0) as f32)
        }
    }

    /// Fills where DWM's caption buttons are with the caption's color, in
    /// a picture of the window's client area composed away from its
    /// window (a minimized window's, ADR 0164): the caption stops where
    /// the buttons start ([`DeviceGfx::draw_caption`]) and DWM draws them
    /// only on the window itself, so that part would be black. The
    /// buttons keep their distance from their edge at any width.
    /// Nothing changes without a caption color (the backdrop shows there).
    pub fn fill_buttons_area(&self, img: &mut Image) {
        let Some(bg) = self.background else {
            return;
        };
        let columns = if self.rtl {
            0..(self.buttons.1.max(0) as u32).min(img.width)
        } else {
            let from_right = (self.width - self.buttons.0).max(0) as u32;
            img.width.saturating_sub(from_right)..img.width
        };
        let rows = (self.height.max(0) as u32).min(img.height);
        let px = [bg.0 as u8, (bg.0 >> 8) as u8, (bg.0 >> 16) as u8, 0xFF];
        for y in 0..rows {
            for x in columns.clone() {
                let i = ((y * img.width + x) * 4) as usize;
                img.bgra[i..i + 4].copy_from_slice(&px);
            }
        }
    }
}

/// The back arrow (Segoe Fluent Icons).
pub const GLYPH_BACK: char = '\u{E72B}';
/// The arrow pointing right: the back button of a right-to-left window.
pub const GLYPH_BACK_RTL: char = '\u{E72A}';
/// The location pin.
pub const GLYPH_LOCATION: char = '\u{E81D}';
/// The bug: "Report a problem", as in the manager.
pub const GLYPH_REPORT: char = '\u{EBE8}';
/// The page between two arrows: "Fit to window".
pub const GLYPH_FIT: char = '\u{E9A6}';

/// A chrome button drawn as an icon.
#[derive(Clone, Debug, PartialEq)]
pub struct Glyph {
    /// In client coordinates.
    pub rect: Rect,
    pub glyph: char,
    pub hover: bool,
    pub pressed: bool,
    /// The icon's color instead of the foreground (the indicator's
    /// accent).
    pub color: Option<Rgb>,
}

/// What the bottom bar shows (ADR 0145).
#[derive(Clone, Debug, PartialEq)]
pub struct Bar {
    /// Its top in the client, and its size.
    pub top: i32,
    pub width: i32,
    pub height: i32,
    pub dpi: u32,
    pub background: Option<Rgb>,
    pub foreground: Rgb,
    pub glyphs: Vec<Glyph>,
}

/// Draws a chrome button: the hover or pressed fill, then the icon; `top`
/// is the drawing surface's top in the client.
///
/// # Safety
/// `dc` is inside BeginDraw/EndDraw.
unsafe fn draw_glyph(
    dc: &ID2D1DeviceContext,
    format: &IDWriteTextFormat,
    g: &Glyph,
    fg: Rgb,
    top: i32,
) -> windows::core::Result<()> {
    let r = D2D_RECT_F {
        left: g.rect.left as f32,
        top: (g.rect.top - top) as f32,
        right: g.rect.right as f32,
        bottom: (g.rect.bottom - top) as f32,
    };
    let mut buf = [0u16; 2];
    let text: &[u16] = g.glyph.encode_utf16(&mut buf);
    // SAFETY: the caller is inside BeginDraw/EndDraw.
    unsafe {
        if g.hover || g.pressed {
            let a = if g.pressed { 0.05 } else { 0.09 };
            let fill = dc.CreateSolidColorBrush(&fg.f(a), None)?;
            dc.FillRectangle(&r, &fill);
        }
        let alpha = if g.pressed { 0.6 } else { 1.0 };
        let brush = dc.CreateSolidColorBrush(&g.color.unwrap_or(fg).f(alpha), None)?;
        dc.DrawText(
            text,
            format,
            &r,
            &brush,
            D2D1_DRAW_TEXT_OPTIONS_NONE,
            DWRITE_MEASURING_MODE_NATURAL,
        );
    }
    Ok(())
}

/// The visual tree of one window.
pub struct WindowTree {
    target: IDCompositionTarget,
    root: IDCompositionVisual2,
    content: IDCompositionVisual2,
    clip: IDCompositionRectangleClip,
    caption: IDCompositionVisual2,
    caption_surface: Option<(IDCompositionSurface, Size)>,
    bar: IDCompositionVisual2,
    bar_surface: Option<(IDCompositionSurface, Size)>,
    splash: Option<(IDCompositionVisual2, IDCompositionEffectGroup, bool)>,
}

impl WindowTree {
    /// Places the app's area: offset in the client, scale of app pixels.
    /// The app's window starts below the caption (ADR 0163); pixels an
    /// app's surface puts above it (client rows above `caption_px`, such
    /// as a popup moved above the window's top) are hidden, so nothing of
    /// the app is drawn in the title bar (`None` would let them show).
    /// The app's pixels below `bottom_px` (the bottom bar's top) are
    /// hidden too: the bar is outside the app's window (ADR 0145).
    pub fn set_content(
        &self,
        rect: Rect,
        scale: f32,
        caption_px: Option<i32>,
        bottom_px: Option<i32>,
    ) -> io::Result<()> {
        let top = caption_px.map_or(-1e6, |c| (c - rect.top) as f32 / scale);
        let bottom = bottom_px.map_or(1e6, |b| (b - rect.top) as f32 / scale);
        let m = Matrix3x2 {
            M11: scale,
            M12: 0.0,
            M21: 0.0,
            M22: scale,
            M31: rect.left as f32,
            M32: rect.top as f32,
        };
        // SAFETY: COM calls with valid arguments.
        unsafe {
            self.content.SetTransform2(&m).map_err(to_io)?;
            self.clip.SetLeft2(-1e6).map_err(to_io)?;
            self.clip.SetRight2(1e6).map_err(to_io)?;
            self.clip.SetBottom2(bottom).map_err(to_io)?;
            self.clip.SetTop2(top).map_err(to_io)?;
            self.content
                .SetBitmapInterpolationMode(if scale == 1.0 {
                    DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR
                } else {
                    DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR
                })
                .map_err(to_io)?;
        }
        Ok(())
    }

    /// Re-adds the surface visuals in z order (bottom first).
    pub fn set_surfaces(&self, layers: &[Layer]) -> io::Result<()> {
        // SAFETY: COM calls with valid visuals.
        unsafe {
            self.content.RemoveAllVisuals().map_err(to_io)?;
            for l in layers {
                let v = match l {
                    Layer::Backing(s) => match &s.backing {
                        Some(b) => b,
                        None => continue,
                    },
                    Layer::Content(s) => &s.visual,
                    Layer::Dim(d) => &d.visual,
                };
                // On top of the ones added before.
                self.content.AddVisual(v, false, None).map_err(to_io)?;
            }
        }
        Ok(())
    }

    pub fn has_splash(&self) -> bool {
        self.splash.is_some()
    }

    /// Shows the window's content in `host` instead of its own window
    /// (a minimized window's content composed off screen, ADR 0164), or
    /// back in its window with `None`. A visual is the root of one target
    /// at a time.
    pub fn show_in(&self, host: Option<&CaptureTarget>) -> io::Result<()> {
        // SAFETY: COM calls with valid visuals and targets.
        unsafe {
            match host {
                Some(h) => {
                    self.target
                        .SetRoot(None::<&IDCompositionVisual>)
                        .map_err(to_io)?;
                    h.target.SetRoot(&self.root).map_err(to_io)?;
                }
                None => self.target.SetRoot(&self.root).map_err(to_io)?,
            }
        }
        Ok(())
    }
}

/// A DirectComposition target on a capture host window
/// ([`super::win::create_capture_host`]).
pub struct CaptureTarget {
    target: IDCompositionTarget,
}

impl CaptureTarget {
    /// Leaves the target empty (the content went back to its window).
    pub fn clear(&self) -> io::Result<()> {
        // SAFETY: a COM call; no visual.
        unsafe { self.target.SetRoot(None::<&IDCompositionVisual>) }.map_err(to_io)
    }
}

/// One entry of a window's surface stack ([`WindowTree::set_surfaces`]).
#[derive(Clone, Copy)]
pub enum Layer<'a> {
    /// An opaque surface's backing (ADR 0120): opaque black where the
    /// surface's buffer is shown. Producers present premultiplied alpha;
    /// over black that shows exactly what ignoring alpha shows, and a
    /// child surface stacked between the backing and the surface shows
    /// through the surface's transparent pixels (a `SurfaceView`'s hole).
    Backing(&'a SurfaceVisual),
    Content(&'a SurfaceVisual),
    /// The task's dim layer (`FLAG_DIM_BEHIND`), below the window that
    /// dims.
    Dim(&'a DimVisual),
}

/// Half the side of the dim layer, in app pixels around the content's
/// origin: more than any app area, so it covers all of it (the content's
/// clip and the window's client area bound it).
const DIM_EXTENT: f32 = 32768.0;

/// The dim layer of a task window: black over the whole app area at the
/// dimming window's `dimAmount` (WindowManager's dim layer).
pub struct DimVisual {
    visual: IDCompositionVisual2,
    effect: IDCompositionEffectGroup,
    amount: std::cell::Cell<f32>,
}

impl DimVisual {
    /// The dim's opacity (0 to 1).
    pub fn set_amount(&self, amount: f32) -> io::Result<()> {
        let a = amount.clamp(0.0, 1.0);
        if self.amount.get() == a {
            return Ok(());
        }
        // SAFETY: a COM call with a plain value.
        unsafe { self.effect.SetOpacity2(a) }.map_err(to_io)?;
        self.amount.set(a);
        Ok(())
    }

    /// The opacity set last.
    pub fn amount(&self) -> f32 {
        self.amount.get()
    }
}

/// Where a surface's buffer is shown, in app pixels of the content area.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Place {
    x: i32,
    y: i32,
    /// For bottom-up content, the buffer height it is flipped over.
    flip: Option<u32>,
    /// Buffer pixels to app pixels.
    scale: (f32, f32),
    /// The part of the buffer shown (top-down buffer pixels).
    crop: Option<Rect>,
    /// The buffer size (what the backing covers).
    size: (u32, u32),
}

/// A visual showing a composition surface.
pub struct SurfaceVisual {
    visual: IDCompositionVisual2,
    handle: Handle,
    _content: IUnknown,
    clip: IDCompositionRectangleClip,
    /// The opaque backing of an opaque surface (ADR 0120).
    backing: Option<IDCompositionVisual2>,
    /// The surface's opacity, made at the first opacity below 1.
    effect: std::cell::RefCell<Option<IDCompositionEffectGroup>>,
    place: std::cell::Cell<Place>,
}

/// The transform that places a surface at (`x`, `y`), scaled by `scale`
/// and, for bottom-up content of `flip` rows (OpenGL row order), shown
/// upright: row 0 of the buffer lands at the bottom.
pub fn surface_transform(x: i32, y: i32, flip: Option<u32>, scale: (f32, f32)) -> Matrix3x2 {
    let (sx, sy) = scale;
    match flip {
        None => Matrix3x2 {
            M11: sx,
            M12: 0.0,
            M21: 0.0,
            M22: sy,
            M31: x as f32,
            M32: y as f32,
        },
        Some(h) => Matrix3x2 {
            M11: sx,
            M12: 0.0,
            M21: 0.0,
            M22: -sy,
            M31: x as f32,
            M32: y as f32 + sy * h as f32,
        },
    }
}

/// The clip of a surface's visual, in its buffer's own coordinates
/// (DirectComposition transforms a clip with the visual): the crop, given
/// top-down, flipped over the buffer height for bottom-up content.
pub fn surface_clip(crop: Option<Rect>, flip: Option<u32>) -> (f32, f32, f32, f32) {
    match crop {
        None => (-1e6, -1e6, 1e6, 1e6),
        Some(c) => match flip {
            None => (c.left as f32, c.top as f32, c.right as f32, c.bottom as f32),
            Some(h) => (
                c.left as f32,
                h as f32 - c.bottom as f32,
                c.right as f32,
                h as f32 - c.top as f32,
            ),
        },
    }
}

/// Where the backing goes: the shown part of the buffer in app pixels
/// (left, top, width, height).
fn backing_rect(p: &Place) -> (f32, f32, f32, f32) {
    let (w, h) = (p.size.0 as i32, p.size.1 as i32);
    let full = Rect::new(0, 0, w, h);
    let c = p.crop.map_or(full, |c| {
        Rect::new(
            c.left.clamp(0, w),
            c.top.clamp(0, h),
            c.right.clamp(0, w),
            c.bottom.clamp(0, h),
        )
    });
    let (sx, sy) = p.scale;
    (
        p.x as f32 + sx * c.left as f32,
        p.y as f32 + sy * c.top as f32,
        (sx * c.width().max(0) as f32).max(0.0),
        (sy * c.height().max(0) as f32).max(0.0),
    )
}

/// The backing's content: a small opaque black square, stretched.
const BACKING_PX: u32 = 8;

impl SurfaceVisual {
    /// The composition surface handle (to duplicate into the producer).
    pub fn handle(&self) -> &Handle {
        &self.handle
    }

    fn apply(&self) -> io::Result<()> {
        let p = self.place.get();
        let (l, t, r, b) = surface_clip(p.crop, p.flip);
        // The position is part of the transform (the offsets stay 0), so
        // the flip never depends on the order DirectComposition applies
        // offsets and transforms in.
        // SAFETY: COM calls with plain values.
        unsafe {
            self.visual
                .SetTransform2(&surface_transform(p.x, p.y, p.flip, p.scale))
                .map_err(to_io)?;
            self.clip.SetLeft2(l).map_err(to_io)?;
            self.clip.SetTop2(t).map_err(to_io)?;
            self.clip.SetRight2(r).map_err(to_io)?;
            self.clip.SetBottom2(b).map_err(to_io)?;
            if let Some(v) = &self.backing {
                let (x, y, w, h) = backing_rect(&p);
                let k = BACKING_PX as f32;
                v.SetTransform2(&Matrix3x2 {
                    M11: w / k,
                    M12: 0.0,
                    M21: 0.0,
                    M22: h / k,
                    M31: x,
                    M32: y,
                })
                .map_err(to_io)?;
            }
        }
        Ok(())
    }

    fn update(&self, f: impl FnOnce(&mut Place)) -> io::Result<bool> {
        let old = self.place.get();
        let mut p = old;
        f(&mut p);
        if p == old {
            return Ok(false);
        }
        self.place.set(p);
        self.apply()?;
        Ok(true)
    }

    /// Position in app pixels inside the content area.
    pub fn set_position(&self, x: i32, y: i32) -> io::Result<()> {
        self.update(|p| (p.x, p.y) = (x, y)).map(|_| ())
    }

    /// The position (app pixels inside the content area).
    pub fn position(&self) -> (i32, i32) {
        let p = self.place.get();
        (p.x, p.y)
    }

    /// How the producer's buffers are stored: `Some(height)` for bottom-up
    /// content of that many rows (GL producers), `None` for top-down
    /// content (CPU, video). Returns whether anything changed.
    pub fn set_orientation(&self, flip: Option<u32>) -> io::Result<bool> {
        self.update(|p| p.flip = flip)
    }

    /// The current flip (see [`SurfaceVisual::set_orientation`]).
    pub fn orientation(&self) -> Option<u32> {
        self.place.get().flip
    }

    /// Buffer pixels to app pixels, the part of the buffer shown and the
    /// buffer size (a child surface, ADR 0120). Returns whether anything
    /// changed.
    pub fn set_geometry(
        &self,
        scale: (f32, f32),
        crop: Option<Rect>,
        size: (u32, u32),
    ) -> io::Result<bool> {
        self.update(|p| {
            p.scale = scale;
            p.crop = crop;
            p.size = size;
        })
    }

    /// The buffer size the backing covers. Returns whether it changed.
    pub fn set_size(&self, size: (u32, u32)) -> io::Result<bool> {
        self.update(|p| p.size = size)
    }

    pub fn has_backing(&self) -> bool {
        self.backing.is_some()
    }
}

impl Gfx {
    /// A new surface visual with a composition surface handle a producer
    /// (the app process) presents to. An `opaque` surface gets a backing
    /// ([`Layer::Backing`]).
    pub fn create_surface(&self, opaque: bool) -> io::Result<SurfaceVisual> {
        // SAFETY: COM and kernel calls with valid arguments; the handle is
        // owned by the returned value.
        unsafe {
            let h: HANDLE = DCompositionCreateSurfaceHandle(
                (COMPOSITIONOBJECT_READ | COMPOSITIONOBJECT_WRITE) as u32,
                None,
            )
            .map_err(to_io)?;
            let handle = Handle::from_raw(h.0 as usize);
            let content: IUnknown = self.dcomp.CreateSurfaceFromHandle(h).map_err(to_io)?;
            let visual = self.dcomp.CreateVisual().map_err(to_io)?;
            visual.SetContent(&content).map_err(to_io)?;
            let clip = self.dcomp.CreateRectangleClip().map_err(to_io)?;
            visual.SetClip(&clip).map_err(to_io)?;
            let backing = if opaque {
                let b = self.dcomp.CreateVisual().map_err(to_io)?;
                b.SetContent(&self.black()?).map_err(to_io)?;
                b.SetBitmapInterpolationMode(
                    DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                )
                .map_err(to_io)?;
                b.SetBorderMode(DCOMPOSITION_BORDER_MODE_HARD)
                    .map_err(to_io)?;
                Some(b)
            } else {
                None
            };
            let s = SurfaceVisual {
                visual,
                handle,
                _content: content,
                clip,
                backing,
                effect: std::cell::RefCell::new(None),
                place: std::cell::Cell::new(Place {
                    x: 0,
                    y: 0,
                    flip: None,
                    scale: (1.0, 1.0),
                    crop: None,
                    size: (0, 0),
                }),
            };
            s.apply()?;
            Ok(s)
        }
    }

    /// A dim layer ([`DimVisual`]), at opacity 0 until set.
    pub fn create_dim(&self) -> io::Result<DimVisual> {
        let k = BACKING_PX as f32;
        let side = 2.0 * DIM_EXTENT;
        // SAFETY: COM calls with valid arguments.
        unsafe {
            let visual = self.dcomp.CreateVisual().map_err(to_io)?;
            visual.SetContent(&self.black()?).map_err(to_io)?;
            visual
                .SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR)
                .map_err(to_io)?;
            visual
                .SetBorderMode(DCOMPOSITION_BORDER_MODE_HARD)
                .map_err(to_io)?;
            visual
                .SetTransform2(&Matrix3x2 {
                    M11: side / k,
                    M12: 0.0,
                    M21: 0.0,
                    M22: side / k,
                    M31: -DIM_EXTENT,
                    M32: -DIM_EXTENT,
                })
                .map_err(to_io)?;
            let effect = self.dcomp.CreateEffectGroup().map_err(to_io)?;
            effect.SetOpacity2(0.0).map_err(to_io)?;
            visual.SetEffect(&effect).map_err(to_io)?;
            Ok(DimVisual {
                visual,
                effect,
                amount: std::cell::Cell::new(0.0),
            })
        }
    }

    /// The backings' content, made once.
    fn black(&self) -> io::Result<IDCompositionSurface> {
        if let Some(b) = self.black.get() {
            return Ok(b.clone());
        }
        let s = self.surface(Size::new(BACKING_PX as i32, BACKING_PX as i32))?;
        self.draw(&s, |dc| {
            // SAFETY: a drawing call inside BeginDraw/EndDraw.
            unsafe {
                dc.Clear(Some(&D2D1_COLOR_F {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 1.0,
                }))
            };
            Ok(())
        })?;
        let _ = self.black.set(s.clone());
        Ok(s)
    }

    /// The opacity of a surface (and its backing, which is part of it).
    pub fn set_surface_opacity(&self, s: &SurfaceVisual, alpha: f32) -> io::Result<()> {
        let alpha = alpha.clamp(0.0, 1.0);
        let mut e = s.effect.borrow_mut();
        if e.is_none() && alpha >= 1.0 {
            return Ok(());
        }
        // SAFETY: COM calls with valid arguments.
        unsafe {
            if e.is_none() {
                let g = self.dcomp.CreateEffectGroup().map_err(to_io)?;
                s.visual.SetEffect(&g).map_err(to_io)?;
                if let Some(b) = &s.backing {
                    b.SetEffect(&g).map_err(to_io)?;
                }
                *e = Some(g);
            }
            if let Some(g) = e.as_ref() {
                g.SetOpacity2(alpha).map_err(to_io)?;
            }
        }
        Ok(())
    }
}

/// Waits for DWM's next composition (a vsync of the compositor).
pub fn dwm_flush() {
    // SAFETY: no arguments.
    unsafe {
        let _ = DwmFlush();
    }
}

#[cfg(test)]
mod tests {
    use super::Rgb;

    #[test]
    fn caption_foreground_has_the_higher_contrast() {
        let (white, black) = (Rgb(0xFF_FFFF), Rgb(0));
        assert!((white.contrast(black) - 21.0).abs() < 0.01);
        // Light colors take black, dark ones white.
        for light in [0xFF_FFFF, 0xFF_E082, 0xFF_C107, 0x81_D4FA, 0x00_E676] {
            assert_eq!(Rgb(light).foreground(), black, "#{light:06X}");
        }
        for dark in [0, 0x4A_148C, 0x15_65C0, 0x00_695C, 0xB7_1C1C, 0x62_00EE] {
            assert_eq!(Rgb(dark).foreground(), white, "#{dark:06X}");
        }
        // Every gray takes the side with more contrast, which is always
        // at least 4.5:1 (WCAG AA for text).
        for c in (0..=0xFFu32).map(|v| v * 0x01_0101) {
            let fg = Rgb(c).foreground();
            let other = if fg == white { black } else { white };
            assert!(Rgb(c).contrast(fg) >= Rgb(c).contrast(other));
            assert!(Rgb(c).contrast(fg) >= 4.5, "#{c:06X}");
        }
    }

    fn caption(background: Option<Rgb>) -> super::Caption {
        super::Caption {
            width: 100,
            height: 2,
            dpi: 96,
            background,
            foreground: Rgb(0),
            title: String::new(),
            glyphs: vec![],
            buttons: (70, 100),
            rtl: false,
        }
    }

    #[test]
    fn a_composed_captions_buttons_area_takes_the_caption_color() {
        // A picture 40 px wide of a caption laid out 100 px wide with the
        // buttons in its last 30 px: the last 30 px of the caption's rows.
        let mut img = super::Image {
            width: 40,
            height: 3,
            bgra: vec![0; 40 * 3 * 4],
        };
        caption(Some(Rgb(0x11_2233))).fill_buttons_area(&mut img);
        let px = |x: u32, y: u32| {
            let i = ((y * 40 + x) * 4) as usize;
            [
                img.bgra[i],
                img.bgra[i + 1],
                img.bgra[i + 2],
                img.bgra[i + 3],
            ]
        };
        assert_eq!(px(9, 0), [0; 4]);
        assert_eq!(px(10, 0), [0x33, 0x22, 0x11, 0xFF]);
        assert_eq!(px(39, 1), [0x33, 0x22, 0x11, 0xFF]);
        assert_eq!(px(39, 2), [0; 4], "below the caption");
        // Mirrored: the first 30 px.
        let mut rtl = super::Image {
            width: 40,
            height: 3,
            bgra: vec![0; 40 * 3 * 4],
        };
        super::Caption {
            buttons: (0, 30),
            rtl: true,
            ..caption(Some(Rgb(0x11_2233)))
        }
        .fill_buttons_area(&mut rtl);
        assert_eq!(rtl.bgra[..4], [0x33, 0x22, 0x11, 0xFF]);
        assert_eq!(
            rtl.bgra[29 * 4..31 * 4],
            [0x33, 0x22, 0x11, 0xFF, 0, 0, 0, 0]
        );
        // Without a caption color nothing is drawn.
        let mut plain = super::Image {
            width: 40,
            height: 3,
            bgra: vec![0; 40 * 3 * 4],
        };
        caption(None).fill_buttons_area(&mut plain);
        assert!(plain.bgra.iter().all(|&b| b == 0));
    }
}
