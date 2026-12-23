//! How an app process ended, from its exit code and what it wrote to
//! standard error before.
//!
//! The runtime reports a crash on standard error, as it does into logcat on
//! a device: an uncaught exception as the framework's `FATAL EXCEPTION`
//! block (a program without the framework: `Exception in thread "<name>"
//! ...`), a native fault through the linker's report (`[andruna-linker]
//! guest fault ...`), an abort as `F/...` lines. sysd keeps them apart from
//! the last lines of standard error ([`Output`]): an app may log a lot
//! between its crash and its end.
//!
//! The exit code says by itself whether a signal ended the process: lx
//! ends it with `0xE0A00000 | wait status` (ADR 0040), decoded with
//! `andruna_lx::signal::decode_exit_code`.
//!
//! [`Output::ending`] tells four ends apart (ADR 0190):
//!
//! - **Crashed**: an uncaught exception just before the end, however the
//!   process then ended (its handler usually kills it); a signal whose
//!   default action is "core" (a fault, an abort); a Windows exception or a
//!   failure of the host itself.
//! - **Exited**, with a status: the app's own decision, whatever the status.
//! - **Signaled**, by a signal that is no crash: the app sent it to itself
//!   (`Process.killProcess(Process.myPid())`).
//! - **Killed**: something outside ended it (`TerminateProcess`, the Task
//!   Manager, a test's cleanup): no exit status, no fatal report, and an
//!   exit code that is neither a guest signal nor a Windows exception
//!   status.
//!
//! A summary holds only the fatal report: the uncaught exception, the
//! linker's fault report, the abort lines or the signal. Warnings an app
//! wrote before it ended are never part of it.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use andruna_ipc::host::{Crash, CrashKind};
use andruna_lx::signal::{ExitStatus, decode_exit_code};

/// Lines of standard error kept per process.
pub const TAIL_LINES: usize = 64;

/// Stack lines kept in a summary.
const STACK_LINES: usize = 8;

/// The longest first line of an exception kept in a summary, in bytes.
const HEADLINE: usize = 600;

/// Frames of the exception and of each cause, and the longest line, in a
/// full report; and the longest part of it, in bytes.
const REPORT_FRAMES: usize = 40;
const REPORT_LINE: usize = 2000;
const PART: usize = 16 * 1024;

/// Lines and bytes kept of one report.
const REPORT_LINES: usize = 1000;
const REPORT_BYTES: usize = 96 * 1024;

/// An uncaught exception is why the process ended when it ended within
/// this time of the first report: handlers in apps write their own report,
/// or send it, before they end the process. An app whose handler keeps it
/// running and that exits later did not crash then.
const CRASH_TO_END: Duration = Duration::from_secs(15);

/// The last lines of a stream.
#[derive(Debug, Default)]
pub struct Tail(VecDeque<String>);

impl Tail {
    pub fn push(&mut self, line: &str) {
        if self.0.len() == TAIL_LINES {
            self.0.pop_front();
        }
        self.0
            .push_back(line.trim_end_matches(['\r', '\n']).to_string());
    }

    pub fn lines(&self) -> Vec<String> {
        self.0.iter().cloned().collect()
    }
}

/// How a host process ended (the module's documentation says when which).
#[derive(Clone, Debug, PartialEq)]
pub enum Ending {
    Exited(i32),
    Signaled(i32),
    Killed,
    Crashed(Crash),
}

/// An uncaught exception as the process wrote it, without log prefixes.
#[derive(Clone, Debug, PartialEq)]
struct Exception {
    /// The framework's (`FATAL EXCEPTION`), else the runtime's own.
    framework: bool,
    thread: String,
    /// The exception, its stack and its causes.
    lines: Vec<String>,
    bytes: usize,
    at: Instant,
}

impl Exception {
    fn push(&mut self, line: &str) {
        if self.lines.len() < REPORT_LINES && self.bytes + line.len() < REPORT_BYTES {
            self.bytes += line.len() + 1;
            self.lines.push(line.to_string());
        }
    }

    /// The exception with all its causes. What makes it long is cut where
    /// it says least: the end of a message, the outer frames of a stack.
    fn report(&self) -> String {
        let mut out = vec![format!("Uncaught exception in thread \"{}\":", self.thread)];
        let mut bytes = 0;
        let mut frames = 0;
        let mut left = 0;
        let left_out = |out: &mut Vec<String>, n: &mut usize| {
            if *n > 0 {
                out.push(format!("\t... {n} frames left out"));
                *n = 0;
            }
        };
        for l in &self.lines {
            if l.trim_start().starts_with("at ") {
                frames += 1;
                if frames > REPORT_FRAMES {
                    left += 1;
                    continue;
                }
            } else if !l.trim_start().starts_with("... ") {
                left_out(&mut out, &mut left);
                frames = 0;
            }
            let l = cut(l, REPORT_LINE);
            bytes += l.len() + 1;
            if bytes > PART {
                out.push("... cut".to_string());
                break;
            }
            out.push(l);
        }
        left_out(&mut out, &mut left);
        out.join("\n")
    }

