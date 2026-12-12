//! Where the offer goes on the screen (ADR 0208): the app says where it is
//! in its own window, and sysd works out the rest from the app's Windows
//! window, so that the list is over the app and nowhere else.

use andruna_compositor::config::WindowLayout;
use andruna_compositor::geom::Rect;
use andruna_ipc::passwords;

use crate::hardening::indicator::Geometry;

/// The narrowest list, in device independent pixels: user names are longer
/// than some fields.
const MIN_WIDTH: i32 = 240;

/// The offer's place for a list at `at` (pixels of the app's window) in a
/// Windows window at `g` whose content is laid out as `layout`; `None` when
/// the window is not shown or the place is outside it.
pub fn on_screen(
    g: &Geometry,
    layout: &WindowLayout,
    at: &passwords::Rect,
    rtl: bool,
) -> Option<Rect> {
    if !g.shown || g.client.is_empty() || at.right <= at.left || at.bottom <= at.top {
        return None;
    }
    let content = Rect::new(
        g.client.left + layout.content.left,
        g.client.top + layout.content.top,
        (g.client.left + layout.content.right).min(g.client.right),
        (g.client.top + layout.content.bottom).min(g.client.bottom),
    );
    if content.is_empty() {
        return None;
    }
    // The app names any numbers; f64 holds them, and the casts saturate.
    let x = |v: i32| (f64::from(content.left) + f64::from(v) * f64::from(layout.scale)) as i32;
    let y = |v: i32| (f64::from(content.top) + f64::from(v) * f64::from(layout.scale)) as i32;
    let (left, top, right, bottom) = (x(at.left), y(at.top), x(at.right), y(at.bottom));
    if top >= content.bottom
        || bottom <= content.top
        || left >= content.right
        || right <= content.left
    {
        return None;
    }
    let least = (MIN_WIDTH * g.dpi as i32 / 96).min(content.width());
    let width = right.saturating_sub(left).clamp(least, content.width());
    let height = bottom.saturating_sub(top).min(content.height());
    let start = if rtl {
        right.saturating_sub(width)
    } else {
        left
    };
    let left = start.clamp(content.left, content.right - width);
    let top = top.clamp(content.top, content.bottom - height);
    Some(Rect::new(left, top, left + width, top + height))
}

#[cfg(test)]
mod tests {
    use super::*;
    use andruna_compositor::config::{Configuration, WindowConfiguration};

    fn geometry() -> Geometry {
        Geometry {
            client: Rect::new(-1000, 100, -200, 1300),
            dpi: 144,
            buttons_left: None,
            caption_px: None,
            shown: true,
        }
    }

    /// Content below a caption of 48 pixels, at `scale`.
    fn layout(scale: f32) -> WindowLayout {
        WindowLayout {
            config: Configuration {
                font_scale: 1.0,
                density_dpi: 240,
                screen_width_dp: 0,
                screen_height_dp: 0,
                smallest_screen_width_dp: 0,
                orientation: 0,
                screen_layout: 0,
                ui_mode: 0,
                touchscreen: 0,
                keyboard: 0,
                keyboard_hidden: 0,
                hard_keyboard_hidden: 0,
                navigation: 0,
                navigation_hidden: 0,
                window: WindowConfiguration {
                    bounds: Rect::new(0, 0, 0, 0),
                    app_bounds: Rect::new(0, 0, 0, 0),
                    max_bounds: Rect::new(0, 0, 0, 0),
                    windowing_mode: 0,
                },
            },
            content: Rect::new(0, 48, 800, 1200),
            scale,
            letterboxed: false,
        }
    }

    fn at(left: i32, top: i32, right: i32, bottom: i32) -> passwords::Rect {
        passwords::Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn the_list_is_under_the_field() {
        let p = on_screen(&geometry(), &layout(1.0), &at(40, 300, 740, 420), false);
        assert_eq!(p, Some(Rect::new(-960, 448, -260, 568)));
        // A window whose content is drawn smaller.
        let p = on_screen(&geometry(), &layout(0.5), &at(40, 300, 1440, 420), false);
        assert_eq!(p, Some(Rect::new(-980, 298, -280, 358)));
    }

    #[test]
    fn a_narrow_field_gets_a_wider_list_inside_the_window() {
        let l = layout(1.0);
        // 240 dp are 360 pixels here.
        let p = on_screen(&geometry(), &l, &at(40, 0, 140, 100), false).unwrap();
        assert_eq!((p.left, p.width()), (-960, 360));
        let p = on_screen(&geometry(), &l, &at(500, 0, 600, 100), true).unwrap();
        assert_eq!((p.right, p.width()), (-400, 360));
        let p = on_screen(&geometry(), &l, &at(700, 0, 790, 100), false).unwrap();
        assert_eq!(p.right, -200);
    }

    #[test]
    fn nothing_outside_the_app() {
        let l = layout(1.0);
        let mut g = geometry();
        assert_eq!(on_screen(&g, &l, &at(0, 1200, 100, 1300), false), None);
        assert_eq!(on_screen(&g, &l, &at(0, -200, 100, -100), false), None);
        assert_eq!(on_screen(&g, &l, &at(900, 0, 1000, 10), false), None);
        assert_eq!(on_screen(&g, &l, &at(10, 10, 10, 10), false), None);
        let huge = at(i32::MIN, i32::MIN, i32::MAX, i32::MAX);
        let p = on_screen(&g, &l, &huge, false).unwrap();
        assert_eq!(p, Rect::new(-1000, 148, -200, 1300));
        g.shown = false;
        assert_eq!(on_screen(&g, &l, &at(40, 300, 740, 420), false), None);
    }
}
