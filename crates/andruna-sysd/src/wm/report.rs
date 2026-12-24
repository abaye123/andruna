//! "Report a problem" on a task window (ADR 0261): its title bar button and
//! its window menu.
//!
//! The report handler ([`WindowManager::set_report_handler`]) opens the
//! manager's report page for the window's app, with a picture of that
//! window alone ([`WindowManager::report_capture`]).
//!
//! The chrome of an app-owned window (ADR 0172) runs in the app's process,
//! so its request may be the app's own doing. It carries no data: the
//! package is the one sysd opened the window for and the picture is one
//! sysd takes. It counts only while the app's window is in front and the
//! user used the keyboard or the mouse a moment ago ([`may_report`]), and
//! all it does is open a page; sending is the user's.
//!
//! An app that does not allow pictures of its windows (`FLAG_SECURE`) gets
//! none taken. The system server says which packages have such a window
//! (`@andruna secure`); one it said nothing about counts as such.

use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant, SystemTime};

use andruna_compositor::sys::gfx::Image;
use andruna_compositor::sys::{capture, win};

use super::{WindowId, WindowManager};
use crate::processes::Run;
use crate::{info, warn};

/// Called with the package and its window, on a thread of its own.
pub type ReportHandler = Box<dyn Fn(&str, WindowId) + Send + Sync>;

/// The folder of the pictures, in the diagnostics folder.
pub const REPORT_CAPTURES: &str = "report-capture";

/// The page opens at most this often (a double click opens it once).
const INTERVAL: Duration = Duration::from_secs(2);

/// How recent the user's input is behind a request of an app-owned window.
const INPUT_WITHIN: Duration = Duration::from_secs(3);

/// How long an app may take to draw its window for the picture.
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(2);

/// Pictures the manager never took are deleted after this time.
const STALE: Duration = Duration::from_secs(5 * 60);

/// What the running system server said about `FLAG_SECURE`.
#[derive(Default)]
struct Secure {
    /// Counts the system servers: a late line of an ended one is void.
    server: u64,
    /// By process: whether one of its windows is secure.
    processes: HashMap<Run, bool>,
}

/// What the window manager keeps for this.
#[derive(Default)]
pub(super) struct Reports {
    handler: Mutex<Option<Arc<ReportHandler>>>,
    last: Mutex<Option<Instant>>,
    secure: Mutex<Secure>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether a request is taken. `from_app`: it came from the process of an
/// app-owned window; whether that window is in front, and how long ago the
/// user's last input was.
fn may_report(from_app: Option<(bool, Duration)>, last: Option<Instant>, now: Instant) -> bool {
    from_app.is_none_or(|(front, input)| front && input <= INPUT_WITHIN)
        && last.is_none_or(|at| now.saturating_duration_since(at) >= INTERVAL)
}

impl WindowManager {
    /// What happens when the user chooses "Report a problem" on a task
    /// window (sysd opens the manager's report page).
    pub fn set_report_handler(&self, h: ReportHandler) {
        *lock(&self.reports.handler) = Some(Arc::new(h));
    }

    /// The word of system server `server` on the windows of the process
    /// `run` and `FLAG_SECURE`. Called in the order of its lines.
    pub fn set_secure(&self, server: u64, run: &Run, secure: bool) {
        let mut s = lock(&self.reports.secure);
        if s.server == server {
            s.processes.insert(run.clone(), secure);
        }
    }

    /// A new system server starts: what the last one said is void. The
    /// number is the new one's, for [`WindowManager::set_secure`].
    pub fn forget_secure(&self) -> u64 {
        let mut s = lock(&self.reports.secure);
        s.server += 1;
        s.processes.clear();
        s.server
    }

    /// The process `run` ended: what it said of its windows is not the next
    /// one's.
    pub fn forget_secure_of(&self, run: &Run) {
        lock(&self.reports.secure).processes.remove(run);
    }

    /// Known of the package, and none of its processes has a secure window:
    /// the picture is of the screen, where those windows can be together.
    fn may_capture(&self, package: &str) -> bool {
        let s = lock(&self.reports.secure);
        let mut mine = s
            .processes
            .iter()
            .filter(|(r, _)| r.package() == package)
            .map(|(_, secure)| *secure)
            .peekable();
        mine.peek().is_some() && !mine.any(|secure| secure)
    }

