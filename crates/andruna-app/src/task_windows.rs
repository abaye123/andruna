//! The process's task windows (ADR 0172, ADR 0270).
//!
//! A process may have several windows, one for each task it shows, and
//! several one after the other: a window closes while the process goes on,
//! and it gets another (ADR 0187, stage 6). Each has a number
//! ([`andruna_ipc::window::FIRST_WINDOW`] is the one sysd gives with the
//! start) and a surface channel of its own; the surfaces the window service
//! and the guest know carry the number in their ids
//! ([`andruna_ipc::window::surface_id`]), so what the guest asks for by id
//! reaches the window it belongs to.
//!
//! With sysd's compositor (`--compositor`) there is one window, the first.

use std::collections::BTreeMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use andruna_compositor::producer::Connection;
use andruna_ipc::window::{FIRST_WINDOW, split_surface_id};

/// How long the guest's `andruna_window_create` waits for the compositor
/// to hand over a surface.
const SURFACE_WAIT: Duration = Duration::from_secs(30);

/// One of the process's windows.
#[derive(Clone)]
struct TaskWindow<C> {
    connection: Arc<C>,
    /// The task window when this process owns it.
    hwnd: Option<isize>,
}

/// The windows by number; `None`: the window is on its way, and who needs
/// its connection waits for it.
struct Windows<C>(BTreeMap<u32, Option<TaskWindow<C>>>);

impl<C> Windows<C> {
    const fn new() -> Self {
        Self(BTreeMap::new())
    }

    fn window(&self, number: u32) -> Option<&TaskWindow<C>> {
        self.0.get(&number)?.as_ref()
    }

    fn opening(&self, number: u32) -> bool {
        matches!(self.0.get(&number), Some(None))
    }

    /// False: the window is there already.
    fn install(&mut self, number: u32, w: TaskWindow<C>) -> bool {
        if self.window(number).is_some() {
            return false;
        }
        self.0.insert(number, Some(w));
        true
    }

    fn failed(&mut self, number: u32) {
        if self.opening(number) {
            self.0.remove(&number);
        }
    }

    /// The window of `c` is gone. Another one with its number, on its way
    /// or there, stays.
    fn remove(&mut self, number: u32, c: &Arc<C>) {
        if self
            .window(number)
            .is_some_and(|w| Arc::ptr_eq(&w.connection, c))
        {
            self.0.remove(&number);
        }
    }

    fn number_of(&self, hwnd: isize) -> Option<u32> {
        self.0
            .iter()
            .find(|(_, w)| w.as_ref().is_some_and(|w| w.hwnd == Some(hwnd)))
            .map(|(n, _)| *n)
    }

    /// The process's own windows.
    fn own(&self) -> Vec<(u32, isize, Arc<C>)> {
        self.0
            .iter()
            .filter_map(|(n, w)| {
                let w = w.as_ref()?;
                Some((*n, w.hwnd?, w.connection.clone()))
            })
            .collect()
    }
}

static WINDOWS: Mutex<Windows<Connection>> = Mutex::new(Windows::new());
static CHANGED: Condvar = Condvar::new();

fn windows() -> MutexGuard<'static, Windows<Connection>> {
    WINDOWS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The window channel of the window that has the surface `id`, and the id
/// the channel knows it by.
pub(crate) fn connection_of(id: u64) -> Option<(u32, Arc<Connection>, u64)> {
    let (number, local) = split_surface_id(id);
    let c = windows().window(number)?.connection.clone();
    Some((number, c, local))
}

/// The window channel to sysd's compositor, when that has the window.
pub(crate) fn sysd_compositor() -> Option<Arc<Connection>> {
    windows()
        .window(FIRST_WINDOW)
        .filter(|w| w.hwnd.is_none())
        .map(|w| w.connection.clone())
}

/// The channel of the window `number`; waits for one that is opening.
fn awaited_connection(number: u32, limit: Duration) -> Option<Arc<Connection>> {
    let (w, _) = CHANGED
        .wait_timeout_while(windows(), limit, |w| w.opening(number))
        .unwrap_or_else(|e| e.into_inner());
    w.window(number).map(|w| w.connection.clone())
}

/// Opens the window channel given with `--compositor` (inherited handles)
/// and makes the compositor's surfaces the guest's windows.
pub fn connect_compositor(handles: &str) -> Result<(), String> {
    use andruna_compositor::channel::ChannelHandles;
    let h = ChannelHandles::parse(handles)
        .ok_or_else(|| format!("--compositor: bad handles '{handles}'"))?;
    // SAFETY: sysd (or the test host) started this process with these
    // handles inherited; nothing else in the process owns them.
    let c = unsafe { Connection::open(h) }.map_err(|e| format!("--compositor: {e}"))?;
    install(FIRST_WINDOW, Arc::new(c), None).map_err(|_| "--compositor given twice".to_string())
}

/// Makes `connection` the channel of the window `number`: the guest's
/// windows are its surfaces. Either the channel to sysd's compositor
/// (`--compositor`) or the one to the compositor this process runs for its
/// own window `hwnd` ([`crate::window_host`]). An error when the process
/// has that window.
fn install(number: u32, connection: Arc<Connection>, hwnd: Option<isize>) -> Result<(), ()> {
    if !windows().install(number, TaskWindow { connection, hwnd }) {
        return Err(());
    }
    CHANGED.notify_all();
    static PROVIDERS: std::sync::Once = std::sync::Once::new();
    PROVIDERS.call_once(|| {
        andruna_gles::harness::set_window_provider(Some(Box::new(|_, _, _| {
            let c =
                awaited_connection(FIRST_WINDOW, SURFACE_WAIT).ok_or("no compositor connection")?;
            let s = c
                .next_surface(SURFACE_WAIT)
                .ok_or("the compositor handed over no surface")?;
            Ok(s as Arc<dyn andruna_gles::window::WindowTarget>)
        })));
        // The window service's surfaces, by id (ADR 0085).
        andruna_gles::harness::set_surface_provider(Some(Box::new(|id, wait| {
            let (number, local) = split_surface_id(id);
            let c = awaited_connection(number, wait).ok_or("no compositor connection")?;
            let s = c
                .surface(local, wait)
                .ok_or_else(|| format!("the compositor attached no surface {id}"))?;
            Ok(s as Arc<dyn andruna_gles::window::WindowTarget>)
        })));
    });
    Ok(())
}