    /// The exception, the thread, the first frames and causes, and the
    /// last cause when it is not among them.
    fn summary(&self) -> Option<String> {
        let mut s = cut(self.lines.first()?.trim(), HEADLINE);
        s.push_str(&format!("\n(thread \"{}\")", self.thread));
        let stack: Vec<&String> = self.lines[1..]
            .iter()
            .filter(|l| l.starts_with("\tat ") || l.starts_with("Caused by:"))
            .collect();
        for l in stack.iter().take(STACK_LINES) {
            s.push('\n');
            s.push_str(&cut(l.trim(), HEADLINE));
        }
        if let Some(i) = stack.iter().rposition(|l| l.starts_with("Caused by:"))
            && i >= STACK_LINES
        {
            for l in stack[i..].iter().take(1 + STACK_LINES / 2) {
                s.push('\n');
                s.push_str(&cut(l.trim(), HEADLINE));
            }
        }
        Some(s)
    }
}

/// The start of `s`, at most `max` bytes.
pub(crate) fn cut(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let end = (0..=max)
        .rev()
        .find(|i| s.is_char_boundary(*i))
        .unwrap_or(0);
    format!("{}...", &s[..end])
}

/// What sysd keeps of a process's standard error.
#[derive(Debug, Default)]
pub struct Output {
    tail: Tail,
    /// The first uncaught exception of the last [`CRASH_TO_END`], and the
    /// log prefix of its lines while they arrive (`None`: the runtime's
    /// own report, which has none).
    exception: Option<Exception>,
    open: Option<Option<String>>,
    /// The linker's last fault or abort report, without its prefix.
    fault: Vec<String>,
    /// The arm64 translator's last report of a fault, without its prefix.
    translated: Vec<String>,
    /// The linker's reports of allocations that failed.
    memory: Vec<String>,
    /// Which of the linker's two its next indented lines belong to.
    in_memory: bool,
    /// The runtime's abort lines ([`is_fatal`]): the first ones of the last
    /// abort, which say why (`JNI FatalError called: ...`, a failed
    /// check), and the last ones. Between them the runtime dumps every
    /// thread, often more lines than [`TAIL_LINES`].
    fatal: Fatal,
    /// Lines taken so far.
    lines: u64,
}

/// Lines of an abort kept from its start.
const FATAL_HEAD: usize = 3;

/// The runtime's abort lines, as [`Output`] keeps them.
#[derive(Debug, Default)]
struct Fatal {
    head: Vec<String>,
    recent: VecDeque<String>,
    /// Abort lines of this abort so far.
    count: usize,
    /// The number of the line that was the last abort line.
    last: Option<u64>,
}

impl Fatal {
    /// Takes abort line number `n`. One that follows the last by more
    /// than [`TAIL_LINES`] lines starts another abort: what was before
    /// (`Log.wtf`, an abort of a child) did not end the process.
    fn push(&mut self, line: &str, n: u64) {
        if self.last.is_none_or(|l| n - l > TAIL_LINES as u64) {
            *self = Fatal::default();
        }
        self.last = Some(n);
        self.count += 1;
        if self.head.len() < FATAL_HEAD {
            self.head.push(line.to_string());
        }
        if self.recent.len() == STACK_LINES {
            self.recent.pop_front();
        }
        self.recent.push_back(line.to_string());
    }

    /// The first and the last lines of the abort, once each, with `...`
    /// where lines were left out; empty when the last abort line is more
    /// than [`TAIL_LINES`] lines before line `now`.
    fn lines(&self, now: u64) -> Vec<String> {
        if self.last.is_none_or(|l| now - l > TAIL_LINES as u64) {
            return Vec::new();
        }
        // Lines in both: the head's last ones are the recent's first ones.
        let shared = (self.head.len() + self.recent.len()).saturating_sub(self.count);
        let mut out = self.head.clone();
        if self.count > self.head.len() + self.recent.len() {
            out.push("...".to_string());
        }
        out.extend(self.recent.iter().skip(shared).cloned());
        out
    }
}