    /// The window as it is on the screen. Not
    /// [`WindowManager::screenshot`], which asks the app for the picture of
    /// a minimized window: here the app supplies none.
    fn picture_of(&self, window: WindowId) -> io::Result<Image> {
        if !self.brokered(window) {
            return self.screenshot(window);
        }
        let h = self
            .native_window(window)
            .map(win::Hwnd)
            .ok_or(io::ErrorKind::NotConnected)?;
        if win::is_minimized(h) {
            return Err(io::Error::other("the window is minimized"));
        }
        capture::client(h)
    }

    /// "Report a problem" on `window`; `from_app`: its app's process says so.
    pub(super) fn report_problem(&self, window: WindowId, from_app: bool) {
        let Some(package) = self.state().tasks.get(&window).map(|t| t.package.clone()) else {
            return;
        };
        let origin = from_app.then(|| {
            let front = self.native_window(window);
            (
                front.is_some() && crate::sys::foreground_window().map(|(h, _)| h) == front,
                crate::sys::since_user_input(),
            )
        });
        {
            let mut last = lock(&self.reports.last);
            let now = Instant::now();
            if !may_report(origin, *last, now) {
                return;
            }
            *last = Some(now);
        }
        info!("report_requested", package = package);
        if let Some(h) = lock(&self.reports.handler).clone() {
            let _ = std::thread::Builder::new()
                .name("report-problem".into())
                .spawn(move || h(&package, window));
        }
    }

    /// Takes a picture of `window` for a report on `package` into `dir`;
    /// the value of the manager's `--capture`: the picture's id, or
    /// `protected` (the app does not allow it) or `none` (it failed).
    pub fn report_capture(self: &Arc<Self>, package: &str, window: WindowId, dir: &Path) -> String {
        remove_captures(dir, SystemTime::now(), STALE);
        if !self.may_capture(package) {
            return "protected".into();
        }
        // Drawn by the app's process, which may hang: a thread that is then
        // left alone, and whose late picture goes nowhere.
        let (tx, rx) = mpsc::channel();
        let me = self.clone();
        let _ = std::thread::Builder::new()
            .name("report-capture".into())
            .spawn(move || {
                let _ = tx.send(me.picture_of(window));
            });
        let image = rx
            .recv_timeout(CAPTURE_TIMEOUT)
            .unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()));
        // The app may have protected its window meanwhile.
        if !self.may_capture(package) {
            return "protected".into();
        }
        image.and_then(|i| write(dir, &i)).unwrap_or_else(|e| {
            warn!("report_capture_failed", package = package, error = e);
            "none".into()
        })
    }
}

/// Writes `image` as a PNG with a random name; the name without ending.
fn write(dir: &Path, image: &Image) -> io::Result<String> {
    let mut rgb = Vec::with_capacity(image.bgra.len() / 4 * 3);
    for p in image.bgra.chunks_exact(4) {
        rgb.extend_from_slice(&[p[2], p[1], p[0]]);
    }
    let mut data = Vec::new();
    let mut e = png::Encoder::new(&mut data, image.width, image.height);
    e.set_color(png::ColorType::Rgb);
    e.set_depth(png::BitDepth::Eight);
    e.set_compression(png::Compression::Fast);
    let mut w = e.write_header().map_err(io::Error::other)?;
    w.write_image_data(&rgb).map_err(io::Error::other)?;
    w.finish().map_err(io::Error::other)?;

    let id: String = crate::appcontainer::random_bytes(16)?
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    std::fs::create_dir_all(dir)?;
    std::fs::write(dir.join(format!("{id}.png")), data)?;
    Ok(id)
}

/// Deletes the picture `id` when no manager came for it: at once when none
/// started, else after [`STALE`] (the manager deletes it when it reads it).
pub fn drop_report_capture(dir: &Path, id: &str, started: bool) {
    let file = dir.join(format!("{id}.png"));
    if !file.exists() {
        return;
    }
    if started {
        std::thread::sleep(STALE);
    }
    let _ = std::fs::remove_file(file);
}

