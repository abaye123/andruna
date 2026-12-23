//! Spike S9 part D: which Windows features a top-level window keeps when
//! the process that owns it runs inside a package's AppContainer
//! (docs/plan/spike-app-owned-window.md).
//!
//! The program has two roles:
//!
//! - the launcher (the role without `inside`) stands in for sysd: it
//!   installs a throwaway package, starts a copy of this program in the
//!   package's AppContainer the way sysd starts app processes, and checks
//!   from outside what the window offers;
//! - the probe (`inside`, started by the launcher) creates a top-level
//!   window of the kind the compositor creates (DirectComposition
//!   content, no redirection bitmap, the caption in the client area,
//!   per-monitor DPI v2) and checks from inside.
//!
//! ```text
//! cargo run -p andruna-compositor --example aow_probe -- auto [--inject] [--lpac] [--out DIR]
//! cargo run -p andruna-compositor --example aow_probe -- manual ITEM [--seconds N] [--out DIR]
//! ```
//!
//! `auto` needs nobody. `--inject` adds real input through Windows' input
//! stack (touch, mouse, wheel, keys); it is used only while the probe's
//! window is on top at the point and, for mouse and keys, in the
//! foreground. `--lpac` starts the probe in a less privileged
//! AppContainer. `manual ITEM` (`activation`, `ime`, `dragdrop`, `snap`)
//! keeps the window open for a person and prints what to do.
//!
//! Every check is one line, `R <item> <check> <ok|FAIL|info> <evidence>`,
//! where `<item>` is the item's number in the spike plan (0: the
//! environment). The launcher writes them to `results.txt` in the output
//! directory (`out/aow-probe` by default), next to the screenshots.

mod sys;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fmt::Display;
use std::io::{BufRead, Read, Write};
use std::os::windows::io::AsHandle;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use andruna_compositor::chrome::{Button, ChromeText};
use andruna_compositor::geom::{Rect, Size};
use andruna_compositor::surface::{BufferFormat, NativeSurface, SurfaceHandle};
use andruna_compositor::sys::gfx::{Gfx, Image, Layer, SurfaceVisual, WindowTree};
use andruna_compositor::sys::inject::{self, Phase};
use andruna_compositor::sys::toast::{
    ToastPresenter, Tooltip, bubble_window, primary_anchor, tooltip_window, window_anchor,
};
use andruna_compositor::sys::win::{self, Hwnd, Msg};
use andruna_compositor::sys::{capture, ime, pointer, shell, uia};
use andruna_compositor::toast::Toast;
use andruna_sysd::Layout;
use andruna_sysd::appcontainer::{self, Capability, Launch, Salt, Sandbox};
use windows::Win32::UI::WindowsAndMessaging as wm;

/// The client rows the probe keeps free of content: the caption, where
/// the backdrop shows.
const CAPTION_PX: i32 = 48;
/// The content's color (red, green, blue).
const CONTENT: (u8, u8, u8) = (0x33, 0x99, 0x66);
const AUMID: &str = "Andruna.Spike.AppOwnedWindow";
const TEXT_FROM_CONTAINER: &str = "andruna-aow-from-container";
const TEXT_FROM_LAUNCHER: &str = "andruna-aow-from-launcher";
/// The pixel (blue, green, red, alpha) of the image each side writes.
const IMAGE_FROM_CONTAINER: [u8; 4] = [0x10, 0x20, 0x30, 0xff];
const IMAGE_FROM_LAUNCHER: [u8; 4] = [0x40, 0x50, 0x60, 0xff];
/// Launcher to probe, sent: the probe answers `wparam + 1`.
const WM_PROBE_SEND: u32 = 0x8000 + 0x101;
/// Launcher to probe, posted.
const WM_PROBE_POST: u32 = 0x8000 + 0x102;
/// Probe to launcher; the launcher's window answers `wparam + 1`.
const WM_LAUNCHER_UP: u32 = 0x8000 + 0x103;
const TIMER_TICK: usize = 1;
const TIMER_TOAST: usize = 2;
/// The chrome button the probe offers to UI Automation (client
/// coordinates).
const BACK_BUTTON: Rect = Rect::new(8, 8, 40, 40);
/// The scan code of the A key (Hebrew layout: shin).
const SCAN_A: u16 = 0x1E;

fn status(ok: bool) -> &'static str {
    if ok { "ok" } else { "FAIL" }
}

fn text<E: Display>(e: E) -> String {
    e.to_string()
}

fn utf16_bytes(s: &str) -> Vec<u8> {
    s.encode_utf16()
        .chain(Some(0))
        .flat_map(u16::to_le_bytes)
        .collect()
}

/// The text of `CF_UNICODETEXT` bytes, up to the first NUL.
fn text_of(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|p| u16::from_le_bytes([p[0], p[1]]))
        .take_while(|c| *c != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

/// A `CF_DIB` image: 2 x 2 pixels of one color.
fn dib(bgra: [u8; 4]) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(&40u32.to_le_bytes());
    v.extend_from_slice(&2i32.to_le_bytes());
    v.extend_from_slice(&2i32.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&32u16.to_le_bytes());
    v.extend_from_slice(&[0u8; 24]);
    for _ in 0..4 {
        v.extend_from_slice(&bgra);
    }
    v
}

/// A 32 x 32 32-bit `.ico` of one color (blue, green, red, alpha).
fn ico(bgra: [u8; 4]) -> Vec<u8> {
    let n = 32u32;
    let xor = (n * n * 4) as usize;
    let and = (n * n / 8) as usize;
    let mut v = vec![0, 0, 1, 0, 1, 0, n as u8, n as u8, 0, 0, 1, 0, 32, 0];
    v.extend_from_slice(&((40 + xor + and) as u32).to_le_bytes());
    v.extend_from_slice(&22u32.to_le_bytes());
    v.extend_from_slice(&40u32.to_le_bytes());
    v.extend_from_slice(&(n as i32).to_le_bytes());
    v.extend_from_slice(&(2 * n as i32).to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&32u16.to_le_bytes());
    v.extend_from_slice(&[0u8; 24]);
    for _ in 0..n * n {
        v.extend_from_slice(&bgra);
    }
    v.extend(std::iter::repeat_n(0u8, and));
    v
}