/// Whether a line is one of the runtime's abort lines.
fn is_fatal(line: &str) -> bool {
    line.starts_with("F/") || line.contains("Runtime aborting")
}

const LINKER: &str = "[andruna-linker] ";

/// The arm64 translator's report of a fault no guest handler takes: a
/// `SIGSEGV: ...` line, then the guest's registers.
const TRANSLATOR: &str = "[andruna-xlate] ";

/// The first words of the linker's reports of an end.
const FAULTS: [&str; 4] = ["guest fault", "host fault", "guest abort", "host abort"];

impl Output {
    /// The last line written.
    pub fn last_line(&self) -> String {
        self.tail.0.back().cloned().unwrap_or_default()
    }

    /// Takes a line; whether it is part of a report (and so is kept, and
    /// logged whatever the number of lines before it).
    pub fn push(&mut self, line: &str) -> bool {
        self.push_at(line, Instant::now())
    }

    fn push_at(&mut self, line: &str, now: Instant) -> bool {
        let line = line.trim_end_matches(['\r', '\n']);
        self.tail.push(line);
        self.lines += 1;
        let trimmed = line.trim();
        if is_fatal(trimmed) {
            self.fatal.push(trimmed, self.lines);
        }
        if let Some(l) = line.strip_prefix(LINKER) {
            if FAULTS.iter().any(|f| l.starts_with(f)) {
                self.fault = vec![l.to_string()];
                self.in_memory = false;
                return true;
            }
            if l.starts_with("out of memory") {
                self.memory.push(l.to_string());
                self.in_memory = true;
                return true;
            }
            let block = if self.in_memory {
                &mut self.memory
            } else {
                &mut self.fault
            };
            if l.starts_with(' ') && !block.is_empty() {
                if block.len() < REPORT_LINES {
                    // Two spaces are the prefix's; what is more says that a
                    // line belongs to the one before it.
                    block.push(l.strip_prefix("  ").unwrap_or(l).to_string());
                }
                return true;
            }
            return false;
        }
        if let Some(l) = line.strip_prefix(TRANSLATOR) {
            if l.starts_with("SIG") {
                self.translated = vec![l.to_string()];
                return true;
            }
            if l.starts_with(' ') && !self.translated.is_empty() {
                if self.translated.len() < REPORT_LINES {
                    self.translated.push(l.trim_start().to_string());
                }
                return true;
            }
            return false;
        }
        if line.starts_with("[andruna-lx] process terminated") {
            return true;
        }
        self.java(line, now)
    }

    fn java(&mut self, line: &str, now: Instant) -> bool {
        // `E/AndroidRuntime(123): FATAL EXCEPTION: main`
        let framework = line
            .split_once("): ")
            .filter(|(p, _)| p.contains("/AndroidRuntime("))
            .and_then(|(p, b)| Some((p, b.split_once("FATAL EXCEPTION: ")?.1)));
        // `Exception in thread "main" java.lang.X: message`
        let runtime = line
            .strip_prefix("Exception in thread \"")
            .and_then(|r| r.split_once("\" "));
        let start = match (framework, runtime) {
            (Some((p, thread)), _) => Some((Some(p), thread, None)),
            (None, Some((thread, what))) => Some((None, thread, Some(what))),
            (None, None) => None,
        };
        if let Some((prefix, thread, what)) = start {
            // The first one counts: what follows it is usually its effect.
            // One the app survived for longer is not why it ends.
            let old = self
                .exception
                .as_ref()
                .is_some_and(|e| now.duration_since(e.at) <= CRASH_TO_END && !e.lines.is_empty());
            if old {
                self.open = None;
                return true;
            }
            let mut e = Exception {
                framework: prefix.is_some(),
                thread: thread.trim().to_string(),
                lines: Vec::new(),
                bytes: 0,
                at: now,
            };
            if let Some(w) = what {
                e.push(w);
            }
            self.exception = Some(e);
            self.open = Some(prefix.map(str::to_string));
            return true;
        }
        let (Some(open), Some(e)) = (&self.open, &mut self.exception) else {
            return false;
        };
        match open {
            // Other threads' lines come between; those of this block have
            // its tag and thread.
            Some(prefix) => match line.strip_prefix(prefix.as_str()) {
                Some(b) if b.starts_with("): ") => {
                    let b = &b[3..];
                    if !(e.lines.is_empty() && b.starts_with("Process: ")) {
                        e.push(b);
                    }
                    true
                }
                _ => false,
            },
            None if line.starts_with('\t') || line.starts_with("Caused by:") => {
                e.push(line);
                true
            }
            None => {
                self.open = None;
                false
            }
        }
    }

