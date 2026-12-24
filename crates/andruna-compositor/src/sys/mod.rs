//! Windows API wrappers. All `unsafe` code of the crate is in this module
//! tree, in small modules with a `SAFETY` comment on every block.

pub mod capture;
pub mod dmanip;
pub mod gfx;
pub mod ime;
pub mod inject;
pub mod input_guard;
pub mod pointer;
pub mod shell;
pub mod shm;
pub mod swapchain;
pub mod time;
pub mod toast;
pub mod touch_keyboard;
pub mod uia;
pub mod uia_app;
pub mod vsync;
pub mod win;
