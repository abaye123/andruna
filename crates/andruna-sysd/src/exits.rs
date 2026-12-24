//! Why an app process ended, as sysd tells the system server
//! (`process-exit`, ADR 0187), which keeps it as Android's exit reason
//! (java/services `ExitRecords`).
//!
//! | Cause | Code | The process |
//! | --- | --- | --- |
//! | `exit` | its status | ended itself |
//! | `signal` | the signal | was ended by a guest signal that is no crash (it killed itself) |
//! | `killed` | 0 | was ended from outside sysd (the Task Manager) |
//! | `crash` | 0 | had an uncaught exception; the text is its report |
//! | `crash-native` | the signal, or 0 | had a native fault or aborted; the text says which |
//! | the words of [`StopCause`] | 0 | was ended by sysd |

use std::time::Duration;

use andruna_ipc::host::{Crash, CrashKind};
use andruna_lx::signal::{ExitStatus, decode_exit_code};

use crate::apps::ExitReport;

/// Why sysd ended a process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopCause {
    /// Someone asked for the app to be stopped.
    Stopped,
    /// The user closed its window.
    WindowClosed,
    /// Its data is being cleared.
    DataCleared,
    /// The user took a permission back from it.
    PermissionRevoked,
    /// Its own code opened the PC's microphone past sysd (ADR 0254).
    MicrophoneBlocked,
    /// It ran without a window and the app is opened: a process with a
    /// window takes its place.
    Replaced,
    /// The system server asked for it (`kill-process`) and knows why.
    Requested,
    /// The host refused the app, or did not get to run it.
    StartFailed,
    /// sysd is ending.
    Shutdown,
}

impl StopCause {
    /// Its word in a `process-exit` line.
    pub fn word(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::WindowClosed => "window-closed",
            Self::DataCleared => "data-cleared",
            Self::PermissionRevoked => "permission-revoked",
            Self::MicrophoneBlocked => "microphone-blocked",
            Self::Replaced => "replaced",
            Self::Requested => "requested",
            Self::StartFailed => "start-failed",
            Self::Shutdown => "shutdown",
        }
    }
}

/// The longest text in a `process-exit` line, in bytes.
const MAX_TEXT: usize = 1024;

/// What the end of a process was: the one reading of an [`ExitReport`]
/// that its exit record, the log, the manager's events and the dialogs
/// share (ADR 0190).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End<'a> {
    /// sysd ended it.
    Stopped(StopCause),
    /// Something outside sysd ended it.
    Killed,
    /// It ended itself with a status, whatever the status.
    Exited(i32),
    /// It ended itself with a signal (`Process.killProcess`).
    Signaled(i32),
    /// It crashed.
    Crashed(&'a Crash),
}

/// An app that ended itself less than this after its first frame closed
/// "at once" for the user: what there was to see was a splash screen.
pub const AT_ONCE: Duration = Duration::from_secs(3);

/// How long the user is not told that an app closed at once: one that
/// restarts itself is started again by then (often by an alarm 100 ms later).
pub const RESTART_TIME: Duration = Duration::from_secs(1);

impl<'a> End<'a> {
    pub fn of(r: &'a ExitReport) -> Self {
        if let Some(s) = r.stop {
            Self::Stopped(s)
        } else if r.killed {
            Self::Killed
        } else if let Some(c) = &r.crash {
            Self::Crashed(c)
        } else if let Some(sig) = r.signal {
            Self::Signaled(sig)
        } else {
            Self::Exited(r.status.unwrap_or(r.exit_code as i32))
        }
    }

    /// The app's own doing, and no crash.
    pub fn is_its_own(&self) -> bool {
        matches!(self, Self::Exited(_) | Self::Signaled(_))
    }

    /// In a few words, for the log and for a start that waits for the app.
    pub fn describe(&self) -> String {
        match self {
            Self::Stopped(s) => s.word().to_string(),
            Self::Killed => "killed".to_string(),
            Self::Exited(s) => format!("the app closed itself (exit status {s})"),
            Self::Signaled(s) => format!("the app closed itself (signal {s})"),
            Self::Crashed(c) => c.summary.replace('\n', " | "),
        }
    }
}

/// What a report says about an app that closed itself `run_time` after its
/// start, `shown` after its first frame (`None`: it had none).
pub fn closed_text(end: End<'_>, run_time: Duration, shown: Option<Duration>) -> String {
    format!(
        "{} {:.1} s after it started, {}. It reported no error.",
        end.describe(),
        run_time.as_secs_f64(),
        match shown {
            Some(d) => format!("{:.1} s after its first frame", d.as_secs_f64()),
            None => "before it showed anything".to_string(),
        }
    )
}

/// The code, cause and text of `r` (see the module's table).
fn cause(r: &ExitReport) -> (i32, &'static str, &str) {
    match End::of(r) {
        End::Stopped(s) => (
            0,
            s.word(),
            r.crash.as_ref().map_or("", |c| c.summary.as_str()),
        ),
        End::Killed => (0, "killed", ""),
        End::Exited(status) => (status, "exit", ""),
        End::Signaled(sig) => (sig, "signal", ""),
        End::Crashed(c) if c.kind == CrashKind::UncaughtException => (0, "crash", &c.summary),
        End::Crashed(c) => match decode_exit_code(r.exit_code) {
            ExitStatus::Signaled { sig, .. } => (sig, "crash-native", &c.summary),
            _ => (0, "crash-native", &c.summary),
        },
    }
}

