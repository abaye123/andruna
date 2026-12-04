//! A test program for the host outside an app: loads one URL in one view
//! and prints the host's events as JSON lines, for the AppContainer tests
//! (`tests/appcontainer.rs`), which run it inside a package's container.
//!
//! ```text
//! andruna-webview-probe <user data folder> <mode> <url> [linger ms]
//! mode: adopt | top | click | click-owned | click-owned-dcomp
//! ```
//!
//! With `adopt`, the view's window is offered for adoption: the probe
//! prints `hwnd <value>` and waits (up to 20 s) until another process made
//! it a child window, as sysd's compositor does. After the page finished
//! it prints the document's title (`title <json>`), keeps the window
//! for `linger` milliseconds (default 0) and exits with 0, or with 1 when
//! the view could not be created.
//!
//! With `click` (adopted as with `adopt`), the page is a click test: the
//! probe prints every event and keeps the view until it is ended (at most
//! 5 minutes, then exits with 4). After each click the page reports
//! (`event click` in its console) it loads the page again a second later,
//! so the overlay is back for the next click.
//!
//! With `click-owned` or `click-owned-dcomp` (spike S9 part A), the probe
//! itself creates a top-level window, on a thread of its own, and adopts
//! the view's window into it, so the window, the view's host and the
//! browser processes all run in the same AppContainer. `click-owned`
//! makes a plain window (redirection bitmap, system background);
//! `click-owned-dcomp` makes one styled like the compositor's task window
//! (`WS_EX_NOREDIRECTIONBITMAP`, per-monitor DPI v2, its client area
//! filled by a DirectComposition surface of color `OWNED_COLOR`, beneath
//! the child windows). The probe prints `owner <hwnd>` for that window
//! before `hwnd <value>`, and then behaves as in `click`.

use std::io::Write;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::{Duration, Instant};

use andruna_webview::proto::{Bounds, Command, Settings};
use andruna_webview::{Config, Host, configure};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{GA_PARENT, GetAncestor, GetDesktopWindow};

/// The probe's own top-level window in the `click-owned*` modes.
static OWNED: AtomicIsize = AtomicIsize::new(0);

/// Adopts the view's window into the probe's own top-level window, as
/// the compositor's `adopt_child` does across processes.
fn adopt_owned(raw: isize) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_STYLE, GetWindowLongW, SetParent, SetWindowLongW, WS_CHILD, WS_CLIPSIBLINGS, WS_POPUP,
    };
    let parent = OWNED.load(Ordering::Acquire);
    println!("hwnd {raw}");
    let _ = std::io::stdout().flush();
    let c = HWND(raw as *mut _);
    // SAFETY: style and parent changes of this process's own windows.
    unsafe {
        let style = GetWindowLongW(c, GWL_STYLE) as u32;
        let style = (style & !WS_POPUP.0) | WS_CHILD.0 | WS_CLIPSIBLINGS.0;
        SetWindowLongW(c, GWL_STYLE, style as i32);
        if let Err(e) = SetParent(c, Some(HWND(parent as *mut _))) {
            println!("error adopt {e}");
            let _ = std::io::stdout().flush();
            return false;
        }
    }
    true
}

/// The probe's own top-level window (spike S9 part A).
mod owned {
    use std::sync::mpsc;