/// A 32-bit `.bmp` file of an image.
fn bmp(img: &Image) -> Vec<u8> {
    let mut v = Vec::with_capacity(54 + img.bgra.len());
    v.extend_from_slice(b"BM");
    v.extend_from_slice(&((54 + img.bgra.len()) as u32).to_le_bytes());
    v.extend_from_slice(&0u32.to_le_bytes());
    v.extend_from_slice(&54u32.to_le_bytes());
    v.extend_from_slice(&40u32.to_le_bytes());
    v.extend_from_slice(&(img.width as i32).to_le_bytes());
    // Top-down rows.
    v.extend_from_slice(&(-(img.height as i32)).to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&32u16.to_le_bytes());
    v.extend_from_slice(&[0u8; 24]);
    v.extend_from_slice(&img.bgra);
    v
}

/// The pixel of an image as (red, green, blue).
fn pixel(img: &Image, x: i32, y: i32) -> Option<(u8, u8, u8)> {
    if x < 0 || y < 0 || x as u32 >= img.width || y as u32 >= img.height {
        return None;
    }
    let i = ((y as u32 * img.width + x as u32) * 4) as usize;
    Some((img.bgra[i + 2], img.bgra[i + 1], img.bgra[i]))
}

fn close(a: (u8, u8, u8), b: (u8, u8, u8)) -> bool {
    let d = |x: u8, y: u8| x.abs_diff(y) <= 6;
    d(a.0, b.0) && d(a.1, b.1) && d(a.2, b.2)
}

/// The screen point of a mouse message's `lParam`.
fn point(lparam: isize) -> (i32, i32) {
    (
        (lparam & 0xFFFF) as u16 as i16 as i32,
        ((lparam >> 16) & 0xFFFF) as u16 as i16 as i32,
    )
}

fn point_lparam(x: i32, y: i32) -> isize {
    (((y as u16 as u32) << 16) | x as u16 as u32) as i32 as isize
}

// ---------------------------------------------------------------------
// The probe: inside the AppContainer.
// ---------------------------------------------------------------------

/// Prints one check of the probe.
fn report(item: u32, check: &str, status: &str, evidence: impl Display) {
    println!("R {item} {check} {status} {evidence}");
}

fn report_result<T, E: Display>(item: u32, check: &str, r: &Result<T, E>) {
    match r {
        Ok(_) => report(item, check, "ok", "-"),
        Err(e) => report(item, check, "FAIL", e),
    }
}

/// What the probe's window procedure shares with its command loop.
struct Probe {
    /// How many events of each kind were received.
    seen: RefCell<HashMap<&'static str, u32>>,
    toasts: RefCell<Option<ToastPresenter>>,
    /// The file a press on the content's left part drags out (`manual
    /// dragdrop`).
    drag_file: Option<PathBuf>,
    dragging: Cell<bool>,
}

impl Probe {
    /// Prints an event the window received: the first five of a kind.
    fn event(&self, kind: &'static str, detail: &str) {
        let n = {
            let mut seen = self.seen.borrow_mut();
            let n = seen.entry(kind).or_insert(0);
            *n += 1;
            *n
        };
        if n <= 5 {
            println!("E {kind} {detail}");
        }
    }
}

fn hit_test(m: Msg) -> isize {
    const HTCLIENT: isize = 1;
    const HTCAPTION: isize = 2;
    let def = win::def_window_proc(m);
    if def != HTCLIENT {
        return def;
    }
    let (sx, sy) = point(m.lparam);
    let (x, y) = win::screen_to_client(m.hwnd, sx, sy);
    if y >= CAPTION_PX {
        return HTCLIENT;
    }
    win::caption_button_at(m.hwnd, x, y).unwrap_or(HTCAPTION)
}

fn pointer_event(p: &Probe, m: Msg) {
    let id = (m.wparam & 0xFFFF) as u32;
    let name = match m.msg {
        wm::WM_POINTERDOWN => "pointer_down",
        wm::WM_POINTERUP => "pointer_up",
        wm::WM_POINTERWHEEL => "pointer_wheel",
        _ => "pointer_update",
    };
    p.event(name, &format!("kind={:?}", pointer::kind(id)));
    if m.msg != wm::WM_POINTERDOWN || p.dragging.get() {
        return;
    }
    let Some(file) = &p.drag_file else {
        return;
    };
    let (sx, sy) = point(m.lparam);
    let (x, y) = win::screen_to_client(m.hwnd, sx, sy);
    if y >= CAPTION_PX && x < 200 {
        p.dragging.set(true);
        let r = sys::drag_out(m.hwnd, file);
        p.dragging.set(false);
        match r {
            Ok(effect) => report(
                6,
                "drag_out",
                status(effect != 0),
                format!("effect={effect}"),
            ),
            Err(e) => report(6, "drag_out", "FAIL", e),
        }
    }
}

fn on_message(p: &Probe, m: Msg) -> Option<isize> {
    // Caption buttons (hover, click, snap layouts) first, as the
    // compositor does.
    if let Some(r) = win::dwm_def_window_proc(m) {
        return Some(r);
    }
    match m.msg {
        wm::WM_NCCALCSIZE if m.wparam != 0 => Some(win::nccalcsize(m)),
        wm::WM_NCHITTEST => Some(hit_test(m)),
        wm::WM_GETOBJECT => uia::get_object(m),
        wm::WM_PAINT => {
            win::validate(m.hwnd);
            Some(0)
        }
        wm::WM_ERASEBKGND => Some(1),
        wm::WM_DESTROY => {
            win::quit();
            None
        }
        WM_PROBE_SEND => Some(m.wparam as isize + 1),
        WM_PROBE_POST => {
            p.event("posted_by_launcher", &format!("wparam={}", m.wparam));
            Some(0)
        }
        uia::WM_APP_INVOKE => {
            p.event("uia_invoke", &format!("button={}", m.wparam));
            Some(0)
        }
        wm::WM_POINTERDOWN | wm::WM_POINTERUP | wm::WM_POINTERUPDATE | wm::WM_POINTERWHEEL => {
            pointer_event(p, m);
            None
        }
        wm::WM_KEYDOWN | wm::WM_SYSKEYDOWN => {
            p.event("key_down", &format!("vk={:#x}", m.wparam));
            None
        }
        wm::WM_CHAR => {
            p.event("char", &format!("U+{:04X}", m.wparam));
            None
        }
        wm::WM_MOUSEWHEEL => {
            p.event("mouse_wheel", &format!("wparam={:#x}", m.wparam));
            None
        }
        wm::WM_INPUTLANGCHANGE => {
            p.event("input_lang_change", &format!("hkl={:#x}", m.lparam));
            None
        }
        wm::WM_IME_STARTCOMPOSITION => {
            p.event("ime_start_composition", "-");
            None
        }
        wm::WM_IME_ENDCOMPOSITION => {
            p.event("ime_end_composition", "-");
            None
        }
        wm::WM_IME_COMPOSITION => {
            let c = ime::composition(m.hwnd, m.lparam as u32);
            p.event(
                "ime_composition",
                &format!("result={:?} composing={:?}", c.result, c.composing),
            );
            None
        }
        wm::WM_ACTIVATE => {
            p.event("activate", &format!("state={}", m.wparam & 0xFFFF));
            None
        }
        wm::WM_SIZE => {
            let (w, h) = point(m.lparam);
            p.event("size", &format!("kind={} client={w}x{h}", m.wparam));
            None
        }
        wm::WM_TIMER if m.wparam == TIMER_TOAST => {
            win::kill_timer(m.hwnd, TIMER_TOAST);
            match bubble_window() {
                Some(b) => report(
                    11,
                    "toast_bubble",
                    status(b.visible && b.no_activate && !b.foreground),
                    format!("{b:?}"),
                ),
                None => report(11, "toast_bubble", "FAIL", "no bubble window"),
            }
            Some(0)
        }
        _ => None,
    }
}