    /// How the process ended: its exit `code`, the `status` the app ended
    /// with (the host's `Exit`, absent when the host never sent one) and the
    /// host's own crash report.
    pub fn ending(&self, code: u32, status: Option<i32>, host_crash: Option<Crash>) -> Ending {
        self.ending_at(code, status, host_crash, Instant::now())
    }

    fn ending_at(
        &self,
        code: u32,
        status: Option<i32>,
        host_crash: Option<Crash>,
        now: Instant,
    ) -> Ending {
        if let Some(s) = self.uncaught(code, status, now) {
            return crashed(CrashKind::UncaughtException, s);
        }
        if let Some(c) = host_crash {
            return Ending::Crashed(c);
        }
        if let Some(s) = status {
            return Ending::Exited(s);
        }
        match decode_exit_code(code) {
            ExitStatus::Signaled { sig, core: false } => Ending::Signaled(sig),
            ExitStatus::Signaled { sig, core: true } => {
                let abort = sig == andruna_lx::linux::signal::SIGABRT;
                let fatal = self.fatal_lines();
                let kind = if abort {
                    CrashKind::Abort
                } else {
                    CrashKind::NativeFault
                };
                if abort && !fatal.is_empty() {
                    crashed(kind, fatal)
                } else if self.has_fault() {
                    crashed(kind, self.fault_summary())
                } else {
                    crashed(kind, describe_code(code.into()))
                }
            }
            // A Windows exception in the host, or a panic of it (Rust's
            // report).
            ExitStatus::Other(c) if (0xC000_0000..0xFFFF_FFFF).contains(&c) => {
                if !self.has_fault() {
                    let mut s = describe_code(code.into());
                    if let Some(m) = self.memory.first() {
                        s = format!("{s}\n{m}");
                    }
                    crashed(CrashKind::Other, s)
                } else {
                    crashed(CrashKind::NativeFault, self.fault_summary())
                }
            }
            _ if self.tail.0.iter().any(|l| l.contains("panicked at")) => {
                crashed(CrashKind::Other, describe_code(code.into()))
            }
            ExitStatus::Exited(0) => Ending::Exited(0),
            _ => Ending::Killed,
        }
    }

    /// The summary of the uncaught exception that ended the process.
    fn uncaught(&self, code: u32, status: Option<i32>, now: Instant) -> Option<String> {
        let e = self.exception.as_ref()?;
        // A program's exception outside its main thread does not end it.
        let ended_by_it = e.framework || status.map_or(code != 0, |s| s != 0);
        (ended_by_it && now.saturating_duration_since(e.at) <= CRASH_TO_END)
            .then(|| e.summary())
            .flatten()
    }

    fn has_fault(&self) -> bool {
        !self.fault.is_empty() || !self.translated.is_empty()
    }

    /// Where the process faulted. For translated arm64 code that is the
    /// guest's `pc` and `lr`; the linker's report of the same end shows the
    /// translator repeating the fault.
    fn fault_summary(&self) -> String {
        if !self.translated.is_empty() {
            return self.translated[..self.translated.len().min(3)].join("\n");
        }
        self.fault[..self.fault.len().min(STACK_LINES + 1)].join("\n")
    }

    /// The runtime's abort: its `F/` lines (a failed check, `Runtime
    /// aborting`), nothing else; the first ones, which say why, and the
    /// last ones.
    fn fatal_lines(&self) -> String {
        self.fatal.lines(self.lines).join("\n")
    }

    /// All that is known about a crash, for a report about it: the first
    /// uncaught exception with every cause, the abort lines, the linker's
    /// report with the native stack, and failed allocations. Nothing of
    /// what else the app logged.
    pub fn report(&self) -> String {
        let mut parts = Vec::new();
        if let Some(e) = &self.exception
            && !e.lines.is_empty()
        {
            parts.push(e.report());
        }
        for p in [
            self.fatal_lines(),
            self.translated.join("\n"),
            self.fault.join("\n"),
            self.memory.join("\n"),
        ] {
            if !p.is_empty() {
                parts.push(cut(&p, PART));
            }
        }
        parts.join("\n\n")
    }

    /// Why a host that refused its assignment ended, if not cleanly.
    pub fn refusal(&self, code: u32, status: Option<i32>) -> Option<Crash> {
        let effective = status.map_or(i64::from(code), i64::from);
        (effective != 0).then(|| Crash {
            kind: CrashKind::Other,
            summary: describe_code(effective),
        })
    }
}

fn crashed(kind: CrashKind, summary: String) -> Ending {
    Ending::Crashed(Crash { kind, summary })
}