/// sysd gives the process the window `number`: a connection it had under
/// that number is not used any more, and what asks for a surface of it
/// waits for the new one.
pub(crate) fn opening(number: u32) {
    windows().0.insert(number, None);
}

/// The window that was announced ([`opening`]) does not come.
pub(crate) fn failed(number: u32) {
    windows().failed(number);
    CHANGED.notify_all();
}

/// Makes the window channel of the window `number` this process runs itself
/// ([`crate::window_host::WindowHost::open`]) the guest's: the window's
/// surfaces are that compositor's, and `hwnd`, the window, is the parent of
/// the WebViews in it ([`crate::configure_webview`]).
/// [`detach_guest_window`] follows when the window closed.
pub fn attach_guest_window(
    number: u32,
    c: Connection,
    hwnd: isize,
) -> Result<Arc<Connection>, String> {
    let c = Arc::new(c);
    install(number, c.clone(), Some(hwnd))
        .map_err(|()| format!("the process has a window {number} already"))?;
    if andruna_webview::is_configured() {
        open_to_webviews(number, hwnd, &c);
    }
    Ok(c)
}

/// The window of `c` ([`attach_guest_window`]) is gone.
pub fn detach_guest_window(number: u32, c: &Arc<Connection>) {
    windows().remove(number, c);
    CHANGED.notify_all();
}

/// The app's area in the window `number` and the surfaces above its main
/// one, which clip the views in it, go to the WebViews.
fn follow_layout(number: u32, c: &Connection) {
    c.set_occluder_handler(Box::new(move |o| {
        andruna_webview::set_window_layout(number, o.area, o.scale, o.rects)
    }));
}

/// The app's WebViews may go into the window.
fn open_to_webviews(number: u32, hwnd: isize, c: &Connection) {
    follow_layout(number, c);
    andruna_webview::window_opened(number, hwnd);
}

/// Where WebViews go while the process has no window of its own: adopted
/// into sysd's task window through the window channel to its compositor,
/// else nowhere, hidden until there is a window ([`webviews_ready`]).
pub(crate) fn webview_parent() -> andruna_webview::Parent {
    let Some(c) = sysd_compositor() else {
        return andruna_webview::Parent::Hidden;
    };
    follow_layout(FIRST_WINDOW, &c);
    andruna_webview::Parent::Adopted(Arc::new(move |hwnd: isize| {
        c.adopt_child(hwnd, Duration::from_secs(5))
    }))
}

/// The WebViews are configured: they learn of the windows there are.
pub(crate) fn webviews_ready() {
    let own = windows().own();
    for (number, hwnd, c) in own {
        open_to_webviews(number, hwnd, &c);
    }
}

/// Takes the WebViews out of the process's own window `hwnd`, which is
/// about to be destroyed (and its child windows with it): they wait hidden
/// until a window shows them, as a view that an app keeps without an
/// activity.
pub(crate) fn withdraw_webviews(hwnd: isize) {
    if !andruna_webview::is_configured() {
        return;
    }
    let number = windows().number_of(hwnd);
    if let Some(n) = number {
        andruna_webview::window_closed(n);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(name: &'static str, hwnd: isize) -> TaskWindow<&'static str> {
        TaskWindow {
            connection: Arc::new(name),
            hwnd: Some(hwnd),
        }
    }

    #[test]
    fn windows_are_found_by_number_and_handle() {
        let mut w = Windows::new();
        assert!(w.window(1).is_none() && w.own().is_empty());
        assert!(w.install(1, window("first", 0x10)));
        assert!(!w.install(1, window("again", 0x11)), "it is there");
        assert!(w.install(4, window("fourth", 0x40)));
        assert_eq!(*w.window(4).unwrap().connection, "fourth");
        assert_eq!(w.number_of(0x40), Some(4));
        assert_eq!(w.number_of(0x41), None);
        assert_eq!(w.own().len(), 2);

        // One closes, the other stays.
        let c = w.window(1).unwrap().connection.clone();
        w.remove(1, &c);
        assert!(w.window(1).is_none());
        assert_eq!(*w.window(4).unwrap().connection, "fourth");
    }

    #[test]
    fn a_window_on_its_way_replaces_the_one_before() {
        let mut w = Windows::new();
        assert!(w.install(1, window("before", 0x10)));
        let before = w.window(1).unwrap().connection.clone();
        w.0.insert(1, None);
        assert!(w.opening(1) && !w.opening(2));
        // The end of the one before is late: the new one is still awaited.
        w.remove(1, &before);
        assert!(w.opening(1));
        assert!(w.install(1, window("after", 0x12)));
        w.remove(1, &before);
        assert_eq!(*w.window(1).unwrap().connection, "after");
        // Only a window that is on its way fails.
        w.failed(1);
        assert!(w.window(1).is_some());
        w.0.insert(2, None);
        w.failed(2);
        assert!(!w.opening(2));
    }
}
