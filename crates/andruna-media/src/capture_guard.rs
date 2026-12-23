//! Tells which processes open a stream on a sound input (ADR 0254).
//!
//! Apps record through sysd (ADR 0134), but Windows does not stop the native
//! code of an app that calls the audio service itself (ADR 0114). Every
//! stream belongs to an audio session, and the session manager of an input
//! tells of each new one with its process, before the stream starts.
//!
//! Not seen: loopback capture, whose session is one of the output, like
//! that of a process that plays.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::wasapi::{self, Event, SessionWatch};
use crate::{devices, log};

/// Process ids that opened a capture stream and were not reported yet, and
/// the wake of the thread that reports them.
pub(crate) struct Found {
    pids: Mutex<Vec<u32>>,
    wake: Arc<Event>,
}

impl Found {
    pub(crate) fn add(&self, pid: u32) {
        self.pids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(pid);
        self.wake.set();
    }

    fn take(&self) -> Vec<u32> {
        std::mem::take(&mut *self.pids.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

/// Reports while it is alive.
pub struct Guard {
    stop: Arc<AtomicBool>,
    wake: Arc<Event>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.wake.set();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Calls `found` with the id of each process that has or opens a capture
/// stream, this one's included, on a thread of its own. A process may be
/// reported more than once.
pub fn watch(found: impl Fn(u32) + Send + 'static) -> io::Result<Guard> {
    let wake = Arc::new(Event::new().map_err(io::Error::other)?);
    // The worker's endpoint notifications wake this thread too.
    devices::subscribe(&wake);
    let stop = Arc::new(AtomicBool::new(false));
    let (w, s) = (wake.clone(), stop.clone());
    let thread = std::thread::Builder::new()
        .name("andruna-capture-guard".into())
        .spawn(move || {
            let _com = wasapi::ComThread::init();
            let pids = Arc::new(Found {
                pids: Mutex::default(),
                wake: w.clone(),
            });
            let mut watches: Vec<SessionWatch> = Vec::new();
            let mut seen = None;
            while !s.load(Ordering::SeqCst) {
                // The first call starts the notifications.
                let _ = devices::on_worker(|_| ());
                let now = devices::generation();
                if seen != Some(now) {
                    seen = Some(now);
                    // New ones first, so that no moment is unwatched.
                    let new = watch_inputs(&pids);
                    watches = new;
                }
                for pid in pids.take() {
                    found(pid);
                }
                wasapi::wait_any(&[w.handle()], u32::MAX);
            }
            drop(watches);
        })?;
    Ok(Guard {
        stop,
        wake,
        thread: Some(thread),
    })
}

fn watch_inputs(found: &Arc<Found>) -> Vec<SessionWatch> {
    let inputs =
        wasapi::enumerator().and_then(|e| wasapi::active_devices(&e, wasapi::Flow::Capture));
    let inputs = match inputs {
        Ok(d) => d,
        Err(e) => {
            log(true, format_args!("the sound inputs are not watched: {e}"));
            return Vec::new();
        }
    };
    inputs
        .iter()
        .filter_map(|d| {
            SessionWatch::new(d, found.clone())
                .map_err(|e| log(true, format_args!("a sound input is not watched: {e}")))
                .ok()
        })
        .collect()
}
