//! The configuration an Android window gets from its Windows window.
//!
//! Pure functions: the Windows side measures the window (client rectangle,
//! monitor, DPI, caption height) and this module computes what the
//! application sees - `Configuration` with its `WindowConfiguration`,
//! where the app's surface goes in the window, and the window's minimum
//! size. The rules are recorded in
//! [ADR 0031](../../../docs/decisions/0031-freeform-window-configuration.md)
//! and [ADR 0163](../../../docs/decisions/0163-app-window-below-the-title-bar.md):
//!
//! - **Density.** `densityDpi = dpi * 160 / 96`, rounded: one Android `dp` is
//!   one Windows effective pixel, so Android UI has the size Windows UI has
//!   on the same monitor and scale (100% = 160, 125% = 200, 150% = 240,
//!   200% = 320). No rounding to density buckets.
//! - **Bounds.** The Android window is the client area of the Windows
//!   window below the caption (title bar) and above the bottom bar (ADR
//!   0145), like the client area of any Windows program. The caption is
//!   not part of the app's window, so the app gets no inset for it: no
//!   `captionBar`, `statusBars` or `navigationBars` inset, whatever its
//!   target SDK (ADR 0163).
//! - **Orientation** from the aspect: portrait when width <= height.
//! - **Not resizable** (`resizeableActivity="false"`): a fixed content size
//!   in dp, chosen once at launch from the requested orientation and
//!   aspect ratio limits; the window is sized to it, and when the window is
//!   larger (maximized), the content is centered in the app's area and the
//!   rest is the window's backdrop. If the window is smaller (a smaller
//!   monitor), the content is scaled down uniformly, never stretched, and
//!   the configuration stays the same (Android's size compatibility mode).
//! - **Minimum size**: Android's freeform minimum of 220 dp, or the
//!   activity's `<layout android:minWidth/minHeight>` when larger.
//!
//! [ADR 0109](../../../docs/decisions/0109-default-window-size-and-remembered-placement.md)
//! adds the size a new window opens at ([`SizePreset`], phone portrait by
//! default) and the size and position the user left an app's window at
//! ([`Placement`]). [ADR 0110](../../../docs/decisions/0110-every-window-resizable.md)
//! makes every window freely resizable: an app that is not resizable or
//! that locks its orientation is letterboxed inside the window the user
//! chose, never given a locked frame.
//! [ADR 0293](../../../docs/decisions/0293-an-open-screen-keeps-its-size.md)
//! keeps the size of an activity that locks its orientation while it is
//! open ([`compute_held`]).

use crate::android::config::*;
use crate::geom::{Rect, Size};

/// Windows' baseline DPI (100% scale).
pub const BASELINE_DPI: u32 = 96;

/// The smallest freeform window on Android (`default_minimal_size_resizable_task`).
pub const MIN_FREEFORM_DP: i32 = 220;

/// The height of the caption (title bar) in Windows effective pixels.
pub const CAPTION_HEIGHT_DIP: i32 = 32;

/// The first SDK level whose apps are laid out edge to edge by default.
/// The window's layout does not depend on it (ADR 0163): the app's window
/// has no insets, so edge to edge and inset layouts look the same.
pub const EDGE_TO_EDGE_SDK: u32 = 35;

/// Aspect ratio (long side / short side) of a non-resizable app's content
/// when the app does not limit it.
pub const DEFAULT_FIXED_ASPECT: f32 = 16.0 / 9.0;

/// Fraction of the monitor's work area a new window uses on its long side
/// with the [`SizePreset::Large`] preset.
pub const INITIAL_WORK_AREA_FRACTION: f32 = 0.75;

/// A phone's content size in dp, portrait (ADR 0284). With the caption and
/// the bottom bar (32 dp each) the window is 412 x 893, the 19.5:9 of a
/// current phone's whole screen, where the system's bars are inside too.
pub const PHONE_DP: Size = Size::new(412, 829);

/// A phone's content size in dp, landscape (ADR 0109).
pub const PHONE_LANDSCAPE_DP: Size = Size::new(915, 412);

/// [`PHONE_DP`] before ADR 0284; saved placements may have its size.
const OLD_PHONE_DP: Size = Size::new(412, 915);

/// A tablet's content size in dp, portrait (ADR 0109).
pub const TABLET_DP: Size = Size::new(800, 1280);

/// The largest share of the monitor's work area a preset window takes:
/// a preset that does not fit is scaled down uniformly to this.
pub const FIT_WORK_AREA_FRACTION: f32 = 0.95;

/// The narrowest a preset is scaled to on its short side, in dp: the width
/// of a common small phone (ADR 0264). Android's own lower limit for a
/// phone is 320 dp, and many apps' layouts do not hold below 360.
pub const NARROWEST_PRESET_DP: i32 = 360;

/// The size a new window opens at (ADR 0109): a phone or tablet in either
/// orientation (content size in dp plus the caption), or `Large`, 3/4 of
/// the monitor's work area. An app that requests an orientation gets the
/// preset's size class in that orientation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SizePreset {
    #[default]
    PhonePortrait,
    PhoneLandscape,
    TabletPortrait,
    TabletLandscape,
    Large,
}

impl SizePreset {
    pub const ALL: [SizePreset; 5] = [
        SizePreset::PhonePortrait,
        SizePreset::PhoneLandscape,
        SizePreset::TabletPortrait,
        SizePreset::TabletLandscape,
        SizePreset::Large,
    ];

    /// The name in settings files (`phone_portrait`, ...).
    pub const fn name(self) -> &'static str {
        match self {
            SizePreset::PhonePortrait => "phone_portrait",
            SizePreset::PhoneLandscape => "phone_landscape",
            SizePreset::TabletPortrait => "tablet_portrait",
            SizePreset::TabletLandscape => "tablet_landscape",
            SizePreset::Large => "large",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.name() == s.trim())
    }

    /// The content size in dp in the preset's own orientation; `None` for
    /// `Large`, which follows the monitor.
    pub const fn content_dp(self) -> Option<Size> {
        match self {
            SizePreset::PhonePortrait => Some(PHONE_DP),
            SizePreset::PhoneLandscape => Some(PHONE_LANDSCAPE_DP),
            SizePreset::TabletPortrait => Some(TABLET_DP),
            SizePreset::TabletLandscape => Some(Size::new(TABLET_DP.height, TABLET_DP.width)),
            SizePreset::Large => None,
        }
    }

    /// The preset's content size turned to the orientation the activity
    /// requests (its own orientation when the activity has none).
    pub fn oriented_dp(self, orientation: RequestedOrientation) -> Option<Size> {
        self.oriented_with(orientation, PHONE_DP)
    }

    /// [`Self::oriented_dp`] with `phone` as the portrait phone's size.
    fn oriented_with(self, orientation: RequestedOrientation, phone: Size) -> Option<Size> {
        let own = self.content_dp()?;
        let landscape = match orientation {
            RequestedOrientation::Landscape => true,
            RequestedOrientation::Portrait => false,
            RequestedOrientation::Unspecified => own.width > own.height,
        };
        Some(match (self, landscape) {
            (Self::PhonePortrait | Self::PhoneLandscape, false) => phone,
            (Self::PhonePortrait | Self::PhoneLandscape, true) => PHONE_LANDSCAPE_DP,
            (_, false) => TABLET_DP,
            (_, true) => Size::new(TABLET_DP.height, TABLET_DP.width),
        })
    }
}

/// Where the user left an app's window (ADR 0109): the outer window's top
/// left corner in screen coordinates (physical pixels) and the client size
/// in Windows effective pixels (DIP), so the size means the same on a
/// monitor with another scale.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placement {
    pub left: i32,
    pub top: i32,
    pub width_dip: i32,
    pub height_dip: i32,
}

/// Physical pixels at `dpi` to Windows effective pixels, rounded.
pub fn px_to_dip(px: i32, dpi: u32) -> i32 {
    let d = dpi.max(1) as i64;
    ((px as i64 * BASELINE_DPI as i64 * 2 + d) / (2 * d)) as i32
}

/// The placement of a window whose outer rectangle is `outer` and whose
/// client area is `client` (physical pixels) at `dpi`.
pub fn placement_of(outer: Rect, client: Size, dpi: u32) -> Placement {
    Placement {
        left: outer.left,
        top: outer.top,
        width_dip: px_to_dip(client.width, dpi),
        height_dip: px_to_dip(client.height, dpi),
    }
}

