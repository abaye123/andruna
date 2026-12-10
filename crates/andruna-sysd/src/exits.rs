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

use andruna_ipc::host::CrashKind;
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
            Self::Replaced => "replaced",
            Self::Requested => "requested",
            Self::StartFailed => "start-failed",
            Self::Shutdown => "shutdown",
        }
    }
}

/// The longest text in a `process-exit` line, in bytes.
const MAX_TEXT: usize = 1024;

/// The code, cause and text of `r` (see the module's table).
fn cause(r: &ExitReport) -> (i32, &'static str, &str) {
    let summary = r.crash.as_ref().map_or("", |c| c.summary.as_str());
    if let Some(s) = r.stop {
        return (0, s.word(), summary);
    }
    if r.killed {
        return (0, "killed", "");
    }
    let Some(c) = &r.crash else {
        return (r.status.unwrap_or(r.exit_code as i32), "exit", "");
    };
    if c.kind == CrashKind::UncaughtException {
        return (0, "crash", summary);
    }
    match (decode_exit_code(r.exit_code), r.status) {
        (ExitStatus::Signaled { sig, core: false }, _) if c.kind == CrashKind::NativeFault => {
            (sig, "signal", "")
        }
        (ExitStatus::Signaled { sig, .. }, _) => (sig, "crash-native", summary),
        // The app's own status, with no report of a crash.
        (_, Some(status)) if c.kind == CrashKind::Other => (status, "exit", ""),
        _ => (0, "crash-native", summary),
    }
}

/// `process-exit <package> <pid> <seq> <code> <cause> <text|->`.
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
        "process-exit {} {} {} {code} {cause} {text}\n",
        r.package, r.pid, r.start_seq
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::StartTimes;
    use andruna_ipc::host::Crash;
    use std::time::Duration;

    fn report(exit_code: u32, status: Option<i32>, crash: Option<(CrashKind, &str)>) -> ExitReport {
        ExitReport {
            package: "a.b".into(),
            pid: 42,
            start_seq: 7,
            exit_code,
            status,
            crash: crash.map(|(kind, s)| Crash {
                kind,
                summary: s.into(),
            }),
            stop: None,
            stopped: false,
            killed: false,
            run_time: Duration::ZERO,
            times: StartTimes::default(),
        }
    }

    fn line(r: &ExitReport) -> String {
        let l = process_exit_line(r);
        l.strip_prefix("process-exit a.b 42 7 ")
            .and_then(|l| l.strip_suffix('\n'))
            .unwrap_or_else(|| panic!("{l:?}"))
            .to_string()
    }

    #[test]
    fn ends_of_its_own() {
        assert_eq!(line(&report(0, Some(0), None)), "0 exit -");
        assert_eq!(line(&report(0, None, None)), "0 exit -");
        // A status other than 0 is reported as an unexplained crash to the
        // user, and as the app's own exit to Android's record.
        let other = Some((CrashKind::Other, "the process ended with code 3"));
        assert_eq!(line(&report(3, Some(3), other)), "3 exit -");
        // Process.killProcess(Process.myPid())
        let sig = Some((CrashKind::NativeFault, "the process was ended by signal 9"));
        assert_eq!(line(&report(0xE0A0_0009, None, sig)), "9 signal -");
    }

    #[test]
    fn crashes() {
        // The framework's handler kills the process after its report.
        let java = Some((CrashKind::UncaughtException, "java.lang.X: y\n\tat Z"));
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