    use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
        ID3D11Texture2D,
    };
    use windows::Win32::Graphics::DirectComposition::{
        DCompositionCreateDevice, IDCompositionDevice, IDCompositionSurface, IDCompositionTarget,
        IDCompositionVisual,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
    };
    use windows::Win32::Graphics::Dxgi::IDXGIDevice;
    use windows::Win32::Graphics::Gdi::HBRUSH;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
    };
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::{Interface, w};

    /// The color (RGB) of the DirectComposition content.
    pub const OWNED_COLOR: (u8, u8, u8) = (0x20, 0x50, 0x90);

    extern "system" fn wndproc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        // SAFETY: forwarding the message as received.
        unsafe { DefWindowProcW(h, m, wp, lp) }
    }

    /// The DirectComposition objects that keep the content shown; held,
    /// never read.
    #[allow(dead_code)]
    struct Content {
        device: IDCompositionDevice,
        target: IDCompositionTarget,
        visual: IDCompositionVisual,
        surface: IDCompositionSurface,
    }

    fn d3d() -> windows::core::Result<ID3D11Device> {
        let mut last = None;
        for driver in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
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
                (Ok(()), Some(d)) => return Ok(d),
                (Err(e), _) => last = Some(e),
                _ => {}
            }
        }
        Err(last.unwrap_or_else(windows::core::Error::empty))
    }

    /// Fills the client area of `h` with `OWNED_COLOR` through
    /// DirectComposition, beneath the child windows, as the task window's
    /// content is.
    fn content(h: HWND) -> windows::core::Result<Content> {
        let dev = d3d()?;
        let dxgi: IDXGIDevice = dev.cast()?;
        let mut r = RECT::default();
        // SAFETY: COM calls on objects created here; the drawing is
        // bracketed by BeginDraw and EndDraw.
        unsafe {
            GetClientRect(h, &mut r)?;
            let device: IDCompositionDevice = DCompositionCreateDevice(&dxgi)?;
            let target = device.CreateTargetForHwnd(h, false)?;
            let visual = device.CreateVisual()?;
            let surface = device.CreateSurface(
                (r.right - r.left).max(1) as u32,
                (r.bottom - r.top).max(1) as u32,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_ALPHA_MODE_PREMULTIPLIED,
            )?;
            let mut offset = POINT::default();
            let tex: ID3D11Texture2D = surface.BeginDraw(None, &mut offset)?;
            let mut rtv = None;
            dev.CreateRenderTargetView(&tex, None, Some(&mut rtv))?;
            let ctx = dev.GetImmediateContext()?;
            let (cr, cg, cb) = OWNED_COLOR;
            if let Some(rtv) = rtv {
                ctx.ClearRenderTargetView(
                    &rtv,
                    &[
                        f32::from(cr) / 255.0,
                        f32::from(cg) / 255.0,
                        f32::from(cb) / 255.0,
                        1.0,
                    ],
                );
            }
            surface.EndDraw()?;
            visual.SetContent(&surface)?;
            target.SetRoot(&visual)?;
            device.Commit()?;
            Ok(Content {
                device,
                target,
                visual,
                surface,
            })
        }
    }

    /// Starts the window on a thread of its own and returns its handle.
    pub fn start(dcomp: bool) -> isize {
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("owned-window".into())
            .spawn(move || {
                // SAFETY: class registration and window creation with
                // static strings; the standard message pump.
                unsafe {
                    SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                    let inst = GetModuleHandleW(None).unwrap();
                    let wc = WNDCLASSW {
                        lpfnWndProc: Some(wndproc),
                        hInstance: inst.into(),
                        lpszClassName: w!("AndrunaOwnedWindow"),
                        // COLOR_WINDOW + 1 for the plain window; none where
                        // DirectComposition draws.
                        hbrBackground: if dcomp {
                            HBRUSH::default()
                        } else {
                            HBRUSH(6usize as *mut _)
                        },
                        hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                        ..Default::default()
                    };
                    RegisterClassW(&wc);
                    let ex = if dcomp {
                        WS_EX_NOREDIRECTIONBITMAP
                    } else {
                        WINDOW_EX_STYLE(0)
                    };
                    let h = CreateWindowExW(
                        ex,
                        w!("AndrunaOwnedWindow"),
                        w!("Andruna owned window"),
                        WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                        100,
                        100,
                        640,
                        480,
                        None,
                        None,
                        Some(inst.into()),
                        None,
                    )
                    .unwrap();
                    let _content = if dcomp {
                        match content(h) {
                            Ok(c) => Some(c),
                            Err(e) => {
                                println!("error dcomp {e}");
                                std::process::exit(5);
                            }
                        }
                    } else {
                        None
                    };
                    let _ = tx.send(h.0 as isize);
                    let mut msg = MSG::default();
                    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            })
            .unwrap();
        rx.recv().unwrap()
    }
}

fn adopt(raw: isize) -> bool {
    println!("hwnd {raw}");
    let _ = std::io::stdout().flush();
    let h = HWND(raw as *mut _);
    let end = Instant::now() + Duration::from_secs(20);
    while Instant::now() < end {
        // SAFETY: queries of a window handle; no pointers.
        let child = unsafe { GetAncestor(h, GA_PARENT) != GetDesktopWindow() };
        if child {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 {
        eprintln!("usage: andruna-webview-probe <user data> <adopt|top> <url> [linger ms]");
        std::process::exit(2);
    }
    let linger = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(0u64);
    let owned = args[2].starts_with("click-owned");
    if owned {
        let h = owned::start(args[2] == "click-owned-dcomp");
        OWNED.store(h, Ordering::Release);
        println!("owner {h}");
        let _ = std::io::stdout().flush();
    }
    configure(Config {
        user_data: args[1].clone().into(),
        adopter: if owned {
            Some(Box::new(adopt_owned) as andruna_webview::Adopter)
        } else {
            (args[2] == "adopt" || args[2] == "click")
                .then(|| Box::new(adopt) as andruna_webview::Adopter)
        },
    });
    let host = Host::get();
    host.send(
        Command::Create {
            id: 1,
            bounds: Bounds {
                x: 20,
                y: 60,
                width: 400,
                height: 300,
                visible: true,
                clip: None,
                main: true,
            },
            settings: Settings {
                javascript: true,
                ..Default::default()
            },
            language: None,
        },
        Vec::new(),
    );
    host.send(
        Command::Load {
            id: 1,
            url: args[3].clone(),
            headers: Vec::new(),
        },
        Vec::new(),
    );
    let click = args[2].starts_with("click");
    let mut reload: Option<Instant> = None;
    let end = Instant::now()
        + if click {
            Duration::from_secs(300)
        } else {
            Duration::from_secs(60)
        };
    while Instant::now() < end {
        if reload.is_some_and(|r| Instant::now() > r) {
            reload = None;
            host.send(
                Command::Load {
                    id: 1,
                    url: args[3].clone(),
                    headers: Vec::new(),
                },
                Vec::new(),
            );
        }
        let Some(e) = host.next_event(Duration::from_millis(100)) else {
            continue;
        };
        println!("{e}");
        let _ = std::io::stdout().flush();
        match e["ev"].as_str() {
            Some("created") if e["ok"] != true => {
                eprintln!(
                    "andruna-webview-probe: the view was not created ({}); exiting",
                    e["error"]
                );
                std::process::exit(1)
            }
            Some("console") if click && e["message"] == "event click" => {
                reload = Some(Instant::now() + Duration::from_millis(1000));
            }
            _ if click => {}
            Some("pageFinished") => {
                host.send(
                    Command::Eval {
                        id: 1,
                        token: 1,
                        script: "document.title".into(),
                    },
                    Vec::new(),
                );
            }
            Some("evalResult") => {
                println!("title {}", e["result"].as_str().unwrap_or(""));
                let _ = std::io::stdout().flush();
                std::thread::sleep(Duration::from_millis(linger));
                std::process::exit(0);
            }
            _ => {}
        }
    }
    std::process::exit(if click { 4 } else { 3 });
}
