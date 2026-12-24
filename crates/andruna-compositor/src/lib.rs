//! `andruna-compositor`: what SurfaceFlinger and WindowManager do on a
//! device, on Windows.
//!
//! - [`compositor::Compositor`]: one thread owning the task windows
//!   (one Windows window per Android task) and their DirectComposition
//!   trees; commands in, [`compositor::Event`]s out.
//! - [`chrome`]: the window chrome's buttons, the bottom bar and the
//!   location indicator (pure functions; ADR 0145).
//! - [`config`]: the configuration an Android window gets from its
//!   Windows window (pure functions).
//! - [`input`]: pointer and key translation to Android events (pure state
//!   machines), key character maps from Windows layouts.
//! - [`surface`]: the producer side of a surface, the interface the GLES
//!   track builds `ANativeWindow` on.
//! - [`vsync`]: vsync events from the compositor clock;
//!   [`display_event`]: the same as Android's display event records on a
//!   channel per `DisplayEventReceiver` (ADR 0087).
//! - [`wire`] and [`channel`]: the input message format and transport to
//!   app processes until Binder's `InputChannel`.
//! - [`producer`]: the app process's end of a window channel (surfaces
//!   handed over by the compositor, configuration, input); with the
//!   `gles` feature its surfaces are EGL window targets.
//!
//! - [`drive`]: input straight into a window's input path, for tests and
//!   development tools (ADR 0164).
//!
//! - [`a11y`]: the app's views as UI Automation asks for them (ADR 0269).
//!
//! All `unsafe` code is in [`sys`].

pub mod a11y;
pub mod android;
pub mod app_drag;
pub mod channel;
pub mod child_input;
pub mod chrome;
pub mod clock;
pub mod compositor;
pub mod config;
pub mod display_event;
pub mod drive;
mod editor_wait;
pub mod geom;
pub mod input;
pub mod input_channel;
pub mod inputmsg;
pub mod producer;
pub mod surface;
pub mod sys;
pub mod toast;
pub mod touch_keyboard;
pub mod vsync;
pub mod wire;