/// Deletes what an ended sysd left in `dir`.
pub fn clear_report_captures(dir: &Path) {
    remove_captures(dir, SystemTime::now(), Duration::ZERO);
}

/// Deletes the pictures in `dir` older than `age`, by their name's form.
fn remove_captures(dir: &Path, now: SystemTime, age: Duration) {
    for f in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = f.file_name();
        let ours = name
            .to_str()
            .and_then(|n| n.strip_suffix(".png"))
            .is_some_and(|n| {
                n.len() == 32
                    && n.bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            });
        let old = f
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|t| now.duration_since(t).is_ok_and(|d| d >= age));
        if ours && old {
            let _ = std::fs::remove_file(f.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_app_window_reports_only_with_the_user_there() {
        let now = Instant::now();
        let s = Duration::from_secs;
        assert!(may_report(None, None, now));
        assert!(may_report(Some((true, s(0))), None, now));
        // Behind another window, or nobody at the PC.
        assert!(!may_report(Some((false, s(0))), None, now));
        assert!(!may_report(Some((true, s(4))), None, now));
        // A double click opens one page.
        assert!(!may_report(None, Some(now), now + s(1)));
        assert!(may_report(Some((true, s(1))), Some(now), now + s(2)));
    }

    #[test]
    fn no_picture_unless_the_system_server_said_the_app_allows_it() {
        let wm = WindowManager::new();
        let dir = std::env::temp_dir().join(format!("andruna-report-{}", std::process::id()));
        let w = WindowId(1);
        let (main, other) = (Run::new("a.b", "a.b", 1), Run::new("a.b", "a.b:o", 2));
        assert_eq!(wm.report_capture("a.b", w, &dir), "protected");
        let server = wm.forget_secure();
        wm.set_secure(server, &main, true);
        assert_eq!(wm.report_capture("a.b", w, &dir), "protected");
        // Allowed, but there is no such window: no picture, and it says so.
        wm.set_secure(server, &main, false);
        assert_eq!(wm.report_capture("a.b", w, &dir), "none");
        assert_eq!(wm.report_capture("c.d", w, &dir), "protected");
        // A secure window of another process of the app counts too.
        wm.set_secure(server, &other, true);
        assert_eq!(wm.report_capture("a.b", w, &dir), "protected");
        wm.forget_secure_of(&other);
        assert_eq!(wm.report_capture("a.b", w, &dir), "none");
        // The app's next process has not said anything yet.
        wm.forget_secure_of(&main);
        assert_eq!(wm.report_capture("a.b", w, &dir), "protected");
        // The next system server; a late line of the last one changes nothing.
        wm.forget_secure();
        wm.set_secure(server, &main, false);
        assert_eq!(wm.report_capture("a.b", w, &dir), "protected");
        assert!(!dir.exists());
    }

    #[test]
    fn pictures_are_pngs_and_do_not_stay() {
        let dir = std::env::temp_dir().join(format!("andruna-capture-{}", std::process::id()));
        let image = Image {
            width: 2,
            height: 1,
            bgra: vec![1, 2, 3, 0, 4, 5, 6, 255],
        };
        let id = write(&dir, &image).unwrap();
        assert_eq!(id.len(), 32);
        let file = dir.join(format!("{id}.png"));
        let mut r = png::Decoder::new(std::fs::File::open(&file).unwrap())
            .read_info()
            .unwrap();
        let mut buf = vec![0; r.output_buffer_size()];
        r.next_frame(&mut buf).unwrap();
        assert_eq!(buf, [3, 2, 1, 6, 5, 4]);

        let other = dir.join("notes.png");
        std::fs::write(&other, b"x").unwrap();
        remove_captures(&dir, SystemTime::now(), STALE);
        assert!(file.exists());
        let later = SystemTime::now() + STALE + Duration::from_secs(1);
        remove_captures(&dir, later, STALE);
        assert!(!file.exists());
        // The manager did not start.
        let id = write(&dir, &image).unwrap();
        drop_report_capture(&dir, &id, false);
        assert!(!dir.join(format!("{id}.png")).exists());
        drop_report_capture(&dir, "none", true);
        assert!(other.exists());
        std::fs::remove_file(&other).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }
}