/// The outer window rectangle that restores `p` on a monitor with this
/// work area and `dpi`: the saved size in DIP at the monitor's scale, at
/// least `min_client`, shrunk to the work area, and moved inside it.
/// `frame` is the outer size minus the client size.
pub fn restore_placement(
    p: &Placement,
    dpi: u32,
    work: Rect,
    frame: Size,
    min_client: Size,
) -> Rect {
    let fit = |want: i32, min: i32, avail: i32| want.max(min).min(avail.max(min));
    let client = Size::new(
        fit(
            dip_to_px(p.width_dip, dpi),
            min_client.width,
            work.width() - frame.width,
        ),
        fit(
            dip_to_px(p.height_dip, dpi),
            min_client.height,
            work.height() - frame.height,
        ),
    );
    let outer = Size::new(client.width + frame.width, client.height + frame.height);
    let place = |at: i32, lo: i32, hi: i32, len: i32| at.min(hi - len).max(lo);
    Rect::from_size(
        place(p.left, work.left, work.right, outer.width),
        place(p.top, work.top, work.bottom, outer.height),
        outer,
    )
}

/// Scales `size` down uniformly, if needed, to [`FIT_WORK_AREA_FRACTION`]
/// of `work_area`.
fn fit_work_area(size: Size, work_area: Size) -> Size {
    let f = FIT_WORK_AREA_FRACTION;
    let scale = (work_area.width as f32 * f / size.width.max(1) as f32)
        .min(work_area.height as f32 * f / size.height.max(1) as f32)
        .min(1.0);
    if scale >= 1.0 {
        return size;
    }
    Size::new(
        (size.width as f32 * scale).round() as i32,
        (size.height as f32 * scale).round() as i32,
    )
}

/// Android `densityDpi` for a Windows DPI.
pub fn density_dpi(dpi: u32) -> u32 {
    (dpi * DENSITY_DEFAULT + BASELINE_DPI / 2) / BASELINE_DPI
}

/// Pixels to dp, rounded as Android rounds (`(int) (px / density + 0.5f)`).
pub fn px_to_dp(px: i32, density_dpi: u32) -> i32 {
    let d = density_dpi as i64;
    let px = px as i64;
    ((px * DENSITY_DEFAULT as i64 * 2 + d) / (2 * d)) as i32
}

/// dp to pixels, rounded (`(int) (dp * density + 0.5f)`).
pub fn dp_to_px(dp: i32, density_dpi: u32) -> i32 {
    let d = density_dpi as i64;
    ((dp as i64 * d * 2 + DENSITY_DEFAULT as i64) / (2 * DENSITY_DEFAULT as i64)) as i32
}

/// Windows effective pixels (DIP) to physical pixels at `dpi`.
pub fn dip_to_px(dip: i32, dpi: u32) -> i32 {
    ((dip as i64 * dpi as i64 * 2 + BASELINE_DPI as i64) / (2 * BASELINE_DPI as i64)) as i32
}

/// The orientation an activity requests (`android:screenOrientation`),
/// reduced to what matters for a desktop window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RequestedOrientation {
    #[default]
    Unspecified,
    Portrait,
    Landscape,
}

/// The size and density an activity has while it is open, whatever the
/// user does to its window (ADR 0293).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeldSize {
    /// The app's window in its own pixels.
    pub size: Size,
    pub density_dpi: u32,
}

/// An activity that keeps the size it opened with (ADR 0293).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hold {
    /// Names one opening of one activity. A new id takes the size the
    /// window gives now; the same id keeps what it has.
    pub id: u64,
    /// The size it had before another activity took the window.
    pub size: Option<HeldSize>,
}

/// What the activity declares about its window (from the manifest).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ActivitySpec {
    /// `android:resizeableActivity` (true by default from SDK 24).
    pub resizeable: bool,
    /// `<layout android:minWidth>` in dp.
    pub min_width_dp: Option<i32>,
    /// `<layout android:minHeight>` in dp.
    pub min_height_dp: Option<i32>,
    pub orientation: RequestedOrientation,
    /// `android:minAspectRatio` (long / short, >= 1).
    pub min_aspect_ratio: Option<f32>,
    /// `android:maxAspectRatio` (long / short, >= 1).
    pub max_aspect_ratio: Option<f32>,
    /// The app's `targetSdkVersion`.
    pub target_sdk: u32,
    /// It keeps its size while it is open; `None`: it follows the window.
    pub hold: Option<Hold>,
}

impl Default for ActivitySpec {
    fn default() -> Self {
        Self {
            resizeable: true,
            min_width_dp: None,
            min_height_dp: None,
            orientation: RequestedOrientation::Unspecified,
            min_aspect_ratio: None,
            max_aspect_ratio: None,
            target_sdk: EDGE_TO_EDGE_SDK,
            hold: None,
        }
    }
}

/// Facts about the PC and the user's settings that are part of the
/// configuration.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DeviceTraits {
    /// The PC has a touch screen.
    pub touchscreen: bool,
    /// A hardware keyboard is present.
    pub keyboard: bool,
    /// Windows apps use the dark theme.
    pub night: bool,
    /// The UI language is written right to left.
    pub rtl: bool,
    /// Windows text scale (Accessibility > Text size), 1.0 by default.
    pub font_scale: f32,
}

impl Default for DeviceTraits {
    fn default() -> Self {
        Self {
            touchscreen: false,
            keyboard: true,
            night: false,
            rtl: false,
            font_scale: 1.0,
        }
    }
}

/// The measured state of a Windows window. Its place on the monitor is not
/// part of it: the app's window is the app's screen (ADR 0279).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowMetrics {
    /// The size of the client area, physical pixels.
    pub client: Size,
    /// The window's DPI (its monitor's DPI).
    pub dpi: u32,
    /// The caption height in physical pixels.
    pub caption_px: i32,
    /// The height of the window's bottom bar in physical pixels (ADR
    /// 0145), 0 without one. The bar is outside the Android window: the
    /// app's window is the client area above it.
    pub bottom_bar_px: i32,
}

/// `android.app.WindowConfiguration`, the fields a freeform window has.
/// All three rectangles are the app's window, which starts at 0, 0: the
/// only screen an app knows is its window ([`compute`], ADR 0279).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowConfiguration {
    pub bounds: Rect,
    pub app_bounds: Rect,
    pub max_bounds: Rect,
    pub windowing_mode: i32,
}

/// `android.content.res.Configuration`, the fields the compositor owns.
/// Locale, MCC/MNC and the like are set by the system server.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Configuration {
    pub font_scale: f32,
    pub density_dpi: u32,
    pub screen_width_dp: i32,
    pub screen_height_dp: i32,
    pub smallest_screen_width_dp: i32,
    pub orientation: i32,
    pub screen_layout: i32,
    pub ui_mode: i32,
    pub touchscreen: i32,
    pub keyboard: i32,
    pub keyboard_hidden: i32,
    pub hard_keyboard_hidden: i32,
    pub navigation: i32,
    pub navigation_hidden: i32,
    pub window: WindowConfiguration,
}

/// Everything an Android window gets from one state of its Windows window.
/// The app's window has no insets (ADR 0163): the caption and the bottom
/// bar are outside it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowLayout {
    pub config: Configuration,
    /// Where the app's surfaces go, in client coordinates: the client area
    /// below the caption and above the bottom bar, unless letterboxed.
    pub content: Rect,
    /// Content pixels per app pixel: 1.0 unless the fixed content does not
    /// fit (size compatibility scaling) or an activity keeps its size in a
    /// window of another one ([`compute_held`]).
    pub scale: f32,
    pub letterboxed: bool,
}

/// `Configuration.screenLayout` for a size in dp (Android's documented
/// size buckets: normal from 470x320 dp, large from 640x480, xlarge from
/// 960x720).
pub fn screen_layout(width_dp: i32, height_dp: i32, rtl: bool) -> i32 {
    let long = width_dp.max(height_dp);
    let short = width_dp.min(height_dp);
    let (size, is_long) = if long < 470 {
        (SCREENLAYOUT_SIZE_SMALL, false)
    } else {
        let size = if long >= 960 && short >= 720 {
            SCREENLAYOUT_SIZE_XLARGE
        } else if long >= 640 && short >= 480 {
            SCREENLAYOUT_SIZE_LARGE
        } else {
            SCREENLAYOUT_SIZE_NORMAL
        };
        (size, (long * 3) / 5 >= short - 1)
    };
    size | if is_long {
        SCREENLAYOUT_LONG_YES
    } else {
        SCREENLAYOUT_LONG_NO
    } | if rtl {
        SCREENLAYOUT_LAYOUTDIR_RTL
    } else {
        SCREENLAYOUT_LAYOUTDIR_LTR
    } | SCREENLAYOUT_ROUND_NO
}

