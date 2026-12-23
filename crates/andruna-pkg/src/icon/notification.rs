//! A notification's icons, drawn for Windows (ADR 0200).
//!
//! An Android notification has a small icon, usually a white drawable of
//! the app's resources that the system tints, and may have a large icon (a
//! contact's photo, an album cover). A Windows notification has one logo
//! of 48 by 48 px (at 100%), so [`compose`] draws them into one image: the
//! large icon with the small one in its corner, or the small one alone.
//! The small icon is drawn as Android's notification shade does: its shape
//! in white on a disc of the notification's color. An icon that has colors
//! of its own is drawn as it is.
//!
//! [`resource`] draws a drawable resource from the app's APKs (the base and
//! its splits) and the framework's, [`image`] an encoded image.

use std::path::{Path, PathBuf};

use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, Rect, Transform};

use super::{Drawable, Loader, MASK_CORNER, MAX_BITMAP, Source, attr, decode_bitmap, draw_bitmap};
use crate::arsc::{Preferences, ResTable};
use crate::axml::Value;
use crate::sys::MappedFile;
use crate::zip::Archive;

/// Side of the composed image: the logo's 48 px at 200%.
pub const SIZE: u32 = 96;

/// Side of the small icon's disc on a large icon.
const BADGE: f32 = 40.0;

/// Side of the small icon's shape, as a fraction of its disc.
const GLYPH: f32 = 0.6;

/// The disc's color when the notification names none.
const DEFAULT_COLOR: u32 = 0xFF5F_6368;

/// Side a resource is drawn at before it is composed.
const RASTER: u32 = 192;

/// A drawn icon.
#[derive(Clone)]
pub struct Raster(Pixmap);

impl Raster {
    fn new(p: Pixmap) -> Option<Self> {
        // An icon nobody can see is no icon.
        p.pixels().iter().any(|p| p.alpha() > 0).then_some(Self(p))
    }

    /// Whether Android would tint it: a gray shape on a transparent ground.
    /// (A gray square without transparency would become a blank square.)
    fn is_shape(&self) -> bool {
        let mut opaque = 0;
        for p in self.0.pixels() {
            if p.alpha() < 50 {
                continue;
            }
            opaque += 1;
            let c = p.demultiply();
            let (r, g, b) = (c.red(), c.green(), c.blue());
            if r.abs_diff(g) > 20 || g.abs_diff(b) > 20 || r.abs_diff(b) > 20 {
                return false;
            }
        }
        opaque * 10 < self.0.pixels().len() * 9
    }

    /// Its shape in one color.
    fn tinted(&self, argb: u32) -> Pixmap {
        let mut out = self.0.clone();
        let c = [(argb >> 16) as u8, (argb >> 8) as u8, argb as u8];
        for p in out.data_mut().chunks_exact_mut(4) {
            let a = p[3] as u32;
            for (v, c) in p.iter_mut().zip(c) {
                *v = ((c as u32 * a + 127) / 255) as u8;
            }
        }
        out
    }
}

/// An encoded image (PNG or WebP), at most [`MAX_BITMAP`] px a side.
pub fn image(bytes: &[u8]) -> Option<Raster> {
    let name = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        // The size is in the first chunk: checked before anything is
        // allocated for it.
        let side = |at: usize| Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
        if side(16)? > MAX_BITMAP || side(20)? > MAX_BITMAP {
            return None;
        }
        "x.png"
    } else {
        "x.webp"
    };
    Raster::new(decode_bitmap(name, bytes)?)
}

/// Draws the drawable resource `id` of the app whose APKs are `apks` (the
/// base first). `framework` is `framework-res.apk`, for the framework's
/// drawables and the colors the app's refer to. A theme attribute counts
/// as white: there is no theme here, and the shape is what matters.
pub fn resource(apks: &[PathBuf], framework: Option<&Path>, id: u32) -> Option<Raster> {
    let maps: Vec<MappedFile> = apks
        .iter()
        .map(PathBuf::as_path)
        .chain(framework)
        .filter_map(|p| MappedFile::open(p).ok())
        .collect();
    let archives: Vec<Archive<'_>> = maps.iter().filter_map(|m| Archive::parse(m).ok()).collect();
    let tables: Vec<Option<ResTable>> = archives
        .iter()
        .map(|a| ResTable::parse(&a.read(a.find("resources.arsc")?).ok()?).ok())
        .collect();
    draw_resource(
        archives
            .iter()
            .zip(&tables)
            .map(|(apk, t)| Source {
                apk,
                table: t.as_ref(),
            })
            .collect(),
        id,
    )
}

