//! The surfaces of the app's further windows (dialogs, popups, menus; ADR
//! 0108) in the task window the app process owns (ADR 0172).
//!
//! The window service asks sysd for a surface for each further window of
//! the app (`@andruna surface`, `surface-layout`, `surface-dim`,
//! `surface-remove`). With sysd's task window sysd's compositor adds it and
//! hands it to the app on the window's channel. With the app's own window
//! sysd passes the requests on as [`w::ToApp::AddSurface`],
//! [`w::ToApp::LayoutSurface`], [`w::ToApp::DimSurface`] and
//! [`w::ToApp::RemoveSurface`], and the compositor of this process does what
//! sysd's would: it adds the surface above the main one and offers it on the
//! window's channel in this process, where the further window's drawing
//! takes it by the id the window service names. The rest is the same
//! compositor code on both paths: the dim layer below the topmost surface
//! that dims, and the occluders and the app's area that keep the app's
//! WebView windows below a dialog and inside the app's area.
//!
//! sysd is trusted, but each request is checked again here
//! ([`w::ToApp::check_surface`]), only surfaces added on this channel can
//! be changed or removed, and a window has at most [`w::MAX_SURFACES`].

use std::io;

use andruna_compositor::compositor::SurfaceId;
use andruna_compositor::geom::Rect;
use andruna_ipc::window as w;

use crate::window_host::WindowHost;

fn invalid(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, what.to_string())
}

fn frame(r: w::Rect) -> Rect {
    Rect::new(r.left, r.top, r.right, r.bottom)
}

impl WindowHost {
    /// Applies one of sysd's surface messages ([`WindowHost::apply`] passes
    /// them here); the answer for [`w::ToApp::AddSurface`]. A surface that
    /// cannot be added is answered with none.
    pub(crate) fn apply_surface(&self, m: w::ToApp) -> io::Result<Option<w::FromApp>> {
        use w::{FromApp, ToApp};
        if let Err(e) = m.check_surface() {
            if let ToApp::AddSurface { id, .. } = m {
                eprintln!("andruna-app: surface request refused: {e}");
                return Ok(Some(FromApp::SurfaceAdded { id, surface: None }));
            }
            return Err(invalid(&format!("surface request refused: {e}")));
        }
        match m {
            ToApp::AddSurface {
                id,
                z,
                rect,
                translucent,
            } => {
                let surface = self
                    .add_surface(z, frame(rect), translucent)
                    .inspect_err(|e| eprintln!("andruna-app: no surface: {e}"))
                    .ok()
                    .map(|s| s.0);
                Ok(Some(FromApp::SurfaceAdded { id, surface }))
            }
            ToApp::LayoutSurface { surface, rect } => {
                let s = self.own_surface(surface)?;
                let r = frame(rect);
                let c = self.compositor();
                c.move_surface(self.window(), s, r.left, r.top)?;
                c.resize_surface(self.window(), s, r.width() as u32, r.height() as u32)?;
                Ok(None)
            }
            ToApp::DimSurface { surface, per_mille } => {
                let s = self.own_surface(surface)?;
                self.compositor().set_surface_dim(
                    self.window(),
                    s,
                    f32::from(per_mille) / 1000.0,
                )?;
                Ok(None)
            }
            ToApp::RemoveSurface { surface } => {
                let s = self.own_surface(surface)?;
                self.surfaces().retain(|x| *x != s);
                self.compositor().remove_surface(self.window(), s)?;
                Ok(None)
            }
            other => Err(invalid(&format!("not a surface message: {other:?}"))),
        }
    }

    /// Adds a further window's surface above the main surface and offers
    /// it on the window's channel in this process.
    pub fn add_surface(&self, z: i32, rect: Rect, translucent: bool) -> io::Result<SurfaceId> {
        if self.surfaces().len() >= w::MAX_SURFACES {
            return Err(io::Error::other(
                "the window has as many surfaces as it may",
            ));
        }
        let c = self.compositor();
        let s = c.add_own_surface(self.window(), z, rect, translucent)?;
        if s == self.main_surface() || s.0 == 0 {
            let _ = c.remove_surface(self.window(), s);
            return Err(io::Error::other(format!("surface id {} is reserved", s.0)));
        }
        self.surfaces().push(s);
        Ok(s)
    }

    /// `surface` when this channel added it.
    fn own_surface(&self, surface: u64) -> io::Result<SurfaceId> {
        let s = SurfaceId(surface);
        if !self.surfaces().contains(&s) {
            return Err(invalid(&format!(
                "surface {surface} is not a further window's"
            )));
        }
        Ok(s)
    }
}

#[cfg(test)]
mod tests {
    use super::frame;
    use andruna_ipc::window as w;

    #[test]
    fn frames_keep_their_edges() {
        let r = frame(w::Rect::new(-20, 40, 600, 1200));
        assert_eq!((r.left, r.top, r.right, r.bottom), (-20, 40, 600, 1200));
        assert_eq!((r.width(), r.height()), (620, 1160));
    }
}