/// What keeps the window's content alive.
struct Painted {
    warp: bool,
    _native: NativeSurface,
    _surface: SurfaceVisual,
    _tree: WindowTree,
    _gfx: Gfx,
}

fn at<E: Display>(step: &'static str) -> impl Fn(E) -> String {
    move |e| format!("{step}: {e}")
}

/// The window's content as the compositor and an app process make it
/// together: a DirectComposition tree on the window, one surface below
/// the caption, and a swap chain on a Direct3D 11 device presenting one
/// frame of [`CONTENT`] into it.
fn paint(h: Hwnd) -> Result<Painted, String> {
    let gfx = Gfx::new().map_err(at("devices"))?;
    let tree = gfx.create_tree(h).map_err(at("composition target"))?;
    let client = win::client_size(h);
    let (w, ht) = (client.width.max(1), (client.height - CAPTION_PX).max(1));
    tree.set_content(
        Rect::new(0, CAPTION_PX, w, CAPTION_PX + ht),
        1.0,
        Some(CAPTION_PX),
        None,
    )
    .map_err(at("content placement"))?;
    let surface = gfx.create_surface(true).map_err(at("surface handle"))?;
    surface
        .set_size((w as u32, ht as u32))
        .map_err(at("surface size"))?;
    tree.set_surfaces(&[Layer::Backing(&surface), Layer::Content(&surface)])
        .map_err(at("surface stack"))?;
    let handle = SurfaceHandle {
        handle: surface.handle().raw(),
        width: w as u32,
        height: ht as u32,
    };
    let native =
        NativeSurface::open(&gfx.d3d, &handle, BufferFormat::Bgra8888).map_err(at("swap chain"))?;
    let c = |v: u8| f32::from(v) / 255.0;
    native
        .clear([c(CONTENT.0), c(CONTENT.1), c(CONTENT.2), 1.0])
        .map_err(at("clear"))?;
    native.present(0).map_err(at("present"))?;
    gfx.commit().map_err(at("commit"))?;
    Ok(Painted {
        warp: gfx.warp,
        _native: native,
        _surface: surface,
        _tree: tree,
        _gfx: gfx,
    })
}

/// Prints where DWM's caption buttons are, in screen coordinates.
fn print_buttons(h: Hwnd) {
    match win::caption_button_bounds(h) {
        Some(b) => {
            let s = win::client_to_screen(h, b);
            println!("buttons {} {} {} {}", s.left, s.top, s.right, s.bottom);
        }
        None => println!("buttons none"),
    }
}

/// One command of the launcher (a line on stdin).
fn command(p: &Probe, h: Hwnd, launcher: isize, line: &str) {
    let mut words = line.split_whitespace();
    let name = words.next().unwrap_or("");
    let tag = words.next().unwrap_or("");
    match name {
        "fg" => {
            let asked = shell::focus(h);
            let fg = win::is_foreground(h);
            report(
                2,
                &format!("set_foreground_from_inside_{tag}"),
                status(asked && fg),
                format!("SetForegroundWindow={asked} foreground={fg}"),
            );
        }
        "max" => {
            win::maximize(h);
            report(
                8,
                "maximize",
                status(win::is_maximized(h)),
                format!("rect={:?}", win::window_rect(h)),
            );
        }
        "restore" => {
            win::restore(h);
            report(
                8,
                "restore",
                status(!win::is_maximized(h)),
                format!("rect={:?}", win::window_rect(h)),
            );
        }
        "buttons" => print_buttons(h),
        "up" => {
            let posted = sys::post(launcher, WM_LAUNCHER_UP, 1);
            report(
                9,
                &format!("post_to_launcher_{tag}"),
                "info",
                match &posted {
                    Ok(()) => "posted".to_string(),
                    Err(e) => format!("error: {e}"),
                },
            );
            let sent = sys::send(launcher, WM_LAUNCHER_UP, 41, 0);
            report(
                9,
                &format!("send_to_launcher_{tag}"),
                "info",
                match &sent {
                    Ok(v) => format!("reply={v}"),
                    Err(e) => format!("error: {e}"),
                },
            );
        }
        "clip-write" => {
            let t = utf16_bytes(TEXT_FROM_CONTAINER);
            let image = dib(IMAGE_FROM_CONTAINER);
            let r = sys::clip_write(
                h.0,
                &[
                    (sys::CF_TEXT, t.as_slice()),
                    (sys::CF_IMAGE, image.as_slice()),
                ],
            );
            report_result(7, "write_text_and_image", &r);
        }
        "clip-read" => {
            match sys::clip_read(sys::CF_TEXT) {
                Ok(Some(b)) => {
                    let same = text_of(&b) == TEXT_FROM_LAUNCHER;
                    report(
                        7,
                        "read_launcher_text",
                        status(same),
                        format!("matches={same}"),
                    );
                }
                Ok(None) => report(7, "read_launcher_text", "FAIL", "no text"),
                Err(e) => report(7, "read_launcher_text", "FAIL", e),
            }
            match sys::clip_read(sys::CF_IMAGE) {
                Ok(Some(b)) => {
                    let same = b.starts_with(&dib(IMAGE_FROM_LAUNCHER));
                    report(
                        7,
                        "read_launcher_image",
                        status(same),
                        format!("matches={same}"),
                    );
                }
                Ok(None) => report(7, "read_launcher_image", "FAIL", "no image"),
                Err(e) => report(7, "read_launcher_image", "FAIL", e),
            }
        }
        "toast" => {
            let anchor = window_anchor(h.0).unwrap_or_else(primary_anchor);
            match ToastPresenter::start(Box::new(move |_| anchor)) {
                Ok(t) => {
                    t.show(Toast {
                        package: "org.andruna.spike.aow".into(),
                        text: "Andruna S9 probe".into(),
                        duration: Duration::from_millis(1500),
                    });
                    *p.toasts.borrow_mut() = Some(t);
                    win::set_timer(h, TIMER_TOAST, 800);
                }
                Err(e) => report(11, "toast_bubble", "FAIL", e),
            }
        }
        "quit" => win::destroy(h),
        _ => println!("E unknown_command {line}"),
    }
    println!("done {}", line.trim());
}

