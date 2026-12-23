//! Starts that fail after the app's window opened (ADR 0190).
//!
//! The task window opens with the app's splash before the app runs, so a
//! start that comes to nothing later must close it and say so:
//!
//! | What happens | Who tells the user |
//! | --- | --- |
//! | the process cannot be started, or its host refuses the app | who asked for the start; for another app's start, this module |
//! | the process crashes or ends itself | [`Supervisor::ended`] |
//! | the system server refuses the launch (`failed`) | this module |
//! | the process does not attach to the system server | this module |
//!
//! Only a start that opened a window is told of: a process for a broadcast,
//! a service or a job ends without a word.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use super::{STOP_GRACE, Supervisor};
use crate::apps::ExitReport;
use crate::exits::StopCause;
use crate::framework::{Attach, SystemServer};
use crate::processes::ProcessKey;
use crate::{info, warn};

/// How long an app with a window may take from its process's start until it
/// attaches to the system server, the time the PC sleeps not counted.
/// Android gives a process 10 s; a busy PC may need more, and the user can
/// close the splash before.
const ATTACH_LIMIT: Duration = Duration::from_secs(60);

impl Supervisor {
    /// Follows the launch `seq` of the process `key`, which has a window, until its
    /// process attached to `server`.
    pub(super) fn watch_attach(
        self: &Arc<Self>,
        server: &Arc<SystemServer>,
        key: &ProcessKey,
        seq: u64,
    ) {
        let me = Arc::downgrade(self);
        let (server, process) = (Arc::clone(server), key.clone());
        let spawned = std::thread::Builder::new()
            .name("start-watch".into())
            .spawn(move || {
                let reason = match server.wait_attached(&process, seq, ATTACH_LIMIT) {
                    Attach::Attached | Attach::Over => return,
                    Attach::ServerEnded => "the system server ended".to_string(),
                    Attach::TimedOut => {
                        format!("it did not attach within {} s", ATTACH_LIMIT.as_secs())
                    }
                };
                if let Some(sup) = me.upgrade() {
                    let windowed = !sup.windows.windows_of(&process.package).is_empty();
                    sup.start_refused(&process, seq, false, windowed, &reason);
                }
            });
        if let Err(e) = spawned {
            warn!(
                "start_not_watched",
                package = key.package,
                error = e,
                process = key
            );
        }
    }

    /// The launch `seq` of the process `key` came to nothing. Unless its process
    /// `attached` before (it goes on with its other work, and the system
    /// server closes the window), the window closes and the process, which
    /// has nothing to do, ends. The user is told when there was a window
    /// (`windowed`) that they did not close themselves.
    pub(super) fn start_refused(
        &self,
        key: &ProcessKey,
        seq: u64,
        attached: bool,
        windowed: bool,
        reason: &str,
    ) {
        let package = key.package.as_str();
        let find = || {
            let host = self.processes().host(key);
            host.filter(|h| h.start_seq() == seq)
        };
        // The refusal can come while the start is not done: the process is
        // among the hosts after it.
        let host = find().or_else(|| {
            let _starting = self.starting.lock().unwrap_or_else(|e| e.into_inner());
            find()
        });
        // Without one, or with one on its way out, its end is told of.
        let Some(h) = host.filter(|h| !h.was_stopped() && !h.is_ending()) else {
            return;
        };
        let report = if attached {
            None
        } else {
            h.stopping(StopCause::StartFailed);
            self.windows.close_package(package, Some(h.pid));
            h.kill(StopCause::StartFailed);
            self.wait_exit(package, h.pid, STOP_GRACE * 2)
        };
        info!(
            "start_given_up",
            package = package,
            pid = h.pid,
            attached = attached,
            window = windowed,
            reason = reason
        );
        if windowed {
            self.tell_not_opened(package, reason, report.as_ref());
        }
    }

    /// Tells the user that `package` did not open, in the window that tells
    /// of crashes; `reason` is for a report. `report`: its process's end.
    pub(super) fn tell_not_opened(&self, package: &str, reason: &str, report: Option<&ExitReport>) {
        if self.stopping.load(Ordering::SeqCst) {
            return;
        }
        self.dialogs.post(
            package,
            andruna_ipc::DialogBody::Crash(andruna_ipc::CrashDialog {
                pid: report.map_or(0, |r| r.pid),
                exit_code: report.map_or(0, |r| r.exit_code),
                reason: format!("the app was not started: {reason}"),
                closed: true,
                not_opened: true,
                details: report
                    .map_or_else(|| self.store.install_facts(package), |r| self.details(r)),
            }),
            crate::dialogs::CRASH_TTL,
        );
    }
}
