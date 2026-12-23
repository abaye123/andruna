//! The window chrome on the real desktop (ADR 0145, ADR 0163): the title
//! bar is above the app's window and the bottom bar below it, neither over
//! its pixels; its back button and the
//! location indicator are UI Automation buttons with names, tooltips and
//! the Invoke pattern; Back sends `KEYCODE_BACK`, the indicator asks for
//! the manual location choice; the bar mirrors for right-to-left languages
//! and is sized by DPI.

use std::sync::Mutex;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use andruna_compositor::android::keycode;
use andruna_compositor::chrome::{
    BACK_WIDTH_DIP, Button, ChromeText, INDICATOR_WIDTH_DIP, LocationUse, bar_height,
};
use andruna_compositor::compositor::{Compositor, Event, WindowId, WindowSpec};
use andruna_compositor::config::{self, CAPTION_HEIGHT_DIP};
use andruna_compositor::geom::{Rect, Size};
use andruna_compositor::input::InputEvent;
use andruna_compositor::surface::{BufferFormat, NativeSurface, create_device};
use andruna_compositor::sys::gfx::Image;
use andruna_compositor::sys::{capture, inject, toast, uia, win};

static DESKTOP: Mutex<()> = Mutex::new(());

fn desktop() -> std::sync::MutexGuard<'static, ()> {
    let g = DESKTOP.lock().unwrap_or_else(|e| e.into_inner());
    win::init_thread();
    g
}

fn wait_for<T>(
    rx: &Receiver<Event>,
    timeout: Duration,
    mut f: impl FnMut(&Event) -> Option<T>,
) -> Option<T> {
    let end = Instant::now() + timeout;
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(left) {
            Ok(e) => {
                if let Some(t) = f(&e) {
                    return Some(t);
                }
            }
            Err(_) => return None,
        }
    }
    None
}