fn draw_resource(sources: Vec<Source<'_, '_>>, id: u32) -> Option<Raster> {
    let loader = Loader {
        sources,
        prefs: Preferences {
            density: 640,
            ..Preferences::default()
        },
        attribute_color: Some(0xFFFF_FFFF),
    };
    let d = loader.drawable_value(&Value::Reference(id), 0)?;
    let d = match d {
        // A bitmap keeps its own size and shape.
        Drawable::Bitmap(b) => return Raster::new(b),
        d => d,
    };
    let ratio = match &d {
        Drawable::Vector(v) => {
            let side = |n: &str| {
                attr(v, n)
                    .and_then(|_| loader.float(v, n))
                    .filter(|f| *f > 0.0)
            };
            side("viewportWidth")? / side("viewportHeight")?
        }
        _ => 1.0,
    };
    let mut pm = Pixmap::new(RASTER, RASTER)?;
    let rect = fit(
        ratio,
        Rect::from_xywh(0.0, 0.0, RASTER as f32, RASTER as f32)?,
    )?;
    loader.draw(&d, &mut pm, rect, None);
    Raster::new(pm)
}

/// The largest rectangle of `ratio` (width to height) centered in `r`.
fn fit(ratio: f32, r: Rect) -> Option<Rect> {
    let (w, h) = if ratio >= r.width() / r.height() {
        (r.width(), r.width() / ratio)
    } else {
        (r.height() * ratio, r.height())
    };
    Rect::from_xywh(
        r.x() + (r.width() - w) / 2.0,
        r.y() + (r.height() - h) / 2.0,
        w,
        h,
    )
}

fn draw_fitted(out: &mut Pixmap, p: &Pixmap, r: Rect) -> Option<()> {
    let at = fit(p.width() as f32 / p.height() as f32, r)?;
    draw_bitmap(out, p, at, None);
    Some(())
}

fn solid(argb: u32) -> Paint<'static> {
    let mut p = Paint {
        anti_alias: true,
        ..Default::default()
    };
    p.set_color(Color::from_rgba8(
        (argb >> 16) as u8,
        (argb >> 8) as u8,
        argb as u8,
        255,
    ));
    p
}

/// The small icon in `r`: its shape on a disc of `color`, or as it is when
/// it has colors.
fn draw_small(out: &mut Pixmap, small: &Raster, color: u32, r: Rect) -> Option<()> {
    if !small.is_shape() {
        return draw_fitted(out, &small.0, r);
    }
    // Android ignores the color's transparency; 0 is COLOR_DEFAULT.
    let color = if color == 0 { DEFAULT_COLOR } else { color };
    let (cr, cg, cb) = ((color >> 16) & 0xff, (color >> 8) & 0xff, color & 0xff);
    let light = (cr * 299 + cg * 587 + cb * 114) / 1000 > 170;
    let disc = PathBuilder::from_circle(
        r.x() + r.width() / 2.0,
        r.y() + r.height() / 2.0,
        r.width() / 2.0,
    )?;
    out.fill_path(
        &disc,
        &solid(color),
        FillRule::Winding,
        Transform::identity(),
        None,
    );
    let glyph = small.tinted(if light { 0xFF20_2124 } else { 0xFFFF_FFFF });
    let side = r.width() * GLYPH;
    let inner = Rect::from_xywh(
        r.x() + (r.width() - side) / 2.0,
        r.y() + (r.height() - side) / 2.0,
        side,
        side,
    )?;
    draw_fitted(out, &glyph, inner)
}

/// The notification's logo as a PNG of [`SIZE`] px: the large icon with the
/// small one in its corner, or the one there is. `None` without either.
pub fn compose(small: Option<&Raster>, large: Option<&Raster>, color: u32) -> Option<Vec<u8>> {
    let mut out = Pixmap::new(SIZE, SIZE)?;
    let side = SIZE as f32;
    let all = Rect::from_xywh(0.0, 0.0, side, side)?;
    match (small, large) {
        (None, None) => return None,
        (Some(s), None) => draw_small(&mut out, s, color, all)?,
        (small, Some(l)) => {
            draw_fitted(&mut out, &l.0, all)?;
            if let Some(s) = small {
                let corner = Rect::from_xywh(side - BADGE, side - BADGE, BADGE, BADGE)?;
                draw_small(&mut out, s, color, corner)?;
            }
        }
    }
    out.encode_png().ok()
}