/// The probe: `inside <launcher window> <directory> [drag]`.
fn inside(args: &[String]) -> i32 {
    let launcher: isize = args.first().and_then(|s| s.parse().ok()).unwrap_or(0);
    let dir = args.get(1).map(PathBuf::from).unwrap_or_default();
    let drag = args.get(2).is_some_and(|s| s == "drag");
    win::init_thread();
    shell::init_com();

    match appcontainer::pid_sid(std::process::id()) {
        Ok(Some(sid)) => report(0, "app_container_sid", "ok", sid.to_string_sid()),
        Ok(None) => report(0, "app_container_sid", "FAIL", "not in an AppContainer"),
        Err(e) => report(0, "app_container_sid", "FAIL", e),
    }
    match sys::integrity_rid() {
        Ok(rid) => report(0, "integrity_level", "info", format!("{rid:#x}")),
        Err(e) => report(0, "integrity_level", "FAIL", e),
    }

    let probe = Rc::new(Probe {
        seen: RefCell::new(HashMap::new()),
        toasts: RefCell::new(None),
        drag_file: drag.then(|| dir.join("drag-me.txt")),
        dragging: Cell::new(false),
    });
    let p = probe.clone();
    win::set_handler(move |m| on_message(&p, m));

    // Item 1: the window, its content and its frame.
    let h = match win::create_window("Andruna S9 probe", Size::new(640, 420), 96) {
        Ok(h) => h,
        Err(e) => {
            report(1, "create_window", "FAIL", e);
            return 2;
        }
    };
    report(
        1,
        "create_window",
        "ok",
        format!("hwnd={:#x} dpi={}", h.0, win::dpi(h)),
    );
    println!("hwnd {}", h.0);
    let painted = paint(h);
    match &painted {
        Ok(p) => report(
            1,
            "dcomp_d3d11_swap_chain_present",
            "ok",
            format!("warp={}", p.warp),
        ),
        Err(e) => report(1, "dcomp_d3d11_swap_chain_present", "FAIL", e),
    }
    win::style_frame(h, true, None, false);
    let dark = sys::dwm_dark(h, true);
    match &dark {
        Ok(()) => report(
            1,
            "dwm_dark_mode",
            status(win::dark_frame(h)),
            format!("read back {}", win::dark_frame(h)),
        ),
        Err(e) => report(1, "dwm_dark_mode", "FAIL", e),
    }
    report_result(
        1,
        "dwm_caption_color",
        &sys::dwm_caption_color(h, Some(0x66_33_99)),
    );
    report_result(
        1,
        "dwm_caption_color_default",
        &sys::dwm_caption_color(h, None),
    );
    report_result(1, "dwm_mica_backdrop", &sys::dwm_mica(h));

    // Item 3: the taskbar's view of the window, before it shows.
    report_result(
        3,
        "set_app_user_model_id",
        &shell::set_app_user_model_id(h, AUMID),
    );
    let id = shell::app_user_model_id(h.0);
    report(
        3,
        "app_user_model_id_read_back",
        status(id.as_deref() == Some(AUMID)),
        format!("{id:?}"),
    );
    let icon = dir.join("icon.ico");
    let icons = shell::load_icon(&icon, 16).and_then(|s| Ok((s, shell::load_icon(&icon, 32)?)));
    match &icons {
        Ok((small, big)) => {
            shell::set_window_icons(h, small, big);
            report(3, "window_icons", "ok", icon.display());
        }
        Err(e) => report(3, "window_icons", "FAIL", e),
    }
    match sys::jump_list(AUMID) {
        Ok(slots) => report(3, "jump_list_begin", "ok", format!("slots={slots}")),
        Err(e) => report(3, "jump_list_begin", "FAIL", e),
    }

    win::center_on_monitor(h);
    win::show(h, true);
    report(
        2,
        "foreground_at_show",
        status(win::is_foreground(h)),
        format!("foreground={}", win::is_foreground(h)),
    );

    // Item 5: text input.
    report(
        5,
        "imm_context",
        status(sys::imm_context(h)),
        "ImmGetContext",
    );
    match sys::tsf_activate() {
        Ok(id) => report(5, "tsf_thread_manager", "ok", format!("client={id}")),
        Err(e) => report(5, "tsf_thread_manager", "FAIL", e),
    }
    let before = ime::current_layout();
    match ime::load_layout("0000040D") {
        Some(hkl) => {
            let on = ime::activate_for_process(hkl);
            report(
                5,
                "hebrew_layout_activated",
                status(on),
                format!(
                    "hkl={hkl:#x} before={before:#x} now={:#x}",
                    ime::current_layout()
                ),
            );
        }
        None => report(5, "hebrew_layout_activated", "FAIL", "no layout 0000040D"),
    }

    // Item 6: a drop target.
    report_result(6, "register_drop_target", &sys::register_drop_target(h));

    // Item 7: the clipboard as found (its content is never printed).
    match sys::clip_read(sys::CF_TEXT) {
        Ok(t) => report(
            7,
            "open_and_read",
            "ok",
            format!("has_text={}", t.is_some()),
        ),
        Err(e) => report(7, "open_and_read", "FAIL", e),
    }

    // Item 8: DWM's caption buttons.
    report(
        8,
        "caption_button_bounds",
        status(win::caption_button_bounds(h).is_some()),
        format!("{:?}", win::caption_button_bounds(h)),
    );
    print_buttons(h);

    // Item 10: the chrome's UI Automation provider.
    uia::set(
        h,
        &[(Button::CaptionBack, BACK_BUTTON)],
        &ChromeText::default(),
    );

    // Item 11: the rest of the shell and toast code.
    let mut tip = Tooltip::new();
    match &mut tip {
        Ok(t) => {
            let shown = t.show(
                "Andruna S9 probe",
                win::client_to_screen(h, BACK_BUTTON),
                win::dpi(h),
                false,
            );
            match (shown, tooltip_window()) {
                (Ok(r), Some(w)) => report(
                    11,
                    "tooltip",
                    status(w.visible && !w.foreground),
                    format!("at={r:?} {w:?}"),
                ),
                (Err(e), _) => report(11, "tooltip", "FAIL", e),
                (Ok(_), None) => report(11, "tooltip", "FAIL", "no tooltip window"),
            }
            t.hide();
        }
        Err(e) => report(11, "tooltip", "FAIL", e),
    }
    let found = shell::find_window(AUMID);
    report(
        11,
        "find_own_window_by_app_user_model_id",
        status(found == Some(h.0)),
        format!("{found:?}"),
    );
    report(
        11,
        "theme_and_accent",
        "info",
        format!(
            "apps_use_dark_theme={} accent={:x?}",
            win::apps_use_dark_theme(),
            win::accent_color()
        ),
    );

    println!("ready");

    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                return;
            }
        }
        // The launcher is gone: do not leave a window behind.
        let _ = tx.send("quit".into());
    });
    win::set_timer(h, TIMER_TICK, 30);
    while win::pump_one(&mut |_| {}) {
        while let Ok(line) = rx.try_recv() {
            command(&probe, h, launcher, &line);
        }
    }
    // Stop the toast thread while it still runs: the presenter is held by
    // the window handler in a thread local, which is only dropped at exit,
    // after Windows has ended the thread, and joining it then aborts.
    drop(probe.toasts.borrow_mut().take());
    drop(painted);
    drop(icons);
    0
}

