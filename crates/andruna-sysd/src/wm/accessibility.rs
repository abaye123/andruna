//! The accessibility tree of app-owned windows between the app's process,
//! which answers Windows' UI Automation, and the system server's
//! `accessibility` service (ADR 0269). sysd passes the app's requests on
//! with the package and process they came from, and the service's answers
//! to the windows of that process only; it keeps none of either. It also
//! tells the service whether a screen reader runs in Windows.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::info;
use andruna_ipc::broker::{Notice, Secret};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::WindowsAndMessaging::{
    SPI_GETSCREENREADER, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
};
use windows::core::{BOOL, w};

/// Gets the notices for the system server.
pub type Sink = Arc<dyn Fn(Notice) + Send + Sync>;

#[derive(Default)]
pub struct Accessibility {
    sink: Mutex<Option<Sink>>,
    /// What the sink was told last.
    screen_reader: AtomicBool,
}

impl Accessibility {
    /// Where the notices go; the first one says whether a screen reader
    /// runs, when one does. `None`: the system server is gone.
    pub fn set_sink(&self, sink: Option<Sink>) {
        *self.sink.lock().unwrap_or_else(|e| e.into_inner()) = sink;
        self.screen_reader.store(false, Ordering::SeqCst);
        self.poll();
    }

    /// Looks whether a screen reader started or ended. Cheap: called with
    /// the look at the settings while windows are open.
    pub fn poll(&self) {
        self.told(screen_reader_runs());
    }

    fn told(&self, on: bool) {
        let Some(sink) = self.sink() else { return };
        if self.screen_reader.swap(on, Ordering::SeqCst) != on {
            info!("screen_reader", on = on);
            sink(Notice::ScreenReader { on });
        }
    }

    fn sink(&self) -> Option<Sink> {
        self.sink.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// A checked request ([`andruna_ipc::window::FromApp::validate`]) of
    /// the process `pid` of `package`.
    pub fn request(&self, package: String, pid: u32, request: Secret) {
        if let Some(sink) = self.sink() {
            sink(Notice::Accessibility {
                package,
                pid,
                request,
            });
        }
    }
}

/// Whether a screen reader runs: the flag screen readers set in Windows
/// (`SPI_SETSCREENREADER`), or Narrator, which does not set it and keeps
/// its state in the registry.
fn screen_reader_runs() -> bool {
    let mut on = BOOL(0);
    // SAFETY: the call writes one BOOL to `on`, which lives through it.
    let set = unsafe {
        SystemParametersInfoW(
            SPI_GETSCREENREADER,
            0,
            Some((&raw mut on).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    if set.is_ok() && on.as_bool() {
        return true;
    }
    let mut running = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: `running` is a DWORD of `size` bytes; both live through the
    // call, which writes no more than `size`.
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Narrator\\NoRoam"),
            w!("RunningState"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut running).cast()),
            Some(&mut size),
        )
    };
    r == ERROR_SUCCESS && running == 1
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The system server hears of a screen reader once per change, and a
    /// new one hears of a running one.
    #[test]
    fn a_screen_reader_is_told_once_per_change() {
        let a = Accessibility::default();
        let told: Arc<Mutex<Vec<bool>>> = Arc::default();
        let sink = |told: &Arc<Mutex<Vec<bool>>>| -> Sink {
            let told = told.clone();
            Arc::new(move |n| {
                if let Notice::ScreenReader { on } = n {
                    told.lock().unwrap().push(on);
                }
            })
        };
        a.told(true);
        assert!(told.lock().unwrap().is_empty());
        *a.sink.lock().unwrap() = Some(sink(&told));
        for on in [false, true, true, false, false] {
            a.told(on);
        }
        assert_eq!(*told.lock().unwrap(), [true, false]);
    }

    #[test]
    fn a_request_goes_with_its_process() {
        let a = Accessibility::default();
        let got: Arc<Mutex<Vec<Notice>>> = Arc::default();
        a.request("org.example.a".into(), 7, Secret::new(vec![2, 1, 0, 0, 0]));
        let g = got.clone();
        *a.sink.lock().unwrap() = Some(Arc::new(move |n| g.lock().unwrap().push(n)));
        a.request("org.example.a".into(), 7, Secret::new(vec![2, 1, 0, 0, 0]));
        assert_eq!(
            *got.lock().unwrap(),
            [Notice::Accessibility {
                package: "org.example.a".into(),
                pid: 7,
                request: Secret::new(vec![2, 1, 0, 0, 0]),
            }]
        );
    }
}
