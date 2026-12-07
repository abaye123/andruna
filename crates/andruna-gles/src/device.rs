//! The process's Direct3D 11 device (ADR 0172, amendment "one Direct3D
//! device per app process").
//!
//! ANGLE's default display and the app's own window compositor
//! (andruna-compositor's `Gfx`) draw with one device, so an app process
//! holds one device and one driver context instead of two. The device is
//! created here with BGRA support, which Direct2D needs and ANGLE does not
//! ask for when it creates a device itself, and ANGLE's display is made on
//! it (`EGL_ANGLE_device_creation_d3d11`: `eglCreateDeviceANGLE`, then
//! `eglGetPlatformDisplay(EGL_PLATFORM_DEVICE_EXT)`).
//!
//! Multithread protection is on: ANGLE, this crate's buffers and window
//! surfaces, and the compositor use the immediate context from different
//! threads. The compositor also holds the device's lock across each
//! Direct2D drawing, so ANGLE's calls never land in the middle of one.
//!
//! `ANDRUNA_GLES_SHARED_DEVICE=0` turns sharing off: ANGLE creates its own
//! device and the compositor its own, as before.

use std::sync::OnceLock;

use windows::Win32::Foundation::{E_INVALIDARG, HMODULE};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL,
    D3D_FEATURE_LEVEL_9_3, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0,
    D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_12_0, D3D_FEATURE_LEVEL_12_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
    ID3D11Multithread,
};
use windows::core::Interface;

use crate::angle::angle_fn;

/// `EGL_PLATFORM_DEVICE_EXT`.
pub const EGL_PLATFORM_DEVICE_EXT: u32 = 0x313F;

/// Environment variable: `0` gives ANGLE and the compositor a device each.
pub const SHARED_VAR: &str = "ANDRUNA_GLES_SHARED_DEVICE";

/// The feature levels ANGLE asks for when it creates its device itself,
/// highest first; the second list is for runtimes that reject 12_x.
const LEVELS: [D3D_FEATURE_LEVEL; 7] = [
    D3D_FEATURE_LEVEL_12_1,
    D3D_FEATURE_LEVEL_12_0,
    D3D_FEATURE_LEVEL_11_1,
    D3D_FEATURE_LEVEL_11_0,
    D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_10_0,
    D3D_FEATURE_LEVEL_9_3,
];

/// The process's device and whether it is WARP.
struct Shared {
    device: ID3D11Device,
    warp: bool,
}

// SAFETY: an ID3D11Device is free-threaded (its methods may be called from
// any thread); its immediate context is multithread protected (`create`).
unsafe impl Send for Shared {}
// SAFETY: as above; the struct is read-only after creation.
unsafe impl Sync for Shared {}

static DEVICE: OnceLock<Option<Shared>> = OnceLock::new();
/// ANGLE's display on the device, 0 when it could not be made.
static DISPLAY: OnceLock<usize> = OnceLock::new();

/// Whether ANGLE and the compositor share the process's device.
pub fn sharing() -> bool {
    std::env::var(SHARED_VAR).as_deref() != Ok("0")
}

fn warp_only() -> bool {
    std::env::var("ANDRUNA_GLES_DEVICE").as_deref() == Ok("warp")
}

fn create_with(
    driver: D3D_DRIVER_TYPE,
    levels: &[D3D_FEATURE_LEVEL],
) -> windows::core::Result<ID3D11Device> {
    let mut d = None;
    // SAFETY: valid out pointer and feature level list; no adapter or
    // software module.
    unsafe {
        D3D11CreateDevice(
            None,
            driver,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(levels),
            D3D11_SDK_VERSION,
            Some(&mut d),
            None,
            None,
        )?;
    }
    d.ok_or_else(|| windows::core::Error::from(E_INVALIDARG))
}

fn create() -> Option<Shared> {
    let drivers: &[(D3D_DRIVER_TYPE, bool)] = if warp_only() {
        &[(D3D_DRIVER_TYPE_WARP, true)]
    } else {
        &[
            (D3D_DRIVER_TYPE_HARDWARE, false),
            (D3D_DRIVER_TYPE_WARP, true),
        ]
    };
    for &(driver, warp) in drivers {
        let r = match create_with(driver, &LEVELS) {
            Err(e) if e.code() == E_INVALIDARG => create_with(driver, &LEVELS[2..]),
            r => r,
        };
        match r {
            Ok(device) => {
                if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                    // SAFETY: a COM call on a new device.
                    unsafe {
                        let _ = mt.SetMultithreadProtected(true);
                    }
                }
                return Some(Shared { device, warp });
            }
            Err(e) => {
                if crate::tracing() {
                    crate::log(format_args!("process device ({driver:?}): {e}"));
                }
            }
        }
    }
    None
}

fn shared() -> Option<&'static Shared> {
    if !sharing() {
        return None;
    }
    DEVICE.get_or_init(create).as_ref()
}

/// The process's Direct3D 11 device (with BGRA support and multithread
/// protection) and whether it is WARP; `None` when sharing is off or no
/// device could be made. ANGLE's default display draws with it when
/// [`display`] could make one.
pub fn get() -> Option<(ID3D11Device, bool)> {
    shared().map(|s| (s.device.clone(), s.warp))
}

/// ANGLE's display on the process's device, or `None` (sharing off, no
/// device, or this ANGLE cannot take a device).
pub fn display() -> Option<usize> {
    let s = shared()?;
    // Not cached before ANGLE is loaded: its functions are not resolved yet.
    crate::angle::load().ok()?;
    let d = *DISPLAY.get_or_init(|| {
        let create = angle_fn!("eglCreateDeviceANGLE", fn(i32, usize, usize) -> usize);
        let platform = angle_fn!("eglGetPlatformDisplay", fn(u32, usize, usize) -> usize);
        let (Some(create), Some(platform)) = (create, platform) else {
            return 0;
        };
        // SAFETY: ANGLE's functions with a live device (ANGLE adds its own
        // reference) and no attribute lists.
        let dev = unsafe {
            create(
                crate::egl::EGL_D3D11_DEVICE_ANGLE,
                s.device.as_raw() as usize,
                0,
            )
        };
        if dev == 0 {
            crate::log(format_args!(
                "ANGLE did not take the process's device; it creates its own"
            ));
            return 0;
        }
        // SAFETY: as above; `dev` is ANGLE's EGLDevice.
        let dpy = unsafe { platform(EGL_PLATFORM_DEVICE_EXT, dev, 0) };
        if dpy == 0 {
            crate::log(format_args!(
                "no ANGLE display on the process's device; ANGLE creates its own"
            ));
        }
        dpy
    });
    (d != 0).then_some(d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_process_device_supports_bgra_and_is_protected() {
        let Some((d, _warp)) = get() else {
            panic!("no Direct3D 11 device");
        };
        // SAFETY: COM calls on a live device.
        unsafe {
            assert_ne!(
                d.GetCreationFlags() & D3D11_CREATE_DEVICE_BGRA_SUPPORT.0 as u32,
                0
            );
            let mt: ID3D11Multithread = d.cast().unwrap();
            assert!(mt.GetMultithreadProtected().as_bool());
        }
        let (again, _) = get().unwrap();
        assert_eq!(again.as_raw(), d.as_raw(), "one device per process");
    }
}