/// Portrait when width <= height, as Android decides it.
pub fn orientation(width: i32, height: i32) -> i32 {
    if width <= height {
        ORIENTATION_PORTRAIT
    } else {
        ORIENTATION_LANDSCAPE
    }
}

/// The aspect ratio a non-resizable app gets: `base`, within the app's
/// limits.
fn fixed_aspect(spec: &ActivitySpec, base: f32) -> f32 {
    let mut a = base;
    if let Some(max) = spec.max_aspect_ratio.filter(|m| *m >= 1.0) {
        a = a.min(max);
    }
    if let Some(min) = spec.min_aspect_ratio.filter(|m| *m >= 1.0) {
        a = a.max(min);
    }
    a
}

/// The content size, in dp, of a non-resizable app. With
/// [`SizePreset::Large`]: 3/4 of the work area on the long side of the
/// requested orientation (portrait unless landscape is requested), at
/// 16:9 within the app's aspect ratio limits (ADR 0031). With a phone or
/// tablet preset: the preset's size in the requested orientation, its
/// aspect ratio brought within the app's limits by shortening one side.
/// Either way fitted into the work area below the caption.
pub fn fixed_content_dp(
    spec: &ActivitySpec,
    work_area: Size,
    dpi: u32,
    preset: SizePreset,
) -> Size {
    fixed_content_for(spec, work_area, dpi, preset.oriented_dp(spec.orientation))
}

/// [`fixed_content_dp`] for a preset of `dims` (`None`: `Large`).
fn fixed_content_for(spec: &ActivitySpec, work_area: Size, dpi: u32, dims: Option<Size>) -> Size {
    let density = density_dpi(dpi);
    let caption = dip_to_px(CAPTION_HEIGHT_DIP, dpi);
    let work_w = px_to_dp(work_area.width, density) as f32;
    let work_h = px_to_dp(work_area.height - caption, density) as f32;
    let min = MIN_FREEFORM_DP as f32;
    let Some(dims) = dims else {
        let avail_w = work_w * INITIAL_WORK_AREA_FRACTION;
        let avail_h = work_h * INITIAL_WORK_AREA_FRACTION;
        let aspect = fixed_aspect(spec, DEFAULT_FIXED_ASPECT);
        let landscape = spec.orientation == RequestedOrientation::Landscape;
        let (w, h) = if landscape {
            // Long side horizontal.
            let w = avail_w.min(avail_h * aspect);
            (w, w / aspect)
        } else {
            let h = avail_h.min(avail_w * aspect);
            (h / aspect, h)
        };
        return Size::new(w.max(min).round() as i32, h.max(min).round() as i32);
    };
    let landscape = dims.width > dims.height;
    let (mut long, mut short) = (
        dims.width.max(dims.height) as f32,
        dims.width.min(dims.height) as f32,
    );
    let own = long / short;
    let aspect = fixed_aspect(spec, own);
    if aspect < own {
        long = short * aspect;
    } else if aspect > own {
        short = long / aspect;
    }
    let (w, h) = if landscape {
        (long, short)
    } else {
        (short, long)
    };
    let f = FIT_WORK_AREA_FRACTION;
    let scale = (work_w * f / w).min(work_h * f / h).min(1.0);
    Size::new(
        (w * scale).max(min).round() as i32,
        (h * scale).max(min).round() as i32,
    )
}

/// The client size of a new window for `spec` on a monitor with this
/// work area, with the size preset `preset` (ADR 0109). `fixed_dp` is the
/// content size of a non-resizable app: its window fits the content. A
/// resizable app gets the preset's size in the orientation it requests
/// for its window, plus the caption above it; `Large` is 3/4 of the work area (a portrait window
/// at 16:9 for an app that requests portrait). A window larger than the
/// work area is scaled down to fit, a preset's short side to no less than
/// [`NARROWEST_PRESET_DP`] where the work area has room (ADR 0264); none is
/// smaller than the minimum.
pub fn initial_client_size(
    spec: &ActivitySpec,
    fixed_dp: Option<Size>,
    work_area: Size,
    dpi: u32,
    preset: SizePreset,
) -> Size {
    let dims = preset.oriented_dp(spec.orientation);
    client_size_for(spec, fixed_dp, work_area, dpi, dims)
}

/// [`initial_client_size`] for a preset of `dims` (`None`: `Large`).
fn client_size_for(
    spec: &ActivitySpec,
    fixed_dp: Option<Size>,
    work_area: Size,
    dpi: u32,
    dims: Option<Size>,
) -> Size {
    let mut size = uniform_client_size(spec, fixed_dp, work_area, dpi, dims);
    // The content of a non-resizable app is scaled with its window: its
    // size in dp does not change, only its window's shape would.
    if (spec.resizeable || fixed_dp.is_none())
        && let Some(d) = dims
    {
        let narrowest = dp_to_px(NARROWEST_PRESET_DP, density_dpi(dpi));
        let room = |px: i32| (px as f32 * FIT_WORK_AREA_FRACTION).round() as i32;
        if d.width < d.height {
            size.width = size.width.max(narrowest.min(room(work_area.width)));
        } else {
            let caption = dip_to_px(CAPTION_HEIGHT_DIP, dpi);
            size.height = size
                .height
                .max((narrowest + caption).min(room(work_area.height)));
        }
    }
    size
}

/// `p`, a saved placement, or the same place with the size a new window has
/// now when `p` has a size new windows were given before: scaled below
/// [`NARROWEST_PRESET_DP`] (ADR 0264) or as tall as the old phone (ADR
/// 0284). A window that was only moved was saved with that size. `bar` is
/// the bottom bar's height, which the client area includes and `work_area`
/// does not.
pub fn update_saved(
    p: Placement,
    spec: &ActivitySpec,
    work_area: Size,
    dpi: u32,
    preset: SizePreset,
    bar: i32,
) -> Placement {
    let fixed = |dims| (!spec.resizeable).then(|| fixed_content_for(spec, work_area, dpi, dims));
    let now = preset.oriented_dp(spec.orientation);
    let old = preset.oriented_with(spec.orientation, OLD_PHONE_DP);
    let new = client_size_for(spec, fixed(now), work_area, dpi, now);
    let given = [
        uniform_client_size(spec, fixed(old), work_area, dpi, old),
        client_size_for(spec, fixed(old), work_area, dpi, old),
    ];
    let same = |px: i32, dip: i32| (px_to_dip(px, dpi) - dip).abs() <= 1;
    let is_old =
        |s: &Size| *s != new && same(s.width, p.width_dip) && same(s.height + bar, p.height_dip);
    if !given.iter().any(is_old) {
        return p;
    }
    Placement {
        width_dip: px_to_dip(new.width, dpi),
        height_dip: px_to_dip(new.height + bar, dpi),
        ..p
    }
}

/// [`initial_client_size`] with a preset scaled by the same factor on both
/// sides, however narrow it gets.
fn uniform_client_size(
    spec: &ActivitySpec,
    fixed_dp: Option<Size>,
    work_area: Size,
    dpi: u32,
    dims: Option<Size>,
) -> Size {
    let density = density_dpi(dpi);
    let caption = dip_to_px(CAPTION_HEIGHT_DIP, dpi);
    let size = if let (false, Some(f)) = (spec.resizeable, fixed_dp) {
        Size::new(
            dp_to_px(f.width, density),
            dp_to_px(f.height, density) + caption,
        )
    } else if let Some(d) = dims {
        Size::new(
            dp_to_px(d.width, density),
            dp_to_px(d.height, density) + caption,
        )
    } else {
        let frac = INITIAL_WORK_AREA_FRACTION;
        match spec.orientation {
            // A portrait-first app gets a portrait window of the default
            // aspect; others a landscape share of the work area.
            RequestedOrientation::Portrait => {
                let h = work_area.height as f32 * frac;
                Size::new((h / DEFAULT_FIXED_ASPECT) as i32, h as i32)
            }
            _ => Size::new(
                (work_area.width as f32 * frac) as i32,
                (work_area.height as f32 * frac) as i32,
            ),
        }
    };
    let size = fit_work_area(size, work_area);
    let min = min_client_size(spec, dpi);
    Size::new(size.width.max(min.width), size.height.max(min.height))
}

