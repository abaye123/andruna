//! Child surfaces for guest code (ADR 0120).
//!
//! Andruna's view natives (`aosp/guest/view/andruna_view.cpp`) keep the
//! process's layer tree; a buffer layer under a window's surface (a
//! `SurfaceView`'s) gets a child surface of that surface from the
//! compositor, which shows it where the tree places it. Host functions:
//!
//! ```c
//! uint64_t __andruna_child_surface(uint64_t parent, uint32_t width,
//!                                  uint32_t height, uint32_t flags);
//!     // the new surface's id (attached: andruna_window_surface takes it),
//!     // 0 when there is no window channel or the compositor refused;
//!     // flags bit 0: opaque
//! int __andruna_child_place(const struct andruna_child_geometry *g);
//! int __andruna_child_remove(uint64_t surface);
//!     // 0, or -ENODEV without a window channel, -EIO when it failed
//! ```

use std::sync::Once;
use std::time::Duration;

use andruna_compositor::wire::ChildGeometry;
use andruna_ipc::window::surface_id;
use andruna_lx::errno::Errno;

use crate::task_windows::connection_of;

/// How long a child surface request waits for the compositor.
const CREATE_WAIT: Duration = Duration::from_secs(5);

/// `struct andruna_child_geometry` (AndrunaChildGeometry in
/// andruna_view.cpp).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GuestChildGeometry {
    pub surface: u64,
    pub x: i32,
    pub y: i32,
    pub scale_x: f32,
    pub scale_y: f32,
    pub sub_z: i32,
    /// [`VISIBLE`], [`CROPPED`].
    pub flags: u32,
    pub alpha: f32,
    pub crop: [i32; 4],
    pub width: u32,
    pub height: u32,
}

const _: () = assert!(size_of::<GuestChildGeometry>() == 64);
const _: () = assert!(std::mem::offset_of!(GuestChildGeometry, sub_z) == 24);
const _: () = assert!(std::mem::offset_of!(GuestChildGeometry, crop) == 36);
const _: () = assert!(std::mem::offset_of!(GuestChildGeometry, width) == 52);

pub const VISIBLE: u32 = 0x1;
pub const CROPPED: u32 = 0x2;
/// `__andruna_child_surface`'s flags.
pub const OPAQUE: u32 = 0x1;

impl GuestChildGeometry {
    /// The window channel's form.
    pub fn to_wire(&self) -> ChildGeometry {
        let finite = |v: f32, d: f32| if v.is_finite() { v } else { d };
        ChildGeometry {
            surface: self.surface,
            x: self.x,
            y: self.y,
            scale_x: finite(self.scale_x, 1.0),
            scale_y: finite(self.scale_y, 1.0),
            sub_z: self.sub_z,
            visible: self.flags & VISIBLE != 0,
            alpha: finite(self.alpha, 1.0).clamp(0.0, 1.0),
            crop: (self.flags & CROPPED != 0).then_some((
                self.crop[0],
                self.crop[1],
                self.crop[2],
                self.crop[3],
            )),
            width: self.width.max(1),
            height: self.height.max(1),
        }
    }
}

fn create(parent: u64, width: u32, height: u32, flags: u32) -> u64 {
    let Some((number, c, parent)) = connection_of(parent) else {
        return 0;
    };
    c.create_child(parent, width, height, flags & OPAQUE != 0, CREATE_WAIT)
        .and_then(|local| surface_id(number, local))
        .unwrap_or(0)
}

fn place(g: &GuestChildGeometry) -> i32 {
    let Some((_, c, surface)) = connection_of(g.surface) else {
        return -Errno::ENODEV.0;
    };
    let g = ChildGeometry {
        surface,
        ..g.to_wire()
    };
    match c.place_child(g) {
        Ok(()) => 0,
        Err(_) => -Errno::EIO.0,
    }
}

fn remove(surface: u64) -> i32 {
    let Some((_, c, surface)) = connection_of(surface) else {
        return -Errno::ENODEV.0;
    };
    match c.remove_child(surface) {
        Ok(()) => 0,
        Err(_) => -Errno::EIO.0,
    }
}

macro_rules! guest_fn {
    ($name:ident($($a:ident: $t:ty),*) -> $r:ty $body:block) => {
        #[cfg(target_arch = "x86_64")]
        unsafe extern "sysv64" fn $name($($a: $t),*) -> $r $body
        #[cfg(not(target_arch = "x86_64"))]
        unsafe extern "C" fn $name($($a: $t),*) -> $r $body
    };
}

guest_fn! {
    child_surface(parent: u64, width: u32, height: u32, flags: u32) -> u64 {
        andruna_linker::host::guard(0, || create(parent, width, height, flags))
    }
}

guest_fn! {
    child_place(g: *const GuestChildGeometry) -> i32 {
        andruna_linker::host::guard(-Errno::EIO.0, || {
            if g.is_null() {
                return -Errno::EINVAL.0;
            }
            // SAFETY: the guest's struct (the function's contract).
            let g = unsafe { g.read_unaligned() };
            place(&g)
        })
    }
}

guest_fn! {
    child_remove(surface: u64) -> i32 {
        andruna_linker::host::guard(-Errno::EIO.0, || remove(surface))
    }
}

/// Adds the child surface functions to the linker's host table (once,
/// before the guest starts).
pub fn register() {
    static R: Once = Once::new();
    R.call_once(|| {
        andruna_linker::host::register(&[
            ("__andruna_child_surface", child_surface as usize as u64),
            ("__andruna_child_place", child_place as usize as u64),
            ("__andruna_child_remove", child_remove as usize as u64),
        ])
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_a_window_channel_there_are_no_child_surfaces() {
        assert_eq!(create(2, 10, 10, OPAQUE), 0);
        assert_eq!(place(&GuestChildGeometry::default()), -Errno::ENODEV.0);
        assert_eq!(remove(3), -Errno::ENODEV.0);
        register();
        register();
    }

    #[test]
    fn geometry_reaches_the_wire() {
        let g = GuestChildGeometry {
            surface: 7,
            x: 10,
            y: -4,
            scale_x: 1.0,
            scale_y: f32::NAN,
            sub_z: -2,
            flags: VISIBLE | CROPPED,
            alpha: 2.0,
            crop: [0, 0, 100, 50],
            width: 0,
            height: 300,
        };
        assert_eq!(
            g.to_wire(),
            ChildGeometry {
                surface: 7,
                x: 10,
                y: -4,
                scale_x: 1.0,
                scale_y: 1.0,
                sub_z: -2,
                visible: true,
                alpha: 1.0,
                crop: Some((0, 0, 100, 50)),
                width: 1,
                height: 300,
            }
        );
        let hidden = GuestChildGeometry { flags: 0, ..g }.to_wire();
        assert!(!hidden.visible);
        assert_eq!(hidden.crop, None);
    }
}