/// `process-exit <package> <process> <pid> <seq> <code> <cause> <text|->`.
pub fn process_exit_line(r: &ExitReport) -> String {
    let (code, cause, text) = cause(r);
    let mut text: String = text
        .replace('\n', " | ")
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if text.len() > MAX_TEXT {
        let cut = (0..=MAX_TEXT)
            .rev()
            .find(|i| text.is_char_boundary(*i))
            .unwrap_or(0);
        text.truncate(cut);
    }
    let text = match text.trim() {
        "" => "-",
        t => t,
    };
    format!(
        "process-exit {} {} {} {} {code} {cause} {text}\n",
        r.key.package, r.key.process, r.pid, r.start_seq
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::StartTimes;
    use crate::processes::ProcessKey;

    fn report(exit_code: u32, status: Option<i32>, crash: Option<(CrashKind, &str)>) -> ExitReport {
        ExitReport {
            key: ProcessKey::new("a.b", "a.b"),
            pid: 42,
            start_seq: 7,
            exit_code,
            status,
            signal: None,
            details: String::new(),
            crash: crash.map(|(kind, s)| Crash {
                kind,
                summary: s.into(),
            }),
            stop: None,
            stopped: false,
            killed: false,
            run_time: Duration::ZERO,
            ended: std::time::Instant::now(),
            times: StartTimes::default(),
        }
    }

    fn line(r: &ExitReport) -> String {
        let l = process_exit_line(r);
        l.strip_prefix("process-exit a.b a.b 42 7 ")
            .and_then(|l| l.strip_suffix('\n'))
            .unwrap_or_else(|| panic!("{l:?}"))
            .to_string()
    }

    #[test]
    fn ends_of_its_own() {
        assert_eq!(line(&report(0, Some(0), None)), "0 exit -");
        assert_eq!(line(&report(0, None, None)), "0 exit -");
        let r = report(3, Some(3), None);
        assert_eq!(line(&r), "3 exit -");
        assert!(End::of(&r).is_its_own());
        // Process.killProcess(Process.myPid())
        let mut r = report(0xE0A0_0009, None, None);
        r.signal = Some(9);
        assert_eq!(line(&r), "9 signal -");
        assert_eq!(End::of(&r), End::Signaled(9));
        assert!(End::of(&r).is_its_own());
        assert_eq!(
            closed_text(End::of(&r), Duration::from_millis(1234), None),
            "the app closed itself (signal 9) 1.2 s after it started, \
             before it showed anything. It reported no error."
        );
        assert_eq!(
            closed_text(
                End::Exited(1),
                Duration::from_secs(4),
                Some(Duration::from_millis(900))
            ),
            "the app closed itself (exit status 1) 4.0 s after it started, \
             0.9 s after its first frame. It reported no error."
        );
    }

    #[test]
    fn crashes() {
        // The framework's handler kills the process after its report.
        let java = Some((CrashKind::UncaughtException, "java.lang.X: y\n\tat Z"));
        assert!(!End::of(&report(0xE0A0_0009, None, java)).is_its_own());
        assert_eq!(
            line(&report(0xE0A0_0009, None, java)),
            "0 crash java.lang.X: y |  at Z"
        );
        let segv = Some((CrashKind::NativeFault, "guest fault"));
        assert_eq!(
            line(&report(0xE0A0_008B, None, segv)),
            "11 crash-native guest fault"
        );
        let abort = Some((CrashKind::Abort, "F/art: check failed"));
        assert_eq!(
            line(&report(0xE0A0_0086, None, abort)),
            "6 crash-native F/art: check failed"
        );
        // A Windows exception in the host has no signal.
        let win = Some((CrashKind::Other, "the process ended with status 0xc0000005"));
        assert_eq!(
            line(&report(0xC000_0005, None, win)),
            "0 crash-native the process ended with status 0xc0000005"
        );
    }

    #[test]
    fn ends_from_outside_and_by_sysd() {
        let mut r = report(u32::MAX, None, None);
        r.killed = true;
        assert_eq!(line(&r), "0 killed -");
        for (stop, word) in [
            (StopCause::Stopped, "stopped"),
            (StopCause::WindowClosed, "window-closed"),
            (StopCause::DataCleared, "data-cleared"),
            (StopCause::PermissionRevoked, "permission-revoked"),
            (StopCause::MicrophoneBlocked, "microphone-blocked"),
            (StopCause::Replaced, "replaced"),
            (StopCause::Requested, "requested"),
            (StopCause::StartFailed, "start-failed"),
            (StopCause::Shutdown, "shutdown"),
        ] {
            let mut r = report(0, Some(0), None);
            r.stop = Some(stop);
            assert_eq!(line(&r), format!("0 {word} -"));
        }
    }

    #[test]
    fn a_long_text_is_cut_between_characters() {
        let long = "\u{5d0}".repeat(MAX_TEXT);
        let l = line(&report(
            1,
            None,
            Some((CrashKind::UncaughtException, &format!("x{long}"))),
        ));
        let text = l.strip_prefix("0 crash ").unwrap();
        assert!(text.len() <= MAX_TEXT && text.len() > MAX_TEXT - 4);
        assert!(text.starts_with("x\u{5d0}"));
    }
}
