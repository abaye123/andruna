//! Spike S9 part B (docs/plan/spike-app-owned-window.md): the app side of
//! the input latency and memory measurement. `aow_latency_bench` (in
//! andruna-sysd) starts this program in a package's AppContainer, as sysd
//! starts app processes, and drives it over stdin and stdout.
//!
//! Two modes:
//!
//! - `today <width> <height>`: today's app process. It owns no window: it
//!   reads Android `InputMessage`s from the window's `InputChannel`,
//!   answers each with a finished signal, and presents a frame into the
//!   compositor's surface for every key. Both are inherited handles whose
//!   values are in `AOW_HANDLES` (`input;surface`), as sysd passes them.
//! - `own <width> <height>`: the candidate. The process creates its own
//!   top-level window with DirectComposition content (as the compositor's
//!   task window), its own composition device, target and visual, and the
//!   same swap chain on a composition surface handle; input arrives as
//!   window messages, and every key or pointer message presents a frame
//!   (Windows does not let pointer messages be posted, so the bench
//!   samples keys).
//!
//! For every input it prints `S <kind> <received> <presented> <tick>`:
//! uptime-clock nanoseconds (the same clock in every process) when the
//! input reached the app's code, when `Present` returned, and when the
//! next compositor clock tick came after it (the composition that shows
//! the frame).
//!
//! Before each setup step it prints `STAGE <name>` and waits for a line on
//! stdin, so that the bench can read the process's memory between steps.

use std::cell::RefCell;
use std::io::{BufRead, Write};
use std::os::windows::io::{FromRawHandle, OwnedHandle, RawHandle};
use std::time::Duration;

use andruna_compositor::clock::uptime_ns;
use andruna_compositor::inputmsg::{self, Message};
use andruna_compositor::surface::{BufferFormat, NativeSurface, SurfaceHandle, create_device};
use andruna_compositor::sys::vsync::wait_for_compositor_clock;
use andruna_seqpacket::{Send as How, SeqPacket};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Direct2D::{
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1CreateFactory, ID2D1Device, ID2D1Factory1,
};
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWriteCreateFactory, IDWriteFactory,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::Input::Pointer::EnableMouseInPointer;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{IUnknown, Interface, w};

fn stage(name: &str) {
    println!("STAGE {name}");
    let _ = std::io::stdout().flush();
    let mut l = String::new();
    let _ = std::io::stdin().lock().read_line(&mut l);
}

fn sample(kind: &str, received: i64, surface: &NativeSurface, shade: f32) {
    let _ = surface.clear([shade, 0.3, 0.5, 1.0]);
    let _ = surface.present(0);
    let presented = uptime_ns();
    let tick = if wait_for_compositor_clock(100) {
        uptime_ns()
    } else {
        0
    };
    println!("S {kind} {received} {presented} {tick}");
    let _ = std::io::stdout().flush();
}

fn today(args: &[String]) {
    let handles: Vec<usize> = std::env::var("AOW_HANDLES")
        .expect("AOW_HANDLES")
        .split(';')
        .map(|v| v.trim().parse().expect("handle value"))
        .collect();
    let (input, surface) = (handles[0], handles[1]);
    let width: u32 = args[0].parse().unwrap();
    let height: u32 = args[1].parse().unwrap();
    stage("start");
    let device = create_device().expect("d3d11 device");
    stage("d3d11");
    let s = NativeSurface::open(
        &device,
        &SurfaceHandle {
            handle: surface,
            width,
            height,
        },
        BufferFormat::Rgba8888,
    )
    .expect("swap chain");
    let _ = s.clear([0.1, 0.3, 0.5, 1.0]);
    let _ = s.present(0);
    stage("swapchain");
    // SAFETY: an inherited handle of this process, owned by nobody else.
    let owned = unsafe { OwnedHandle::from_raw_handle(input as RawHandle) };
    let ch = SeqPacket::from_handle(owned).expect("input channel");
    println!("READY");
    let _ = std::io::stdout().flush();
    let mut n = 0u32;
    while let Ok(m) = ch.recv(Some(Duration::from_secs(60))) {
        let received = uptime_ns();
        let Ok(msg) = inputmsg::decode(&m) else {
            continue;
        };
        let seq = match &msg {
            Message::Key { seq, .. }
            | Message::Motion { seq, .. }
            | Message::Focus { seq, .. }
            | Message::Capture { seq, .. }
            | Message::Drag { seq, .. }
            | Message::TouchMode { seq, .. } => *seq,
            _ => continue,
        };
        let kind = match &msg {
            Message::Key { body, .. } if body.action == 0 => Some("key"),
            Message::Motion { head, .. } if head.action == 2 => Some("motion"),
            _ => None,
        };
        // Finished once the event is handled, before the frame is drawn,
        // as the framework does.
        let reply = inputmsg::encode(&Message::Finished {
            seq,
            handled: true,
            consume_time: received,
        });
        if ch.send(&reply, How::Block).is_err() {
            break;
        }
        if let Some(kind) = kind {
            n += 1;
            sample(kind, received, &s, (n % 2) as f32);
        }
    }
}