/// The signal that ended a process with exit code `code` (ADR 0040).
pub fn signal_of(code: i64) -> Option<i32> {
    match decode_exit_code(code as u32) {
        ExitStatus::Signaled { sig, .. } => Some(sig),
        _ => None,
    }
}

/// Text for an exit code without output: signal deaths by signal, NTSTATUS
/// codes in hex.
pub fn describe_code(code: i64) -> String {
    let c = code as u32;
    if let ExitStatus::Signaled { sig, core } = decode_exit_code(c) {
        return format!(
            "the process was ended by signal {sig}{}",
            if core { " (core)" } else { "" }
        );
    }
    if c >= 0xC000_0000 {
        format!("the process ended with status {c:#010x}")
    } else {
        format!("the process ended with code {code}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(s: &str) -> Output {
        let mut o = Output::default();
        for l in s.lines() {
            o.push(l);
        }
        o
    }

    fn crash(e: Ending) -> Crash {
        match e {
            Ending::Crashed(c) => c,
            e => panic!("{e:?}"),
        }
    }

    const SIG9: u32 = 0xE0A0_0009;

    #[test]
    fn uncaught_exception() {
        let o = output(
            "E/dalvikvm(1): IcuRegistration: no time zone files\n\
             Exception in thread \"main\" java.lang.NullPointerException: Attempt to read from field 'int Faults.value'\n\
             \tat Faults.read(Faults.java:10)\n\
             \tat Faults.main(Faults.java:23)\n",
        );
        let c = crash(o.ending(1, Some(1), None));
        assert_eq!(c.kind, CrashKind::UncaughtException);
        assert_eq!(
            c.summary,
            "java.lang.NullPointerException: Attempt to read from field 'int Faults.value'\n\
             (thread \"main\")\nat Faults.read(Faults.java:10)\nat Faults.main(Faults.java:23)"
        );
        // Another thread's exception, and the program ended well.
        assert_eq!(o.ending(0, Some(0), None), Ending::Exited(0));
    }

    #[test]
    fn faults_aborts_and_windows_exceptions_are_crashes() {
        let o = output(
            "[andruna-linker] guest fault 0xc0000005 at 0x1234 libfoo.so+0x34\n\
             [andruna-linker]   read from address 0x0\n\
             [andruna-linker]   #1 0x99 libart.so+0x10\nother\n\
             [andruna-linker] an unrelated line\n",
        );
        let c = crash(o.ending(0xE0A0_008B, None, None));
        assert_eq!(c.kind, CrashKind::NativeFault);
        assert_eq!(
            c.summary,
            "guest fault 0xc0000005 at 0x1234 libfoo.so+0x34\n\
             read from address 0x0\n#1 0x99 libart.so+0x10"
        );
        let o = output("F/art: check failed\n[andruna-lx] process terminated by signal 6\n");
        let c = crash(o.ending(0xE0A0_0086, None, None));
        assert_eq!(
            (c.kind, c.summary.as_str()),
            (CrashKind::Abort, "F/art: check failed")
        );
        // A signal death is known from the exit code alone.
        let none = output("last words\n");
        let c = crash(none.ending(0xE0A0_008B, None, None));
        assert_eq!(c.kind, CrashKind::NativeFault);
        assert_eq!(c.summary, "the process was ended by signal 11 (core)");
        let c = crash(none.ending(0xE0A0_0086, None, None));
        assert_eq!(c.kind, CrashKind::Abort);
        for code in [0xC000_0005, 0xC000_0409] {
            let c = crash(none.ending(code, None, None));
            assert_eq!(c.kind, CrashKind::Other);
            assert_eq!(
                c.summary,
                format!("the process ended with status {code:#x}")
            );
        }
        let panic = output("thread 'main' panicked at src/x.rs:1:1:\nno\n");
        crash(panic.ending(101, None, None));
        assert_eq!(signal_of(0xE0A0_0009), Some(9));
        assert_eq!(signal_of(139), None);
    }

    /// `System.exit`, `Process.killProcess(Process.myPid())`: the app's own
    /// decision, whatever it wrote before.
    #[test]
    fn an_end_of_its_own_is_not_a_crash() {
        let o = output(
            "W/Activity(1): something\n\
             F/App(1): Log.wtf does not end the app\n\
             [andruna-linker] guest fault 0xc0000005 at 0x1 (a child's)\n\
             [andruna-lx] process terminated by signal 9\n",
        );
        assert_eq!(o.ending(SIG9, None, None), Ending::Signaled(9));
        assert_eq!(o.ending(0xE0A0_000F, None, None), Ending::Signaled(15));
        for status in [0, 1, 3, 255] {
            assert_eq!(
                o.ending(status as u32, Some(status), None),
                Ending::Exited(status)
            );
        }
        assert_eq!(output("").ending(0, None, None), Ending::Exited(0));
    }

    /// The process that a test's cleanup ended on 2026-12-01: warnings,
    /// then `TerminateProcess(-1)`. Not a crash, and nothing of the
    /// warnings is a summary.
    #[test]
    fn ended_from_outside_is_killed_not_a_crash() {
        let o = output(
            "W/SystemServiceRegistry(30744): No service published for: netstats\n\
             E/TrafficStats(30744): TrafficStats not initialized, uid=10001\n\
             W/Activity(30744): notifyVoiceInteractionManagerServiceActivityEvent: Can not get VoiceInteractionManagerService\n",
        );
        assert_eq!(o.ending(0xFFFF_FFFF, None, None), Ending::Killed);
        // taskkill /F
        assert_eq!(o.ending(1, None, None), Ending::Killed);
        // A Windows exception in the host is a crash, with no warnings.
        let c = crash(o.ending(0xC000_0005, None, None));
        assert!(c.summary.contains("0xc0000005"), "{}", c.summary);
        assert!(!c.summary.contains("netstats"));
        // The host's own report wins over an unrecognized ending.
        let host = Crash {
            kind: CrashKind::NativeFault,
            summary: "guest fault".into(),
        };
        assert_eq!(
            o.ending(0xFFFF_FFFF, None, Some(host.clone())),
            Ending::Crashed(host)
        );
    }

    const FATAL: &str = "W/ContextImpl(77): something unrelated\n\
         E/AndroidRuntime(77): FATAL EXCEPTION: main\n\
         E/AndroidRuntime(77): Process: org.example, PID: 77\n\
         E/AndroidRuntime(77): java.lang.IllegalStateException: boom\n\
         W/Other(78): another thread\n\
         E/AndroidRuntime(77): \tat org.example.Main.onCreate(Main.java:5)\n\
         E/AndroidRuntime(77): Caused by: java.lang.NullPointerException\n\
         W/Later(77): a warning after the report\n";

    const BOOM: &str = "java.lang.IllegalStateException: boom\n(thread \"main\")\n\
         at org.example.Main.onCreate(Main.java:5)\nCaused by: java.lang.NullPointerException";

    /// The handler ends the process after its report, by a signal or with
    /// a status: a crash either way.
    #[test]
    fn framework_fatal_exception_is_the_summary() {
        let o = output(FATAL);
        for (code, status) in [(SIG9, None), (u32::MAX, None), (10, Some(10)), (0, Some(0))] {
            let c = crash(o.ending(code, status, None));
            assert_eq!(c.kind, CrashKind::UncaughtException);
            assert_eq!(c.summary, BOOM);
        }
    }

    /// The app's own handler logs hundreds of lines, and further
    /// exceptions follow: the first one is still the crash.
    #[test]
    fn the_first_exception_survives_what_follows_it() {
        let mut o = output(FATAL);
        for i in 0..5000 {
            assert!(!o.push(&format!("E/Reporter(77): line {i}")));
        }
        for l in [
            "E/AndroidRuntime(77): FATAL EXCEPTION: worker",
            "E/AndroidRuntime(77): Process: org.example, PID: 77",
            "E/AndroidRuntime(77): java.lang.RuntimeException: the effect",
        ] {
            o.push(l);
        }
        assert_eq!(crash(o.ending(SIG9, None, None)).summary, BOOM);
    }

    /// An app that lives on after an exception (its handler keeps it) and
    /// later ends itself did not crash; a later exception is the crash.
    #[test]
    fn an_exception_the_app_survived_is_not_its_end() {
        let t = Instant::now();
        let mut o = Output::default();
        for l in FATAL.lines() {
            o.push_at(l, t);
        }
        let later = t + CRASH_TO_END + Duration::from_secs(1);
        assert_eq!(o.ending_at(SIG9, None, None, later), Ending::Signaled(9));
        for l in FATAL.replace("boom", "again").lines() {
            o.push_at(l, later);
        }
        let c = crash(o.ending_at(SIG9, None, None, later));
        assert!(c.summary.contains("IllegalStateException: again"), "{c:?}");
    }

    /// A message of several lines, long first lines and deep causes: the
    /// exception, its first frames and the last cause are in the summary.
    #[test]
    fn the_summary_of_a_long_exception() {
        let p = "E/AndroidRuntime(5): ";
        let mut text = format!(
            "{p}FATAL EXCEPTION: main\n{p}Process: a.b, PID: 5\n\
             {p}a.SoError: not found: {}\n{p}\texisting sources:\n{p}\n",
            "x".repeat(4000)
        );
        for i in 0..40 {
            text.push_str(&format!("{p}\tat a.A.f{i}(A.java:{i})\n"));
        }
        text.push_str(&format!(
            "{p}Caused by: a.Middle: m\n{p}\tat a.M.m(M.java:1)\n{p}\t... 40 more\n\
             {p}Caused by: a.Root: r\n{p}\tat a.R.r(R.java:1)\n"
        ));
        let c = crash(output(&text).ending(SIG9, None, None));
        let l: Vec<_> = c.summary.lines().collect();
        assert!(l[0].starts_with("a.SoError: not found: xxx") && l[0].ends_with("..."));
        assert!(l[0].len() < 700);
        assert_eq!(l[2], "at a.A.f0(A.java:0)");
        assert_eq!(l[9], "at a.A.f7(A.java:7)");
        assert_eq!(l[10..], ["Caused by: a.Root: r", "at a.R.r(R.java:1)"]);
    }

    #[test]
    fn a_report_has_every_cause_however_long_the_app_logs() {
        let mut s = String::from(
            "E/AndroidRuntime(7): FATAL EXCEPTION: main\n\
             E/AndroidRuntime(7): Process: a.b, PID: 1\n\
             E/AndroidRuntime(7): java.lang.RuntimeException: outer\n",
        );
        for i in 0..60 {
            s.push_str(&format!("W/other(9): noise {i}\n"));
            s.push_str(&format!(
                "E/AndroidRuntime(7): \tat a.b.C{i}.m(C.java:{i})\n"
            ));
        }
        s.push_str("E/AndroidRuntime(7): Caused by: java.io.IOException: inner\n");
        s.push_str("E/AndroidRuntime(7): \tat a.b.D.m(D.java:1)\n");
        s.push_str("E/AndroidRuntime(7): \t... 60 more\n");
        for i in 0..500 {
            s.push_str(&format!("E/other(9): after {i}\n"));
        }
        let r = output(&s).report();
        assert!(
            r.starts_with("Uncaught exception in thread \"main\":\njava.lang.RuntimeException: outer\n\tat a.b.C0.m"),
            "{r}"
        );
        assert!(
            r.ends_with(
                "C39.m(C.java:39)\n\t... 20 frames left out\n\
                 Caused by: java.io.IOException: inner\n\tat a.b.D.m(D.java:1)\n\t... 60 more"
            ),
            "{r}"
        );
        assert!(!r.contains("noise") && !r.contains("after"), "{r}");
    }

    #[test]
    fn a_report_has_the_native_stack_and_the_memory() {
        let o = output(
            "[andruna-linker] out of memory: 4096 bytes asked for on thread 8\n\
             [andruna-linker]   memory: private 3 MB\n\
             F/libc(7): fdsan: failed to exchange ownership\n\
             [andruna-linker] guest abort (signal 6) on thread 7 (main)\n\
             W/x(1): between\n\
             [andruna-linker]   #0 0x1 libc.so+0x1 build-id=ab path=x\n\
             [andruna-linker]   descriptor 0: closed 1.000 s before by thread 9 (file)\n\
             [andruna-linker]     at 0x2 liba.so+0x2 build-id=cd path=y\n",
        );
        assert_eq!(
            o.report(),
            "F/libc(7): fdsan: failed to exchange ownership\n\n\
             guest abort (signal 6) on thread 7 (main)\n\
             #0 0x1 libc.so+0x1 build-id=ab path=x\n\
             descriptor 0: closed 1.000 s before by thread 9 (file)\n  \
             at 0x2 liba.so+0x2 build-id=cd path=y\n\n\
             out of memory: 4096 bytes asked for on thread 8\nmemory: private 3 MB"
        );
        // A fast fail with nothing else says that memory was short.
        let o = output("[andruna-linker] out of memory: 64 bytes asked for on thread 8\n");
        assert_eq!(
            crash(o.ending(0xC000_0409, None, None)).summary,
            "the process ended with status 0xc0000409\nout of memory: 64 bytes asked for on thread 8"
        );
    }

    /// The translator's report, as in issue 149, is the reason and is part
    /// of the report, whichever way the process ended.
    #[test]
    fn a_fault_of_translated_code_names_the_guest_code() {
        let o = output(
            "[andruna-xlate] SIGSEGV: guest read at 0x1000 (host: free) (translated arm64 code)\n\
             [andruna-xlate]   pc 0x10 (libapp.so+0x367e4)\n\
             [andruna-xlate]   lr 0x20 (libapp.so+0x35c24)\n\
             [andruna-xlate]   sp 0x30\n\
             [andruna-xlate] exit(1) from translated arm64 code\n\
             [andruna-linker] host fault 0xc0000005 at 0x40 on thread 7\n\
             [andruna-linker]   #0 0x40 host andruna-app.exe+0x40\n",
        );
        for code in [0xE0A0_008B, 0xC000_0005] {
            let c = crash(o.ending(code, None, None));
            assert_eq!(c.kind, CrashKind::NativeFault);
            assert_eq!(
                c.summary,
                "SIGSEGV: guest read at 0x1000 (host: free) (translated arm64 code)\n\
                 pc 0x10 (libapp.so+0x367e4)\nlr 0x20 (libapp.so+0x35c24)"
            );
        }
        let r = o.report();
        assert!(r.contains("sp 0x30\n\nhost fault 0xc0000005"), "{r}");
        assert!(!r.contains("exit(1)"), "{r}");
    }

    /// An abort through JNI's FatalError as reported on 2026-12-15: the
    /// reason comes first, then the runtime dumps every thread, more lines
    /// than the tail keeps. The reason is in the summary and the report.
    #[test]
    fn an_abort_keeps_its_reason_before_a_long_thread_dump() {
        let p = "F/android.app.ActivityThread(3328): ";
        let mut s = format!(
            "{p}Log.wtf long before, not part of the abort\n\
             W/x(1): between\n"
        );
        for i in 0..100 {
            s.push_str(&format!("W/noise(1): {i}\n"));
        }
        s.push_str(&format!(
            "{p}jni_internal.cc:778] JNI FatalError called: tampering detected\n\
             {p}runtime.cc:761] Runtime aborting...\n\
             {p}runtime.cc:761] Aborting thread:\n"
        ));
        for i in 0..150 {
            s.push_str(&format!("{p}runtime.cc:761]   frame {i}\n"));
        }
        s.push_str(
            "[andruna-linker] guest abort (signal 6) on thread 3328 (main)\n\
             [andruna-linker]   #0 0x1 libc.so+0x1\n\
             [andruna-lx] process terminated by signal 6\n",
        );
        let o = output(&s);
        let c = crash(o.ending(0xE0A0_0086, None, None));
        assert_eq!(c.kind, CrashKind::Abort);
        let l: Vec<&str> = c.summary.lines().collect();
        assert_eq!(
            l[0],
            format!("{p}jni_internal.cc:778] JNI FatalError called: tampering detected")
        );
        assert_eq!(l[2], format!("{p}runtime.cc:761] Aborting thread:"));
        assert_eq!(l[3], "...");
        assert_eq!(l.len(), FATAL_HEAD + 1 + STACK_LINES);
        assert_eq!(
            *l.last().unwrap(),
            format!("{p}runtime.cc:761]   frame 149")
        );
        assert!(!c.summary.contains("Log.wtf"), "{}", c.summary);
        let r = o.report();
        assert!(r.starts_with(l[0]), "{r}");
        assert!(r.contains("guest abort (signal 6)"), "{r}");
    }

    /// A short abort is reported once, without a gap or a line twice.
    #[test]
    fn a_short_abort_has_each_line_once() {
        for n in 1..=(FATAL_HEAD + STACK_LINES + 2) {
            let mut s = String::new();
            for i in 0..n {
                s.push_str(&format!("F/art(1): line {i}\n"));
            }
            let c = crash(output(&s).ending(0xE0A0_0086, None, None));
            let l: Vec<&str> = c.summary.lines().collect();
            if n <= FATAL_HEAD + STACK_LINES {
                let want: Vec<String> = (0..n).map(|i| format!("F/art(1): line {i}")).collect();
                assert_eq!(l, want, "{n}");
            } else {
                assert_eq!(l[FATAL_HEAD], "...", "{n}");
                assert_eq!(l.len(), FATAL_HEAD + 1 + STACK_LINES, "{n}");
                assert_eq!(*l.last().unwrap(), format!("F/art(1): line {}", n - 1));
            }
        }
    }

    #[test]
    fn tail_keeps_the_last_lines() {
        let mut t = Tail::default();
        for i in 0..100 {
            t.push(&format!("{i}\r\n"));
        }
        let l = t.lines();
        assert_eq!(l.len(), TAIL_LINES);
        assert_eq!(l.last().unwrap(), "99");
    }
}
