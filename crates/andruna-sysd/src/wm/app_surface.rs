//! The surfaces of an app's further windows (dialogs, popups, menus; ADR
//! 0108) when the app process owns its task window (ADR 0172).
//!
//! The window service asks sysd for each further window's surface
//! (`@andruna surface`, `surface-layout`, `surface-dim`, `surface-remove`,
//! [`crate::framework::Request`]). For sysd's own task window, sysd's
//! compositor adds the surface and hands it to the app. For a window the
//! app owns, sysd passes the request on the window channel
//! ([`ToApp::AddSurface`], [`ToApp::LayoutSurface`],
//! [`ToApp::DimSurface`], [`ToApp::RemoveSurface`]); the app's compositor
//! adds the surface in the app's process and answers its id
//! ([`FromApp::SurfaceAdded`]), which sysd gives the window service, as it
//! does with its own compositor's ids. Dimming, the occluders and the
//! app's area that keep WebView windows below a dialog are the same
//! compositor code in the app's process.
//!
//! The requests come from the system server, for the window of the
//! package it names: sysd finds that package's task window, so a request
//! reaches only the channel of the app the window service means. sysd
//! checks each request before sending it ([`ToApp::check_surface`]: `z`
//! above the main surface, a frame in range with a size, a dim of at most
//! 1000 per mille). The app is not trusted: its answer is validated and
//! passed through the window's [`andruna_ipc::window::Session`] (an
//! answer to a request sysd made, an id the window does not have yet, not
//! the main surface), a window has at most [`MAX_SURFACES`] further
//! surfaces, and layout, dim and removal are sent only for surfaces the
//! app added on that window.

use std::io;

use andruna_compositor::compositor::{SurfaceId, WindowId};
use andruna_compositor::geom::Rect;
use andruna_ipc::window::{self as proto, FromApp, MAX_SURFACES, ToApp};

use super::WindowManager;
use crate::{info, warn};

fn wire(r: Rect) -> proto::Rect {
    proto::Rect::new(r.left, r.top, r.right, r.bottom)
}

fn refused(e: proto::Invalid) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, e.to_string())
}

impl WindowManager {
    /// A further window's surface in the app's own window: added by the
    /// app's compositor, its id recorded as the window's child.
    pub(super) fn app_add_surface(
        &self,
        window: WindowId,
        z: i32,
        rect: Rect,
        translucent: bool,
    ) -> io::Result<SurfaceId> {
        let count = self
            .state()
            .tasks
            .get(&window)
            .map_or(0, |t| t.children.len());
        if count >= MAX_SURFACES {
            return Err(io::Error::other(
                "the window has as many further surfaces as it may",
            ));
        }
        let rect = wire(rect);
        ToApp::AddSurface {
            id: 0,
            z,
            rect,
            translucent,
        }
        .check_surface()
        .map_err(refused)?;
        let answer = self.ask_app(window, |id| ToApp::AddSurface {
            id,
            z,
            rect,
            translucent,
        })?;
        let sid = match answer {
            FromApp::SurfaceAdded {
                surface: Some(s), ..
            } => SurfaceId(s),
            _ => return Err(io::Error::other("the app added no surface")),
        };
        let recorded = match self.state().tasks.get_mut(&window) {
            Some(t) if !t.children.contains(&sid) => {
                t.children.push(sid);
                true
            }
            _ => false,
        };
        if !recorded {
            self.send(window, ToApp::RemoveSurface { surface: sid.0 });
            return Err(io::Error::other("the task window closed"));
        }
        info!(
            "app_surface_added",
            window = window.0,
            surface = sid.0,
            z = z
        );
        Ok(sid)
    }

    /// A new frame for a further window's surface the app added.
    pub(super) fn app_layout_surface(
        &self,
        window: WindowId,
        sid: SurfaceId,
        rect: Rect,
    ) -> io::Result<()> {
        self.send_surface(
            window,
            ToApp::LayoutSurface {
                surface: sid.0,
                rect: wire(rect),
            },
        )
    }

    /// The dim behind a further window's surface the app added.
    pub(super) fn app_dim_surface(
        &self,
        window: WindowId,
        sid: SurfaceId,
        amount: f32,
    ) -> io::Result<()> {
        let per_mille = (amount.clamp(0.0, 1.0) * 1000.0).round() as u16;
        self.send_surface(
            window,
            ToApp::DimSurface {
                surface: sid.0,
                per_mille,
            },
        )
    }

    /// Removes a further window's surface the app added (the caller took
    /// it out of the window's children). A window whose channel is closed
    /// (the app exited or was stopped) has no surfaces left to remove: its
    /// compositor went with the app's process, so the removal is done.
    pub(super) fn app_remove_surface(&self, window: WindowId, sid: SurfaceId) -> io::Result<()> {
        let m = ToApp::RemoveSurface { surface: sid.0 };
        m.check_surface().map_err(refused)?;
        if !self.send(window, m) {
            info!("app_surface_gone", window = window.0, surface = sid.0);
        }
        Ok(())
    }

    fn send_surface(&self, window: WindowId, m: ToApp) -> io::Result<()> {
        m.check_surface().map_err(refused)?;
        if self.send(window, m) {
            Ok(())
        } else {
            warn!("app_surface_not_sent", window = window.0);
            Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "the app's window channel is not connected",
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_go_on_the_wire_as_they_are() {
        let r = wire(Rect::new(-20, 40, 600, 1200));
        assert_eq!(r, proto::Rect::new(-20, 40, 600, 1200));
    }
}