fn poll<T>(timeout: Duration, mut f: impl FnMut() -> Option<T>) -> Option<T> {
    let end = Instant::now() + timeout;
    loop {
        if let Some(t) = f() {
            return Some(t);
        }
        if Instant::now() > end {
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// (b, g, r) at a pixel.
fn pixel(img: &Image, x: i32, y: i32) -> (u8, u8, u8) {
    let i = ((y as u32 * img.width + x as u32) * 4) as usize;
    (img.bgra[i], img.bgra[i + 1], img.bgra[i + 2])
}

fn near(c: (u8, u8, u8), want: (u8, u8, u8)) -> bool {
    let d = |a: u8, b: u8| (a as i32 - b as i32).abs() <= 8;
    d(c.0, want.0) && d(c.1, want.1) && d(c.2, want.2)
}

const RED: (u8, u8, u8) = (0, 0, 255);

fn open(c: &Compositor, rx: &Receiver<Event>, rtl: bool) -> (WindowId, win::Hwnd, u32) {
    let text = ChromeText {
        rtl,
        ..ChromeText::default()
    };
    let w = c
        .create_window(WindowSpec {
            title: "Andruna chrome test".into(),
            client_size: Some(Size::new(480, 640)),
            bottom_bar: true,
            chrome_text: text,
            ..Default::default()
        })
        .expect("window");
    let h = win::Hwnd(c.native_window(w).unwrap().unwrap());
    let dpi = win::dpi(h);
    // The first configuration.
    wait_for(rx, Duration::from_secs(5), |e| {
        matches!(e, Event::Configuration { window, .. } if *window == w).then_some(())
    })
    .expect("configuration");
    (w, h, dpi)
}

fn back_keys(rx: &Receiver<Event>, w: WindowId) -> bool {
    let mut down = false;
    wait_for(rx, Duration::from_secs(5), |e| match e {
        Event::Input {
            window,
            event: InputEvent::Key(k),
            ..
        } if *window == w && k.key_code == keycode::BACK => {
            if k.action == andruna_compositor::android::key::ACTION_DOWN {
                down = true;
                None
            } else {
                down.then_some(())
            }
        }
        _ => None,
    })
    .is_some()
}

#[test]
fn bottom_bar_is_outside_the_app_window() {
    let _g = desktop();
    let (c, rx) = Compositor::start().expect("compositor");
    let (w, _h, dpi) = open(&c, &rx, false);
    let bar = bar_height(true, dpi);
    let caption = config::dip_to_px(CAPTION_HEIGHT_DIP, dpi);
    let l = c.layout(w).unwrap().expect("layout");
    // The app's window is the client area between the title bar and the
    // bottom bar (ADR 0163).
    assert_eq!(
        l.config.window.bounds.size(),
        Size::new(480, 640 - caption - bar)
    );
    assert_eq!(l.content, Rect::new(0, caption, 480, 640 - bar));

    // A surface larger than the app's window, red: neither bar is drawn
    // over its pixels (they are clipped), the app shows right below the
    // title bar and right above the bottom bar.
    let (_sid, handle) = c
        .create_surface(w, 0, Rect::new(0, 0, 480, 640))
        .expect("surface");
    let device = create_device().expect("device");
    let s = NativeSurface::open(&device, &handle, BufferFormat::Rgba8888).expect("swap chain");
    s.clear([1.0, 0.0, 0.0, 1.0]).unwrap();
    s.present(0).unwrap();
    c.first_frame(w).unwrap();
    let img = poll(Duration::from_secs(3), || {
        let img = c.screenshot(w).ok()?;
        near(pixel(&img, 240, 320), RED).then_some(img)
    })
    .expect("the app's pixels");
    let above = pixel(&img, 240, 640 - bar - 2);
    assert!(near(above, RED), "above the bar: {above:?}");
    let top = pixel(&img, 240, caption + 1);
    assert!(near(top, RED), "below the title bar: {top:?}");
    let in_caption = pixel(&img, 240, caption - 2);
    assert!(
        !near(in_caption, RED),
        "the title bar shows the app: {in_caption:?}"
    );
    for x in [100, 240, 380] {
        let in_bar = pixel(&img, x, 640 - bar / 2);
        assert!(
            !near(in_bar, RED),
            "the bar at x {x} shows the app: {in_bar:?}"
        );
    }

    // Resizing keeps the bar out of the app's window.
    c.set_client_size(w, Size::new(600, 500)).unwrap();
    let l = poll(Duration::from_secs(5), || {
        c.layout(w)
            .ok()
            .flatten()
            .filter(|l| l.config.window.bounds.width() == 600)
    })
    .expect("resized");
    assert_eq!(l.config.window.bounds.height(), 500 - caption - bar);
    c.close(w).unwrap();
}

#[test]
fn chrome_buttons_are_named_and_invoked() {
    let _g = desktop();
    let (c, rx) = Compositor::start().expect("compositor");
    let (w, h, dpi) = open(&c, &rx, false);
    let bar = bar_height(true, dpi);
    let origin = win::client_to_screen(h, Rect::new(0, 0, 0, 0));

    // UI Automation finds both back buttons, named, with their tooltip as
    // help text, never in the keyboard's tab order.
    let back = poll(Duration::from_secs(5), || {
        uia::find(h, Button::BarBack.automation_id())
    })
    .expect("the bottom bar's back button in UI Automation");
    assert_eq!(back.name, "Back");
    assert!(back.help.contains("Alt+Left"), "{back:?}");
    assert_eq!(back.control_type, 50000, "a button");
    assert!(!back.focusable);
    let want = Rect::new(0, 640 - bar, config::dip_to_px(BACK_WIDTH_DIP, dpi), 640)
        .offset(origin.left, origin.top);
    assert_eq!(back.rect, want);
    let caption_back = uia::find(h, Button::CaptionBack.automation_id()).expect("caption back");
    assert_eq!(caption_back.name, "Back");
    assert_eq!(caption_back.rect.top, origin.top);

    // Invoking it sends Back to the app.
    assert!(uia::invoke(h, Button::BarBack.automation_id()));
    assert!(back_keys(&rx, w), "no KEYCODE_BACK from the bottom bar");

    // "Report a problem", left of Windows' buttons, and in the window menu.
    let report = uia::find(h, Button::Report.automation_id()).expect("the report button");
    assert_eq!(report.name, "Report a problem");
    assert_eq!(report.help, "Report a problem with this app");
    assert_eq!(report.rect.top, origin.top);
    let system = win::caption_button_bounds(h).expect("Windows' buttons");
    assert_eq!(report.rect.right, origin.left + system.left);
    let reported = || {
        wait_for(&rx, Duration::from_secs(5), |e| {
            matches!(e, Event::ReportProblem { window } if *window == w).then_some(())
        })
        .is_some()
    };
    assert!(uia::invoke(h, Button::Report.automation_id()));
    assert!(reported(), "the button did not ask for a report");
    let id = win::menu_item(h, "Report a problem").expect("the window menu's item");
    win::post_syscommand(h, id);
    assert!(reported(), "the menu did not ask for a report");

    // No location indicator until the app uses the location.
    assert!(uia::find(h, Button::Location.automation_id()).is_none());
    c.location_used(w, LocationUse::Status).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        uia::find(h, Button::Location.automation_id()).is_none(),
        "a status check turned the indicator on"
    );
    c.location_used(
        w,
        LocationUse::Position {
            hold: Duration::from_secs(1),
        },
    )
    .unwrap();
    let ind = poll(Duration::from_secs(5), || {
        uia::find(h, Button::Location.automation_id())
    })
    .expect("the location indicator");
    assert_eq!(ind.name, "Location in use");
    assert!(ind.help.contains("choose a location"), "{ind:?}");
    // At the bar's trailing (right) edge.
    assert_eq!(ind.rect.right, origin.left + 480);
    assert_eq!(
        ind.rect.width(),
        config::dip_to_px(INDICATOR_WIDTH_DIP, dpi)
    );
    // Invoking it asks for the manual location choice.
    assert!(uia::invoke(h, Button::Location.automation_id()));
    assert!(
        wait_for(&rx, Duration::from_secs(5), |e| {
            matches!(e, Event::LocationIndicator { window } if *window == w).then_some(())
        })
        .is_some(),
        "no location choice request"
    );
    // The app stops: the indicator goes.
    c.location_used(w, LocationUse::Stopped).unwrap();
    assert!(
        poll(Duration::from_secs(5), || uia::find(
            h,
            Button::Location.automation_id()
        )
        .is_none()
        .then_some(()))
        .is_some(),
        "the indicator stayed"
    );

    // A real click on the bar's back button, and the tooltip of a resting
    // pointer, when the window is on top under the pointer.
    let center = (want.left + want.width() / 2, want.top + want.height() / 2);
    if win::window_at(center.0, center.1) != Some(h.0) {
        eprintln!("click and tooltip: the window is covered; skipped");
    } else {
        inject::mouse_move(center.0, center.1).unwrap();
        let tip = poll(Duration::from_secs(3), || {
            toast::tooltip_window().filter(|t| t.visible)
        });
        match tip {
            None => eprintln!("tooltip: no pointer hover (no interactive desktop); skipped"),
            Some(t) => {
                assert!(t.click_through && t.no_activate && !t.foreground, "{t:?}");
                // Above the bar's button or below it, near it.
                assert!(
                    (t.rect.left - want.left).abs() < 400 && (t.rect.top - want.top).abs() < 200,
                    "tooltip at {:?} for {want:?}",
                    t.rect
                );
            }
        }
        match inject::mouse_click(center.0, center.1) {
            Ok(()) => assert!(back_keys(&rx, w), "no KEYCODE_BACK from a click"),
            Err(e) => eprintln!("click: {e}; skipped"),
        }
        // Leaving hides the tooltip.
        inject::mouse_move(origin.left + 240, origin.top + 300).unwrap();
        assert!(
            poll(Duration::from_secs(3), || toast::tooltip_window()
                .is_none_or(|t| !t.visible)
                .then_some(()))
            .is_some(),
            "the tooltip stayed"
        );
    }
    c.close(w).unwrap();
}

#[test]
fn bottom_bar_mirrors_right_to_left() {
    let _g = desktop();
    let (c, rx) = Compositor::start().expect("compositor");
    let (w, h, dpi) = open(&c, &rx, true);
    let origin = win::client_to_screen(h, Rect::new(0, 0, 0, 0));
    let back = poll(Duration::from_secs(5), || {
        uia::find(h, Button::BarBack.automation_id())
    })
    .expect("back");
    // Back at the right edge, the indicator at the left.
    assert_eq!(back.rect.right, origin.left + 480);
    assert_eq!(back.rect.width(), config::dip_to_px(BACK_WIDTH_DIP, dpi));
    c.location_used(
        w,
        LocationUse::Position {
            hold: Duration::from_secs(5),
        },
    )
    .unwrap();
    let ind = poll(Duration::from_secs(5), || {
        uia::find(h, Button::Location.automation_id())
    })
    .expect("indicator");
    assert_eq!(ind.rect.left, origin.left);
    c.close(w).unwrap();
}

const HTCLIENT: isize = 1;
const HTCAPTION: isize = 2;
const HTMINBUTTON: isize = 8;
const HTMAXBUTTON: isize = 9;
const HTCLOSE: isize = 20;

/// Saves a 32-bit top-down BMP (screenshots for review, when
/// `ANDRUNA_SHOT_DIR` is set).
fn save_shot(name: &str, img: &Image) {
    let Some(dir) = std::env::var_os("ANDRUNA_SHOT_DIR") else {
        return;
    };
    let (w, h) = (img.width, img.height);
    let mut f = Vec::with_capacity(54 + img.bgra.len());
    f.extend(b"BM");
    f.extend((54 + w * h * 4).to_le_bytes());
    f.extend(0u32.to_le_bytes());
    f.extend(54u32.to_le_bytes());
    f.extend(40u32.to_le_bytes());
    f.extend((w as i32).to_le_bytes());
    f.extend((-(h as i32)).to_le_bytes());
    f.extend(1u16.to_le_bytes());
    f.extend(32u16.to_le_bytes());
    f.extend(0u32.to_le_bytes());
    f.extend((w * h * 4).to_le_bytes());
    f.extend([0u8; 16]);
    f.extend(&img.bgra);
    let dir = std::path::PathBuf::from(dir);
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(dir.join(name), f);
}

/// Maximizes the window and waits until Windows reports it maximized.
fn maximize(c: &Compositor, w: WindowId, h: win::Hwnd) {
    c.maximize(w, true).unwrap();
    poll(Duration::from_secs(5), || {
        win::is_maximized(h).then_some(())
    })
    .expect("maximized");
    // The relayout that follows the size change.
    std::thread::sleep(Duration::from_millis(300));
}

/// The screen centers of the minimize, maximize and close buttons.
fn button_centers(h: win::Hwnd) -> [(i32, i32); 3] {
    let b = win::caption_button_bounds(h).expect("caption button bounds");
    let b = win::client_to_screen(h, b);
    let third = b.width() / 3;
    let y = b.top + b.height() / 2;
    let order = if win::caption_mirrored(h) {
        [2, 1, 0]
    } else {
        [0, 1, 2]
    };
    order.map(|i| (b.left + third * i + third / 2, y))
}

/// A maximized window's caption buttons are on the screen and are the
/// system's buttons to the hit-test (DwmDefWindowProc does not answer for
/// a maximized window); the chrome's back button stays the client's and
/// the rest of the caption moves the window. Real clicks restore,
/// minimize and close it.
fn maximized_caption_works(rtl: bool) {
    let _g = desktop();
    let (c, rx) = Compositor::start().expect("compositor");
    let (w, h, dpi) = open(&c, &rx, rtl);
    maximize(&c, w, h);
    let mon = win::monitor_of(h);
    let client = win::client_to_screen(h, Rect::from_size(0, 0, win::client_size(h)));
    // The caption starts at the top of the screen, not above it.
    assert_eq!(client.top, mon.work.top, "client {client:?} on {mon:?}");
    let centers = button_centers(h);
    for (i, (want, (x, y))) in [HTMINBUTTON, HTMAXBUTTON, HTCLOSE]
        .into_iter()
        .zip(centers)
        .enumerate()
    {
        assert!(
            mon.rect.left <= x && x < mon.rect.right && mon.rect.top <= y,
            "button {i} at ({x}, {y}) is off {:?}",
            mon.rect
        );
        assert_eq!(win::nc_hit_test(h, x, y), want, "button {i} at ({x}, {y})");
    }
    // Close is at the outer edge, at the left in a right-to-left window.
    assert_eq!(centers[2].0 < centers[0].0, rtl, "{centers:?}");
    // The caption's back button, at the other edge, is the chrome's; the
    // middle of the caption is the caption.
    let caption = config::dip_to_px(CAPTION_HEIGHT_DIP, dpi);
    let half = config::dip_to_px(BACK_WIDTH_DIP, dpi) / 2;
    let back_x = if rtl {
        client.right - half
    } else {
        client.left + half
    };
    assert_eq!(
        win::nc_hit_test(h, back_x, client.top + caption / 2),
        HTCLIENT,
        "caption back"
    );
    assert_eq!(
        win::nc_hit_test(
            h,
            client.left + client.width() / 2,
            client.top + caption / 2
        ),
        HTCAPTION
    );

    // The caption as displayed, when the window can be brought to the top.
    let on_top = c.focus(w).unwrap_or(false)
        && poll(Duration::from_secs(2), || {
            (win::window_at(centers[2].0, centers[2].1) == Some(h.0)).then_some(())
        })
        .is_some();
    if !on_top {
        eprintln!("screenshot and clicks: the window is not on top; skipped");
        c.close(w).unwrap();
        return;
    }
    std::thread::sleep(Duration::from_millis(300));
    let strip = Rect::new(
        mon.rect.left,
        mon.rect.top,
        mon.rect.right,
        mon.rect.top + caption * 2,
    );
    if let Ok(img) = capture::screen(strip) {
        save_shot(&format!("maximized_dpi{dpi}_rtl{rtl}.bmp"), &img);
    }

    // Restore.
    inject::mouse_click(centers[1].0, centers[1].1).unwrap();
    poll(Duration::from_secs(5), || {
        (!win::is_maximized(h)).then_some(())
    })
    .expect("a click on restore left the window maximized");
    // Minimize.
    maximize(&c, w, h);
    let centers = button_centers(h);
    inject::mouse_click(centers[0].0, centers[0].1).unwrap();
    poll(Duration::from_secs(5), || {
        win::is_minimized(h).then_some(())
    })
    .expect("a click on minimize left the window up");
    // Close.
    c.focus(w).unwrap();
    poll(Duration::from_secs(5), || {
        (!win::is_minimized(h)).then_some(())
    })
    .expect("restored from minimized");
    maximize(&c, w, h);
    let _ = c.focus(w);
    let centers = button_centers(h);
    std::thread::sleep(Duration::from_millis(200));
    inject::mouse_click(centers[2].0, centers[2].1).unwrap();
    assert!(
        wait_for(&rx, Duration::from_secs(5), |e| {
            matches!(e, Event::CloseRequested { window } if *window == w).then_some(())
        })
        .is_some(),
        "a click on close asked nothing"
    );
    c.close(w).unwrap();
}

#[test]
fn maximized_caption_buttons_work() {
    maximized_caption_works(false);
}

#[test]
fn maximized_caption_buttons_work_right_to_left() {
    maximized_caption_works(true);
}

/// The pixel of `img` inside `r` (client coordinates) that differs most
/// from `bg`, as (b, g, r).
fn strongest(img: &Image, r: Rect, bg: (u8, u8, u8)) -> (u8, u8, u8) {
    let lum = |c: (u8, u8, u8)| c.0 as i32 + c.1 as i32 + c.2 as i32;
    let mut best = bg;
    for y in r.top.max(0)..r.bottom.min(img.height as i32) {
        for x in r.left.max(0)..r.right.min(img.width as i32) {
            let p = pixel(img, x, y);
            if (lum(p) - lum(bg)).abs() > (lum(best) - lum(bg)).abs() {
                best = p;
            }
        }
    }
    best
}

/// WCAG relative luminance of a (b, g, r) color.
fn luminance(c: (u8, u8, u8)) -> f64 {
    let lin = |v: u8| {
        let v = v as f64 / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(c.2) + 0.7152 * lin(c.1) + 0.0722 * lin(c.0)
}

/// WCAG contrast ratio of two (b, g, r) colors.
fn contrast(a: (u8, u8, u8), b: (u8, u8, u8)) -> f64 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// Checks that `p`, the strongest pixel of antialiased text drawn in
/// `fg` on `bg`, is `fg` blended over `bg` (the same coverage in every
/// channel where they differ, so no other color), on the side of `fg`
/// (darker on a light caption, lighter on a dark one), and has at least
/// WCAG AA text contrast (4.5:1) against `bg`. At 100 % scale a thin
/// stroke covers no pixel fully, so `p` need not be `fg` itself.
fn drawn_in(p: (u8, u8, u8), fg: (u8, u8, u8), bg: (u8, u8, u8)) -> Result<(), String> {
    let cover: Vec<f64> = [(p.0, fg.0, bg.0), (p.1, fg.1, bg.1), (p.2, fg.2, bg.2)]
        .into_iter()
        .filter(|&(_, f, b)| (f as i32 - b as i32).abs() >= 32)
        .map(|(p, f, b)| (p as f64 - b as f64) / (f as f64 - b as f64))
        .collect();
    let lo = cover.iter().copied().fold(f64::INFINITY, f64::min);
    let hi = cover.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if cover.is_empty() || lo <= 0.0 || hi - lo > 0.15 {
        return Err(format!("{p:?} is not {fg:?} blended over {bg:?}"));
    }
    if (luminance(p) < luminance(bg)) != (luminance(fg) < luminance(bg)) {
        return Err(format!("{p:?} has the wrong polarity on {bg:?}"));
    }
    let r = contrast(p, bg);
    if r < 4.5 {
        return Err(format!(
            "{p:?} has a contrast of {r:.2}:1 on {bg:?}, want 4.5:1"
        ));
    }
    Ok(())
}

/// A check of `drawn_in` itself on the pixels CI's 100 % scale gives.
#[test]
fn drawn_in_accepts_blends_and_rejects_the_wrong_glyph() {
    let yellow = (0x82, 0xE0, 0xFF);
    let purple = (0x8C, 0x14, 0x4A);
    let (black, white) = ((0, 0, 0), (0xFF, 0xFF, 0xFF));
    // About 80 % black over the yellow, as seen at 96 dpi.
    assert!(drawn_in((27, 46, 52), black, yellow).is_ok());
    assert!(drawn_in(black, black, yellow).is_ok());
    assert!(drawn_in((232, 208, 219), white, purple).is_ok());
    // White on the light color, black on the dark one: wrong polarity.
    assert!(drawn_in(white, black, yellow).is_err());
    assert!(drawn_in(black, white, purple).is_err());
    // A faint stroke without text contrast.
    assert!(drawn_in((0x60, 0xA8, 0xC0), black, yellow).is_err());
    // Another color, not black blended over the yellow.
    assert!(drawn_in((0xC0, 0x20, 0x20), black, yellow).is_err());
}

/// The caption in an app's color (ADR 0166): its background is the
/// color, the title and the back glyph are black on a light color and
/// white on a dark one (WCAG contrast), DWM draws its buttons (glyphs,
/// hover, pressed, close) for the same mode, and without a color the
/// window has the Windows style again.
fn caption_takes_the_app_color(rtl: bool) {
    // The back glyph's font is part of Windows 11; a fallback glyph would
    // pass the pixel checks below without being the product's glyph.
    let fonts = std::path::Path::new(&std::env::var_os("WINDIR").expect("WINDIR")).join("Fonts");
    assert!(
        fonts.join("SegoeIcons.ttf").is_file(),
        "Segoe Fluent Icons is not installed"
    );
    let _g = desktop();
    let (c, rx) = Compositor::start().expect("compositor");
    let (w, h, dpi) = open(&c, &rx, rtl);
    let caption = config::dip_to_px(CAPTION_HEIGHT_DIP, dpi);
    let back = uia::find(h, Button::CaptionBack.automation_id()).expect("caption back");
    let (ox, oy) = win::client_origin(h);
    let back = Rect::new(
        back.rect.left - ox,
        back.rect.top - oy,
        back.rect.right - ox,
        back.rect.bottom - oy,
    );
    // (color, its (b, g, r), the glyphs' (b, g, r), DWM's dark mode)
    let cases = [
        (0xFFE082u32, (0x82, 0xE0, 0xFF), (0u8, 0u8, 0u8), false),
        (0x4A148C, (0x8C, 0x14, 0x4A), (0xFF, 0xFF, 0xFF), true),
    ];
    for (rgb, bgr, fg, dark) in cases {
        c.set_caption_color(w, Some(rgb)).unwrap();
        let img = poll(Duration::from_secs(5), || {
            let img = c.screenshot(w).ok()?;
            near(pixel(&img, img.width as i32 / 2, 2), bgr).then_some(img)
        })
        .unwrap_or_else(|| panic!("the caption never took #{rgb:06X}"));
        save_shot(&format!("caption_{rgb:06X}_rtl{rtl}.bmp"), &img);
        // Antialiased glyphs: the darkest (lightest) pixel is black
        // (white) blended over the color, with text contrast.
        let glyph = strongest(&img, back, bgr);
        if let Err(e) = drawn_in(glyph, fg, bgr) {
            panic!("#{rgb:06X} at {dpi} dpi: the back glyph: {e}");
        }
        // The title, between the back button and the caption buttons
        // (each at the other's side in a right-to-left window).
        let buttons = win::caption_button_bounds(h).expect("caption buttons");
        assert_eq!(buttons.left < back.left, rtl, "{buttons:?} {back:?}");
        let title = if rtl {
            Rect::new(buttons.right, 0, back.left, caption)
        } else {
            Rect::new(back.right, 0, buttons.left, caption)
        };
        let text = strongest(&img, title, bgr);
        if let Err(e) = drawn_in(text, fg, bgr) {
            panic!("#{rgb:06X} at {dpi} dpi: the title: {e}");
        }
        assert_eq!(win::dark_frame(h), dark, "#{rgb:06X}: DWM's button mode");
    }
    // Back to the Windows style: Mica, not the app's color.
    c.set_caption_color(w, None).unwrap();
    let img = poll(Duration::from_secs(5), || {
        let img = c.screenshot(w).ok()?;
        (!near(pixel(&img, img.width as i32 / 2, 2), (0x8C, 0x14, 0x4A))).then_some(img)
    })
    .expect("the caption kept the app's color");
    save_shot(&format!("caption_windows_rtl{rtl}.bmp"), &img);
    assert_eq!(win::dark_frame(h), win::apps_use_dark_theme());
    c.close(w).unwrap();
}

#[test]
fn caption_takes_the_app_color_with_contrasting_glyphs() {
    caption_takes_the_app_color(false);
}

#[test]
fn caption_takes_the_app_color_right_to_left() {
    caption_takes_the_app_color(true);
}
