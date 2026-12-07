//! One Direct3D 11 device per app process (ADR 0172): ANGLE's default
//! display and the app's own window compositor draw with the process's
//! device, and neither disturbs the other's drawing when both use it at
//! once from their own threads.
//!
//! ANGLE draws full-viewport triangles in changing colors on one thread and
//! reads each back, while the compositor redraws its title bar with
//! Direct2D on its thread as fast as it is asked to. Each read-back pixel
//! must be the color just drawn: Direct2D's work never lands in ANGLE's
//! render target or state, and the reverse.
//!
//! Inputs: ANGLE's DLLs (`ANDRUNA_ANGLE_DIR`, default `out/angle/<arch>/bin`);
//! skipped without them unless `ANDRUNA_REQUIRE_GLES=1`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use andruna_compositor::compositor::{Compositor, SharedDevice, WindowSpec};
use andruna_compositor::geom::Size;
use andruna_gles::thunk::angle_address;
use windows::core::Interface;

fn angle_dir() -> Option<PathBuf> {
    let arch = if cfg!(target_arch = "x86_64") {
        "x64"
    } else {
        "arm64"
    };
    let dir = std::env::var_os("ANDRUNA_ANGLE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../../out/angle/{arch}/bin"))
        });
    if dir.join("libGLESv2.dll").is_file() {
        return Some(dir);
    }
    if std::env::var_os("ANDRUNA_REQUIRE_GLES").is_some() {
        panic!("ANGLE is missing in {}", dir.display());
    }
    eprintln!("skipped: ANGLE not built in {}", dir.display());
    None
}

/// ANGLE's export `name` as `F`.
///
/// # Safety
///
/// `F` is the export's C prototype.
unsafe fn f<F: Copy>(name: &str) -> F {
    let p = angle_address(name);
    assert_ne!(p, 0, "ANGLE exports {name}");
    assert_eq!(size_of::<F>(), size_of::<usize>());
    // SAFETY: a function pointer of the caller's prototype (contract).
    unsafe { std::mem::transmute_copy(&p) }
}