/// The smallest client size the window may be resized to: Android's
/// freeform minimum, or the activity's declared minimum when larger, for
/// the app's window, plus the caption above it. Every app's window can be made this small (ADR 0110): the
/// fixed content of a non-resizable app is scaled down to fit.
pub fn min_client_size(spec: &ActivitySpec, dpi: u32) -> Size {
    let density = density_dpi(dpi);
    let caption = dip_to_px(CAPTION_HEIGHT_DIP, dpi);
    let w = spec.min_width_dp.unwrap_or(0).max(MIN_FREEFORM_DP);
    let h = spec.min_height_dp.unwrap_or(0).max(MIN_FREEFORM_DP);
    // The app's window is below the caption (ADR 0163): the minimum height
    // is the app's, the caption comes on top of it.
    Size::new(dp_to_px(w, density), dp_to_px(h, density) + caption)
}

/// The content of a resizable app that requests an orientation the
/// window does not have (ADR 0110): the largest rectangle of that
/// orientation, at 16:9 within the app's aspect limits, centered in
/// `area`.
fn orientation_letterbox(spec: &ActivitySpec, area: Rect) -> Rect {
    let aspect = fixed_aspect(spec, DEFAULT_FIXED_ASPECT);
    let (w, h) = (area.width() as f32, area.height() as f32);
    let want = if spec.orientation == RequestedOrientation::Landscape {
        let ww = w.min(h * aspect);
        Size::new(ww.round() as i32, (ww / aspect).round() as i32)
    } else {
        let hh = h.min(w * aspect);
        Size::new((hh / aspect).round() as i32, hh.round() as i32)
    };
    area.center(want)
}

/// Computes the configuration and layout of an Android window from the
/// state of its Windows window. `fixed_dp` is the content size of a
/// non-resizable app ([`fixed_content_dp`]), ignored for resizable apps.
///
/// This decides where an app believes its window is: at 0, 0, wherever
/// Windows shows it (ADR 0279). The configuration, the window service's
/// frames and the raw coordinates of pointers all follow it. What needs the
/// real place (UI Automation, the touch keyboard, WebView windows) takes it
/// from the Windows window and [`WindowLayout::content`].
pub fn compute(
    m: &WindowMetrics,
    spec: &ActivitySpec,
    fixed_dp: Option<Size>,
    traits: &DeviceTraits,
) -> WindowLayout {
    let density = density_dpi(m.dpi);
    let caption = m.caption_px.clamp(0, m.client.height.max(0));
    // The caption and the bottom bar are not part of the Android window
    // (ADR 0145, ADR 0163): the app's window is the client area between
    // them, here in client coordinates.
    let bar = m.bottom_bar_px.clamp(0, (m.client.height - caption).max(0));
    let area = Rect::new(0, caption, m.client.width, m.client.height - bar);

    let (size, content, scale, letterboxed, size_dp) = match (spec.resizeable, fixed_dp) {
        (false, Some(f)) => {
            // Centered in the app's area, scaled down only if needed.
            let want = Size::new(dp_to_px(f.width, density), dp_to_px(f.height, density));
            let scale = if want.width > area.width() || want.height > area.height() {
                (area.width() as f32 / want.width as f32)
                    .min(area.height() as f32 / want.height as f32)
                    .max(0.0)
            } else {
                1.0
            };
            let shown = Size::new(
                (want.width as f32 * scale).round() as i32,
                (want.height as f32 * scale).round() as i32,
            );
            let content = area.center(shown);
            let letterboxed = content != area;
            // Android sees its unscaled window.
            (want, content, scale, letterboxed, f)
        }
        _ => {
            let size_dp = Size::new(
                px_to_dp(area.width(), density),
                px_to_dp(area.height(), density),
            );
            let wanted = match spec.orientation {
                RequestedOrientation::Unspecified => None,
                RequestedOrientation::Portrait => Some(ORIENTATION_PORTRAIT),
                RequestedOrientation::Landscape => Some(ORIENTATION_LANDSCAPE),
            };
            match wanted {
                Some(o) if o != orientation(size_dp.width, size_dp.height) => {
                    // The window has the other orientation: the app keeps
                    // its own, letterboxed in the app's area at its real
                    // size (ADR 0110).
                    let content = orientation_letterbox(spec, area);
                    let size_dp = Size::new(
                        px_to_dp(content.width(), density),
                        px_to_dp(content.height(), density),
                    );
                    (content.size(), content, 1.0, true, size_dp)
                }
                _ => (area.size(), area, 1.0, false, size_dp),
            }
        }
    };
    assemble(size, size_dp, density, content, scale, letterboxed, traits)
}

/// The layout of an activity that keeps the size `held` while it is open
/// (ADR 0293): its configuration is that size at that density, and its
/// picture is scaled uniformly, up or down, to the largest that fits the
/// app's area, centered there.
pub fn compute_held(m: &WindowMetrics, held: HeldSize, traits: &DeviceTraits) -> WindowLayout {
    let caption = m.caption_px.clamp(0, m.client.height.max(0));
    let bar = m.bottom_bar_px.clamp(0, (m.client.height - caption).max(0));
    let area = Rect::new(0, caption, m.client.width, m.client.height - bar);
    let want = Size::new(held.size.width.max(1), held.size.height.max(1));
    let scale = (area.width() as f32 / want.width as f32)
        .min(area.height() as f32 / want.height as f32)
        .max(0.0);
    let shown = Size::new(
        (want.width as f32 * scale).round() as i32,
        (want.height as f32 * scale).round() as i32,
    );
    let content = area.center(shown);
    let size_dp = Size::new(
        px_to_dp(want.width, held.density_dpi),
        px_to_dp(want.height, held.density_dpi),
    );
    assemble(
        want,
        size_dp,
        held.density_dpi,
        content,
        scale,
        content != area,
        traits,
    )
}

/// Whether the window would give the activity another size than `held` by
/// more than a few dp: then it offers to open the activity again at its own
/// (ADR 0293).
pub fn offers_fit(held: HeldSize, fresh: &Configuration) -> bool {
    /// Differences nobody sees, such as a pixel of rounding.
    const SAME_DP: i32 = 8;
    let differs = |px: i32, dp: i32| (px_to_dp(px, held.density_dpi) - dp).abs() > SAME_DP;
    held.density_dpi != fresh.density_dpi
        || differs(held.size.width, fresh.screen_width_dp)
        || differs(held.size.height, fresh.screen_height_dp)
}

/// The layout of an app's window of `size` app pixels (`size_dp` at
/// `density`), shown at `content` with `scale`.
fn assemble(
    size: Size,
    size_dp: Size,
    density: u32,
    content: Rect,
    scale: f32,
    letterboxed: bool,
    traits: &DeviceTraits,
) -> WindowLayout {
    // No decor insets: the app's bounds are its window's bounds.
    let bounds = Rect::from_size(0, 0, size);

    let config = Configuration {
        font_scale: traits.font_scale,
        density_dpi: density,
        screen_width_dp: size_dp.width,
        screen_height_dp: size_dp.height,
        smallest_screen_width_dp: size_dp.width.min(size_dp.height),
        orientation: orientation(size_dp.width, size_dp.height),
        screen_layout: screen_layout(size_dp.width, size_dp.height, traits.rtl),
        ui_mode: UI_MODE_TYPE_NORMAL
            | if traits.night {
                UI_MODE_NIGHT_YES
            } else {
                UI_MODE_NIGHT_NO
            },
        touchscreen: if traits.touchscreen {
            TOUCHSCREEN_FINGER
        } else {
            TOUCHSCREEN_NOTOUCH
        },
        keyboard: if traits.keyboard {
            KEYBOARD_QWERTY
        } else {
            KEYBOARD_NOKEYS
        },
        keyboard_hidden: if traits.keyboard {
            KEYBOARDHIDDEN_NO
        } else {
            KEYBOARDHIDDEN_YES
        },
        hard_keyboard_hidden: if traits.keyboard {
            HARDKEYBOARDHIDDEN_NO
        } else {
            HARDKEYBOARDHIDDEN_YES
        },
        navigation: NAVIGATION_NONAV,
        navigation_hidden: NAVIGATIONHIDDEN_NO,
        window: WindowConfiguration {
            bounds,
            app_bounds: bounds,
            max_bounds: bounds,
            windowing_mode: WINDOWING_MODE_FREEFORM,
        },
    };
    WindowLayout {
        config,
        content,
        scale,
        letterboxed,
    }
}