// ---------------------------------------------------------------------
// The launcher: outside the AppContainer, in sysd's place.
// ---------------------------------------------------------------------

struct Options {
    /// The item a person checks (`manual ITEM`), `None` for `auto`.
    manual: Option<String>,
    inject: bool,
    lpac: bool,
    out: PathBuf,
    seconds: u64,
}

fn parse(args: &[String]) -> Result<Options, String> {
    let mut o = Options {
        manual: None,
        inject: false,
        lpac: false,
        out: PathBuf::from("out/aow-probe"),
        seconds: 120,
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "auto" => o.manual = None,
            "manual" => o.manual = Some(it.next().ok_or("`manual` needs an item")?.clone()),
            "--inject" => o.inject = true,
            "--lpac" => o.lpac = true,
            "--out" => o.out = PathBuf::from(it.next().ok_or("`--out` needs a directory")?),
            "--seconds" => {
                o.seconds = it
                    .next()
                    .and_then(|s| s.parse().ok())
                    .ok_or("`--seconds` needs a number")?;
            }
            other => return Err(format!("unexpected argument `{other}`")),
        }
    }
    Ok(o)
}

/// A throwaway package with this program in its install directory.
struct Pkg {
    root: PathBuf,
    name: String,
    salt: Salt,
    sandbox: Sandbox,
    exe: PathBuf,
}