/// Draws `frames` triangles in changing colors into a pbuffer of ANGLE's
/// default display, reading each back; returns the first mismatch.
fn angle_draws(frames: u32, stop: &AtomicBool) -> Result<u32, String> {
    type Init = unsafe extern "C" fn(usize, usize, usize) -> u32;
    type Choose = unsafe extern "C" fn(usize, *const i32, *mut usize, i32, *mut i32) -> u32;
    type CreateCtx = unsafe extern "C" fn(usize, usize, usize, *const i32) -> usize;
    type CreatePb = unsafe extern "C" fn(usize, usize, *const i32) -> usize;
    type MakeCurrent = unsafe extern "C" fn(usize, usize, usize, usize) -> u32;
    // SAFETY: the prototypes are EGL's and OpenGL ES's; every pointer
    // passed is a live local; the context is current on this thread only.
    unsafe {
        // The display the guest gets for EGL_DEFAULT_DISPLAY.
        let dpy = andruna_gles::egl::default_display();
        assert_eq!(f::<Init>("eglInitialize")(dpy, 0, 0), 1);
        let device = andruna_gles::egl::d3d11_device(dpy).expect("ANGLE's device");
        let (shared, _) = andruna_gles::device::get().expect("the process's device");
        if device.as_raw() != shared.as_raw() {
            return Err("ANGLE does not draw with the process's device".into());
        }
        let attrs = [
            0x3024, 8, 0x3023, 8, 0x3022, 8, 0x3021, 8, 0x3033, 1, 0x3040, 0x40, 0x3038,
        ];
        let (mut config, mut n) = (0usize, 0i32);
        f::<Choose>("eglChooseConfig")(dpy, attrs.as_ptr(), &mut config, 1, &mut n);
        assert_eq!(n, 1, "a config");
        let ctx = f::<CreateCtx>("eglCreateContext")(dpy, config, 0, [0x3098, 3, 0x3038].as_ptr());
        let pb = f::<CreatePb>("eglCreatePbufferSurface")(
            dpy,
            config,
            [0x3057, 256, 0x3056, 256, 0x3038].as_ptr(),
        );
        assert!(ctx != 0 && pb != 0);
        assert_eq!(f::<MakeCurrent>("eglMakeCurrent")(dpy, pb, pb, ctx), 1);

        let create_shader = f::<unsafe extern "C" fn(u32) -> u32>("glCreateShader");
        let source =
            f::<unsafe extern "C" fn(u32, i32, *const *const u8, *const i32)>("glShaderSource");
        let compile = f::<unsafe extern "C" fn(u32)>("glCompileShader");
        let program = f::<unsafe extern "C" fn() -> u32>("glCreateProgram")();
        let attach = f::<unsafe extern "C" fn(u32, u32)>("glAttachShader");
        let vs = b"#version 300 es\nvoid main(){vec2 p=vec2(float((gl_VertexID<<1)&2),\
float(gl_VertexID&2));gl_Position=vec4(p*2.0-1.0,0.0,1.0);}\0";
        let fs = b"#version 300 es\nprecision mediump float;uniform vec4 c;out vec4 o;\
void main(){o=c;}\0";
        for (kind, src) in [(0x8B31, &vs[..]), (0x8B30, &fs[..])] {
            let s = create_shader(kind);
            source(s, 1, &src.as_ptr(), std::ptr::null());
            compile(s);
            attach(program, s);
        }
        f::<unsafe extern "C" fn(u32)>("glLinkProgram")(program);
        f::<unsafe extern "C" fn(u32)>("glUseProgram")(program);
        let loc = f::<unsafe extern "C" fn(u32, *const std::ffi::c_char) -> i32>(
            "glGetUniformLocation",
        )(program, c"c".as_ptr());
        assert!(loc >= 0, "the program links");
        let uniform = f::<unsafe extern "C" fn(i32, f32, f32, f32, f32)>("glUniform4f");
        let draw = f::<unsafe extern "C" fn(u32, i32, i32)>("glDrawArrays");
        let read = f::<unsafe extern "C" fn(i32, i32, i32, i32, u32, u32, *mut u8)>("glReadPixels");
        let mut done = 0;
        for i in 0..frames {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let want = [
                (i * 37 % 256) as u8,
                (i * 91 % 256) as u8,
                (i * 13 % 256) as u8,
            ];
            uniform(
                loc,
                want[0] as f32 / 255.0,
                want[1] as f32 / 255.0,
                want[2] as f32 / 255.0,
                1.0,
            );
            draw(4, 0, 3);
            let mut px = [0u8; 4];
            read(128, 128, 1, 1, 0x1908, 0x1401, px.as_mut_ptr());
            let close = (0..3).all(|k| (px[k] as i32 - want[k] as i32).abs() <= 1);
            if !close {
                return Err(format!("frame {i}: read {px:?}, drew {want:?}"));
            }
            done += 1;
        }
        f::<MakeCurrent>("eglMakeCurrent")(dpy, 0, 0, 0);
        Ok(done)
    }
}

#[test]
fn angle_and_the_compositor_share_the_process_device_without_disturbing_each_other() {
    let Some(dir) = angle_dir() else {
        return;
    };
    // SAFETY: set before any other thread of this test runs.
    unsafe { std::env::set_var("ANDRUNA_ANGLE_DIR", &dir) };
    andruna_gles::angle::load().expect("ANGLE loads");

    let (device, warp) = andruna_gles::device::get().expect("the process's device");
    let (c, _events) =
        Compositor::start_on(Some(SharedDevice::new(device, warp))).expect("compositor");
    assert!(
        c.shared_device,
        "the compositor draws with the process's device"
    );
    assert_eq!(c.software, warp);
    let w = c
        .create_window(WindowSpec {
            title: "Andruna one device test".into(),
            client_size: Some(Size::new(480, 320)),
            bottom_bar: true,
            ..Default::default()
        })
        .expect("window");

    let stop = Arc::new(AtomicBool::new(false));
    let s = stop.clone();
    let angle = std::thread::spawn(move || angle_draws(3000, &s));
    // The compositor redraws its title bar with Direct2D meanwhile.
    let end = Instant::now() + Duration::from_secs(20);
    let mut titles = 0;
    while !angle.is_finished() && Instant::now() < end {
        c.set_title(w, &format!("Andruna one device test {titles}"))
            .expect("title");
        // A round trip: the title is drawn before the next one is sent.
        c.layout(w).expect("layout");
        titles += 1;
    }
    stop.store(true, Ordering::Relaxed);
    let frames = angle
        .join()
        .expect("ANGLE's thread")
        .expect("ANGLE's pixels");
    eprintln!("ANGLE drew {frames} frames while the title bar was drawn {titles} times");
    assert!(frames > 100 && titles > 20, "both drew: {frames} {titles}");
    c.close(w).unwrap();
}