/// The `ActivityInfo.CONFIG_*` bits that differ between two
/// configurations (what `Configuration.diff` returns for these fields).
pub fn diff(old: &Configuration, new: &Configuration) -> u32 {
    let mut c = 0;
    let mut set = |cond: bool, bit: u32| {
        if cond {
            c |= bit;
        }
    };
    set(old.font_scale != new.font_scale, CONFIG_FONT_SCALE);
    set(old.density_dpi != new.density_dpi, CONFIG_DENSITY);
    set(
        old.screen_width_dp != new.screen_width_dp || old.screen_height_dp != new.screen_height_dp,
        CONFIG_SCREEN_SIZE,
    );
    set(
        old.smallest_screen_width_dp != new.smallest_screen_width_dp,
        CONFIG_SMALLEST_SCREEN_SIZE,
    );
    set(old.orientation != new.orientation, CONFIG_ORIENTATION);
    let dir = SCREENLAYOUT_LAYOUTDIR_LTR | SCREENLAYOUT_LAYOUTDIR_RTL;
    set(
        (old.screen_layout & !dir) != (new.screen_layout & !dir),
        CONFIG_SCREEN_LAYOUT,
    );
    set(
        (old.screen_layout & dir) != (new.screen_layout & dir),
        CONFIG_LAYOUT_DIRECTION,
    );
    set(old.ui_mode != new.ui_mode, CONFIG_UI_MODE);
    set(old.touchscreen != new.touchscreen, CONFIG_TOUCHSCREEN);
    set(old.keyboard != new.keyboard, CONFIG_KEYBOARD);
    set(
        old.keyboard_hidden != new.keyboard_hidden
            || old.hard_keyboard_hidden != new.hard_keyboard_hidden,
        CONFIG_KEYBOARD_HIDDEN,
    );
    set(
        old.navigation != new.navigation || old.navigation_hidden != new.navigation_hidden,
        CONFIG_NAVIGATION,
    );
    set(old.window != new.window, CONFIG_WINDOW_CONFIGURATION);
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn density_follows_windows_scale() {
        for (dpi, density) in [
            (96, 160),
            (120, 200),
            (144, 240),
            (168, 280),
            (192, 320),
            (216, 360),
            (240, 400),
            (288, 480),
            (336, 560),
            (384, 640),
        ] {
            assert_eq!(density_dpi(dpi), density, "dpi {dpi}");
        }
    }

    #[test]
    fn dp_px_round_trip_and_rounding() {
        assert_eq!(px_to_dp(1000, 160), 1000);
        assert_eq!(px_to_dp(1001, 240), 667); // 667.33
        assert_eq!(px_to_dp(1003, 240), 669); // 668.67 rounds up
        assert_eq!(px_to_dp(3, 240), 2); // 2.0
        assert_eq!(dp_to_px(220, 240), 330);
        assert_eq!(dp_to_px(1, 200), 1); // 1.25
        assert_eq!(dp_to_px(3, 200), 4); // 3.75
        assert_eq!(dip_to_px(32, 144), 48);
        assert_eq!(dip_to_px(32, 120), 40);
    }

    #[test]
    fn screen_layout_buckets() {
        use crate::android::config::*;
        let size = |w, h| screen_layout(w, h, false) & 0x0f;
        assert_eq!(size(320, 426), SCREENLAYOUT_SIZE_SMALL);
        assert_eq!(size(320, 470), SCREENLAYOUT_SIZE_NORMAL);
        assert_eq!(size(411, 891), SCREENLAYOUT_SIZE_NORMAL);
        assert_eq!(size(480, 640), SCREENLAYOUT_SIZE_LARGE);
        assert_eq!(size(800, 1280), SCREENLAYOUT_SIZE_XLARGE);
        assert_eq!(size(1280, 720), SCREENLAYOUT_SIZE_XLARGE);
        // A phone is long, a 4:3 tablet is not.
        assert_ne!(screen_layout(411, 891, false) & SCREENLAYOUT_LONG_YES, 0);
        assert_ne!(screen_layout(768, 1024, false) & SCREENLAYOUT_LONG_NO, 0);
        assert_ne!(
            screen_layout(768, 1024, true) & SCREENLAYOUT_LAYOUTDIR_RTL,
            0
        );
    }

    fn metrics(w: i32, h: i32, dpi: u32) -> WindowMetrics {
        WindowMetrics {
            client: Size::new(w, h),
            dpi,
            caption_px: dip_to_px(CAPTION_HEIGHT_DIP, dpi),
            bottom_bar_px: 0,
        }
    }

    #[test]
    fn resizable_window_table() {
        // (client w, h, dpi, target sdk) ->
        // (density, w dp, h dp, smallest, orientation, caption px). The
        // app's window is the client area below the caption, for every
        // target SDK (ADR 0163).
        let table = [
            (
                800,
                600,
                96,
                35,
                (160, 800, 568, 568, ORIENTATION_LANDSCAPE, 32),
            ),
            (
                800,
                600,
                96,
                33,
                (160, 800, 568, 568, ORIENTATION_LANDSCAPE, 32),
            ),
            (
                600,
                900,
                144,
                36,
                (240, 400, 568, 400, ORIENTATION_PORTRAIT, 48),
            ),
            (
                600,
                900,
                144,
                30,
                (240, 400, 568, 400, ORIENTATION_PORTRAIT, 48),
            ),
            (
                1000,
                1000,
                120,
                35,
                (200, 800, 768, 768, ORIENTATION_LANDSCAPE, 40),
            ),
            (
                2560,
                1528,
                192,
                35,
                (320, 1280, 732, 732, ORIENTATION_LANDSCAPE, 64),
            ),
        ];
        let traits = DeviceTraits::default();
        for (w, h, dpi, sdk, want) in table {
            let spec = ActivitySpec {
                target_sdk: sdk,
                ..Default::default()
            };
            let l = compute(&metrics(w, h, dpi), &spec, None, &traits);
            let c = &l.config;
            let caption = want.5;
            assert_eq!(
                (
                    c.density_dpi,
                    c.screen_width_dp,
                    c.screen_height_dp,
                    c.smallest_screen_width_dp,
                    c.orientation,
                    l.content.top
                ),
                want,
                "{w}x{h} at {dpi} dpi, sdk {sdk}"
            );
            assert!(!l.letterboxed);
            assert_eq!(l.scale, 1.0);
            // The surface starts below the caption and fills the rest.
            assert_eq!(l.content, Rect::new(0, caption, w, h));
            assert_eq!(
                c.window.bounds,
                Rect::from_size(0, 0, Size::new(w, h - caption))
            );
            assert_eq!(c.window.windowing_mode, WINDOWING_MODE_FREEFORM);
            // The window is the app's screen.
            assert_eq!(c.window.max_bounds, c.window.bounds);
            // No decor insets: the app bounds are the bounds.
            assert_eq!(c.window.app_bounds, c.window.bounds);
        }
    }

    #[test]
    fn the_bottom_bar_is_outside_the_app_window() {
        // 800x600 at 150%: the caption is 48 px, a 48 px bottom bar.
        let t = DeviceTraits::default();
        let spec = ActivitySpec::default();
        let plain = compute(&metrics(800, 600, 144), &spec, None, &t);
        let mut m = metrics(800, 600, 144);
        m.bottom_bar_px = 48;
        let l = compute(&m, &spec, None, &t);
        // The app's window is between the caption and the bar.
        assert_eq!(
            l.config.window.bounds,
            Rect::from_size(0, 0, Size::new(800, 504))
        );
        assert_eq!(l.content, Rect::new(0, 48, 800, 552));
        assert_eq!(l.config.screen_height_dp, 336);
        assert_eq!(l.config.screen_width_dp, plain.config.screen_width_dp);
        // Turning the bar on is a configuration change of the window size.
        assert_eq!(
            diff(&plain.config, &l.config),
            CONFIG_SCREEN_SIZE | CONFIG_SMALLEST_SCREEN_SIZE | CONFIG_WINDOW_CONFIGURATION
        );
        // Legacy apps get the same window.
        let legacy = ActivitySpec {
            target_sdk: 30,
            ..Default::default()
        };
        let l = compute(&m, &legacy, None, &t);
        assert_eq!(l.config.screen_height_dp, 336);
        // Letterboxed content stays above the bar.
        let fixed = ActivitySpec {
            resizeable: false,
            ..Default::default()
        };
        let l = compute(&m, &fixed, Some(Size::new(300, 300)), &t);
        assert!(l.content.bottom <= 552, "{:?}", l.content);
        // A bar taller than the window leaves an empty app window, never a
        // negative one.
        m.bottom_bar_px = 5000;
        let l = compute(&m, &spec, None, &t);
        assert_eq!(l.content, Rect::new(0, 48, 800, 48));
    }

    #[test]
    fn traits_reach_the_configuration() {
        let spec = ActivitySpec::default();
        let m = metrics(800, 600, 96);
        let plain = compute(&m, &spec, None, &DeviceTraits::default()).config;
        assert_eq!(plain.touchscreen, TOUCHSCREEN_NOTOUCH);
        assert_eq!(plain.keyboard, KEYBOARD_QWERTY);
        assert_eq!(plain.hard_keyboard_hidden, HARDKEYBOARDHIDDEN_NO);
        assert_eq!(plain.ui_mode, UI_MODE_TYPE_NORMAL | UI_MODE_NIGHT_NO);
        let t = DeviceTraits {
            touchscreen: true,
            night: true,
            rtl: true,
            font_scale: 1.25,
            ..Default::default()
        };
        let dark = compute(&m, &spec, None, &t).config;
        assert_eq!(dark.touchscreen, TOUCHSCREEN_FINGER);
        assert_eq!(dark.ui_mode, UI_MODE_TYPE_NORMAL | UI_MODE_NIGHT_YES);
        assert_eq!(
            diff(&plain, &dark),
            CONFIG_TOUCHSCREEN | CONFIG_UI_MODE | CONFIG_LAYOUT_DIRECTION | CONFIG_FONT_SCALE
        );
    }

    #[test]
    fn resize_and_monitor_change_diffs() {
        let spec = ActivitySpec::default();
        let t = DeviceTraits::default();
        let a = compute(&metrics(800, 600, 96), &spec, None, &t).config;
        // Narrower: screen size and window, orientation flips.
        let b = compute(&metrics(500, 600, 96), &spec, None, &t).config;
        assert_eq!(
            diff(&a, &b),
            CONFIG_SCREEN_SIZE
                | CONFIG_SMALLEST_SCREEN_SIZE
                | CONFIG_ORIENTATION
                | CONFIG_SCREEN_LAYOUT
                | CONFIG_WINDOW_CONFIGURATION
        );
        // Moved to a 150% monitor with the same dp size: density and
        // window bounds change, sizes in dp do not.
        let c = compute(&metrics(1200, 900, 144), &spec, None, &t).config;
        assert_eq!(diff(&a, &c), CONFIG_DENSITY | CONFIG_WINDOW_CONFIGURATION);
        assert_eq!(diff(&a, &a), 0);
    }

    #[test]
    fn non_resizable_apps_are_letterboxed_not_stretched() {
        let spec = ActivitySpec {
            resizeable: false,
            orientation: RequestedOrientation::Portrait,
            ..Default::default()
        };
        // A 1920x1080 work area at 100%: 75% of the height below the
        // caption, at 16:9.
        let fixed = fixed_content_dp(&spec, Size::new(1920, 1040), 96, SizePreset::Large);
        assert_eq!(fixed, Size::new(425, 756));
        let t = DeviceTraits::default();

        // Window sized to the content: no letterbox.
        let init = initial_client_size(
            &spec,
            Some(fixed),
            Size::new(1920, 1040),
            96,
            SizePreset::Large,
        );
        assert_eq!(init, Size::new(425, 756 + 32));
        let l = compute(
            &metrics(init.width, init.height, 96),
            &spec,
            Some(fixed),
            &t,
        );
        assert!(!l.letterboxed);
        assert_eq!(l.content, Rect::new(0, 32, 425, 788));
        assert_eq!(
            (l.config.screen_width_dp, l.config.screen_height_dp),
            (425, 756)
        );
        assert_eq!(l.config.orientation, ORIENTATION_PORTRAIT);

        // Maximized: the same configuration, content centered below the
        // caption.
        let big = compute(&metrics(1920, 1040, 96), &spec, Some(fixed), &t);
        assert!(big.letterboxed);
        assert_eq!(big.scale, 1.0);
        assert_eq!(big.content, Rect::new(747, 158, 1172, 914));
        assert_eq!(big.config.window.bounds, Rect::new(0, 0, 425, 756));
        assert_eq!(diff(&l.config, &big.config), 0);

        // Moved to a 150% monitor of the same pixel size: the content keeps
        // its dp size (638x1134 px), which no longer fits below the 48 px
        // caption, so it is scaled down to the 992 px available.
        let hi = compute(&metrics(1920, 1040, 144), &spec, Some(fixed), &t);
        assert_eq!(
            (hi.config.screen_width_dp, hi.config.screen_height_dp),
            (425, 756)
        );
        assert_eq!(hi.config.density_dpi, 240);
        assert_eq!(hi.content.height(), 992);
        assert_eq!(hi.content.top, 48);
        assert!((hi.scale - 992.0 / 1134.0).abs() < 1e-4);
    }

    #[test]
    fn fixed_content_scales_down_uniformly_when_it_does_not_fit() {
        let spec = ActivitySpec {
            resizeable: false,
            ..Default::default()
        };
        let fixed = Size::new(400, 800);
        let t = DeviceTraits::default();
        // 432 px below a 32 px caption: half the height.
        let l = compute(&metrics(1000, 432, 96), &spec, Some(fixed), &t);
        assert!(l.letterboxed);
        assert_eq!(l.scale, 0.5);
        assert_eq!(l.content, Rect::new(400, 32, 600, 432));
        assert_eq!(
            (l.config.screen_width_dp, l.config.screen_height_dp),
            (400, 800)
        );
    }

    #[test]
    fn aspect_limits_shape_fixed_content() {
        let work = Size::new(1920, 1040);
        let base = ActivitySpec {
            resizeable: false,
            ..Default::default()
        };
        let landscape = ActivitySpec {
            orientation: RequestedOrientation::Landscape,
            ..base
        };
        let l = fixed_content_dp(&landscape, work, 96, SizePreset::Large);
        assert!(l.width > l.height);
        assert!(((l.width as f32 / l.height as f32) - 16.0 / 9.0).abs() < 0.01);
        let narrow = ActivitySpec {
            max_aspect_ratio: Some(1.5),
            ..base
        };
        let n = fixed_content_dp(&narrow, work, 96, SizePreset::Large);
        assert!(((n.height as f32 / n.width as f32) - 1.5).abs() < 0.01);
        let wide = ActivitySpec {
            min_aspect_ratio: Some(2.0),
            ..base
        };
        let w = fixed_content_dp(&wide, work, 96, SizePreset::Large);
        assert!(((w.height as f32 / w.width as f32) - 2.0).abs() < 0.01);
    }

    #[test]
    fn minimum_sizes() {
        let t = ActivitySpec::default();
        assert_eq!(min_client_size(&t, 96), Size::new(220, 252));
        assert_eq!(min_client_size(&t, 144), Size::new(330, 378));
        let big = ActivitySpec {
            min_width_dp: Some(400),
            min_height_dp: Some(100),
            ..t
        };
        assert_eq!(min_client_size(&big, 96), Size::new(400, 252));
        let fixed = ActivitySpec {
            resizeable: false,
            ..t
        };
        // A non-resizable app's window can be made as small as any other
        // (ADR 0110): its content is scaled down.
        assert_eq!(min_client_size(&fixed, 120), Size::new(275, 275 + 40));
        // A new resizable window respects the minimum on a tiny monitor.
        let s = initial_client_size(&big, None, Size::new(300, 200), 96, SizePreset::Large);
        assert_eq!(s, Size::new(400, 252));
    }

    const WORK_1080P: Size = Size::new(1920, 1032);

    /// Reports 132 and 145: on a 1080p laptop at 150% the phone was scaled
    /// to 265 dp, narrower than any phone, and apps' layouts broke.
    #[test]
    fn a_phone_window_on_a_small_screen_stays_as_wide_as_a_phone() {
        let spec = ActivitySpec::default();
        let phone = SizePreset::PhonePortrait;
        // (work area, dpi, content in dp).
        let cases = [
            // 1920x1080 at 150% and 125%, 1366x768 at 100%.
            (Size::new(1920, 1008), 144, Size::new(360, 607)),
            (Size::new(1920, 1020), 120, Size::new(371, 743)),
            (Size::new(1366, 720), 96, Size::new(360, 652)),
            // Room for the whole phone.
            (WORK_1080P, 96, Size::new(412, 829)),
        ];
        for (work, dpi, want) in cases {
            let s = initial_client_size(&spec, None, work, dpi, phone);
            let d = density_dpi(dpi);
            let caption = dip_to_px(CAPTION_HEIGHT_DIP, dpi);
            let dp = Size::new(px_to_dp(s.width, d), px_to_dp(s.height - caption, d));
            assert_eq!(dp, want, "{work:?} at {dpi}");
            assert!(s.width <= work.width && s.height <= work.height);
        }
        // Landscape on a narrow, tall monitor: the height is the short side.
        let land = SizePreset::PhoneLandscape;
        let s = initial_client_size(&spec, None, Size::new(600, 1000), 96, land);
        assert_eq!(s, Size::new(570, 360 + 32));
        // No wider than the monitor has room for.
        let s = initial_client_size(&spec, None, Size::new(300, 500), 96, phone);
        assert_eq!(s.width, 285);
        // A non-resizable app's window keeps the shape of its content.
        let fixed = ActivitySpec {
            resizeable: false,
            ..Default::default()
        };
        let work = Size::new(1920, 1008);
        let f = fixed_content_dp(&fixed, work, 144, phone);
        let s = initial_client_size(&fixed, Some(f), work, 144, phone);
        assert!(s.width < dip_to_px(NARROWEST_PRESET_DP, 144), "{s:?}");
    }

    #[test]
    fn a_saved_window_of_the_old_narrow_size_is_widened_and_no_other() {
        let spec = ActivitySpec::default();
        let work = Size::new(1920, 1008);
        let phone = SizePreset::PhonePortrait;
        let widen = |p: Placement, bar: i32| update_saved(p, &spec, work, 144, phone, bar);
        // As reported: 265 x 640 (rounded from the scaled window).
        let old = uniform_client_size(&spec, None, work, 144, Some(OLD_PHONE_DP));
        let p = Placement {
            left: 750,
            top: 18,
            width_dip: px_to_dip(old.width, 144),
            height_dip: px_to_dip(old.height, 144),
        };
        assert!(p.width_dip < 300, "{p:?}");
        let w = widen(p, 0);
        assert_eq!((w.left, w.top, w.width_dip), (750, 18, 360));
        assert_eq!(w.height_dip, p.height_dip);
        // With a bottom bar, which the saved height includes.
        let barred = Placement {
            height_dip: px_to_dip(old.height + 72, 144),
            ..p
        };
        assert_eq!(widen(barred, 72).width_dip, 360);
        // A size the user chose stays, however narrow.
        for (dw, dh) in [(-20, 0), (0, -40), (30, 30)] {
            let own = Placement {
                width_dip: p.width_dip + dw,
                height_dip: p.height_dip + dh,
                ..p
            };
            assert_eq!(widen(own, 0), own);
        }
    }

    #[test]
    fn a_saved_window_of_the_old_phone_height_gets_the_new_one_and_no_other() {
        let phone = SizePreset::PhonePortrait;
        let work = Size::new(1920, 1000);
        let at = |w: i32, h: i32| Placement {
            left: 1120,
            top: 124,
            width_dip: w,
            height_dip: h,
        };
        let update =
            |p: Placement, spec: &ActivitySpec, preset| update_saved(p, spec, work, 96, preset, 32);
        let free = ActivitySpec::default();
        let fixed = ActivitySpec {
            resizeable: false,
            ..Default::default()
        };
        // 412 x 915 with both bars, whether or not the app is resizable.
        for spec in [&free, &fixed] {
            assert_eq!(update(at(412, 979), spec, phone), at(412, 893));
            // The new size, and sizes the user chose, stay.
            for p in [at(412, 893), at(412, 950), at(500, 979), at(640, 420)] {
                assert_eq!(update(p, spec, phone), p);
            }
        }
        // Landscape phones and tablets did not change.
        let land = at(915, 412 + 64);
        assert_eq!(update(land, &free, SizePreset::PhoneLandscape), land);
        // A chosen size that a phone once had says nothing under another
        // preset.
        let p = at(412, 979);
        assert_eq!(update(p, &free, SizePreset::TabletLandscape), p);
        assert_eq!(update(p, &free, SizePreset::Large), p);
    }

    /// The whole window, bars included, has the shape of a phone's screen.
    #[test]
    fn a_phone_window_with_its_bars_has_a_phones_shape() {
        let bar = 32;
        let work = Size::new(1920, 1032 - bar);
        let s = initial_client_size(
            &ActivitySpec::default(),
            None,
            work,
            96,
            SizePreset::PhonePortrait,
        );
        let whole = Size::new(s.width, s.height + bar);
        assert_eq!(whole, Size::new(412, 893));
        let shape = whole.height as f32 / whole.width as f32;
        assert!((shape - 19.5 / 9.0).abs() < 0.005, "{shape}");
    }

    #[test]
    fn presets_size_a_new_resizable_window() {
        let spec = ActivitySpec::default();
        // 100%: the phone's 412x829 dp content plus the 32 dp caption.
        let cases = [
            (SizePreset::PhonePortrait, Size::new(412, 829 + 32)),
            (SizePreset::PhoneLandscape, Size::new(915, 412 + 32)),
            (SizePreset::TabletLandscape, Size::new(1280, 800 + 32)),
            // 3/4 of the work area.
            (SizePreset::Large, Size::new(1440, 774)),
        ];
        for (preset, want) in cases {
            assert_eq!(
                initial_client_size(&spec, None, WORK_1080P, 96, preset),
                want,
                "{preset:?}"
            );
        }
        // A tablet in portrait does not fit 1032 px: scaled uniformly to
        // 95% of the work area's height.
        let t = initial_client_size(&spec, None, WORK_1080P, 96, SizePreset::TabletPortrait);
        assert_eq!(
            t.height,
            (1032.0f32 * FIT_WORK_AREA_FRACTION).round() as i32
        );
        let aspect = t.height as f32 / t.width as f32;
        assert!((aspect - 1312.0 / 800.0).abs() < 0.01, "{t:?}");

        // 150% and a work area 1192 px high: phone portrait is 618 x 1292
        // px, too tall, so it is scaled to fit.
        let hi = initial_client_size(
            &spec,
            None,
            Size::new(2560, 1192),
            144,
            SizePreset::PhonePortrait,
        );
        assert_eq!(
            hi.height,
            (1192.0f32 * FIT_WORK_AREA_FRACTION).round() as i32
        );
        assert!(hi.width < hi.height);
        let want_aspect = (829.0 + 32.0) / 412.0;
        assert!(((hi.height as f32 / hi.width as f32) - want_aspect).abs() < 0.01);
        // 200% on a 3840x2160 monitor: fits as is.
        let uhd = initial_client_size(
            &spec,
            None,
            Size::new(3840, 2112),
            192,
            SizePreset::PhonePortrait,
        );
        assert_eq!(uhd, Size::new(824, 1722));

        // The window's configuration: a portrait phone, the preset's size
        // exactly, for every target SDK (ADR 0163).
        let l = compute(
            &metrics(412, 861, 96),
            &spec,
            None,
            &DeviceTraits::default(),
        );
        assert_eq!(l.config.orientation, ORIENTATION_PORTRAIT);
        assert_eq!(
            (l.config.screen_width_dp, l.config.screen_height_dp),
            (412, 829)
        );
        assert_eq!(l.config.smallest_screen_width_dp, 412);
        assert_eq!(l.config.screen_layout & 0x0f, SCREENLAYOUT_SIZE_NORMAL);
    }

    #[test]
    fn requested_orientation_turns_the_preset() {
        let landscape = ActivitySpec {
            orientation: RequestedOrientation::Landscape,
            ..Default::default()
        };
        let portrait = ActivitySpec {
            orientation: RequestedOrientation::Portrait,
            ..Default::default()
        };
        // A landscape-only game opens landscape with the phone portrait
        // default; the preset gives the size class.
        assert_eq!(
            initial_client_size(&landscape, None, WORK_1080P, 96, SizePreset::PhonePortrait),
            Size::new(915, 412 + 32)
        );
        assert_eq!(
            initial_client_size(&portrait, None, WORK_1080P, 96, SizePreset::PhoneLandscape),
            Size::new(412, 829 + 32)
        );
        // Not resizable: the preset's size class, the requested
        // orientation, the app's aspect ratio limits.
        let fixed = ActivitySpec {
            resizeable: false,
            ..landscape
        };
        assert_eq!(
            fixed_content_dp(&fixed, WORK_1080P, 96, SizePreset::PhonePortrait),
            Size::new(915, 412)
        );
        let limited = ActivitySpec {
            resizeable: false,
            max_aspect_ratio: Some(16.0 / 9.0),
            ..Default::default()
        };
        let f = fixed_content_dp(&limited, WORK_1080P, 96, SizePreset::PhonePortrait);
        assert_eq!(f.width, 412);
        assert_eq!(f.height, (412.0f32 * 16.0 / 9.0).round() as i32);
        let init =
            initial_client_size(&limited, Some(f), WORK_1080P, 96, SizePreset::PhonePortrait);
        assert_eq!(init, Size::new(f.width, f.height + 32));
        // A tablet's content is fitted to the work area below the caption.
        let tab = fixed_content_dp(
            &ActivitySpec {
                resizeable: false,
                ..Default::default()
            },
            WORK_1080P,
            96,
            SizePreset::TabletPortrait,
        );
        assert!(tab.height <= ((1032 - 32) as f32 * FIT_WORK_AREA_FRACTION).round() as i32);
        assert!(((tab.height as f32 / tab.width as f32) - 1.6).abs() < 0.01);
    }

    #[test]
    fn preset_names_round_trip() {
        for p in SizePreset::ALL {
            assert_eq!(SizePreset::parse(p.name()), Some(p));
        }
        assert_eq!(SizePreset::parse(" large\r"), Some(SizePreset::Large));
        assert_eq!(SizePreset::parse("huge"), None);
        assert_eq!(SizePreset::default(), SizePreset::PhonePortrait);
    }

    #[test]
    fn orientation_locked_apps_are_letterboxed_in_the_other_orientation() {
        let t = DeviceTraits::default();
        let landscape = ActivitySpec {
            orientation: RequestedOrientation::Landscape,
            ..Default::default()
        };
        // A landscape game in a landscape window: the whole window.
        let wide = compute(&metrics(915, 444, 96), &landscape, None, &t);
        assert!(!wide.letterboxed);
        assert_eq!(wide.config.orientation, ORIENTATION_LANDSCAPE);
        // The user makes the window portrait: the game stays landscape, at
        // the window's width and 16:9, centered below the caption, at its
        // real size (no scaling); the configuration follows the size.
        let tall = compute(&metrics(412, 947, 96), &landscape, None, &t);
        assert!(tall.letterboxed);
        assert_eq!(tall.scale, 1.0);
        assert_eq!(tall.config.orientation, ORIENTATION_LANDSCAPE);
        assert_eq!(tall.content.width(), 412);
        assert_eq!(tall.content.height(), 232);
        assert_eq!(tall.content.top, 32 + (915 - 232) / 2);
        assert_eq!(
            (tall.config.screen_width_dp, tall.config.screen_height_dp),
            (412, 232)
        );
        assert_eq!(tall.config.window.bounds.size(), tall.content.size());
        assert_ne!(diff(&wide.config, &tall.config) & CONFIG_SCREEN_SIZE, 0);

        // A portrait app in a landscape window: full height, 16:9.
        let portrait = ActivitySpec {
            orientation: RequestedOrientation::Portrait,
            ..Default::default()
        };
        let l = compute(&metrics(1200, 632, 96), &portrait, None, &t);
        assert!(l.letterboxed);
        assert_eq!(l.config.orientation, ORIENTATION_PORTRAIT);
        assert_eq!(l.content.height(), 600);
        assert_eq!(l.content.width(), (600.0f32 / (16.0 / 9.0)).round() as i32);
    }

    #[test]
    fn a_held_size_is_scaled_and_never_changes_the_configuration() {
        let traits = DeviceTraits::default();
        let spec = ActivitySpec {
            orientation: RequestedOrientation::Portrait,
            ..Default::default()
        };
        // Report 234: 360x576 dp at 150%, then a maximized 1080p window.
        let m = |w, h, dpi| WindowMetrics {
            client: Size::new(w, h),
            dpi,
            caption_px: dip_to_px(32, dpi),
            bottom_bar_px: dip_to_px(32, dpi),
        };
        let first = m(540, 960, 144);
        let open = compute(&first, &spec, None, &traits);
        assert_eq!(
            (open.config.screen_width_dp, open.config.screen_height_dp),
            (360, 576)
        );
        let held = HeldSize {
            size: open.config.window.bounds.size(),
            density_dpi: open.config.density_dpi,
        };
        // Where it opened: nothing is scaled.
        assert_eq!(compute_held(&first, held, &traits), open);
        assert!(!offers_fit(held, &open.config));
        // Maximized, a snapped half, small, taller, another monitor.
        for (w, h, dpi) in [
            (1920, 1008, 144),
            (960, 1008, 144),
            (400, 500, 144),
            (540, 1400, 144),
            (1280, 1300, 96),
            (3000, 2000, 192),
        ] {
            let m = m(w, h, dpi);
            let l = compute_held(&m, held, &traits);
            assert_eq!(diff(&open.config, &l.config), 0, "{w}x{h} at {dpi}");
            assert_eq!(l.config, open.config);
            let area = Rect::new(0, m.caption_px, w, h - m.bottom_bar_px);
            assert!(
                l.content.left >= area.left
                    && l.content.right <= area.right
                    && l.content.top >= area.top
                    && l.content.bottom <= area.bottom,
                "{l:?} in {area:?}"
            );
            assert!(
                l.content.width() == area.width() || l.content.height() == area.height(),
                "as large as fits: {l:?}"
            );
            assert!(offers_fit(held, &compute(&m, &spec, None, &traits).config));
        }
        let wide = compute_held(&m(1920, 1008, 144), held, &traits);
        assert!(wide.letterboxed && wide.scale > 1.0);
        // What the window would give it, and what ended the app before.
        let fresh = compute(&m(1920, 1008, 144), &spec, None, &traits);
        assert_eq!(
            (fresh.config.screen_width_dp, fresh.config.screen_height_dp),
            (342, 608)
        );
        assert_ne!(diff(&open.config, &fresh.config), 0);
    }

    #[test]
    fn placements_restore_dpi_aware_and_inside_the_work_area() {
        // Saved at 150%: a 618x1374 px client is 412x916 DIP.
        let outer = Rect::from_size(300, 10, Size::new(618 + 16, 1374 + 8));
        let p = placement_of(outer, Size::new(618, 1374), 144);
        assert_eq!(
            p,
            Placement {
                left: 300,
                top: 10,
                width_dip: 412,
                height_dip: 916
            }
        );
        let frame = Size::new(16, 8);
        let min = Size::new(220, 252);
        // The same monitor: the same rectangle.
        let work = Rect::new(0, 0, 2560, 1392);
        assert_eq!(
            restore_placement(&p, 144, work, Size::new(16, 8), Size::new(330, 378)),
            outer
        );
        // A 100% monitor: the same size in DIP.
        let r = restore_placement(&p, 96, Rect::new(0, 0, 1920, 1032), frame, min);
        assert_eq!(r, Rect::from_size(300, 10, Size::new(412 + 16, 916 + 8)));
        // A smaller monitor: shrunk to the work area and moved inside it.
        let small = Rect::new(0, 0, 1366, 728);
        let r = restore_placement(&p, 96, small, frame, min);
        assert_eq!(r.height(), 728);
        assert_eq!(r.top, 0);
        assert_eq!(r.width(), 412 + 16);
        // Off the right edge of a monitor to the left of the primary one.
        let left_mon = Rect::new(-1920, 0, 0, 1032);
        let far = Placement {
            left: -100,
            top: 900,
            width_dip: 500,
            height_dip: 400,
        };
        let r = restore_placement(&far, 96, left_mon, frame, min);
        assert_eq!(r, Rect::from_size(-516, 624, Size::new(516, 408)));
        // Never below the minimum.
        let tiny = Placement {
            width_dip: 10,
            height_dip: 10,
            ..far
        };
        let r = restore_placement(&tiny, 96, left_mon, frame, min);
        assert_eq!(r.size(), Size::new(236, 260));
        assert_eq!(px_to_dip(618, 144), 412);
        assert_eq!(px_to_dip(1001, 120), 801);
    }
}