struct Own {
    surface: NativeSurface,
    n: u32,
}

thread_local! {
    static OWN: RefCell<Option<Own>> = const { RefCell::new(None) };
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let received = uptime_ns();
    let kind = match msg {
        WM_KEYDOWN => Some("key"),
        WM_POINTERUPDATE => Some("pointer"),
        _ => None,
    };
    if let Some(kind) = kind {
        let r = std::panic::catch_unwind(|| {
            OWN.with(|o| {
                if let Some(o) = o.borrow_mut().as_mut() {
                    o.n += 1;
                    sample(kind, received, &o.surface, (o.n % 2) as f32);
                }
            })
        });
        if r.is_ok() {
            return LRESULT(0);
        }
    }
    if msg == WM_DESTROY {
        // SAFETY: no pointers.
        unsafe { PostQuitMessage(0) };
    }
    // SAFETY: forwarding the message as received.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn own(args: &[String]) {
    let width: u32 = args[0].parse().unwrap();
    let height: u32 = args[1].parse().unwrap();
    // SAFETY: no pointers; process and thread state only.
    unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = EnableMouseInPointer(true);
    }
    stage("start");
    let device = create_device().expect("d3d11 device");
    stage("d3d11");
    // SAFETY: COM and window calls with valid arguments on this thread;
    // every object is kept alive until the process ends.
    unsafe {
        let dxgi: IDXGIDevice = device.cast().unwrap();
        let dcomp: IDCompositionDesktopDevice = DCompositionCreateDevice2(&dxgi).unwrap();
        stage("dcomp-device");
        let inst = GetModuleHandleW(None).unwrap();
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: inst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: w!("Andruna.AowProbe"),
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_APPWINDOW,
            w!("Andruna.AowProbe"),
            w!("aow latency probe"),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            width as i32 + 16,
            height as i32 + 40,
            None,
            None,
            Some(inst.into()),
            None,
        )
        .expect("window");
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let target = dcomp.CreateTargetForHwnd(hwnd, false).unwrap();
        let root = dcomp.CreateVisual().unwrap();
        let content = dcomp.CreateVisual().unwrap();
        root.AddVisual(&content, false, None).unwrap();
        target.SetRoot(&root).unwrap();
        dcomp.Commit().unwrap();
        stage("window-target-visuals");
        let h: HANDLE = DCompositionCreateSurfaceHandle(
            (COMPOSITIONOBJECT_READ | COMPOSITIONOBJECT_WRITE) as u32,
            None,
        )
        .unwrap();
        let surface_content: IUnknown = dcomp.CreateSurfaceFromHandle(h).unwrap();
        content.SetContent(&surface_content).unwrap();
        let surface = NativeSurface::open(
            &device,
            &SurfaceHandle {
                handle: h.0 as usize,
                width,
                height,
            },
            BufferFormat::Rgba8888,
        )
        .expect("swap chain");
        let _ = surface.clear([0.1, 0.3, 0.5, 1.0]);
        let _ = surface.present(0);
        dcomp.Commit().unwrap();
        stage("swapchain");
        // What the compositor adds for its title bar: Direct2D on the same
        // device and DirectWrite.
        let factory: ID2D1Factory1 =
            D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).expect("d2d factory");
        let d2d: ID2D1Device = factory.CreateDevice(&dxgi).expect("d2d device");
        let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).unwrap();
        stage("d2d-dwrite");
        OWN.with(|o| *o.borrow_mut() = Some(Own { surface, n: 0 }));
        println!("HWND {}", hwnd.0 as usize);
        println!("READY");
        let _ = std::io::stdout().flush();
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
        drop((
            dwrite,
            d2d,
            factory,
            surface_content,
            content,
            root,
            target,
            dcomp,
        ));
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("today") => today(&args[1..]),
        Some("own") => own(&args[1..]),
        _ => {
            eprintln!("usage: aow_latency_probe today <w> <h> | own <w> <h>");
            std::process::exit(2);
        }
    }
}