impl Pkg {
    fn install(out: &Path) -> Result<Pkg, String> {
        let root = out.join(format!("pkg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let install = root.join("install");
        std::fs::create_dir_all(&install).map_err(text)?;
        // The install directory, readable through the runtime capability
        // as sysd grants it.
        let exe = install.join("aow_probe.exe");
        std::fs::copy(std::env::current_exe().map_err(text)?, &exe).map_err(text)?;
        appcontainer::grant_runtime(&install).map_err(text)?;
        let name = format!("org.andruna.spike.aow.p{}", std::process::id());
        let salt = Salt::generate().map_err(text)?;
        let sandbox =
            appcontainer::install(&Layout::new(root.clone()), &name, &salt).map_err(text)?;
        Ok(Pkg {
            root,
            name,
            salt,
            sandbox,
            exe,
        })
    }

    fn data(&self) -> PathBuf {
        appcontainer::data_dir(&Layout::new(self.root.clone()), &self.name)
    }
}

impl Drop for Pkg {
    fn drop(&mut self) {
        let _ = appcontainer::uninstall(&Layout::new(self.root.clone()), &self.name, &self.salt);
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// The launcher's view of a running probe.
struct Session {
    rx: mpsc::Receiver<String>,
    stdin: std::io::PipeWriter,
    /// The `R` lines of both sides.
    results: Vec<String>,
    /// Every line of the probe.
    lines: Vec<String>,
    /// The probe closed its output.
    closed: bool,
}

impl Session {
    /// Records one check of the launcher.
    fn record(&mut self, item: u32, check: &str, status: &str, evidence: impl Display) {
        let line = format!("R {item} {check} {status} {evidence}");
        println!("{line}");
        self.results.push(line);
    }

    fn record_result<T, E: Display>(&mut self, item: u32, check: &str, r: &Result<T, E>) {
        match r {
            Ok(_) => self.record(item, check, "ok", "-"),
            Err(e) => self.record(item, check, "FAIL", e),
        }
    }

    /// Runs this thread's messages and reads the probe's lines until `f`
    /// accepts one or the time is up.
    fn wait<T>(&mut self, timeout: Duration, mut f: impl FnMut(&str) -> Option<T>) -> Option<T> {
        let end = Instant::now() + timeout;
        loop {
            sys::pump();
            loop {
                match self.rx.try_recv() {
                    Ok(line) => {
                        let hit = f(&line);
                        println!("probe: {line}");
                        if line.starts_with("R ") {
                            self.results.push(line.clone());
                        }
                        self.lines.push(line);
                        if hit.is_some() {
                            return hit;
                        }
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.closed = true;
                        return None;
                    }
                }
            }
            if Instant::now() >= end {
                return None;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Lets the probe and this thread run for `ms`.
    fn settle(&mut self, ms: u64) {
        let _ = self.wait(Duration::from_millis(ms), |_| None::<()>);
    }

    /// Waits for a line that starts with `prefix`.
    fn wait_for(&mut self, prefix: &str, seconds: u64) -> Option<String> {
        self.wait(Duration::from_secs(seconds), |l| {
            l.starts_with(prefix).then(|| l.to_string())
        })
    }

    /// Sends a command and waits until the probe finished it.
    fn command(&mut self, c: &str) -> bool {
        if writeln!(self.stdin, "{c}").is_err() {
            return false;
        }
        let done = format!("done {c}");
        self.wait(Duration::from_secs(10), |l| (l == done).then_some(()))
            .is_some()
    }

    /// The caption buttons' screen rectangle the probe printed last.
    fn buttons(&self) -> Option<Rect> {
        let line = self
            .lines
            .iter()
            .rev()
            .find_map(|l| l.strip_prefix("buttons "))?;
        let v: Vec<i32> = line.split(' ').filter_map(|n| n.parse().ok()).collect();
        (v.len() == 4).then(|| Rect::new(v[0], v[1], v[2], v[3]))
    }
}

fn save(out: &Path, name: &str, img: &Image) -> String {
    let path = out.join(name);
    match std::fs::write(&path, bmp(img)) {
        Ok(()) => path.display().to_string(),
        Err(e) => format!("not saved: {e}"),
    }
}

/// Item 1 from outside: the window's pixels as DWM composes them.
fn check_painting(s: &mut Session, h: Hwnd, out: &Path) {
    let mut last = None;
    for _ in 0..30 {
        let wr = win::window_rect(h);
        let (ox, oy) = win::client_origin(h);
        let c = win::client_size(h);
        let x = ox - wr.left + c.width / 2;
        let y = oy - wr.top + CAPTION_PX + (c.height - CAPTION_PX) / 2;
        match capture::window(h, wr.width(), wr.height()) {
            Ok(img) => {
                let px = pixel(&img, x, y);
                let ok = px.is_some_and(|p| close(p, CONTENT));
                last = Some((ok, format!("{px:?} at {x},{y} want {CONTENT:?}"), Some(img)));
                if ok {
                    break;
                }
            }
            Err(e) => last = Some((false, e.to_string(), None)),
        }
        s.settle(100);
    }
    let Some((ok, evidence, img)) = last else {
        return;
    };
    let file = img.map_or_else(|| "-".to_string(), |i| save(out, "window.bmp", &i));
    s.record(
        1,
        "content_pixel_seen_by_launcher",
        status(ok),
        format!("{evidence} file={file}"),
    );
}

/// Item 4 and the automatic part of item 5.
fn check_input(s: &mut Session, h: Hwnd, inject_real: bool) {
    // A key through the window's message queue: the probe's message loop
    // translates it with the layout the probe activated (Hebrew).
    let down = inject::post(h, wm::WM_KEYDOWN, 0x41, inject::key_lparam(SCAN_A, true));
    let _ = inject::post(h, wm::WM_KEYUP, 0x41, inject::key_lparam(SCAN_A, false));
    let ch = s.wait_for("E char ", 3);
    s.record(
        4,
        "posted_key_becomes_char",
        status(ch.is_some()),
        format!("post={down:?} {ch:?}"),
    );
    s.record(
        5,
        "hebrew_layout_translates_key",
        status(ch.as_deref() == Some("E char U+05E9")),
        format!("{ch:?} want U+05E9"),
    );

    let (ox, oy) = win::client_origin(h);
    let c = win::client_size(h);
    let x = ox + c.width / 2;
    let y = oy + CAPTION_PX + (c.height - CAPTION_PX) / 2;
    let on_top = win::window_at(x, y) == Some(h.0);
    if !inject_real {
        let why = "not exercised: run with --inject";
        s.record(4, "touch_pointer", "info", why);
        s.record(4, "mouse_pointer", "info", why);
        s.record(4, "wheel", "info", why);
        s.record(4, "keyboard", "info", why);
        return;
    }
    if !on_top {
        let why = "not exercised: the probe's window is not on top at its center";
        s.record(4, "touch_pointer", "info", why);
        s.record(4, "mouse_pointer", "info", why);
        s.record(4, "wheel", "info", why);
        s.record(4, "keyboard", "info", why);
        return;
    }
    match inject::Touch::new(1) {
        Ok(t) => {
            let d = t.frame(&[(0, x, y, Phase::Down)]);
            let u = t.frame(&[(0, x, y, Phase::Up)]);
            let seen = s.wait_for("E pointer_down kind=Some(Touch)", 3);
            s.record(
                4,
                "touch_pointer",
                status(seen.is_some()),
                format!("inject down={d:?} up={u:?} got={seen:?}"),
            );
        }
        Err(e) => s.record(4, "touch_pointer", "info", format!("no touch device: {e}")),
    }
    if !win::is_foreground(h) {
        let why = "not exercised: the probe's window is not in the foreground";
        s.record(4, "mouse_pointer", "info", why);
        s.record(4, "wheel", "info", why);
        s.record(4, "keyboard", "info", why);
        return;
    }
    let (_, cursor) = win::foreground_and_cursor();
    let click = inject::mouse_click(x, y);
    let seen = s.wait_for("E pointer_down kind=Some(Mouse)", 3);
    s.record(
        4,
        "mouse_pointer",
        status(seen.is_some()),
        format!("inject={click:?} got={seen:?}"),
    );
    let turned = sys::wheel(120);
    let seen = s.wait(Duration::from_secs(3), |l| {
        (l.starts_with("E pointer_wheel") || l.starts_with("E mouse_wheel")).then(|| l.to_string())
    });
    s.record(
        4,
        "wheel",
        status(seen.is_some()),
        format!("inject={turned:?} got={seen:?}"),
    );
    let key = inject::key(SCAN_A, true);
    let _ = inject::key(SCAN_A, false);
    let seen = s.wait_for("E key_down", 3);
    s.record(
        4,
        "keyboard",
        status(seen.is_some()),
        format!("inject={key:?} got={seen:?}"),
    );
    let _ = inject::mouse_move(cursor.0, cursor.1);
}

/// Item 7: text and an image, both ways. The text the clipboard held is
/// put back.
fn check_clipboard(s: &mut Session, launcher: isize) {
    let before = sys::clip_read(sys::CF_TEXT).ok().flatten();
    s.command("clip-write");
    match sys::clip_read(sys::CF_TEXT) {
        Ok(Some(b)) => {
            let same = text_of(&b) == TEXT_FROM_CONTAINER;
            s.record(
                7,
                "launcher_reads_container_text",
                status(same),
                format!("matches={same}"),
            );
        }
        Ok(None) => s.record(7, "launcher_reads_container_text", "FAIL", "no text"),
        Err(e) => s.record(7, "launcher_reads_container_text", "FAIL", e),
    }
    match sys::clip_read(sys::CF_IMAGE) {
        Ok(Some(b)) => {
            let same = b.starts_with(&dib(IMAGE_FROM_CONTAINER));
            s.record(
                7,
                "launcher_reads_container_image",
                status(same),
                format!("matches={same}"),
            );
        }
        Ok(None) => s.record(7, "launcher_reads_container_image", "FAIL", "no image"),
        Err(e) => s.record(7, "launcher_reads_container_image", "FAIL", e),
    }
    let t = utf16_bytes(TEXT_FROM_LAUNCHER);
    let image = dib(IMAGE_FROM_LAUNCHER);
    let wrote = sys::clip_write(
        launcher,
        &[
            (sys::CF_TEXT, t.as_slice()),
            (sys::CF_IMAGE, image.as_slice()),
        ],
    );
    s.record_result(7, "launcher_writes_text_and_image", &wrote);
    s.command("clip-read");
    let restored = match &before {
        Some(b) => {
            let t = utf16_bytes(&text_of(b));
            sys::clip_write(launcher, &[(sys::CF_TEXT, t.as_slice())])
        }
        None => sys::clip_write(launcher, &[]),
    };
    s.record(
        7,
        "previous_text_restored",
        "info",
        format!("had_text={} result={restored:?}", before.is_some()),
    );
}

/// The maximize button's answer to `WM_NCHITTEST`, asked from outside.
fn hit_max_button(s: &mut Session, h: Hwnd, check: &str) -> Option<(i32, i32)> {
    let Some(b) = s.buttons() else {
        s.record(8, check, "FAIL", "the probe has no caption button bounds");
        return None;
    };
    let (x, y) = (b.left + b.width() / 2, b.top + b.height() / 2);
    match sys::send(h.0, wm::WM_NCHITTEST, 0, point_lparam(x, y)) {
        Ok(ht) => s.record(
            8,
            check,
            status(ht == 9),
            format!("WM_NCHITTEST at {x},{y} = {ht} want 9 (HTMAXBUTTON)"),
        ),
        Err(e) => s.record(8, check, "FAIL", e),
    }
    Some((x, y))
}

/// Item 8: the maximize button, maximize and restore.
fn check_snap(s: &mut Session, h: Hwnd, inject_real: bool, out: &Path) {
    let at = hit_max_button(s, h, "max_button_hit_test");
    s.command("max");
    s.settle(300);
    s.record(
        8,
        "maximized_seen_by_launcher",
        status(win::is_maximized(h)),
        format!(
            "visible={:?} work={:?}",
            win::visible_rect(h),
            win::monitor_of(h).work
        ),
    );
    s.command("buttons");
    hit_max_button(s, h, "max_button_hit_test_maximized");
    s.command("restore");
    s.settle(300);
    s.record(
        8,
        "restored_seen_by_launcher",
        status(!win::is_maximized(h)),
        format!("visible={:?}", win::visible_rect(h)),
    );
    let Some((x, y)) = at else {
        return;
    };
    if !inject_real || win::window_at(x, y) != Some(h.0) {
        s.record(
            8,
            "snap_flyout",
            "info",
            "not exercised: needs --inject and the window on top, or a person",
        );
        return;
    }
    // Hovering the maximize button opens the snap layouts flyout.
    let (_, cursor) = win::foreground_and_cursor();
    let moved = inject::mouse_move(x, y);
    s.settle(1500);
    let m = win::monitor_of(h).rect;
    let file = match capture::screen(m) {
        Ok(img) => save(out, "snap-flyout.bmp", &img),
        Err(e) => format!("no screenshot: {e}"),
    };
    let _ = inject::mouse_move(cursor.0, cursor.1);
    s.record(
        8,
        "snap_flyout",
        "info",
        format!("hovered={moved:?} at {x},{y}; look at {file}"),
    );
}

/// Item 9: messages between the launcher and the probe's window.
fn check_messages(s: &mut Session, h: Hwnd, launcher: isize) {
    match sys::send(h.0, WM_PROBE_SEND, 7, 0) {
        Ok(v) => s.record(
            9,
            "launcher_sends_to_window",
            status(v == 8),
            format!("reply={v} want 8"),
        ),
        Err(e) => s.record(9, "launcher_sends_to_window", "FAIL", e),
    }
    let posted = sys::post(h.0, WM_PROBE_POST, 5);
    let seen = s.wait_for("E posted_by_launcher", 3);
    s.record(
        9,
        "launcher_posts_to_window",
        status(seen.is_some()),
        format!("post={posted:?} got={seen:?}"),
    );
    let n0 = sys::ups();
    s.command("up blocked");
    s.settle(200);
    let n1 = sys::ups();
    s.record(
        9,
        "window_cannot_reach_launcher_by_default",
        status(n1 == n0),
        format!("received={} of 2", n1 - n0),
    );
    let allowed = sys::allow_message(launcher, WM_LAUNCHER_UP);
    s.record_result(9, "change_window_message_filter", &allowed);
    s.command("up allowed");
    s.settle(200);
    let n2 = sys::ups();
    s.record(
        9,
        "window_reaches_launcher_when_allowed",
        status(n2 - n1 == 2),
        format!("received={} of 2", n2 - n1),
    );
}

/// Item 10: the chrome's provider through UI Automation's client API.
fn check_accessibility(s: &mut Session, h: Hwnd) {
    let id = Button::CaptionBack.automation_id();
    match uia::find(h, id) {
        Some(b) => s.record(10, "uia_client_finds_button", "ok", format!("{b:?}")),
        None => s.record(10, "uia_client_finds_button", "FAIL", "not found"),
    }
    let invoked = uia::invoke(h, id);
    let seen = s.wait_for("E uia_invoke", 3);
    s.record(
        10,
        "uia_invoke_reaches_window",
        status(invoked && seen.is_some()),
        format!("invoke={invoked} got={seen:?}"),
    );
}

/// What a person does for an item, one line per action.
fn steps(item: &str) -> &'static [&'static str] {
    match item {
        "activation" => &[
            "Within 5 seconds, click another window, so the probe is behind it.",
            "Watch: the launcher allows the probe and asks it to come forward.",
            "Then click the probe's taskbar button: the window must activate.",
        ],
        "ime" => &[
            "Click the green area of the probe's window.",
            "Switch to the Hebrew keyboard and type a few letters (`E char`).",
            "Switch to an IME (for example Japanese), type and commit a word",
            "(`E ime_start_composition`, `E ime_composition`).",
        ],
        "dragdrop" => &[
            "Drag a file from Explorer onto the probe's window and drop it",
            "(`E drag_enter`, `E drop`).",
            "Press the mouse on the left part of the green area and drag to",
            "an Explorer window or the desktop (`R 6 drag_out`).",
        ],
        "snap" => &[
            "Hover the maximize button: the snap layouts flyout must open.",
            "Pick a layout; then press Win+Up and Win+Down (`E size`).",
        ],
        _ => &["Use the window; the lines below are what it receives."],
    }
}

/// `manual ITEM`: the window stays for a person.
fn manual(s: &mut Session, h: Hwnd, pid: u32, item: &str, seconds: u64) {
    println!();
    println!("Item `{item}`, for {seconds} seconds:");
    for line in steps(item) {
        println!("  - {line}");
    }
    println!();
    if item == "activation" {
        s.settle(5000);
        let before = win::is_foreground(h);
        let allowed = sys::allow_foreground(pid);
        s.command("fg manual");
        s.settle(500);
        s.record(
            2,
            "activation_with_a_person",
            status(win::is_foreground(h)),
            format!(
                "foreground before={before} allow={allowed:?} after={}",
                win::is_foreground(h)
            ),
        );
    }
    let end = Instant::now() + Duration::from_secs(seconds);
    while Instant::now() < end && !s.closed {
        s.settle(200);
    }
}

/// The launcher. Returns the process exit code: 0 when the probe ran and
/// answered, whatever its checks found.
fn launcher(o: &Options) -> Result<i32, String> {
    let out = std::path::absolute(&o.out).map_err(text)?;
    std::fs::create_dir_all(&out).map_err(text)?;
    // Per-monitor DPI aware like the probe and sysd's compositor, so the
    // coordinates the launcher reads and sends are physical pixels.
    win::init_thread();
    shell::init_com();
    let lw = sys::launcher_window().map_err(text)?;
    let pkg = Pkg::install(&out)?;
    let data = pkg.data();
    let temp = data.join("tmp");
    std::fs::create_dir_all(&temp).map_err(text)?;
    std::fs::write(data.join("icon.ico"), ico([0x99, 0x33, 0x66, 0xff])).map_err(text)?;
    std::fs::write(data.join("drag-me.txt"), "Andruna S9 probe\r\n").map_err(text)?;

    let env = appcontainer::container_environment(&temp);
    let mut args = vec![
        "inside".to_string(),
        lw.to_string(),
        data.display().to_string(),
    ];
    if o.manual.as_deref() == Some("dragdrop") {
        args.push("drag".into());
    }
    let (in_r, in_w) = std::io::pipe().map_err(text)?;
    let (mut out_r, out_w) = std::io::pipe().map_err(text)?;
    let process = appcontainer::launch(&Launch {
        sandbox: &pkg.sandbox,
        capabilities: &[Capability::Runtime],
        exe: &pkg.exe,
        args: &args,
        stdio: [
            Some(in_r.as_handle()),
            Some(out_w.as_handle()),
            Some(out_w.as_handle()),
        ],
        inherit: &[],
        job: None,
        environment: Some(&env),
        handle_env: None,
        current_dir: Some(&data),
        suspended: true,
        less_privileged: Some(o.lpac),
    })
    .map_err(text)?;
    drop(in_r);
    drop(out_w);
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut pending = String::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = out_r.read(&mut buf).unwrap_or(0);
            if n == 0 {
                break;
            }
            pending.push_str(&String::from_utf8_lossy(&buf[..n]));
            while let Some(i) = pending.find('\n') {
                let line = pending[..i].trim_end().to_string();
                pending.drain(..=i);
                if tx.send(line).is_err() {
                    return;
                }
            }
        }
    });
    let mut s = Session {
        rx,
        stdin: in_w,
        results: Vec::new(),
        lines: Vec::new(),
        closed: false,
    };

    // Item 0: who runs what.
    match sys::integrity_rid() {
        Ok(rid) => s.record(0, "launcher_integrity_level", "info", format!("{rid:#x}")),
        Err(e) => s.record(0, "launcher_integrity_level", "FAIL", e),
    }
    s.record(0, "less_privileged_app_container", "info", o.lpac);
    // Item 2: the launcher gives the probe the right to the foreground
    // before the probe runs.
    let allowed = sys::allow_foreground(process.pid);
    s.record_result(2, "allow_set_foreground_window", &allowed);
    process.resume().map_err(text)?;

    let hwnd = s.wait(Duration::from_secs(30), |l| {
        l.strip_prefix("hwnd ")
            .and_then(|h| h.parse::<isize>().ok())
    });
    let ready = hwnd.is_some() && s.wait_for("ready", 60).is_some();
    if let (Some(hwnd), true) = (hwnd, ready) {
        let h = Hwnd(hwnd);
        s.settle(500);
        s.record(
            1,
            "window_owned_by_contained_process",
            status(win::is_window_of(h, process.pid)),
            format!("hwnd={hwnd:#x} pid={}", process.pid),
        );
        check_painting(&mut s, h, &out);
        s.record(
            2,
            "foreground_after_show_seen_by_launcher",
            status(win::is_foreground(h)),
            format!("foreground={}", win::is_foreground(h)),
        );
        s.command("fg auto");
        let id = shell::app_user_model_id(hwnd);
        s.record(
            3,
            "app_user_model_id_seen_by_launcher",
            status(id.as_deref() == Some(AUMID)),
            format!("{id:?}"),
        );
        let ex = sys::ex_style(hwnd);
        s.record(
            3,
            "taskbar_button_eligible",
            status(ex & wm::WS_EX_APPWINDOW.0 != 0 && sys::is_visible(hwnd)),
            format!("ex_style={ex:#x} visible={}", sys::is_visible(hwnd)),
        );
        match &o.manual {
            Some(item) => manual(&mut s, h, process.pid, item, o.seconds),
            None => {
                check_input(&mut s, h, o.inject);
                check_clipboard(&mut s, lw);
                check_snap(&mut s, h, o.inject, &out);
                check_messages(&mut s, h, lw);
                check_accessibility(&mut s, h);
                s.command("toast");
                let _ = s.wait_for("R 11 toast_bubble", 5);
            }
        }
        // The desktop with the probe's taskbar button, for a person.
        if let Ok(img) = capture::screen(win::monitor_of(h).rect) {
            let file = save(&out, "desktop.bmp", &img);
            s.record(3, "desktop_screenshot", "info", file);
        }
        s.command("quit");
    } else {
        s.record(
            1,
            "probe_ready",
            "FAIL",
            format!("window={hwnd:?} ready={ready} closed={}", s.closed),
        );
    }
    let code = process.wait(Duration::from_secs(10)).map_err(text)?;
    if code.is_none() {
        process.kill();
    }
    s.settle(200);
    s.record(
        0,
        "probe_exit_code",
        status(code == Some(0)),
        format!("{code:?}"),
    );

    let mut sorted = s.results.clone();
    sorted.sort_by_key(|l| {
        l.split(' ')
            .nth(1)
            .and_then(|n| n.parse::<u32>().ok())
            .unwrap_or(0)
    });
    let file = out.join("results.txt");
    std::fs::write(&file, sorted.join("\n") + "\n").map_err(text)?;
    println!();
    println!("Results ({}):", file.display());
    for line in &sorted {
        println!("{line}");
    }
    Ok(if ready && code == Some(0) { 0 } else { 1 })
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "inside") {
        std::process::exit(inside(&args[1..]));
    }
    let code = match parse(&args).and_then(|o| launcher(&o)) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("aow_probe: {e}");
            2
        }
    };
    // `exit` runs no destructors: `launcher` removed the package already.
    let _ = std::io::stdout().flush();
    std::process::exit(code);
}