/// `r` as an `.ico` file, for the shell (an app's shortcut, ADR 0251).
pub fn ico(r: &Raster) -> Option<Vec<u8>> {
    let mut images = Vec::new();
    for size in super::ICO_SIZES.into_iter().filter(|s| *s <= 64) {
        let mut out = Pixmap::new(size, size)?;
        let all = Rect::from_xywh(0.0, 0.0, size as f32, size as f32)?;
        draw_fitted(&mut out, &r.0, all)?;
        images.push((size, out.encode_png().ok()?));
    }
    Some(super::encode_ico(&images))
}

/// `png` (the app's icon as installed) at the logo's size, for a
/// notification whose own icons cannot be shown.
pub fn app_icon(png: &[u8]) -> Option<Vec<u8>> {
    compose(None, Some(&image(png)?), 0)
}

/// An adaptive icon given as one bitmap (`Icon.createWithAdaptiveBitmap`):
/// the inner 72 of its 108 dp, masked as [`super::render`] masks launcher
/// icons.
pub fn adaptive(full: Raster) -> Option<Raster> {
    let side = RASTER as f32;
    let mut out = Pixmap::new(RASTER, RASTER)?;
    let shape = super::rounded_rect(Rect::from_xywh(0.0, 0.0, side, side)?, MASK_CORNER * side)?;
    let mut mask = tiny_skia::Mask::new(RASTER, RASTER)?;
    mask.fill_path(&shape, FillRule::Winding, true, Transform::identity());
    let layer = Rect::from_xywh(-side / 4.0, -side / 4.0, side * 1.5, side * 1.5)?;
    draw_bitmap(&mut out, &full.0, layer, Some(&mask));
    Raster::new(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::apk::circle_png;
    use crate::testkit::arscw::{TableBuilder, Val};
    use crate::testkit::axmlw::{XmlAttr, XmlElement, XmlValue, write_xml};
    use crate::testkit::zipw::{ZipEntry, ZipWriter};

    fn pixel(png: &[u8], x: u32, y: u32) -> (u8, u8, u8, u8) {
        let p = Pixmap::decode_png(png).unwrap();
        assert_eq!((p.width(), p.height()), (SIZE, SIZE));
        let c = p.pixel(x, y).unwrap().demultiply();
        (c.red(), c.green(), c.blue(), c.alpha())
    }

    fn apk(table: &TableBuilder, files: Vec<ZipEntry>) -> Vec<u8> {
        let mut w = ZipWriter::new();
        w.add(ZipEntry::stored("resources.arsc", table.build()).align(4));
        for f in files {
            w.add(f);
        }
        w.finish()
    }

    /// A vector of 24 by 24 with a square of 12 in the middle.
    fn square(fill: XmlValue) -> Vec<u8> {
        let side = |n: &str, id| XmlAttr::android(n, id, XmlValue::Float(24.0));
        write_xml(
            &XmlElement::new("vector")
                .attr(side("viewportWidth", 0x0101_0402))
                .attr(side("viewportHeight", 0x0101_0403))
                .child(
                    XmlElement::new("path")
                        .attr(XmlAttr::android("fillColor", 0x0101_0404, fill))
                        .attr(XmlAttr::android_str(
                            "pathData",
                            0x0101_0405,
                            "M6,6h12v12h-12z",
                        )),
                ),
            false,
        )
    }

    fn draw(apks: &[&[u8]], id: u32) -> Option<Raster> {
        let archives: Vec<Archive<'_>> = apks.iter().map(|a| Archive::parse(a).unwrap()).collect();
        let tables: Vec<ResTable> = archives
            .iter()
            .map(|a| ResTable::parse(&a.read_name("resources.arsc").unwrap().unwrap()).unwrap())
            .collect();
        draw_resource(
            archives
                .iter()
                .zip(&tables)
                .map(|(apk, t)| Source {
                    apk,
                    table: Some(t),
                })
                .collect(),
            id,
        )
    }

    /// The usual small icon: a vector filled with the framework's white,
    /// which only the framework's table knows.
    #[test]
    fn a_vector_filled_with_a_framework_color() {
        let mut fw = TableBuilder::with_id("android", 1);
        let white = fw.add("color", "white", &[("", Val::Color(0xFFFF_FFFF))]);
        let fw = apk(&fw, Vec::new());
        let mut t = TableBuilder::new("com.example.app");
        let id = t.add("drawable", "ic", &[("", Val::Str("res/ic.xml".into()))]);
        let app = apk(
            &t,
            vec![ZipEntry::deflated(
                "res/ic.xml",
                square(XmlValue::Ref(white)),
            )],
        );
        assert!(
            draw(&[&app], id).is_none(),
            "nothing to see without the framework"
        );
        let small = draw(&[&app, &fw], id).unwrap();
        let png = compose(Some(&small), None, 0xFF1E_88E5).unwrap();
        // The shape in white, the disc in the notification's color, and
        // nothing in the corner.
        assert_eq!(pixel(&png, 48, 48), (255, 255, 255, 255));
        assert_eq!(pixel(&png, 48, 8), (0x1E, 0x88, 0xE5, 255));
        assert_eq!(pixel(&png, 1, 1).3, 0);
        // On a light disc the shape is dark.
        let png = compose(Some(&small), None, 0xFFFF_EB3B).unwrap();
        assert!(pixel(&png, 48, 48).0 < 64);
    }

    /// The drawable's densities are in a split, under a path the base has
    /// too.
    #[test]
    fn a_bitmap_of_a_density_split() {
        let files = |c| vec![ZipEntry::stored("res/a.png", circle_png(48, c))];
        let mut t = TableBuilder::new("com.example.app");
        let id = t.add("drawable", "ic", &[("", Val::Str("res/a.png".into()))]);
        let base = apk(&t, files(0xFFFF_0000));
        let mut t = TableBuilder::new("com.example.app");
        assert_eq!(
            id,
            t.add(
                "drawable",
                "ic",
                &[("xxhdpi", Val::Str("res/a.png".into()))]
            )
        );
        let split = apk(&t, files(0xFF00_FF00));
        let small = draw(&[&base, &split], id).unwrap();
        // It has a color of its own: drawn as it is, without a disc.
        let png = compose(Some(&small), None, 0xFF00_00FF).unwrap();
        assert_eq!(pixel(&png, 48, 48), (0, 255, 0, 255));
        assert_eq!(pixel(&png, 1, 1).3, 0);
    }

    #[test]
    fn a_large_icon_carries_the_small_one() {
        let large = image(&circle_png(200, 0xFFCC_2200)).unwrap();
        let small = image(&circle_png(24, 0xFFFF_FFFF)).unwrap();
        let png = compose(Some(&small), Some(&large), 0xFF00_7700).unwrap();
        assert_eq!(pixel(&png, 40, 40), (0xCC, 0x22, 0, 255));
        // The badge's center is the shape, its edge the disc.
        assert_eq!(pixel(&png, 76, 76), (255, 255, 255, 255));
        assert_eq!(pixel(&png, 76, 59), (0, 0x77, 0, 255));
        let alone = compose(None, Some(&large), 0).unwrap();
        assert_eq!(pixel(&alone, 76, 76), (0xCC, 0x22, 0, 255));
    }

    #[test]
    fn what_cannot_be_drawn_is_none() {
        assert!(compose(None, None, 0).is_none());
        assert!(image(b"not an image").is_none());
        // A PNG that claims to be huge is refused by its header.
        let mut big = circle_png(8, 0xFFFF_FFFF);
        big[16..20].copy_from_slice(&100_000u32.to_be_bytes());
        assert!(image(&big).is_none());
        // Fully transparent.
        assert!(image(&circle_png(8, 0)).is_none());
        assert!(resource(&[PathBuf::from("no-such.apk")], None, 0x7f01_0000).is_none());
    }

    #[test]
    fn adaptive_bitmaps_are_masked() {
        // A full square of a color.
        let mut p = Pixmap::new(108, 108).unwrap();
        p.fill(Color::from_rgba8(0, 0x88, 0, 255));
        let icon = adaptive(image(&p.encode_png().unwrap()).unwrap()).unwrap();
        let png = compose(Some(&icon), None, 0).unwrap();
        assert_eq!(pixel(&png, 48, 48), (0, 0x88, 0, 255));
        assert_eq!(pixel(&png, 0, 0).3, 0);
    }
}
