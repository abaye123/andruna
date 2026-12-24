//! `cargo xtask app-sweep`: installs and starts the open-source apps of
//! `tests/app-sweep/apps.toml` through a real sysd and records how far each
//! one gets (docs/plan/phase3/app-sweep.md).
//!
//! The steps, in order: the APK is fetched (pinned SHA-256, mirrors tried in
//! order), inspected and installed by sysd (andruna-pkg, dex2oat at
//! install), started with `StartPackage`, and then observed through sysd's
//! log: the host process says hello, `Application.onCreate`, the launcher
//! activity's `onResume`, the first frame of its window, and whether it is
//! still alive after the survival time. Every step that does not happen is
//! reported with the reason, never assumed.
//!
//! The manifest, the log parser and the report are plain code (tested on
//! every platform); talking to sysd is Windows only.

// Off Windows only the manifest and report code is used (by the tests).
#![cfg_attr(not(windows), allow(dead_code))]

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::util::{Context, Error, Result};

/// The apps file, relative to the repository root.
pub const APPS_FILE: &str = "tests/app-sweep/apps.toml";

/// The native section's apps file (`--native`, ADR 0112): apps that ship
/// native libraries.
pub const NATIVE_APPS_FILE: &str = "tests/app-sweep/native-apps.toml";

/// The hwui stage's libraries an install puts in the system root's `lib64`
/// (libhwui.so with the graphics JNI and what it links: libnativewindow's
/// `ANativeWindow_*`, libgui, libui). compat-scan reads the same files.
pub const GRAPHICS_LIBS: &[&str] = &[
    "libhwui.so",
    "libandruna_overlay.so",
    "libandruna_view.so",
    "libgui.so",
    "libui.so",
    "libnativewindow.so",
    "libnativedisplay.so",
];

/// Licenses accepted for sweep apps: OSI-approved, as SPDX identifiers.
pub const OSI_LICENSES: &[&str] = &[
    "Apache-2.0",
    "MIT",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "ISC",
    "0BSD",
    "Zlib",
    "MPL-2.0",
    "EPL-2.0",
    "GPL-2.0-only",
    "GPL-2.0-or-later",
    "GPL-3.0-only",
    "GPL-3.0-or-later",
    "LGPL-2.1-only",
    "LGPL-2.1-or-later",
    "LGPL-3.0-only",
    "LGPL-3.0-or-later",
    "AGPL-3.0-only",
    "AGPL-3.0-or-later",
    "EUPL-1.2",
];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub mirrors: Vec<String>,
    #[serde(rename = "app")]
    pub apps: Vec<App>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct App {
    pub package: String,
    pub name: String,
    pub version_name: String,
    pub version_code: u64,
    pub license: String,
    pub source: String,
    pub file: String,
    pub size: u64,
    pub sha256: String,
    pub min_sdk: u32,
    pub target_sdk: u32,
    pub abis: Vec<String>,
    pub permissions: Vec<String>,
    #[serde(default)]
    pub anti_features: Vec<String>,
    pub patterns: Vec<String>,
    pub why: String,
    /// The native section: the app's x86_64 libraries (file names); the
    /// report shows which of them its class loader opened in the run.
    #[serde(default)]
    pub native_libs: Vec<String>,
    /// The native section: the app's launcher activity is a NativeActivity.
    #[serde(default)]
    pub native_activity: bool,
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Self> {
        let m: Self = toml::from_str(text).context(|| APPS_FILE.to_string())?;
        m.check()?;
        Ok(m)
    }

    pub fn load(path: &Path) -> Result<Self> {
        let text =
            std::fs::read_to_string(path).context(|| format!("cannot read {}", path.display()))?;
        Self::parse(&text)
    }

    /// The rules every entry follows (see the file's header).
    fn check(&self) -> Result<()> {
        if self.mirrors.is_empty() {
            return Err(Error::msg("apps.toml: no mirrors"));
        }
        for m in &self.mirrors {
            if !m.starts_with("https://") || !m.ends_with('/') {
                return Err(Error::msg(format!(
                    "apps.toml: mirror `{m}` must be https and end with /"
                )));
            }
        }
        let mut seen = BTreeSet::new();
        for a in &self.apps {
            let bad = |what: &str| Err(Error::msg(format!("apps.toml: {}: {what}", a.package)));
            if !seen.insert(a.package.clone()) {
                return bad("listed twice");
            }
            // F-Droid names a build with a source suffix
            // <package>_<version_code>_<commit>.apk.
            let stem = format!("{}_{}", a.package, a.version_code);
            let suffix_ok = a
                .file
                .strip_prefix(&format!("{stem}_"))
                .and_then(|r| r.strip_suffix(".apk"))
                .is_some_and(|c| !c.is_empty() && c.bytes().all(|b| b.is_ascii_alphanumeric()));
            if a.file != format!("{stem}.apk") && !suffix_ok {
                return bad("file is not <package>_<version_code>[_<suffix>].apk");
            }
            if a.sha256.len() != 64 || !a.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
                return bad("sha256 is not 64 hex digits");
            }
            if a.sha256.bytes().any(|b| b.is_ascii_uppercase()) {
                return bad("sha256 must be lowercase");
            }
            if !OSI_LICENSES.contains(&a.license.as_str()) {
                return bad("license is not an OSI-approved SPDX identifier on the list");
            }
            if !a.source.starts_with("https://") {
                return bad("source is not an https URL");
            }
            if a.why.trim().is_empty() || a.patterns.is_empty() {
                return bad("needs patterns and why");
            }
        }
        Ok(())
    }
}

/// How far the sweep goes (`--stage`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    Install,
    Start,
    Resume,
    Window,
    Interact,
    Use,
}

impl Stage {
    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "install" => Self::Install,
            "start" => Self::Start,
            "resume" => Self::Resume,
            "window" => Self::Window,
            "interact" => Self::Interact,
            "use" => Self::Use,
            _ => {
                return Err(Error::msg(format!(
                    "--stage `{s}`: use install, start, resume, window, interact or use"
                )));
            }
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Install => "install",
            Self::Start => "start",
            Self::Resume => "resume",
            Self::Window => "window",
            Self::Interact => "interact",
            Self::Use => "use",
        }
    }
}

/// The steps of one app, in order, with the stage that attempts them.
pub const STEPS: &[(&str, &str, Stage)] = &[
    ("fetched", "Fetched", Stage::Install),
    ("inspected", "Inspected", Stage::Install),
    ("installed", "Installed", Stage::Install),
    ("compiled", "Compiled", Stage::Install),
    ("process_started", "Process", Stage::Start),
    ("application_created", "onCreate", Stage::Start),
    ("activity_resumed", "onResume", Stage::Resume),
    ("first_frame", "Frame", Stage::Window),
    ("survived", "Survived", Stage::Start),
    ("interacted", "Input", Stage::Interact),
    ("used", "Usable", Stage::Use),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// The step happened (seen, not assumed).
    Reached,
    /// The step was attempted and did not happen.
    Failed,
    /// An earlier step stopped the app, or what the step needs does not
    /// exist yet; `detail` says which.
    NotReached,
    /// Beyond the `--stage` of this run.
    NotAttempted,
}

#[derive(Clone, Debug, Serialize)]
pub struct StepResult {
    pub step: &'static str,
    pub status: Status,
    pub detail: String,
    /// Milliseconds from `StartPackage` (process and later steps) or the
    /// duration of the step (fetch, inspect, install).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ms: Option<f64>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Inspected {
    pub version_code: u64,
    pub version_name: String,
    pub label: String,
    pub min_sdk: u32,
    pub target_sdk: u32,
    pub signature_scheme: u8,
    pub native_abis: Vec<String>,
    pub selected_abi: String,
    pub permissions: Vec<String>,
    /// Where the APK differs from apps.toml.
    pub differences: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Missing {
    pub name: String,
    pub calls: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct Failure {
    /// The step where it happened.
    pub step: &'static str,
    /// `refused`, `crash:<kind>`, `exception`, `exit`, `error`.
    pub kind: String,
    pub summary: String,
    /// What stopped the app, as a key that is the same for every app it
    /// stops (`native <method>`, `not built: <method>`, `class <name>`,
    /// `service <name>`, `<exception class> at <frame>`), from the app's
    /// own log; see [`JavaCrash::blocker`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocker: Option<String>,
    /// The exception and its causes with their top frames, from the app's
    /// log.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub trace: Vec<String>,
    /// `cargo xtask symbolize` output for a native crash.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub symbolized: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct AppResult {
    pub package: String,
    pub name: String,
    pub version_name: String,
    pub version_code: u64,
    pub license: String,
    pub patterns: Vec<String>,
    pub steps: Vec<StepResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inspected: Option<Inspected>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_pid: Option<u32>,
    pub missing_functions: Vec<Missing>,
    /// Every distinct problem in the app's output ([`issues`]).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub issues: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_failure: Option<Failure>,
    /// The app's lines of sysd's log, relative to the output directory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log: Option<String>,
    /// The native section (`--native`): what happened to the app's native
    /// libraries.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeResult>,
}

/// The native libraries of one app (`--native`).
#[derive(Clone, Debug, Default, Serialize)]
pub struct NativeResult {
    /// The ABI sysd selected at install (`x86_64`, or `arm64-v8a` recorded
    /// for translation).
    pub abi: String,
    /// The libraries apps.toml expects the class loader to open.
    pub expected: Vec<String>,
    /// The libraries the class loader opened (libnativeloader's
    /// `Load <path> using class loader ns: ok`).
    pub loaded: Vec<String>,
    /// Failed loads: libnativeloader's errors and UnsatisfiedLinkError.
    pub errors: Vec<String>,
    pub native_activity: bool,
}

impl NativeResult {
    /// Reads the app's output lines.
    pub fn from_output(app: &App, abi: &str, out: &[&str]) -> Self {
        let mut n = Self {
            abi: abi.to_string(),
            expected: app.native_libs.clone(),
            native_activity: app.native_activity,
            ..Self::default()
        };
        for l in out {
            if l.contains("nativeloader")
                && let Some(i) = l.find("Load ")
            {
                let rest = &l[i + 5..];
                let path = rest.split(" using ").next().unwrap_or("");
                let file = path.rsplit('/').next().unwrap_or(path).to_string();
                if rest.trim_end().ends_with(": ok") {
                    if !n.loaded.contains(&file) {
                        n.loaded.push(file);
                    }
                } else if let Some((_, e)) = rest.split_once(": ") {
                    let e = format!("{file}: {}", e.trim_end());
                    if !n.errors.contains(&e) {
                        n.errors.push(e);
                    }
                }
            } else if let Some(i) = l.find("java.lang.UnsatisfiedLinkError")
                // A library that did not load, not a native method that is
                // not registered ("No implementation found for ...").
                && (l.contains("dlopen failed") || l.contains("couldn't find"))
            {
                let e = l[i..].trim().to_string();
                if !n.errors.contains(&e) {
                    n.errors.push(e);
                }
            }
        }
        n
    }

    /// The expected libraries the class loader did not open.
    pub fn missing(&self) -> Vec<&str> {
        self.expected
            .iter()
            .filter(|e| !self.loaded.contains(e))
            .map(String::as_str)
            .collect()
    }
}

impl AppResult {
    pub fn new(app: &App) -> Self {
        Self {
            package: app.package.clone(),
            name: app.name.clone(),
            version_name: app.version_name.clone(),
            version_code: app.version_code,
            license: app.license.clone(),
            patterns: app.patterns.clone(),
            steps: vec![],
            inspected: None,
            host_pid: None,
            missing_functions: vec![],
            issues: vec![],
            first_failure: None,
            log: None,
            native: None,
        }
    }

    pub fn step(&self, name: &str) -> Option<&StepResult> {
        self.steps.iter().find(|s| s.step == name)
    }

    pub fn reached(&self, name: &str) -> bool {
        self.step(name).is_some_and(|s| s.status == Status::Reached)
    }

    /// Records a step; the name must be one of [`STEPS`].
    pub fn set(&mut self, step: &'static str, status: Status, detail: impl Into<String>) {
        self.set_ms(step, status, detail, None);
    }

    pub fn set_ms(
        &mut self,
        step: &'static str,
        status: Status,
        detail: impl Into<String>,
        ms: Option<f64>,
    ) {
        debug_assert!(STEPS.iter().any(|s| s.0 == step), "unknown step {step}");
        let r = StepResult {
            step,
            status,
            detail: detail.into(),
            ms,
        };
        match self.steps.iter_mut().find(|s| s.step == step) {
            Some(s) => *s = r,
            None => self.steps.push(r),
        }
    }

    pub fn fail(&mut self, step: &'static str, kind: &str, summary: impl Into<String>) {
        if self.first_failure.is_none() {
            self.first_failure = Some(Failure {
                step,
                kind: kind.into(),
                summary: summary.into(),
                blocker: None,
                trace: vec![],
                symbolized: None,
            });
        }
    }

    /// Fills every step not recorded yet: beyond `stage` it was not
    /// attempted; otherwise it was not reached, for `reason`.
    pub fn finish(&mut self, stage: Stage, reason: &str) {
        for (name, _, needs) in STEPS {
            if self.step(name).is_some() {
                continue;
            }
            let (status, detail) = if *needs > stage {
                (
                    Status::NotAttempted,
                    format!("beyond --stage {}", stage.name()),
                )
            } else {
                (Status::NotReached, reason.to_string())
            };
            self.set(name, status, detail);
        }
        let order = |s: &StepResult| STEPS.iter().position(|x| x.0 == s.step).unwrap_or(99);
        self.steps.sort_by_key(order);
    }
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub generated: String,
    pub commit: String,
    pub arch: String,
    pub stage: Stage,
    pub survive_s: u64,
    pub runtime: String,
    /// The locales the apps ran with: the fixed list, or `system` (the
    /// PC's languages).
    pub locales: String,
    pub apps: Vec<AppResult>,
}

impl Report {
    pub fn markdown(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(s, "# App sweep results\n");
        let _ = writeln!(
            s,
            "Commit `{}`, {}, `--stage {}`, survival time {} s, {}. Runtime: {}. Locales: {}.\n",
            self.commit,
            self.arch,
            self.stage.name(),
            self.survive_s,
            self.generated,
            self.runtime,
            self.locales
        );
        s.push_str("| App | Version | License |");
        for (_, title, _) in STEPS {
            let _ = write!(s, " {title} |");
        }
        s.push_str(" To onResume | Missing functions | First failure |\n|---|---|---|");
        for _ in STEPS {
            s.push_str("---|");
        }
        s.push_str("---|---|---|\n");
        for a in &self.apps {
            let _ = write!(
                s,
                "| {} (`{}`) | {} | {} |",
                md(&a.name),
                a.package,
                md(&a.version_name),
                a.license
            );
            for (name, _, _) in STEPS {
                let cell = match a.step(name).map(|x| x.status) {
                    Some(Status::Reached) => "yes",
                    Some(Status::Failed) => "**no**",
                    Some(Status::NotReached) => "not reached",
                    Some(Status::NotAttempted) | None => "not run",
                };
                let _ = write!(s, " {cell} |");
            }
            match a
                .step("activity_resumed")
                .filter(|x| x.status == Status::Reached)
                .and_then(|x| x.ms)
            {
                Some(ms) => {
                    let _ = write!(s, " {ms:.0} ms |");
                }
                None => s.push_str(" - |"),
            }
            let missing: u64 = a.missing_functions.iter().map(|m| m.calls).sum();
            let _ = write!(s, " {} ({} calls) |", a.missing_functions.len(), missing);
            match &a.first_failure {
                Some(f) => {
                    let what = f.blocker.as_deref().unwrap_or(&f.summary);
                    let _ = writeln!(s, " {}: {} |", f.step, md(&short(what, 160)));
                }
                None => s.push_str(" - |\n"),
            }
        }
        // What stopped the apps, most common first.
        let mut blockers: Vec<(String, Vec<&str>)> = vec![];
        for a in &self.apps {
            let Some(f) = &a.first_failure else {
                continue;
            };
            let key = format!(
                "{} ({})",
                f.blocker.clone().unwrap_or_else(|| short(&f.summary, 160)),
                f.step
            );
            match blockers.iter_mut().find(|b| b.0 == key) {
                Some(b) => b.1.push(&a.name),
                None => blockers.push((key, vec![&a.name])),
            }
        }
        // Every problem seen, by how many apps it touches.
        let mut all: Vec<(String, Vec<&str>)> = vec![];
        for a in &self.apps {
            for i in &a.issues {
                match all.iter_mut().find(|b| &b.0 == i) {
                    Some(b) => b.1.push(&a.name),
                    None => all.push((i.clone(), vec![&a.name])),
                }
            }
        }
        if !all.is_empty() {
            all.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then(a.0.cmp(&b.0)));
            s.push_str("\n## Every problem seen, fatal or not\n\n| Apps | Problem | Which |\n|---|---|---|\n");
            for (k, apps) in &all {
                let _ = writeln!(
                    s,
                    "| {} | {} | {} |",
                    apps.len(),
                    md(k),
                    md(&apps.join(", "))
                );
            }
        }
        if !blockers.is_empty() {
            blockers.sort_by(|a, b| b.1.len().cmp(&a.1.len()));
            s.push_str(
                "\n## First failures by cause\n\n| Apps | Cause (step) | Which |\n|---|---|---|\n",
            );
            for (k, apps) in &blockers {
                let _ = writeln!(
                    s,
                    "| {} | {} | {} |",
                    apps.len(),
                    md(k),
                    md(&apps.join(", "))
                );
            }
        }
        let native: Vec<(&AppResult, &NativeResult)> = self
            .apps
            .iter()
            .filter_map(|a| a.native.as_ref().map(|n| (a, n)))
            .collect();
        if !native.is_empty() {
            s.push_str(
                "\n## Native libraries\n\n| App | ABI | Opened by the class loader | Not opened | Errors |\n|---|---|---|---|---|\n",
            );
            for (a, n) in native {
                let list = |v: Vec<&str>| {
                    if v.is_empty() {
                        "-".to_string()
                    } else {
                        v.join(", ")
                    }
                };
                let _ = writeln!(
                    s,
                    "| {}{} | {} | {} | {} | {} |",
                    md(&a.name),
                    if n.native_activity {
                        " (NativeActivity)"
                    } else {
                        ""
                    },
                    if n.abi.is_empty() { "-" } else { &n.abi },
                    md(&list(n.loaded.iter().map(String::as_str).collect())),
                    md(&list(n.missing())),
                    md(&short(
                        &list(n.errors.iter().map(String::as_str).collect()),
                        300
                    ))
                );
            }
        }
        s.push_str("\n## Details\n");
        for a in &self.apps {
            let _ = writeln!(s, "\n### {} {}\n", md(&a.name), md(&a.version_name));
            for st in &a.steps {
                let ms = st.ms.map(|m| format!(" ({m:.0} ms)")).unwrap_or_default();
                let _ = writeln!(
                    s,
                    "- {}: {}{}{}",
                    st.step,
                    status_word(st.status),
                    ms,
                    if st.detail.is_empty() {
                        String::new()
                    } else {
                        format!(" - {}", md(&short(&st.detail, 400)))
                    }
                );
            }
            if let Some(i) = &a.inspected
                && !i.differences.is_empty()
            {
                let _ = writeln!(
                    s,
                    "- differences from apps.toml: {}",
                    md(&i.differences.join("; "))
                );
            }
            if !a.missing_functions.is_empty() {
                let top: Vec<String> = a
                    .missing_functions
                    .iter()
                    .take(5)
                    .map(|m| format!("`{}` x{}", m.name, m.calls))
                    .collect();
                let _ = writeln!(s, "- missing functions (top 5): {}", top.join(", "));
            }
            if let Some(f) = &a.first_failure
                && !f.trace.is_empty()
            {
                let _ = writeln!(s, "- exception:\n\n```\n{}\n```", f.trace.join("\n"));
            }
            if let Some(f) = &a.first_failure
                && let Some(sym) = &f.symbolized
            {
                let _ = writeln!(s, "- symbolized:\n\n```\n{}\n```", sym.trim_end());
            }
        }
        s
    }
}

fn status_word(s: Status) -> &'static str {
    match s {
        Status::Reached => "reached",
        Status::Failed => "failed",
        Status::NotReached => "not reached",
        Status::NotAttempted => "not attempted",
    }
}

/// Escapes text for a Markdown table cell.
fn md(s: &str) -> String {
    s.replace('|', "\\|").replace('\n', " ")
}

fn short(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut t: String = s.chars().take(max).collect();
    t.push_str("...");
    t
}

/// One line of sysd's log (logfmt, `crates/andruna-sysd/src/log.rs`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogLine {
    pub raw: String,
    pub fields: Vec<(String, String)>,
}

impl LogLine {
    /// The last value of `key`: sysd writes its own `pid` first and the
    /// event's `pid` field after it.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.fields
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    pub fn event(&self) -> &str {
        self.fields
            .iter()
            .find(|(k, _)| k == "event")
            .map_or("", |(_, v)| v.as_str())
    }

    pub fn pid(&self) -> Option<u32> {
        self.get("pid").and_then(|p| p.parse().ok())
    }

    /// Milliseconds since the Unix epoch of `ts`.
    pub fn time_ms(&self) -> Option<i64> {
        parse_ts_ms(self.get("ts")?)
    }
}

/// Parses one logfmt line: `key=value` pairs, values bare or quoted with
/// `\"`, `\\`, `\n`, `\r`, `\t` and `\u{..}` escapes.
pub fn parse_logfmt(line: &str) -> Option<LogLine> {
    let mut fields = vec![];
    let mut it = line.trim_end_matches(['\r', '\n']).chars().peekable();
    loop {
        while it.peek() == Some(&' ') {
            it.next();
        }
        if it.peek().is_none() {
            break;
        }
        let mut key = String::new();
        loop {
            match it.next() {
                Some('=') => break,
                Some(' ') | None => return None,
                Some(c) => key.push(c),
            }
        }
        let mut value = String::new();
        if it.peek() == Some(&'"') {
            it.next();
            loop {
                match it.next()? {
                    '"' => break,
                    '\\' => match it.next()? {
                        'n' => value.push('\n'),
                        'r' => value.push('\r'),
                        't' => value.push('\t'),
                        'u' => {
                            if it.next()? != '{' {
                                return None;
                            }
                            let mut hex = String::new();
                            loop {
                                match it.next()? {
                                    '}' => break,
                                    c => hex.push(c),
                                }
                            }
                            value.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                        }
                        c => value.push(c),
                    },
                    c => value.push(c),
                }
            }
        } else {
            while let Some(&c) = it.peek() {
                if c == ' ' {
                    break;
                }
                value.push(c);
                it.next();
            }
        }
        fields.push((key, value));
    }
    if fields.is_empty() {
        return None;
    }
    Some(LogLine {
        raw: line.trim_end_matches(['\r', '\n']).to_string(),
        fields,
    })
}

/// `2026-11-27T10:00:00.123Z` as milliseconds since the Unix epoch.
pub fn parse_ts_ms(ts: &str) -> Option<i64> {
    let ts = ts.strip_suffix('Z')?;
    let (date, time) = ts.split_once('T')?;
    let mut d = date.split('-').map(|x| x.parse::<i64>().ok());
    let (y, m, day) = (d.next()??, d.next()??, d.next()??);
    let (hms, frac) = time.split_once('.').unwrap_or((time, "0"));
    let mut t = hms.split(':').map(|x| x.parse::<i64>().ok());
    let (hh, mm, ss) = (t.next()??, t.next()??, t.next()??);
    let frac_ms: i64 = format!("{frac:0<3}")[..3].parse().ok()?;
    // Days from the civil date (proleptic Gregorian).
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(((days * 24 + hh) * 60 + mm) * 60_000 + ss * 1000 + frac_ms)
}

/// Event log tags of Android's activity lifecycle
/// (frameworks/base/core/java/android/app/EventLogTags.logtags), written by
/// the app's own Activity after the callback returned.
pub const EVENT_ON_CREATE: u32 = 30057;
pub const EVENT_ON_RESUME: u32 = 30022;

/// One record of the app's event log as andruna-linker writes it with
/// `ANDRUNA_LOG_EVENTS=1`: `I/event(<tid>): <tag> [<values>]`.
pub fn parse_event_line(text: &str) -> Option<(u32, Vec<String>)> {
    let rest = text.strip_prefix("I/event(")?;
    let (_, rest) = rest.split_once("): ")?;
    let (tag, values) = rest.split_once(' ').unwrap_or((rest, ""));
    let tag = tag.parse().ok()?;
    let values = values.trim();
    let values = values
        .strip_prefix('[')
        .and_then(|v| v.strip_suffix(']'))
        .unwrap_or(values);
    Some((tag, values.split(',').map(String::from).collect()))
}

/// A Java exception that ended the app: the uncaught exception handler's
/// report (`E/AndroidRuntime: FATAL EXCEPTION`) in the app's output.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JavaCrash {
    /// The thread named in the report.
    pub thread: String,
    /// The exception and each `Caused by:`, in order: the header line
    /// (`<class>: <message>`) and its frames (`a.b.C.m(File.java:1)`).
    pub throwables: Vec<(String, Vec<String>)>,
}

impl JavaCrash {
    /// The innermost cause: what actually failed.
    pub fn root(&self) -> Option<&(String, Vec<String>)> {
        self.throwables.last()
    }

    /// The exception class of a header line.
    fn class_of(header: &str) -> &str {
        header.split(':').next().unwrap_or(header).trim()
    }

    /// The key of what stopped the app, the same for every app it stops:
    /// a native method without an implementation, a method the framework
    /// build did not build, a class that is not there, a system service
    /// that is not registered, else the root exception class and the
    /// first frame it was thrown from.
    pub fn blocker(&self) -> String {
        for (h, _) in self.throwables.iter().rev() {
            let class = Self::class_of(h);
            let msg = h.split_once(": ").map_or("", |x| x.1).trim();
            if class == "java.lang.UnsatisfiedLinkError"
                && let Some(m) = msg.strip_prefix("No implementation found for ")
            {
                let m = m.split(" (tried").next().unwrap_or(m);
                return format!("native {m}");
            }
            if let Some(i) = msg.find("Andruna: not built: ") {
                return format!("not built: {}", &msg[i + "Andruna: not built: ".len()..]);
            }
            if matches!(
                class,
                "java.lang.NoClassDefFoundError" | "java.lang.ClassNotFoundException"
            ) {
                let name = msg.split_whitespace().next().unwrap_or(msg);
                return format!(
                    "class {}",
                    name.trim_start_matches('L')
                        .trim_end_matches(';')
                        .replace('/', ".")
                );
            }
            if class == "android.os.ServiceManager$ServiceNotFoundException" {
                return format!(
                    "service {}",
                    msg.trim_start_matches("No service published for: ")
                );
            }
        }
        match self.root() {
            Some((h, frames)) => match frames.first() {
                Some(f) => format!("{} at {}", Self::class_of(h), frame_method(f)),
                None => Self::class_of(h).to_string(),
            },
            None => "an exception".into(),
        }
    }

    /// One line: the root cause with its first frames.
    pub fn summary(&self) -> String {
        let Some((h, frames)) = self.root() else {
            return String::new();
        };
        let mut s = h.clone();
        if !frames.is_empty() {
            s.push_str(" at ");
            s.push_str(
                &frames
                    .iter()
                    .take(3)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(" < "),
            );
        }
        s
    }

    /// The trace kept in the report: each throwable with up to `n` frames.
    pub fn trace(&self, n: usize) -> Vec<String> {
        let mut v = vec![];
        for (i, (h, frames)) in self.throwables.iter().enumerate() {
            v.push(if i == 0 {
                h.clone()
            } else {
                format!("Caused by: {h}")
            });
            for f in frames.iter().take(n) {
                v.push(format!("    at {f}"));
            }
            if frames.len() > n {
                v.push(format!("    ... {} more", frames.len() - n));
            }
        }
        v
    }
}

/// `a.b.C.m` of a frame `a.b.C.m(File.java:1)`.
fn frame_method(f: &str) -> &str {
    f.split('(').next().unwrap_or(f)
}

/// Parses the `AndroidRuntime` report of an uncaught exception out of the
/// app's output lines (`E/AndroidRuntime(<tid>): ...`); the first report
/// counts.
pub fn parse_java_crash(lines: &[&str]) -> Option<JavaCrash> {
    let body = |l: &str| -> Option<String> {
        let rest = l.strip_prefix("E/AndroidRuntime(")?;
        Some(rest.split_once("): ")?.1.to_string())
    };
    let start = lines
        .iter()
        .position(|l| body(l).is_some_and(|b| b.starts_with("FATAL EXCEPTION")))?;
    let mut c = JavaCrash {
        thread: body(lines[start])
            .unwrap_or_default()
            .trim_start_matches("FATAL EXCEPTION:")
            .trim()
            .to_string(),
        throwables: vec![],
    };
    for l in &lines[start + 1..] {
        let Some(b) = body(l) else {
            continue;
        };
        if b.starts_with("FATAL EXCEPTION") {
            break;
        }
        let t = b.trim();
        if t.starts_with("Process: ") || t.is_empty() {
            continue;
        }
        if let Some(f) = t.strip_prefix("at ") {
            if let Some(last) = c.throwables.last_mut() {
                last.1.push(f.to_string());
            }
        } else if t.starts_with("... ") && t.ends_with(" more") {
            continue;
        } else if let Some(h) = t.strip_prefix("Caused by: ") {
            c.throwables.push((h.to_string(), vec![]));
        } else if c.throwables.is_empty() {
            c.throwables.push((t.to_string(), vec![]));
        } else if let Some(last) = c.throwables.last_mut()
            && last.1.is_empty()
        {
            // A message over several lines.
            last.0.push(' ');
            last.0.push_str(t);
        }
    }
    (!c.throwables.is_empty()).then_some(c)
}

/// Every distinct problem an app's output names, fatal or not, as keys that
/// are the same across apps: `native <method>`, `library <name>`,
/// `not built: <method>`, `class <name>`, `service <name>`. A run can then
/// fix all of them at once instead of one first failure per app.
pub fn issues(lines: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    let mut add = |k: String| {
        if !out.contains(&k) {
            out.push(k);
        }
    };
    for l in lines {
        if let Some(i) = l.find("No implementation found for ") {
            let m = &l[i + "No implementation found for ".len()..];
            add(format!(
                "native {}",
                m.split(" (tried").next().unwrap_or(m).trim()
            ));
        }
        if let Some(i) = l.find("dlopen failed: library \"") {
            let m = &l[i + "dlopen failed: library \"".len()..];
            add(format!("library {}", m.split('"').next().unwrap_or(m)));
        }
        if let Some(i) = l.find("Andruna: not built: ") {
            add(format!(
                "not built: {}",
                l[i + "Andruna: not built: ".len()..].trim()
            ));
        }
        if let Some(i) = l.find("No service published for: ") {
            let m = l[i + "No service published for: ".len()..].trim();
            add(format!(
                "service {}",
                m.split_whitespace().next().unwrap_or(m)
            ));
        }
        for e in [
            "java.lang.ClassNotFoundException: ",
            "java.lang.NoClassDefFoundError: ",
        ] {
            if let Some(i) = l.find(e) {
                let m = l[i + e.len()..].trim();
                let name = m.split_whitespace().next().unwrap_or(m);
                add(format!(
                    "class {}",
                    name.trim_start_matches('L')
                        .trim_end_matches(';')
                        .replace('/', ".")
                ));
            }
        }
    }
    out
}

/// What sysd's log says about one start of a package.
#[derive(Debug, Default)]
pub struct Observation {
    pub created: Option<LogLine>,
    pub hello: Option<LogLine>,
    pub running: Option<LogLine>,
    pub refused: Option<String>,
    pub start_failed: Option<String>,
    pub attached: Option<LogLine>,
    pub created_app: Option<LogLine>,
    pub resumed: Option<LogLine>,
    pub launch_failed: Option<String>,
    pub first_frame: Option<LogLine>,
    pub window_opened: Option<LogLine>,
    pub crashed: Option<LogLine>,
    pub exited: Option<LogLine>,
    /// The activity's onCreate and onResume records of the app's event log
    /// (written after the callback returned), with the activity's class.
    pub activity_created_event: Option<(LogLine, String)>,
    pub resumed_event: Option<(LogLine, String)>,
    /// The uncaught exception report of the app's output.
    pub java_crash: Option<JavaCrash>,
    /// Every distinct problem in the app's output.
    pub issues: Vec<String>,
    /// When the harness sent StartPackage (ms since the Unix epoch); step
    /// times are measured from it, else from `host_created`.
    pub t0_ms: Option<i64>,
    pub pid: Option<u32>,
    /// Every line of the package (after the start).
    pub lines: Vec<LogLine>,
}

impl Observation {
    /// Reads the lines of `package` from `lines` (oldest first), from the
    /// last start of the package on (its last `host_created`, or the last
    /// refused start when no host was created), so that an earlier start in
    /// the same log does not count.
    pub fn from_lines(package: &str, lines: &[LogLine]) -> Self {
        let mine: Vec<&LogLine> = lines
            .iter()
            .filter(|l| l.get("package") == Some(package))
            .collect();
        let start = mine
            .iter()
            .rposition(|l| l.event() == "host_created")
            .or_else(|| {
                mine.iter().rposition(|l| {
                    matches!(l.event(), "host_start_failed" | "start_package_refused")
                })
            })
            .unwrap_or(mine.len());
        let mut o = Self::default();
        for l in &mine[start..] {
            let first = |slot: &mut Option<LogLine>| {
                if slot.is_none() {
                    *slot = Some((*l).clone());
                }
            };
            match l.event() {
                "host_created" => {
                    first(&mut o.created);
                    o.pid = o.pid.or(l.pid());
                }
                "host_hello" => first(&mut o.hello),
                "host_running" => first(&mut o.running),
                "host_refused" => {
                    if o.refused.is_none() {
                        o.refused = l.get("message").map(String::from);
                    }
                }
                "host_start_failed" | "start_package_refused" => {
                    if o.start_failed.is_none() {
                        o.start_failed = l
                            .get("error")
                            .or(l.get("reason"))
                            .or(l.get("message"))
                            .map(String::from);
                    }
                }
                "app_attached" => first(&mut o.attached),
                "application_created" => first(&mut o.created_app),
                "activity_resumed" => first(&mut o.resumed),
                "launch_failed" => {
                    if o.launch_failed.is_none() {
                        o.launch_failed = l.get("reason").map(String::from);
                    }
                }
                "first_frame" => first(&mut o.first_frame),
                "task_window_opened" => first(&mut o.window_opened),
                "app_crashed" => first(&mut o.crashed),
                "host_exited" => first(&mut o.exited),
                "app_output" => {
                    if let Some((tag, v)) = l.get("line").and_then(parse_event_line) {
                        let class = v.get(1).cloned().unwrap_or_default();
                        let slot = match tag {
                            EVENT_ON_CREATE => Some(&mut o.activity_created_event),
                            EVENT_ON_RESUME => Some(&mut o.resumed_event),
                            _ => None,
                        };
                        if let Some(slot) = slot
                            && slot.is_none()
                        {
                            *slot = Some(((*l).clone(), class));
                        }
                    }
                }
                _ => {}
            }
            o.lines.push((*l).clone());
        }
        let out: Vec<&str> = o
            .lines
            .iter()
            .filter(|l| l.event() == "app_output")
            .filter_map(|l| l.get("line"))
            .collect();
        o.java_crash = parse_java_crash(&out);
        o.issues = issues(&out);
        o
    }

    /// The activity's onResume: reported by the system server
    /// (`activity_resumed`, after the window was added) or recorded by the
    /// app's Activity in its event log (`wm_on_resume_called`, right after
    /// onResume returned). The line and a description.
    pub fn resumed_any(&self) -> Option<(&LogLine, String)> {
        if let Some(l) = &self.resumed {
            return Some((l, l.get("component").unwrap_or("").to_string()));
        }
        self.resumed_event.as_ref().map(|(l, c)| {
            (
                l,
                format!("{c} (wm_on_resume_called in the app's event log)"),
            )
        })
    }

    /// The lines of a native crash report (andruna-linker frames).
    pub fn has_native_frames(&self) -> bool {
        self.lines.iter().any(|l| {
            l.event() == "app_output"
                && l.get("line")
                    .is_some_and(|t| t.contains("[andruna-linker]") && t.contains('#'))
        })
    }

    /// Milliseconds from StartPackage (or, without it, from the start of
    /// the host) to `l`.
    pub fn since_created(&self, l: &LogLine) -> Option<f64> {
        let a = match self.t0_ms {
            Some(t) => t,
            None => self.created.as_ref()?.time_ms()?,
        };
        Some((l.time_ms()? - a) as f64)
    }
}

/// Reads `sysd.log` and its rotated files (`sysd.<n>.log`), oldest first.
pub fn read_logs(dir: &Path) -> Vec<LogLine> {
    let mut out = vec![];
    for n in (0..=4).rev() {
        let p = if n == 0 {
            dir.join("sysd.log")
        } else {
            dir.join(format!("sysd.{n}.log"))
        };
        if let Ok(bytes) = std::fs::read(&p) {
            for line in String::from_utf8_lossy(&bytes).lines() {
                if let Some(l) = parse_logfmt(line) {
                    out.push(l);
                }
            }
        }
    }
    out
}

/// Fills the start steps of `r` from an observation. `alive_for` is how
/// long the harness watched the host after the start; `survive` the time
/// the app must stay up.
pub fn record_start(
    r: &mut AppResult,
    o: &Observation,
    start_error: Option<&str>,
    alive_for: std::time::Duration,
    survive: std::time::Duration,
    stage: Stage,
) {
    let ms = |l: &Option<LogLine>| l.as_ref().and_then(|l| o.since_created(l));
    r.host_pid = o.pid;
    r.issues = o.issues.clone();
    let refusal = o
        .refused
        .clone()
        .or(o.start_failed.clone())
        .or(start_error.map(String::from));
    // Process.
    match (&o.created, &o.hello) {
        (Some(c), Some(_)) => {
            let detail = format!(
                "andruna-app pid {} in its AppContainer{}",
                c.pid().unwrap_or(0),
                if o.running.is_some() {
                    ", runtime running"
                } else {
                    ""
                }
            );
            r.set_ms("process_started", Status::Reached, detail, ms(&o.hello));
        }
        (Some(c), None) => {
            r.set(
                "process_started",
                Status::Failed,
                format!(
                    "host pid {} created but never said hello{}",
                    c.pid().unwrap_or(0),
                    refusal
                        .as_deref()
                        .map(|m| format!(": {m}"))
                        .unwrap_or_default()
                ),
            );
            r.fail(
                "process_started",
                "error",
                refusal.clone().unwrap_or("no hello".into()),
            );
        }
        (None, _) => {
            let why = refusal
                .clone()
                .unwrap_or_else(|| "no host_created in sysd's log".into());
            r.set("process_started", Status::Failed, why.clone());
            r.fail("process_started", "error", why);
        }
    }
    let crash = o.crashed.as_ref().map(|c| {
        (
            c.get("kind").unwrap_or("Other").to_string(),
            c.get("summary").unwrap_or("").to_string(),
        )
    });
    let exit = o.exited.as_ref().map(|e| {
        format!(
            "the host exited with code {} after {} ms",
            e.get("code").unwrap_or("?"),
            e.get("run_ms").unwrap_or("?")
        )
    });
    // Why the later steps did not happen, in order of precedence.
    let stopper = if let Some(m) = &o.refused {
        Some(("refused", format!("the host refused the start: {m}")))
    } else if let Some(j) = &o.java_crash {
        Some(("exception", format!("uncaught exception: {}", j.summary())))
    } else if let Some((k, s)) = &crash {
        Some(("crash", format!("crashed ({k}): {s}")))
    } else if let Some(m) = &o.launch_failed {
        Some(("refused", format!("the launch failed: {m}")))
    } else if let Some(m) = &o.start_failed {
        Some(("refused", format!("start failed: {m}")))
    } else if let Some(m) = start_error {
        Some(("refused", format!("StartPackage: {m}")))
    } else {
        exit.clone().map(|e| ("exit", e))
    };
    if let Some((kind, why)) = &stopper {
        // The first step the app did not reach.
        let app_created = o.created_app.is_some()
            || o.activity_created_event.is_some()
            || o.resumed_any().is_some();
        let step = if !r.reached("process_started") {
            "process_started"
        } else if !app_created {
            "application_created"
        } else if o.resumed_any().is_none() {
            "activity_resumed"
        } else if stage >= Stage::Window && o.first_frame.is_none() {
            "first_frame"
        } else {
            "survived"
        };
        let kind = match (*kind, &crash) {
            ("crash", Some((k, _))) => format!("crash:{k}"),
            (k, _) => k.to_string(),
        };
        r.fail(step, &kind, why.clone());
        if kind == "exception"
            && let (Some(f), Some(j)) = (r.first_failure.as_mut(), &o.java_crash)
        {
            f.blocker = Some(j.blocker());
            f.trace = j.trace(8);
        }
    }
    let reason = |default: &str| {
        stopper
            .as_ref()
            .map(|(_, w)| w.clone())
            .unwrap_or_else(|| default.to_string())
    };
    // Application.onCreate: reported by the system server, or implied by
    // onResume of an activity of the same process.
    if let Some(l) = &o.created_app {
        r.set_ms(
            "application_created",
            Status::Reached,
            "",
            o.since_created(l),
        );
    } else if let Some((l, c)) = &o.activity_created_event {
        r.set_ms(
            "application_created",
            Status::Reached,
            format!("implied by the onCreate of {c} (wm_on_create_called)"),
            o.since_created(l),
        );
    } else if let Some((l, _)) = o.resumed_any() {
        r.set_ms(
            "application_created",
            Status::Reached,
            "implied by onResume",
            o.since_created(l),
        );
    } else if r.reached("process_started") {
        let detail = if o.attached.is_some() {
            reason("attached to the system server; no onCreate report")
        } else {
            reason(
                "no framework start in this runtime (no app_attached or application_created in the log)",
            )
        };
        r.set("application_created", Status::NotReached, detail);
    }
    if stage >= Stage::Resume {
        if let Some((l, what)) = o.resumed_any() {
            r.set_ms(
                "activity_resumed",
                Status::Reached,
                what,
                o.since_created(l),
            );
        } else if r.reached("process_started") {
            let mut d = reason("no activity_resumed for the package in sysd's log");
            if let Some((_, c)) = &o.activity_created_event {
                d = format!("{c}.onCreate returned; {d}");
            }
            r.set("activity_resumed", Status::NotReached, d);
        }
    }
    if stage >= Stage::Window {
        if let Some(l) = &o.first_frame {
            r.set_ms(
                "first_frame",
                Status::Reached,
                format!(
                    "{}x{}",
                    l.get("width").unwrap_or("?"),
                    l.get("height").unwrap_or("?")
                ),
                o.since_created(l),
            );
        } else if r.reached("process_started") {
            let mut d = reason("no first_frame from the app's surface in sysd's log");
            if o.window_opened.is_some() {
                d.push_str(" (sysd opened the task window with its splash)");
            }
            r.set("first_frame", Status::NotReached, d);
        }
    }
    if r.reached("process_started") {
        if o.exited.is_some() || crash.is_some() || o.refused.is_some() {
            r.set("survived", Status::Failed, reason("the host ended"));
        } else if alive_for >= survive {
            r.set(
                "survived",
                Status::Reached,
                format!("alive {} s after the start", alive_for.as_secs()),
            );
        } else {
            r.set(
                "survived",
                Status::NotReached,
                format!("watched for {} s only", alive_for.as_secs()),
            );
        }
    }
}

/// Options of `cargo xtask app-sweep`.
#[derive(Debug)]
pub struct Options {
    pub apps: Vec<String>,
    pub stage: Stage,
    pub arch: crate::build_cmd::Arch,
    pub out: PathBuf,
    pub cache: PathBuf,
    /// A directory with andruna-sysd.exe, andruna-app.exe and art\ (an
    /// installed Andruna or a staged one); staged from the build when not
    /// given.
    pub runtime: Option<PathBuf>,
    pub bin_dir: Option<PathBuf>,
    pub art_root: Option<PathBuf>,
    pub survive: std::time::Duration,
    pub timeout: std::time::Duration,
    pub keep_installed: bool,
    /// The locales the apps run with (`ANDRUNA_TEST_LOCALES` of sysd,
    /// comma-separated tags such as `en-US`); `None` follows the PC's
    /// languages, as the product does. See [`default_locales`].
    pub locales: Option<String>,
    /// Fail the command when an app does not reach every step of this
    /// stage.
    pub require: Option<Stage>,
    /// The native section: tests/app-sweep/native-apps.toml, with the
    /// apps' libnativeloader lines (ANDRUNA_LOG_PRIORITY=I) read back.
    pub native: bool,
}

/// The locales of a sweep without `--locale`: the scripts of the use
/// stage look for the apps' English text and their left-to-right places,
/// so that stage runs the apps in `en-US` on every PC; the other stages
/// follow the PC's languages, as the product does.
pub fn default_locales(stage: Stage) -> Option<String> {
    (stage == Stage::Use).then(|| "en-US".to_string())
}

/// `--locale`: `system` for the PC's languages, else the fixed list.
pub fn parse_locales(v: &str) -> Result<Option<String>> {
    let v = v.trim();
    if v.eq_ignore_ascii_case("system") {
        return Ok(None);
    }
    let ok = !v.is_empty()
        && v.split(',').all(|t| {
            let t = t.trim();
            !t.is_empty() && t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        });
    if !ok {
        return Err(Error::msg(format!(
            "--locale `{v}`: use `system` or comma-separated locale tags such as en-US"
        )));
    }
    Ok(Some(v.to_string()))
}

/// The steps an app must reach for `--require <stage>`.
pub fn required_steps(stage: Stage) -> Vec<&'static str> {
    let mut v = vec!["fetched", "inspected", "installed", "compiled"];
    if stage >= Stage::Start {
        v.push("process_started");
    }
    if stage >= Stage::Resume {
        v.extend(["application_created", "activity_resumed"]);
    }
    if stage >= Stage::Window {
        v.extend(["first_frame", "survived"]);
    }
    if stage >= Stage::Interact {
        v.push("interacted");
    }
    if stage >= Stage::Use {
        v.push("used");
    }
    v
}

/// The `lParam` of a posted `WM_KEYDOWN` or `WM_KEYUP` for `scan` (set 1,
/// `0xE0xx` for an extended key): a repeat count of 1, the scan code's low
/// byte in bits 16-23, bit 24 for an extended key, and bits 30 and 31 for
/// a release, as Windows reports keys.
pub fn key_lparam(scan: u16, down: bool) -> isize {
    let mut l = 1isize | (((scan & 0xFF) as isize) << 16);
    if scan & 0xFF00 == 0xE000 {
        l |= 1 << 24;
    }
    if !down {
        l |= (1 << 30) | (1 << 31);
    }
    l
}

/// Compares what sysd read from the APK with apps.toml.
pub fn differences(app: &App, i: &Inspected, package: &str) -> Vec<String> {
    let mut d = vec![];
    if package != app.package {
        d.push(format!("package {package}"));
    }
    if i.version_code != app.version_code {
        d.push(format!("version code {}", i.version_code));
    }
    if i.version_name != app.version_name {
        d.push(format!("version name {}", i.version_name));
    }
    if i.min_sdk != app.min_sdk {
        d.push(format!("min SDK {}", i.min_sdk));
    }
    if i.target_sdk != app.target_sdk {
        d.push(format!("target SDK {}", i.target_sdk));
    }
    let set = |v: &[String]| v.iter().cloned().collect::<BTreeSet<_>>();
    if set(&i.native_abis) != set(&app.abis) {
        d.push(format!("native ABIs {:?}", i.native_abis));
    }
    let (have, want) = (set(&i.permissions), set(&app.permissions));
    for p in have.difference(&want) {
        d.push(format!("permission {p} not in apps.toml"));
    }
    for p in want.difference(&have) {
        d.push(format!("permission {p} not in the APK"));
    }
    d
}

pub fn run(o: &Options) -> Result<()> {
    let file = if o.native {
        NATIVE_APPS_FILE
    } else {
        APPS_FILE
    };
    let manifest = Manifest::load(&crate::util::repo_root().join(file))?;
    let mut apps: Vec<App> = manifest.apps.clone();
    if !o.apps.is_empty() {
        for want in &o.apps {
            if !apps.iter().any(|a| &a.package == want) {
                return Err(Error::msg(format!("--app {want}: not in {file}")));
            }
        }
        apps.retain(|a| o.apps.contains(&a.package));
    }
    imp::run(o, &manifest, &apps)
}

// --- the runtime directory's staging ------------------------------------------
//
// The runtime directory is kept between runs (its boot images take minutes
// to make), so staging makes each part of it the same as its source: new
// and changed files are copied, and files the source no longer has are
// removed (a stale library there would shadow the system's own).

/// Copies `from` to `to` unless `to` has the same size and is not older.
/// True when it copied.
fn copy_if_changed(from: &Path, to: &Path) -> Result<bool> {
    let a = std::fs::metadata(from)?;
    if let Ok(b) = std::fs::metadata(to)
        && a.len() == b.len()
        && b.modified().ok() >= a.modified().ok()
    {
        return Ok(false);
    }
    std::fs::copy(from, to).context(|| format!("cannot copy {}", from.display()))?;
    Ok(true)
}

/// Removes `path`, a file or a directory tree.
fn remove_path(path: &Path) -> Result<()> {
    let r = if std::fs::symlink_metadata(path)?.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    r.context(|| format!("cannot remove {}", path.display()))
}

/// Makes the tree `to` a copy of `from`: copies new and changed files and
/// removes what `from` does not have, except the paths (relative to `to`)
/// `keep` accepts. True when anything was copied or removed.
fn sync_tree(from: &Path, to: &Path, keep: &dyn Fn(&Path) -> bool) -> Result<bool> {
    fn walk(from: &Path, to: &Path, rel: &Path, keep: &dyn Fn(&Path) -> bool) -> Result<bool> {
        std::fs::create_dir_all(to)?;
        let mut changed = false;
        let mut names = std::collections::HashSet::new();
        for e in std::fs::read_dir(from).context(|| format!("cannot read {}", from.display()))? {
            let e = e?;
            let name = e.file_name();
            let (p, q, r) = (e.path(), to.join(&name), rel.join(&name));
            if e.file_type()?.is_dir() {
                if q.is_file() {
                    remove_path(&q)?;
                }
                changed |= walk(&p, &q, &r, keep)?;
            } else {
                if q.is_dir() {
                    remove_path(&q)?;
                }
                changed |= copy_if_changed(&p, &q)?;
            }
            names.insert(name);
        }
        for e in std::fs::read_dir(to)? {
            let e = e?;
            if !names.contains(&e.file_name()) && !keep(&rel.join(e.file_name())) {
                remove_path(&e.path())?;
                changed = true;
            }
        }
        Ok(changed)
    }
    walk(from, to, Path::new(""), keep)
}

/// Makes the directory `to` hold the files of `from` with extension `ext`,
/// and nothing else.
fn sync_files(from: &Path, to: &Path, ext: &str) -> Result<()> {
    std::fs::create_dir_all(to)?;
    let mut names = std::collections::HashSet::new();
    for e in std::fs::read_dir(from).context(|| format!("cannot read {}", from.display()))? {
        let e = e?;
        if e.file_type()?.is_file() && e.path().extension().is_some_and(|x| x == ext) {
            copy_if_changed(&e.path(), &to.join(e.file_name()))?;
            names.insert(e.file_name());
        }
    }
    for e in std::fs::read_dir(to)? {
        let e = e?;
        if !names.contains(&e.file_name()) {
            remove_path(&e.path())?;
        }
    }
    Ok(())
}

/// A boot image file prepare_runtime makes in the runtime's ART root:
/// `javalib/<isa>/boot*` or `framework/<isa>/boot-framework*` (.art,
/// .oat, .vdex), or the `<isa>` directory holding them.
fn generated_boot_image(rel: &Path) -> bool {
    let parts: Vec<&str> = rel.iter().filter_map(|c| c.to_str()).collect();
    if let [dir, isa] = parts[..] {
        return matches!(dir, "javalib" | "framework") && matches!(isa, "x86_64" | "arm64");
    }
    let [dir, _isa, name] = parts[..] else {
        return false;
    };
    let ext = Path::new(name).extension().and_then(|e| e.to_str());
    matches!(ext, Some("art" | "oat" | "vdex"))
        && ((dir == "javalib" && name.starts_with("boot"))
            || (dir == "framework" && name.starts_with("boot-framework")))
}

/// Removes the boot images made in the runtime's ART root `art_dst` that
/// the source ART root `art` does not have (they are made again from the
/// changed jars).
fn remove_generated_boot_images(art: &Path, art_dst: &Path) -> Result<()> {
    for dir in ["javalib", "framework"] {
        let Ok(isas) = std::fs::read_dir(art_dst.join(dir)) else {
            continue;
        };
        for isa in isas.flatten() {
            let Ok(files) = std::fs::read_dir(isa.path()) else {
                continue;
            };
            for f in files.flatten() {
                let rel = Path::new(dir).join(isa.file_name()).join(f.file_name());
                if generated_boot_image(&rel) && !art.join(&rel).exists() {
                    remove_path(&f.path())?;
                }
            }
        }
    }
    Ok(())
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    pub fn run(_: &Options, _: &Manifest, _: &[App]) -> Result<()> {
        Err(Error::msg("app-sweep runs on Windows only"))
    }
}

/// Fetches the pinned APKs of apps.toml and native-apps.toml into
/// `cache` (verified copies are kept); their paths.
#[cfg(windows)]
pub fn fetch_pinned(root: &Path, cache: &Path) -> Result<Vec<PathBuf>> {
    std::fs::create_dir_all(cache)?;
    let mut out = Vec::new();
    for f in [APPS_FILE, NATIVE_APPS_FILE] {
        let text = std::fs::read_to_string(root.join(f)).context(|| f.to_string())?;
        let m = Manifest::parse(&text)?;
        for app in &m.apps {
            let (p, _) = imp::fetch(app, &m.mirrors, cache)?;
            out.push(p);
        }
    }
    Ok(out)
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    use andruna_ipc::{Client, CompileStatus, Endpoint, Request, Response};

    use crate::util;

    /// The sysd instance the sweep runs (its own pipe and mutex): one per
    /// data root, so sweeps of other worktrees do not meet.
    fn instance(root: &Path) -> String {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        root.hash(&mut h);
        format!("app-sweep-{:08x}", h.finish() as u32)
    }
    /// The system server's package in sysd's log (ADR 0051).
    const SYSTEM_PACKAGE: &str = "android";

    struct Sysd {
        child: Child,
        client: Client,
        endpoint: Endpoint,
        root: PathBuf,
    }

    impl Sysd {
        fn start(runtime: &Path, root: &Path, native: bool, locales: Option<&str>) -> Result<Self> {
            let exe = runtime.join("andruna-sysd.exe");
            let instance = instance(root);
            let endpoint = Endpoint::for_current_user(&instance)?;
            if Client::connect(&endpoint, Duration::from_millis(200)).is_ok() {
                return Err(Error::msg(format!(
                    "a sysd already serves the `{instance}` instance; end it first (a stale andruna-sysd process)"
                )));
            }
            let mut cmd = Command::new(&exe);
            // A fixed locale list (development and test roots only, which
            // the sweep's is): the system server, the apps and sysd's own
            // UI take it in place of the PC's languages.
            match locales {
                Some(l) => cmd.env("ANDRUNA_TEST_LOCALES", l),
                None => cmd.env_remove("ANDRUNA_TEST_LOCALES"),
            };
            let child = cmd
                .args(["--instance", instance.as_str(), "--root"])
                .arg(root)
                .args(["--idle-timeout-ms", "3600000"])
                // The apps' lifecycle records (andruna-linker writes the
                // event log with ANDRUNA_LOG_EVENTS=1): onCreate and onResume
                // of an activity whose window cannot be added yet.
                // More entries from the harness's own ANDRUNA_APP_ENV (for
                // example RUST_BACKTRACE=1 or ANDRUNA_LOG_PRIORITY=I).
                // The native section reads libnativeloader's info lines.
                .env("ANDRUNA_APP_ENV", {
                    let base = if native {
                        "ANDRUNA_LOG_EVENTS=1;ANDRUNA_LOG_PRIORITY=I"
                    } else {
                        "ANDRUNA_LOG_EVENTS=1"
                    };
                    match std::env::var("ANDRUNA_APP_ENV") {
                        Ok(more) if !more.is_empty() => format!("{base};{more}"),
                        _ => base.to_string(),
                    }
                })
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .context(|| format!("cannot start {}", exe.display()))?;
            let client = Client::connect(&endpoint, Duration::from_secs(30))
                .map_err(|e| Error::msg(format!("sysd did not answer: {e}")))?;
            // sysd answers on its pipe before Binder, servicemanager and the
            // framework are set up; a start before its `ready` event runs
            // without the framework. Wait for it.
            let until = Instant::now() + Duration::from_secs(120);
            while !read_logs(&root.join("logs"))
                .iter()
                .any(|l| l.event() == "ready")
            {
                if Instant::now() > until {
                    return Err(Error::msg("sysd logged no `ready` in 120 s"));
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            // A sysd that predates ANDRUNA_TEST_LOCALES runs the apps in the
            // PC's languages; the scripts' failures would not say why.
            if let Some(l) = locales
                && !read_logs(&root.join("logs"))
                    .iter()
                    .any(|line| line.event() == "locales_fixed")
            {
                return Err(Error::msg(format!(
                    "sysd did not fix the locales to `{l}` (no `locales_fixed` in its log; a sysd without ANDRUNA_TEST_LOCALES?); pass --locale system to run in the PC's languages"
                )));
            }
            Ok(Self {
                child,
                client,
                endpoint,
                root: root.to_path_buf(),
            })
        }

        fn request(&mut self, req: &Request) -> Result<Response> {
            match self.client.request(req) {
                Ok(r) => Ok(r),
                Err(_) => {
                    // A dropped connection: connect again once.
                    self.client = Client::connect(&self.endpoint, Duration::from_secs(10))
                        .map_err(|e| Error::msg(format!("sysd: {e}")))?;
                    self.client
                        .request(req)
                        .map_err(|e| Error::msg(format!("sysd: {e}")))
                }
            }
        }

        fn logs(&self) -> Vec<LogLine> {
            read_logs(&self.root.join("logs"))
        }

        fn stop(mut self) {
            // The hosts are in sysd's kill-on-close job and end with it.
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    /// Puts this process into a kill-on-close job: every process the sweep
    /// starts (sysd, and what sysd starts) is in it and ends when the sweep
    /// ends, however it ends. The job handle is kept open for the life of
    /// the process on purpose.
    fn contain_children() {
        use windows::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };
        use windows::Win32::System::Threading::GetCurrentProcess;
        // SAFETY: an unnamed job whose handle is never closed (it lives as
        // long as this process); the info struct is fully initialized; the
        // current-process pseudo handle is always valid.
        let ok = unsafe {
            CreateJobObjectW(None, windows::core::PCWSTR::null()).and_then(|job| {
                let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const std::ffi::c_void,
                    std::mem::size_of_val(&info) as u32,
                )?;
                AssignProcessToJobObject(job, GetCurrentProcess())
            })
        };
        if let Err(e) = ok {
            println!("app-sweep: no kill-on-close job ({e}); processes may outlive the sweep");
        }
    }

    pub fn run(o: &Options, manifest: &Manifest, apps: &[App]) -> Result<()> {
        contain_children();
        // Window sizes and pictures in physical pixels: a scaled display
        // otherwise gives this process the logical client size, and
        // PrintWindow then cuts the window's picture to it.
        // SAFETY: no pointers; it only changes this process's DPI mode.
        let _ = unsafe {
            windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
                windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            )
        };
        std::fs::create_dir_all(&o.out)?;
        std::fs::create_dir_all(&o.cache)?;
        let runtime = match &o.runtime {
            Some(r) => std::path::absolute(r)?,
            None => stage_runtime(o)?,
        };
        let root = o.out.join("root");
        util::remove_dir_all_if_exists(&root)?;
        std::fs::create_dir_all(&root)?;
        let root = std::path::absolute(&root)?;
        prepare_runtime(&runtime, &root)?;
        let logs_out = o.out.join("logs");
        std::fs::create_dir_all(&logs_out)?;

        println!(
            "app-sweep: {} app(s), --stage {}, locales {}",
            apps.len(),
            o.stage.name(),
            o.locales.as_deref().unwrap_or("system")
        );
        let mut sysd = Sysd::start(&runtime, &root, o.native, o.locales.as_deref())?;
        let mut results = vec![];
        for app in apps {
            println!("app-sweep: {} {}", app.package, app.version_name);
            let r = sweep_one(&mut sysd, o, manifest, app, &logs_out);
            print_summary(&r);
            results.push(r);
        }
        sysd.stop();

        let report = Report {
            generated: utc_now(),
            commit: util::output(Command::new("git").args(["rev-parse", "--short=12", "HEAD"]))
                .unwrap_or_else(|_| "unknown".into()),
            arch: o.arch.name().into(),
            stage: o.stage,
            survive_s: o.survive.as_secs(),
            runtime: runtime.display().to_string(),
            locales: o.locales.clone().unwrap_or_else(|| "system".into()),
            apps: results,
        };
        let json = serde_json::to_string_pretty(&report).map_err(|e| Error::msg(e.to_string()))?;
        std::fs::write(o.out.join("results.json"), json + "\n")?;
        std::fs::write(o.out.join("results.md"), report.markdown())?;
        println!(
            "app-sweep: wrote {} and results.md",
            o.out.join("results.json").display()
        );
        if let Some(req) = o.require {
            let mut short = vec![];
            for a in &report.apps {
                for s in required_steps(req) {
                    if !a.reached(s) {
                        short.push(format!("{} ({s})", a.package));
                        break;
                    }
                }
            }
            if !short.is_empty() {
                return Err(Error::msg(format!(
                    "--require {}: not reached by {}",
                    req.name(),
                    short.join(", ")
                )));
            }
        }
        Ok(())
    }

    fn print_summary(r: &AppResult) {
        let mut line = String::new();
        for s in &r.steps {
            let mark = match s.status {
                Status::Reached => "+",
                Status::Failed => "!",
                Status::NotReached => "-",
                Status::NotAttempted => ".",
            };
            let _ = write!(line, " {mark}{}", s.step);
        }
        println!("  {line}");
        if let Some(f) = &r.first_failure {
            println!("  first failure at {}: {}", f.step, short(&f.summary, 300));
        }
    }

    fn sweep_one(
        sysd: &mut Sysd,
        o: &Options,
        manifest: &Manifest,
        app: &App,
        logs_out: &Path,
    ) -> AppResult {
        let mut r = AppResult::new(app);
        let t = Instant::now();
        let apk = match fetch(app, &manifest.mirrors, &o.cache) {
            Ok((p, from)) => {
                r.set_ms("fetched", Status::Reached, from, Some(ms(t)));
                p
            }
            Err(e) => {
                r.set("fetched", Status::Failed, e.to_string());
                r.fail("fetched", "error", e.to_string());
                r.finish(o.stage, "the APK could not be fetched");
                return r;
            }
        };
        let apk = std::path::absolute(&apk).unwrap_or(apk);
        let paths = vec![apk.display().to_string()];

        let t = Instant::now();
        match sysd.request(&Request::InspectPackage {
            paths: paths.clone(),
            locale: "en".into(),
        }) {
            Ok(Response::PackageDetails(d)) => {
                let mut i = Inspected {
                    version_code: d.version_code,
                    version_name: d.version_name.clone(),
                    label: d.label.clone(),
                    min_sdk: d.min_sdk,
                    target_sdk: d.target_sdk,
                    signature_scheme: d.signature_scheme,
                    native_abis: d.native_abis.clone(),
                    selected_abi: d.selected_abi.clone(),
                    permissions: d.permissions.clone(),
                    differences: vec![],
                };
                i.differences = differences(app, &i, &d.package);
                let detail = format!(
                    "label \"{}\", signature scheme v{}, SDK {}/{}",
                    d.label, d.signature_scheme, d.min_sdk, d.target_sdk
                );
                r.set_ms("inspected", Status::Reached, detail, Some(ms(t)));
                r.inspected = Some(i);
            }
            other => {
                let e = describe(other);
                r.set("inspected", Status::Failed, e.clone());
                r.fail("inspected", "error", e);
                r.finish(o.stage, "sysd did not accept the APK");
                return r;
            }
        }

        let t = Instant::now();
        match sysd.request(&Request::InstallPackage { paths }) {
            Ok(Response::Installed(out)) => {
                r.set_ms(
                    "installed",
                    Status::Reached,
                    format!("{} Start menu shortcut(s) in the test root", out.shortcuts),
                    Some(ms(t)),
                );
                match out.compile {
                    CompileStatus::Compiled => r.set("compiled", Status::Reached, "dex2oat"),
                    c => {
                        let what = format!("{c:?}: {}", out.compile_message);
                        r.set("compiled", Status::Failed, what.clone());
                        r.fail("compiled", "error", what);
                    }
                }
            }
            other => {
                let e = describe(other);
                r.set("installed", Status::Failed, e.clone());
                r.fail("installed", "error", e);
                r.finish(o.stage, "the install failed");
                return r;
            }
        }

        if o.stage >= Stage::Start {
            start_and_watch(sysd, o, app, &mut r, logs_out);
        }

        if let Ok(Response::MissingFunctions { entries, .. }) =
            sysd.request(&Request::GetMissingFunctions {
                package: app.package.clone(),
            })
        {
            r.missing_functions = entries
                .into_iter()
                .map(|m| Missing {
                    name: m.name,
                    calls: m.calls,
                })
                .collect();
        }

        if !o.keep_installed {
            match sysd.request(&Request::UninstallPackage {
                package: app.package.clone(),
                keep_data: false,
            }) {
                Ok(Response::Uninstalled) => {}
                other => println!("  uninstall: {}", describe(other)),
            }
        }
        r.finish(o.stage, "an earlier step did not complete");
        r
    }

    fn start_and_watch(
        sysd: &mut Sysd,
        o: &Options,
        app: &App,
        r: &mut AppResult,
        logs_out: &Path,
    ) {
        let t0 = Instant::now();
        let t0_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .ok();
        let started = sysd.request(&Request::StartPackage {
            package: app.package.clone(),
        });
        let (start_error, started_pid) = match started {
            Ok(Response::Started { pid, .. }) => (None, Some(pid)),
            other => (Some(describe(other)), None),
        };
        // Watch the log until the host ended or the steps of the stage were
        // seen and the survival time passed (or the time limit).
        let deadline = t0 + o.timeout.max(o.survive);
        let mut obs;
        // The interaction (stage interact): when it was done (ms since the
        // epoch) and what it did, or why it could not be done.
        let mut interaction: Option<(i64, std::result::Result<String, String>)> = None;
        // The script of the use stage: what it did, or where it stopped.
        let mut used: Option<std::result::Result<String, String>> = None;
        loop {
            obs = Observation::from_lines(&app.package, &sysd.logs());
            obs.t0_ms = t0_ms;
            let ended = obs.exited.is_some()
                || (started_pid.is_none() && obs.refused.is_some())
                || (started_pid.is_none()
                    && obs.created.is_none()
                    && t0.elapsed() > Duration::from_secs(5));
            let seen = match o.stage {
                Stage::Install | Stage::Start => true,
                Stage::Resume => obs.resumed_any().is_some(),
                Stage::Window => obs.first_frame.is_some(),
                Stage::Interact | Stage::Use => obs.first_frame.is_some() && interaction.is_some(),
            };
            // 1.5 s after the first frame, the input of the smoke run.
            if o.stage >= Stage::Interact
                && interaction.is_none()
                && !ended
                && let Some(ff) = obs.first_frame.as_ref().and_then(LogLine::time_ms)
                && now_ms() >= ff + 1500
            {
                let at = now_ms();
                // The view hierarchy before the input, for the scripts.
                if let Ok(Response::Views { text }) = sysd.request(&Request::DumpViews {
                    package: app.package.clone(),
                }) {
                    let _ =
                        std::fs::write(logs_out.join(format!("{}.views.txt", app.package)), text);
                }
                if o.stage == Stage::Use {
                    used = Some(run_script(sysd, app, logs_out));
                    interaction = Some((at, Ok("the app's script (see used)".into())));
                } else {
                    interaction = Some((at, input_smoke(sysd.child.id())));
                }
            }
            if ended || (seen && t0.elapsed() >= o.survive) || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        let alive_for = t0.elapsed();
        if obs.pid.is_none() {
            obs.pid = started_pid;
        }
        record_start(
            r,
            &obs,
            start_error.as_deref(),
            alive_for,
            o.survive,
            o.stage,
        );
        if o.stage >= Stage::Interact {
            record_interaction(r, &obs, interaction.as_ref());
        }
        if o.stage >= Stage::Use {
            record_use(r, app, &obs, used.as_ref());
        }

        // The system server's lines while this app ran (its view of the
        // launch, missing methods, the crash report); an exit of the system
        // server is part of the failure.
        let since = t0_ms.unwrap_or(0) - 1000;
        let server: Vec<LogLine> = sysd
            .logs()
            .into_iter()
            .filter(|l| l.get("package") == Some(SYSTEM_PACKAGE))
            .filter(|l| l.time_ms().is_some_and(|t| t >= since))
            .collect();
        if let Some(e) = server.iter().find(|l| l.event() == "host_exited")
            && let Some(f) = r.first_failure.as_mut()
        {
            let _ = write!(
                f.summary,
                " (the system server exited with code {} during this start)",
                e.get("code").unwrap_or("?")
            );
        }
        let server_lines: String = server.iter().map(|l| format!("{}\n", l.raw)).collect();
        let _ = std::fs::write(
            logs_out.join(format!("{}.system-server.log", app.package)),
            server_lines,
        );

        if o.native {
            let out: Vec<&str> = obs
                .lines
                .iter()
                .filter(|l| l.event() == "app_output")
                .filter_map(|l| l.get("line"))
                .collect();
            let abi = r
                .inspected
                .as_ref()
                .map(|i| i.selected_abi.clone())
                .unwrap_or_default();
            r.native = Some(NativeResult::from_output(app, &abi, &out));
        }

        // A native crash: symbolize the app's lines.
        let lines: String = obs.lines.iter().map(|l| format!("{}\n", l.raw)).collect();
        let log_file = logs_out.join(format!("{}.log", app.package));
        if std::fs::write(&log_file, &lines).is_ok() {
            r.log = Some(format!("logs/{}.log", app.package));
        }
        let native = obs
            .crashed
            .as_ref()
            .is_some_and(|c| c.get("kind") == Some("NativeFault"))
            || obs.has_native_frames();
        if native && let Some(f) = r.first_failure.as_mut() {
            f.symbolized = Some(
                match crate::symbols::symbolize(&log_file, &crate::symbols::default_archives()) {
                    Ok(s) => s,
                    Err(e) => format!("symbolize failed: {e}"),
                },
            );
        }

        // End the app if it still runs (the harness stops it; this is not
        // a crash of the app and is not counted as one).
        if obs.exited.is_none()
            && let Some(pid) = obs.pid
        {
            let _ = Command::new("taskkill")
                .args(["/F", "/PID", &pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let until = Instant::now() + Duration::from_secs(15);
            while Instant::now() < until {
                let o2 = Observation::from_lines(&app.package, &sysd.logs());
                if o2.exited.is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }

    fn now_ms() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    }

    /// The visible top-level window of sysd's process with the largest
    /// client area: the app's task window (one app runs at a time).
    fn task_window(sysd_pid: u32) -> Option<windows::Win32::Foundation::HWND> {
        use windows::Win32::Foundation::{HWND, LPARAM, RECT};
        use windows::Win32::UI::WindowsAndMessaging::{
            EnumWindows, GetClientRect, GetWindowThreadProcessId, IsWindowVisible,
        };
        use windows::core::BOOL;
        struct Find {
            pid: u32,
            best: Option<(HWND, i64)>,
        }
        unsafe extern "system" fn each(h: HWND, l: LPARAM) -> BOOL {
            // SAFETY: `l` is the `Find` passed to EnumWindows below, alive
            // for the call.
            let f = unsafe { &mut *(l.0 as *mut Find) };
            let mut pid = 0u32;
            // SAFETY: `h` is a window handle EnumWindows gave; the out
            // pointers are valid locals.
            unsafe {
                GetWindowThreadProcessId(h, Some(&mut pid));
                if pid == f.pid && IsWindowVisible(h).as_bool() {
                    let mut r = RECT::default();
                    if GetClientRect(h, &mut r).is_ok() {
                        let area = i64::from(r.right - r.left) * i64::from(r.bottom - r.top);
                        if area > 0 && f.best.is_none_or(|(_, a)| area > a) {
                            f.best = Some((h, area));
                        }
                    }
                }
            }
            BOOL(1)
        }
        let mut f = Find {
            pid: sysd_pid,
            best: None,
        };
        // SAFETY: the callback only reads and writes `f`, which outlives the
        // call.
        let _ = unsafe { EnumWindows(Some(each), LPARAM(&mut f as *mut Find as isize)) };
        f.best.map(|(h, _)| h)
    }

    /// The task window's client area as pixels (PrintWindow with the
    /// window's full content, which includes its swap chain), or None when
    /// Windows gives nothing (all black: the content is not captured).
    fn window_pixels(sysd_pid: u32) -> Option<Vec<u8>> {
        window_shot(sysd_pid).map(|s| s.0)
    }

    /// [window_pixels] with the width and height (top-down BGRA rows).
    fn window_shot(sysd_pid: u32) -> Option<(Vec<u8>, i32, i32)> {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleBitmap, CreateCompatibleDC,
            DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, SelectObject,
        };
        use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
        use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
        const PW_CLIENTONLY: u32 = 1;
        const PW_RENDERFULLCONTENT: u32 = 2;
        let h = task_window(sysd_pid)?;
        let mut r = RECT::default();
        // SAFETY: GDI calls on a live window with locals as out parameters;
        // every object made here is released before returning.
        unsafe {
            GetClientRect(h, &mut r).ok()?;
            let (w, ht) = (r.right - r.left, r.bottom - r.top);
            if w <= 0 || ht <= 0 {
                return None;
            }
            let wdc = GetDC(Some(h));
            let mdc = CreateCompatibleDC(Some(wdc));
            let bmp = CreateCompatibleBitmap(wdc, w, ht);
            let old = SelectObject(mdc, bmp.into());
            let ok = PrintWindow(
                h,
                mdc,
                PRINT_WINDOW_FLAGS(PW_CLIENTONLY | PW_RENDERFULLCONTENT),
            )
            .as_bool();
            let mut info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -ht,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut px = vec![0u8; (w * ht * 4) as usize];
            let lines = GetDIBits(
                mdc,
                bmp,
                0,
                ht as u32,
                Some(px.as_mut_ptr().cast()),
                &mut info,
                DIB_RGB_COLORS,
            );
            SelectObject(mdc, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(mdc);
            ReleaseDC(Some(h), wdc);
            if !ok || lines == 0 || px.chunks(4).all(|p| p[0] == 0 && p[1] == 0 && p[2] == 0) {
                return None;
            }
            Some((px, w, ht))
        }
    }

    /// Writes top-down BGRA pixels as a 32-bit BMP file.
    fn write_bmp(path: &Path, px: &[u8], w: i32, h: i32) {
        let mut b = Vec::with_capacity(54 + px.len());
        b.extend_from_slice(b"BM");
        b.extend_from_slice(&(54 + px.len() as u32).to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&54u32.to_le_bytes());
        b.extend_from_slice(&40u32.to_le_bytes());
        b.extend_from_slice(&w.to_le_bytes());
        b.extend_from_slice(&(-h).to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&32u16.to_le_bytes());
        b.extend_from_slice(&[0u8; 24]);
        b.extend_from_slice(px);
        let _ = std::fs::write(path, b);
    }

    /// The smoke input of the interact stage, through Windows' input stack
    /// to the task window: a tap in the middle of the window with a
    /// synthetic touch screen (only when Windows puts the task window under
    /// that point; the harness never touches another window), then the
    /// text "andruna" as the characters a keyboard produces (`WM_CHAR`,
    /// which the window turns into text input). Returns what was done.
    fn input_smoke(sysd_pid: u32) -> std::result::Result<String, String> {
        use windows::Win32::Foundation::{LPARAM, POINT, RECT, WPARAM};
        use windows::Win32::Graphics::Gdi::ClientToScreen;
        use windows::Win32::UI::Controls::{
            CreateSyntheticPointerDevice, DestroySyntheticPointerDevice, POINTER_FEEDBACK_NONE,
            POINTER_TYPE_INFO, POINTER_TYPE_INFO_0,
        };
        use windows::Win32::UI::Input::Pointer::*;
        use windows::Win32::UI::WindowsAndMessaging::{
            GA_ROOT, GetAncestor, GetClientRect, PT_TOUCH, PostMessageW, SetForegroundWindow,
            TOUCH_MASK_CONTACTAREA, TOUCH_MASK_PRESSURE, WindowFromPoint,
        };
        const WM_CHAR: u32 = 0x102;
        let Some(h) = task_window(sysd_pid) else {
            return Err("no visible task window of sysd".into());
        };
        let mut r = RECT::default();
        // SAFETY: `h` is a live window of sysd; `r` is a valid local.
        unsafe { GetClientRect(h, &mut r) }.map_err(|e| e.to_string())?;
        let mut pt = POINT {
            x: (r.right - r.left) / 2,
            y: (r.bottom - r.top) / 2,
        };
        let mut done = vec![];
        let before = window_pixels(sysd_pid);
        // SAFETY: `pt` is a valid local; `h` a live window.
        let under = unsafe {
            let _ = ClientToScreen(h, &mut pt);
            // Windows lets the process that sent the last input event bring
            // a window to the front: F24 (bound to nothing) down and up.
            {
                use windows::Win32::UI::Input::KeyboardAndMouse::{
                    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VK_F24,
                };
                let key = |flags| INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VK_F24,
                            dwFlags: flags,
                            ..Default::default()
                        },
                    },
                };
                let _ = SendInput(
                    &[key(Default::default()), key(KEYEVENTF_KEYUP)],
                    size_of::<INPUT>() as i32,
                );
            }
            let _ = SetForegroundWindow(h);
            std::thread::sleep(Duration::from_millis(300));
            GetAncestor(WindowFromPoint(pt), GA_ROOT)
        };
        if under == h {
            // SAFETY: no pointers; the device is destroyed below.
            match unsafe { CreateSyntheticPointerDevice(PT_TOUCH, 1, POINTER_FEEDBACK_NONE) } {
                Err(e) => done.push(format!("no tap (synthetic touch unavailable: {e})")),
                Ok(dev) => {
                    let frame = |flags: POINTER_FLAGS, at: POINT| {
                        let touch = POINTER_TOUCH_INFO {
                            pointerInfo: POINTER_INFO {
                                pointerType: PT_TOUCH,
                                pointerId: 1,
                                pointerFlags: flags,
                                ptPixelLocation: at,
                                ..Default::default()
                            },
                            touchMask: TOUCH_MASK_CONTACTAREA | TOUCH_MASK_PRESSURE,
                            rcContact: RECT {
                                left: at.x - 4,
                                top: at.y - 4,
                                right: at.x + 4,
                                bottom: at.y + 4,
                            },
                            pressure: 512,
                            ..Default::default()
                        };
                        let info = POINTER_TYPE_INFO {
                            r#type: PT_TOUCH,
                            Anonymous: POINTER_TYPE_INFO_0 { touchInfo: touch },
                        };
                        // SAFETY: a live device and one initialized entry.
                        unsafe { InjectSyntheticPointerInput(dev, &[info]) }
                    };
                    let down = POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT;
                    let moving =
                        POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT;
                    // A tap in the middle, then a stroke across the lower
                    // middle (what a drawing app draws, a list scrolls).
                    let w = r.right - r.left;
                    let y = (r.bottom - r.top) / 8;
                    let at = |dx: i32| POINT {
                        x: pt.x + dx,
                        y: pt.y + y,
                    };
                    let tapped = frame(down, pt)
                        .and_then(|_| {
                            std::thread::sleep(Duration::from_millis(80));
                            frame(POINTER_FLAG_UP, pt)
                        })
                        .and_then(|_| {
                            std::thread::sleep(Duration::from_millis(600));
                            frame(down, at(-w / 5))?;
                            for i in 1..=10 {
                                std::thread::sleep(Duration::from_millis(16));
                                frame(moving, at(-w / 5 + i * w / 25))?;
                            }
                            frame(POINTER_FLAG_UP, at(w / 5))
                        });
                    // SAFETY: created above, destroyed once.
                    unsafe { DestroySyntheticPointerDevice(dev) };
                    match tapped {
                        Ok(()) => done.push(format!(
                            "tapped the window's middle and drew a stroke below it ({}x{} client)",
                            r.right - r.left,
                            r.bottom - r.top
                        )),
                        Err(e) => done.push(format!("no tap (injection refused: {e})")),
                    }
                }
            }
        } else {
            done.push("no tap (the task window is not under its middle: not in front)".into());
        }
        std::thread::sleep(Duration::from_millis(800));
        let text = "andruna";
        for c in text.chars() {
            // SAFETY: posting to a window of another process of this user;
            // plain values.
            unsafe { PostMessageW(Some(h), WM_CHAR, WPARAM(c as usize), LPARAM(1)) }
                .map_err(|e| e.to_string())?;
            std::thread::sleep(Duration::from_millis(40));
        }
        done.push(format!("typed \"{text}\""));
        std::thread::sleep(Duration::from_millis(1500));
        let after = window_pixels(sysd_pid);
        done.push(match (before, after) {
            (Some(b), Some(a)) if a != b => {
                let changed = a
                    .chunks(4)
                    .zip(b.chunks(4))
                    .filter(|(x, y)| x[..3] != y[..3])
                    .count();
                format!(
                    "the window's content changed ({changed} of {} pixels)",
                    a.len() / 4
                )
            }
            (Some(_), Some(_)) => "the window's content did not change".into(),
            _ => "the window's content could not be captured".into(),
        });
        Ok(done.join(", "))
    }
    /// The interacted step: the input was delivered and the app is still
    /// alive; whether it drew again after the input is in the detail
    /// (sysd's task_frames).
    fn record_interaction(
        r: &mut AppResult,
        o: &Observation,
        i: Option<&(i64, std::result::Result<String, String>)>,
    ) {
        match i {
            None => {
                if r.step("interacted").is_none() || r.reached("first_frame") {
                    r.set(
                        "interacted",
                        Status::NotReached,
                        "the app ended or drew no frame before the input",
                    );
                }
            }
            Some((_, Err(e))) => r.set("interacted", Status::Failed, e.clone()),
            Some((at, Ok(what))) => {
                let ended = o.exited.is_some() || o.crashed.is_some() || o.java_crash.is_some();
                let _ = at;
                let detail = format!(
                    "{what}; {}",
                    if ended {
                        "the app ended after the input"
                    } else {
                        "the app is still running"
                    }
                );
                let status = if ended {
                    Status::Failed
                } else {
                    Status::Reached
                };
                if ended {
                    r.fail("interacted", "exit", detail.clone());
                }
                r.set("interacted", status, detail);
            }
        }
    }
    /// The task window's handle of sysd's process.
    fn post_chars(sysd_pid: u32, text: &str) -> std::result::Result<(), String> {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
        let h = task_window(sysd_pid).ok_or("no task window")?;
        for u in text.encode_utf16() {
            // SAFETY: posting plain values to a window of this user.
            unsafe { PostMessageW(Some(h), 0x102, WPARAM(u as usize), LPARAM(1)) }
                .map_err(|e| e.to_string())?;
            std::thread::sleep(Duration::from_millis(30));
        }
        Ok(())
    }

    /// Types `text` as a keyboard does: each character's key (with Shift
    /// when the keyboard layout needs it) down and up, which the app gets
    /// as key events through its key character map. A character the
    /// layout has no plain or shifted key for goes as text ([post_chars]).
    fn post_typed(sysd_pid: u32, text: &str) -> std::result::Result<(), String> {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            MAP_VIRTUAL_KEY_TYPE, MapVirtualKeyW, VkKeyScanW,
        };
        const VK_SHIFT: (u16, u16) = (0x10, 0x2A);
        for u in text.encode_utf16() {
            // SAFETY: plain value queries of the keyboard layout.
            let r = unsafe { VkKeyScanW(u) };
            let (vk, mods) = ((r & 0xFF) as u16, (r >> 8) & 0xFF);
            if r == -1 || mods & !1 != 0 {
                post_chars(sysd_pid, &String::from_utf16_lossy(&[u]))?;
                continue;
            }
            // SAFETY: as above.
            let scan = unsafe { MapVirtualKeyW(vk as u32, MAP_VIRTUAL_KEY_TYPE(0)) } as u16;
            post_key_mod(sysd_pid, vk, scan, (mods & 1 != 0).then_some(VK_SHIFT))?;
            std::thread::sleep(Duration::from_millis(30));
        }
        Ok(())
    }

    /// A key down and up posted to the task window (as the keyboard's
    /// messages arrive), with Ctrl held when `ctrl`.
    fn post_key(sysd_pid: u32, vk: u16, scan: u16, ctrl: bool) -> std::result::Result<(), String> {
        const VK_CONTROL: (u16, u16) = (0x11, 0x1D);
        post_key_mod(sysd_pid, vk, scan, ctrl.then_some(VK_CONTROL))
    }

    /// A key down and up posted to the task window, with the modifier key
    /// `held` (virtual key, scan code) down around it.
    fn post_key_mod(
        sysd_pid: u32,
        vk: u16,
        scan: u16,
        held: Option<(u16, u16)>,
    ) -> std::result::Result<(), String> {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
        const WM_KEYDOWN: u32 = 0x100;
        const WM_KEYUP: u32 = 0x101;
        let h = task_window(sysd_pid).ok_or("no task window")?;
        let lp = |scan: u16, down: bool| LPARAM(super::key_lparam(scan, down));
        let post = |msg, vk: u16, l| {
            // SAFETY: posting plain values to a window of this user.
            unsafe { PostMessageW(Some(h), msg, WPARAM(vk as usize), l) }.map_err(|e| e.to_string())
        };
        if let Some((mvk, mscan)) = held {
            post(WM_KEYDOWN, mvk, lp(mscan, true))?;
        }
        post(WM_KEYDOWN, vk, lp(scan, true))?;
        std::thread::sleep(Duration::from_millis(40));
        post(WM_KEYUP, vk, lp(scan, false))?;
        if let Some((mvk, mscan)) = held {
            post(WM_KEYUP, mvk, lp(mscan, false))?;
        }
        Ok(())
    }

    fn touch(
        sysd: &mut Sysd,
        package: &str,
        action: u8,
        x: f32,
        y: f32,
    ) -> std::result::Result<(), String> {
        match sysd.request(&Request::InjectTouch {
            package: package.to_string(),
            action,
            x: x.round() as i32,
            y: y.round() as i32,
        }) {
            Ok(Response::Injected) => Ok(()),
            other => Err(describe(other)),
        }
    }

    fn views(
        sysd: &mut Sysd,
        package: &str,
    ) -> std::result::Result<Vec<crate::app_views::View>, String> {
        match sysd.request(&Request::DumpViews {
            package: package.to_string(),
        }) {
            Ok(Response::Views { text }) => {
                Ok(crate::app_views::parse(&String::from_utf8_lossy(&text)))
            }
            other => Err(describe(other)),
        }
    }

    /// Acts as the manager for one document picker of the app: waits for
    /// it (10 s), says it is shown and answers with a picture written to
    /// `path` (a black square and bar on white, 400 x 300).
    fn pick_image(sysd: &mut Sysd, path: &Path) -> std::result::Result<(), String> {
        let (w, h) = (400i32, 300i32);
        let mut px = vec![0xFFu8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                if (60..180).contains(&x) && (60..180).contains(&y)
                    || (220..360).contains(&x) && (130..150).contains(&y)
                {
                    let i = ((y * w + x) * 4) as usize;
                    px[i..i + 3].fill(0);
                }
            }
        }
        write_bmp(path, &px, w, h);
        let path = std::path::absolute(path).map_err(|e| e.to_string())?;
        let mut host = Client::connect(&sysd.endpoint, Duration::from_secs(10))
            .map_err(|e| format!("sysd: {e}"))?;
        let r = host
            .request(&Request::WaitDialog {
                locale: "en".into(),
                timeout_ms: 10_000,
            })
            .map_err(|e| format!("sysd: {e}"))?;
        let Response::Dialogs {
            dialog: Some(d), ..
        } = r
        else {
            return Err("no document picker within 10 s".into());
        };
        if !matches!(d.body, andruna_ipc::DialogBody::FilePicker(_)) {
            return Err(format!("a dialog that is not a picker: {:?}", d.body));
        }
        let ask = |host: &mut Client, req: &Request| {
            host.request(req)
                .map_err(|e| format!("sysd: {e}"))
                .and_then(|r| match r {
                    Response::Error { message, .. } => Err(message),
                    _ => Ok(()),
                })
        };
        ask(&mut host, &Request::DialogShown { id: d.id })?;
        ask(
            &mut host,
            &Request::FinishPicker {
                id: d.id,
                paths: vec![path.display().to_string()],
            },
        )
    }

    /// Acts as the manager for one permission dialog of the app: waits for
    /// it (10 s), checks its group, says it is shown and answers "Allow".
    fn allow_permission(sysd: &mut Sysd, group: &str) -> std::result::Result<(), String> {
        let mut host = Client::connect(&sysd.endpoint, Duration::from_secs(10))
            .map_err(|e| format!("sysd: {e}"))?;
        let r = host
            .request(&Request::WaitDialog {
                locale: "en".into(),
                timeout_ms: 10_000,
            })
            .map_err(|e| format!("sysd: {e}"))?;
        let Response::Dialogs {
            dialog: Some(d), ..
        } = r
        else {
            return Err("no permission dialog within 10 s".into());
        };
        match &d.body {
            andruna_ipc::DialogBody::Permission(p) if p.group == group => {}
            other => return Err(format!("not a {group} dialog: {other:?}")),
        }
        let ask = |host: &mut Client, req: &Request| {
            host.request(req)
                .map_err(|e| format!("sysd: {e}"))
                .and_then(|r| match r {
                    Response::Error { message, .. } => Err(message),
                    _ => Ok(()),
                })
        };
        ask(&mut host, &Request::DialogShown { id: d.id })?;
        ask(
            &mut host,
            &Request::FinishDialog {
                id: d.id,
                choice: andruna_ipc::choice::ALLOW,
            },
        )
    }

    /// Runs the package's script (app_scripts.rs). Ok: what it did; Err:
    /// the step that failed and why. The view dumps before each step are
    /// kept in `<out>/logs/<package>.script.txt`.
    fn run_script(
        sysd: &mut Sysd,
        app: &App,
        logs_out: &Path,
    ) -> std::result::Result<String, String> {
        use crate::app_scripts::Act;
        use crate::app_views::{Find, find, main_size};
        let Some((task, steps)) = crate::app_scripts::script(&app.package) else {
            return Err("no script for this app".into());
        };
        let pid = sysd.child.id();
        let pkg = app.package.clone();
        let mut log = String::new();
        let mut snapshot: Option<(Vec<u8>, i32, i32)> = None;
        // The activity window's size, from a view dump (retried: a dump
        // can come back empty while the app is busy drawing).
        let size = |sysd: &mut Sysd| {
            for _ in 0..6 {
                if let Some(s) = views(sysd, &pkg).ok().and_then(|v| main_size(&v)) {
                    return Ok(s);
                }
                std::thread::sleep(Duration::from_millis(300));
            }
            Err("no window size".to_string())
        };
        let wait_for = |sysd: &mut Sysd, f: Find, ms: u64, present: bool| {
            let end = Instant::now() + Duration::from_millis(ms);
            loop {
                let v = views(sysd, &pkg)?;
                // A dump without the activity's window (its thread did not
                // answer) says nothing about what is gone.
                let complete = v.iter().any(|v| v.main_window) && crate::app_views::complete(&v);
                if find(&v, f).is_some() == present && (present || complete) {
                    return Ok(());
                }
                if Instant::now() >= end {
                    return Err(format!(
                        "{} {f:?} after {ms} ms",
                        if present { "no" } else { "still" }
                    ));
                }
                std::thread::sleep(Duration::from_millis(300));
            }
        };
        for (i, step) in steps.iter().enumerate() {
            let _ = writeln!(log, "step {i}: {step:?}");
            let mut changed_note = String::new();
            let r: std::result::Result<(), String> = (|| match *step {
                Act::Tap(f) | Act::TapIf(f) => {
                    let v = views(sysd, &pkg)?;
                    let Some(view) = find(&v, f) else {
                        return if matches!(step, Act::TapIf(_)) {
                            Ok(())
                        } else {
                            Err(format!("no {f:?} shown"))
                        };
                    };
                    let (x, y) = view.center();
                    touch(sysd, &pkg, 0, x, y)?;
                    std::thread::sleep(Duration::from_millis(60));
                    touch(sysd, &pkg, 2, x, y)?;
                    std::thread::sleep(Duration::from_millis(400));
                    Ok(())
                }
                Act::TapAt(fx, fy) => {
                    let (w, h) = size(sysd)?;
                    touch(sysd, &pkg, 0, fx * w, fy * h)?;
                    std::thread::sleep(Duration::from_millis(60));
                    touch(sysd, &pkg, 2, fx * w, fy * h)
                }
                Act::Swipe(x0, y0, x1, y1) => {
                    let (w, h) = size(sysd)?;
                    touch(sysd, &pkg, 0, x0 * w, y0 * h)?;
                    for k in 1..=12 {
                        std::thread::sleep(Duration::from_millis(16));
                        let t = k as f32 / 12.0;
                        touch(
                            sysd,
                            &pkg,
                            1,
                            (x0 + (x1 - x0) * t) * w,
                            (y0 + (y1 - y0) * t) * h,
                        )?;
                    }
                    touch(sysd, &pkg, 2, x1 * w, y1 * h)
                }
                Act::Type(t) => post_typed(pid, t),
                Act::PickImage => pick_image(sysd, &logs_out.join(format!("{pkg}.picked.bmp"))),
                Act::AllowPermission(group) => allow_permission(sysd, group),
                Act::Key(vk, scan) => post_key(pid, vk, scan, false),
                Act::Ctrl(vk, scan) => post_key(pid, vk, scan, true),
                Act::Wait(ms) => {
                    std::thread::sleep(Duration::from_millis(ms));
                    Ok(())
                }
                Act::Snapshot => {
                    snapshot = window_shot(pid);
                    snapshot
                        .as_ref()
                        .map(|_| ())
                        .ok_or("the window could not be captured".into())
                }
                Act::Expect(f, ms) => wait_for(sysd, f, ms, true),
                Act::ExpectGone(f, ms) => wait_for(sysd, f, ms, false),
                Act::ExpectChanged => {
                    let now = window_shot(pid).ok_or("the window could not be captured")?;
                    let Some(before) = &snapshot else {
                        return Err("no snapshot".into());
                    };
                    // Both pictures are kept for a look at what changed.
                    write_bmp(
                        &logs_out.join(format!("{pkg}.step{i}.before.bmp")),
                        &before.0,
                        before.1,
                        before.2,
                    );
                    write_bmp(
                        &logs_out.join(format!("{pkg}.step{i}.after.bmp")),
                        &now.0,
                        now.1,
                        now.2,
                    );
                    if before.1 != now.1 || before.2 != now.2 {
                        return Ok(());
                    }
                    // How many pixels changed and where (window client
                    // pixels), to tell a drawn stroke from a pressed button.
                    let (mut changed, mut x0, mut y0, mut x1, mut y1) =
                        (0, i32::MAX, i32::MAX, 0, 0);
                    for (k, (a, b)) in before.0.chunks(4).zip(now.0.chunks(4)).enumerate() {
                        if a[..3] != b[..3] {
                            let (x, y) = (k as i32 % now.1, k as i32 / now.1);
                            changed += 1;
                            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
                        }
                    }
                    changed_note = format!("{changed} pixels changed");
                    if changed > 0 {
                        changed_note += &format!(" in {x0},{y0}-{x1},{y1} of {}x{}", now.1, now.2);
                    }
                    if changed == 0 {
                        Err("the window did not change".into())
                    } else {
                        Ok(())
                    }
                }
            })();
            if let Ok(v) = views(sysd, &pkg) {
                for view in v.iter().filter(|v| v.visible && v.width > 0.0) {
                    if view.focused {
                        let _ = writeln!(log, "  focused: {} {}", view.class, view.id);
                    }
                    if !view.text.is_empty()
                        || !view.id.is_empty()
                        || !view.content_description.is_empty()
                    {
                        let _ = writeln!(
                            log,
                            "  {} {} '{}' '{}' @({:.0},{:.0} {:.0}x{:.0})",
                            view.class,
                            view.id,
                            view.text,
                            view.content_description,
                            view.left,
                            view.top,
                            view.width,
                            view.height
                        );
                    }
                }
            }
            if !changed_note.is_empty() {
                let _ = writeln!(log, "  ({changed_note})");
            }
            let _ = std::fs::write(logs_out.join(format!("{}.script.txt", app.package)), &log);
            if let Err(e) = r {
                return Err(format!("{task}: step {} ({step:?}) failed: {e}", i + 1));
            }
        }
        Ok(format!("{task}: {} steps done", steps.len()))
    }

    /// The used step: the app's script did its task (and the app is alive).
    fn record_use(
        r: &mut AppResult,
        app: &App,
        o: &Observation,
        used: Option<&std::result::Result<String, String>>,
    ) {
        let ended = o.exited.is_some() || o.crashed.is_some() || o.java_crash.is_some();
        match used {
            None => r.set(
                "used",
                Status::NotReached,
                "the app drew no frame for its script",
            ),
            Some(Ok(d)) if !ended => r.set("used", Status::Reached, d.clone()),
            Some(Ok(d)) => {
                r.set("used", Status::Failed, format!("{d}, but the app ended"));
                r.fail(
                    "used",
                    "exit",
                    format!("{}: the app ended after its script", app.name),
                );
            }
            Some(Err(e)) => {
                r.set("used", Status::Failed, e.clone());
                r.fail("used", "script", e.clone());
            }
        }
    }
    fn describe(r: Result<Response>) -> String {
        match r {
            Ok(Response::Error { code, message }) => format!("{code:?}: {message}"),
            Ok(other) => format!("unexpected answer {other:?}"),
            Err(e) => e.to_string(),
        }
    }

    fn ms(t: Instant) -> f64 {
        t.elapsed().as_secs_f64() * 1000.0
    }

    /// Downloads the APK into the cache unless a verified copy is there.
    /// Returns its path and where it came from.
    pub(super) fn fetch(app: &App, mirrors: &[String], cache: &Path) -> Result<(PathBuf, String)> {
        let dst = cache.join(&app.file);
        if dst.is_file() && util::sha256_file(&dst)? == app.sha256 {
            return Ok((dst, "cached, SHA-256 verified".into()));
        }
        let tmp = cache.join(format!("{}.part", app.file));
        let mut tried = vec![];
        for m in mirrors {
            let url = format!("{m}{}", app.file);
            let _ = std::fs::remove_file(&tmp);
            let ok = Command::new("curl.exe")
                .args(["-fsSL", "--retry", "2", "--max-time", "300", "-o"])
                .arg(&tmp)
                .arg(&url)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            if !ok {
                tried.push(format!("{url}: download failed"));
                continue;
            }
            let got = util::sha256_file(&tmp)?;
            if got != app.sha256 {
                tried.push(format!("{url}: SHA-256 {got}"));
                continue;
            }
            let _ = std::fs::remove_file(&dst);
            std::fs::rename(&tmp, &dst)?;
            return Ok((dst, format!("{url}, SHA-256 verified")));
        }
        let _ = std::fs::remove_file(&tmp);
        Err(Error::msg(format!(
            "no mirror served the pinned file: {}",
            tried.join("; ")
        )))
    }

    /// Copies sysd, andruna-app and the ART root into `<out>\runtime`, the
    /// layout of an install (ADR 0043), unless they are there already.
    fn stage_runtime(o: &Options) -> Result<PathBuf> {
        let root = util::repo_root();
        let bin = o.bin_dir.clone().unwrap_or_else(|| {
            root.join("target")
                .join(o.arch.rust_target())
                .join("release")
        });
        let art = o.art_root.clone().unwrap_or_else(|| {
            root.join("out")
                .join("guest")
                .join(o.arch.name())
                .join("art-root")
        });
        for f in ["andruna-sysd.exe", "andruna-app.exe"] {
            if !bin.join(f).is_file() {
                return Err(Error::msg(format!(
                    "{} is missing: build it with `cargo build -p andruna-sysd -p andruna-app --release --target {}` or pass --bin-dir",
                    bin.join(f).display(),
                    o.arch.rust_target()
                )));
            }
        }
        if !art.join("lib64").join("libart.so").is_file() {
            return Err(Error::msg(format!(
                "no ART root at {}: run `cargo xtask fetch-guest --stage art --stage boot-image --arch {}` or pass --art-root",
                art.display(),
                o.arch.name()
            )));
        }
        let dst = std::path::absolute(o.out.join("runtime"))?;
        std::fs::create_dir_all(&dst)?;
        for f in ["andruna-sysd.exe", "andruna-app.exe"] {
            copy_if_changed(&bin.join(f), &dst.join(f))?;
        }
        // The WebView2 loader beside andruna-app.exe, as the installer
        // ships it (apps with a WebView open it).
        match o.arch.webview2_loader() {
            Ok(l) => {
                copy_if_changed(&l, &dst.join("WebView2Loader.dll"))?;
            }
            Err(e) => eprintln!("app-sweep: {e}: apps get no WebView"),
        }
        // The ART root as the source has it; the boot images made here
        // (prepare_runtime) stay unless the ART root changed, when they are
        // made again.
        let art_dst = dst.join("art");
        if sync_tree(&art, &art_dst, &|rel| generated_boot_image(rel))? {
            remove_generated_boot_images(&art, &art_dst)?;
        }
        // The framework's pieces where an install has them (ADR 0067, ADR
        // 0076): andruna-elf beside sysd (servicemanager runs under it),
        // the system root (servicemanager, libbinder, andruna_inputd) in
        // `system`, the graphics libraries of the hwui stage in its
        // `lib64`, the guest GLES libraries in `gles`. Without them sysd
        // runs apps without the framework and says so in its log.
        let guest = root.join("out").join("guest").join(o.arch.name());
        if bin.join("andruna-elf.exe").is_file() {
            copy_if_changed(&bin.join("andruna-elf.exe"), &dst.join("andruna-elf.exe"))?;
        }
        let system = guest.join("system-root");
        if system.join("lib64").is_dir() {
            let hwui = guest.join("hwui").join("out");
            let graphics: Vec<PathBuf> = GRAPHICS_LIBS
                .iter()
                .filter(|f| hwui.join(f).is_file())
                .map(|f| Path::new("lib64").join(f))
                .collect();
            sync_tree(&system, &dst.join("system"), &|rel| {
                graphics.iter().any(|g| g == rel)
            })?;
            for f in GRAPHICS_LIBS {
                if hwui.join(f).is_file() {
                    copy_if_changed(&hwui.join(f), &dst.join("system").join("lib64").join(f))?;
                }
            }
        }
        let gles = root
            .join("out")
            .join("gles")
            .join(o.arch.name())
            .join("guest");
        if gles.join("libEGL.so").is_file() {
            sync_files(&gles, &dst.join("gles"), "so")?;
            // libvulkan.so has its own directory (ADR 0265).
            if gles.join("vulkan").is_dir() {
                sync_files(&gles.join("vulkan"), &dst.join("gles").join("vulkan"), "so")?;
            }
        }
        // ANGLE's DLLs in `angle` beside andruna-app (ADR 0048), for apps
        // that draw into their windows (the angle stage's out/angle/<arch>/bin).
        let angle = root
            .join("out")
            .join("angle")
            .join(o.arch.name())
            .join("bin");
        if angle.join("libGLESv2.dll").is_file() {
            sync_files(&angle, &dst.join("angle"), "dll")?;
        } else {
            println!(
                "app-sweep: no ANGLE in {} (cargo xtask fetch-guest --stage angle): apps cannot draw",
                angle.display()
            );
        }
        Ok(dst)
    }

    /// The framework's files in an ART root (sysd's `framework_files`).
    fn framework_in(art: &Path) -> std::result::Result<(), String> {
        let missing: Vec<&str> = [
            "bin/andruna_app_process",
            "lib64/libandroid_runtime.so",
            "framework/framework.jar",
            "framework/framework-res.apk",
            "framework/andruna-services.jar",
        ]
        .into_iter()
        .filter(|f| !art.join(f).is_file())
        .collect();
        if missing.is_empty() {
            Ok(())
        } else {
            Err(missing.join(", "))
        }
    }

    /// The installer's step: the runtime capability on the install folder
    /// and the boot image when it is missing.
    fn prepare_runtime(runtime: &Path, root: &Path) -> Result<()> {
        let t = Instant::now();
        let status = Command::new(runtime.join("andruna-sysd.exe"))
            .arg("--prepare-runtime")
            .arg("--root")
            .arg(root)
            .status()
            .context(|| "cannot run andruna-sysd --prepare-runtime".to_string())?;
        if !status.success() {
            return Err(Error::msg(format!(
                "andruna-sysd --prepare-runtime failed ({status}); see {}",
                root.join("logs").join("sysd.log").display()
            )));
        }
        let art = runtime.join("art");
        // The ART root's own boot image (`javalib/<isa>/boot.art`) when it
        // is missing: the framework's extension is compiled against it.
        let has_boot = std::fs::read_dir(art.join("javalib"))
            .map(|d| d.flatten().any(|e| e.path().join("boot.art").is_file()))
            .unwrap_or(false);
        if !has_boot {
            let t = Instant::now();
            let status = Command::new(runtime.join("andruna-app.exe"))
                .arg("--art-root")
                .arg(&art)
                .arg("--compile-boot")
                .stdout(Stdio::null())
                .status()
                .context(|| "cannot run andruna-app --compile-boot".to_string())?;
            println!(
                "app-sweep: boot image: {status} in {:.1} s",
                t.elapsed().as_secs_f64()
            );
        }
        // The framework: its boot image extension when it is missing
        // (without it the framework's jars run without compiled code).
        match framework_in(&art) {
            Ok(()) => {
                // `framework/<isa>/boot-framework.art`.
                let has_ext = std::fs::read_dir(art.join("framework"))
                    .map(|d| {
                        d.flatten()
                            .any(|e| e.path().join("boot-framework.art").is_file())
                    })
                    .unwrap_or(false);
                if !has_ext {
                    let t = Instant::now();
                    let status = Command::new(runtime.join("andruna-app.exe"))
                        .arg("--art-root")
                        .arg(&art)
                        .args(["--framework", "--compile-boot"])
                        .stdout(Stdio::null())
                        .status()
                        .context(|| {
                            "cannot run andruna-app --framework --compile-boot".to_string()
                        })?;
                    println!(
                        "app-sweep: framework boot image extension: {status} in {:.1} s",
                        t.elapsed().as_secs_f64()
                    );
                }
                println!(
                    "app-sweep: framework present; system root {}",
                    if runtime
                        .join("system")
                        .join("bin")
                        .join("servicemanager")
                        .is_file()
                    {
                        "with servicemanager"
                    } else {
                        "missing: apps start without the framework"
                    }
                );
            }
            Err(m) => println!("app-sweep: no framework in the ART root (missing {m})"),
        }
        println!(
            "app-sweep: runtime prepared in {:.1} s ({})",
            t.elapsed().as_secs_f64(),
            runtime.display()
        );
        Ok(())
    }

    fn utc_now() -> String {
        let d = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let secs = d.as_secs() as i64;
        let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
        // Civil date from days (inverse of parse_ts_ms).
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = doy - (153 * mp + 2) / 5 + 1;
        let month = if mp < 10 { mp + 3 } else { mp - 9 };
        let year = yoe + era * 400 + i64::from(month <= 2);
        format!(
            "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
            rem / 3600,
            rem / 60 % 60,
            rem % 60
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn scripted_runs_fix_the_locale_unless_told_otherwise() {
        assert_eq!(default_locales(Stage::Use).as_deref(), Some("en-US"));
        assert_eq!(default_locales(Stage::Interact), None);
        assert_eq!(default_locales(Stage::Start), None);
        assert_eq!(parse_locales("system").unwrap(), None);
        assert_eq!(
            parse_locales("he-IL,en-US").unwrap().as_deref(),
            Some("he-IL,en-US")
        );
        assert!(parse_locales("").is_err());
        assert!(parse_locales("en-US;x").is_err());
        assert!(parse_locales("en-US,").is_err());
    }

    #[test]
    fn key_lparam_marks_extended_keys_and_releases() {
        // Backspace: scan 0x0E, not extended.
        assert_eq!(key_lparam(0x0E, true), 0x000E_0001);
        assert_eq!(key_lparam(0x0E, false) as u32, 0xC00E_0001);
        // End: E0 4F, the low byte with bit 24.
        assert_eq!(key_lparam(0xE04F, true), 0x014F_0001);
        assert_eq!(key_lparam(0xE04F, false) as u32, 0xC14F_0001);
    }

    fn manifest() -> Manifest {
        Manifest::load(&crate::util::repo_root().join(APPS_FILE)).unwrap()
    }

    fn scratch(name: &str) -> PathBuf {
        let d = crate::util::repo_root().join("scratch").join(name);
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// A file the source no longer has leaves the runtime (a stale
    /// libandroid.so in `system/lib64` shadowed the ART root's), except
    /// the paths staging adds itself; nothing changes on a second run.
    #[test]
    fn runtime_staging_removes_what_the_source_no_longer_has() {
        let d = scratch("app-sweep-sync-test");
        let (src, dst) = (d.join("src"), d.join("dst"));
        write(&src.join("lib64/libbinder.so"), "binder");
        write(&src.join("bin/servicemanager"), "sm");
        write(&dst.join("lib64/libandroid.so"), "stale");
        write(&dst.join("lib64/libhwui.so"), "hwui, added by staging");
        write(&dst.join("old/dir/file"), "stale tree");
        write(&dst.join("bin"), "a file where the source has a directory");
        let keep = |rel: &Path| rel == Path::new("lib64").join("libhwui.so");
        assert!(sync_tree(&src, &dst, &keep).unwrap());
        assert_eq!(
            std::fs::read_to_string(dst.join("lib64/libbinder.so")).unwrap(),
            "binder"
        );
        assert_eq!(
            std::fs::read_to_string(dst.join("bin/servicemanager")).unwrap(),
            "sm"
        );
        assert!(!dst.join("lib64/libandroid.so").exists());
        assert!(!dst.join("old").exists());
        assert!(dst.join("lib64/libhwui.so").is_file());
        assert!(
            !sync_tree(&src, &dst, &keep).unwrap(),
            "a second run changes nothing"
        );

        // A flat directory of one kind of file (gles, angle).
        write(&src.join("gles/libEGL.so"), "egl");
        write(&src.join("gles/gles_test"), "a test program");
        write(&dst.join("gles/libGLESv1_CM.so"), "stale");
        sync_files(&src.join("gles"), &dst.join("gles"), "so").unwrap();
        let mut names: Vec<String> = std::fs::read_dir(dst.join("gles"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, ["libEGL.so"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The boot images made in the runtime's ART root stay while the ART
    /// root is unchanged and are removed (made again) when it changes.
    #[test]
    fn runtime_boot_images_follow_the_art_root() {
        let d = scratch("app-sweep-boot-test");
        let (art, dst) = (d.join("art"), d.join("dst"));
        write(&art.join("framework/framework.jar"), "v1");
        write(&art.join("javalib/core-oj.jar"), "core");
        write(&dst.join("framework/x86_64/boot-framework.art"), "made");
        write(&dst.join("javalib/x86_64/boot.oat"), "made");
        let keep = |rel: &Path| generated_boot_image(rel);
        sync_tree(&art, &dst, &keep).unwrap();
        // The first sync copied the jars: the boot images go.
        remove_generated_boot_images(&art, &dst).unwrap();
        assert!(!dst.join("framework/x86_64/boot-framework.art").exists());
        write(&dst.join("framework/x86_64/boot-framework.art"), "made");
        assert!(!sync_tree(&art, &dst, &keep).unwrap(), "unchanged: kept");
        assert!(dst.join("framework/x86_64/boot-framework.art").is_file());
        assert!(generated_boot_image(Path::new(
            "javalib/arm64/boot-core.vdex"
        )));
        assert!(!generated_boot_image(Path::new("framework/framework.jar")));
        assert!(!generated_boot_image(Path::new(
            "framework/x86_64/other.art"
        )));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_apps_file_follows_its_rules() {
        let m = manifest();
        assert!((40..=60).contains(&m.apps.len()), "{} apps", m.apps.len());
        for a in &m.apps {
            assert!(a.abis.is_empty(), "{}: native code", a.package);
        }
        let text = std::fs::read_to_string(crate::util::repo_root().join(APPS_FILE)).unwrap();
        assert!(!text.contains(['\u{2013}', '\u{2014}']), "en or em dash");
    }

    /// The native section: every app ships x86_64 or arm64-v8a libraries
    /// (arm64-only apps run through the translator on x64), and follows the
    /// same rules. Apps whose libraries load lazily list none at start.
    #[test]
    fn the_native_apps_file_follows_its_rules() {
        let path = crate::util::repo_root().join(NATIVE_APPS_FILE);
        let m = Manifest::load(&path).unwrap();
        assert!((3..=16).contains(&m.apps.len()), "{} apps", m.apps.len());
        for a in &m.apps {
            assert!(
                a.abis.iter().any(|x| x == "x86_64" || x == "arm64-v8a"),
                "{}: neither x86_64 nor arm64-v8a",
                a.package
            );
        }
        assert!(
            m.apps
                .iter()
                .filter(|a| a.abis.iter().any(|x| x == "x86_64"))
                .all(|a| !a.native_libs.is_empty()),
            "an x86_64 app without native_libs"
        );
        assert!(
            m.apps.iter().any(|a| a.native_activity),
            "no NativeActivity app"
        );
        let text = std::fs::read_to_string(path).unwrap();
        assert!(!text.contains(['\u{2013}', '\u{2014}']), "en or em dash");
    }

    #[test]
    fn native_results_from_the_app_output() {
        let app = App {
            native_libs: vec!["liba.so".into(), "libb.so".into()],
            native_activity: true,
            ..manifest().apps[0].clone()
        };
        let out = [
            "I/nativeloader(12): Load /data/app/p/lib/x86_64/liba.so using class loader ns: ok",
            "W/nativeloader(12): Load /data/app/p/lib/x86_64/libb.so using class loader ns: dlopen failed: library \"libc++_shared.so\" not found",
            "E/AndroidRuntime(12): java.lang.UnsatisfiedLinkError: dlopen failed: x",
            "E/AndroidRuntime(12): java.lang.UnsatisfiedLinkError: No implementation found for void a.B.c()",
            "I/other(12): Load something else",
        ];
        let n = NativeResult::from_output(&app, "x86_64", &out);
        assert_eq!(n.loaded, vec!["liba.so"]);
        assert_eq!(n.missing(), vec!["libb.so"]);
        assert_eq!(n.errors.len(), 2, "{:?}", n.errors);
        assert!(n.errors[0].starts_with("libb.so: dlopen failed"));
        assert!(n.native_activity);
    }

    #[test]
    fn manifest_rules_reject_bad_entries() {
        let good = std::fs::read_to_string(crate::util::repo_root().join(APPS_FILE)).unwrap();
        let bad_license = good.replacen("license = \"ISC\"", "license = \"Proprietary\"", 1);
        assert!(Manifest::parse(&bad_license).is_err());
        let bad_sha = good.replacen("sha256 = \"3", "sha256 = \"X", 1);
        assert!(Manifest::parse(&bad_sha).is_err());
        let bad_file = good.replacen("_198.apk", "_199.apk", 1);
        assert!(Manifest::parse(&bad_file).is_err());
    }

    #[test]
    fn logfmt_lines() {
        let l = parse_logfmt(
            r#"ts=2026-11-27T10:00:00.123Z level=info pid=10 event=host_refused package=a.b pid=42 message="the \"x\" entry\n2" u="\u{41}""#,
        )
        .unwrap();
        assert_eq!(l.event(), "host_refused");
        assert_eq!(l.pid(), Some(42));
        assert_eq!(l.get("message"), Some("the \"x\" entry\n2"));
        assert_eq!(l.get("u"), Some("A"));
        assert_eq!(l.time_ms(), Some(1_795_773_600_123));
        assert!(parse_logfmt("not a log line").is_none());
        assert!(parse_logfmt("a=\"unterminated").is_none());
    }

    #[test]
    fn timestamps() {
        assert_eq!(parse_ts_ms("1970-01-01T00:00:00.000Z"), Some(0));
        assert_eq!(parse_ts_ms("2000-03-01T00:00:01.5Z"), Some(951_868_801_500));
        assert_eq!(parse_ts_ms("2026-11-27 10:00"), None);
    }

    fn lines(text: &str) -> Vec<LogLine> {
        text.lines().filter_map(parse_logfmt).collect()
    }

    fn app() -> App {
        manifest().apps[0].clone()
    }

    #[test]
    fn a_refused_framework_start_is_reported_as_such() {
        let a = app();
        let log = lines(&format!(
            "ts=2026-11-29T10:00:00.000Z level=info pid=1 event=installed package={p}\n\
             ts=2026-11-29T10:00:01.000Z level=info pid=1 event=host_created package={p} pid=7 create_ms=1\n\
             ts=2026-11-29T10:00:01.100Z level=info pid=1 event=host_started package={p} activity=- pid=7\n\
             ts=2026-11-29T10:00:01.200Z level=info pid=1 event=host_hello package={p} pid=7 version=2\n\
             ts=2026-11-29T10:00:01.250Z level=error pid=1 event=host_refused package={p} pid=7 message=\"the framework entry is not available\"\n\
             ts=2026-11-29T10:00:01.300Z level=info pid=1 event=host_exited package={p} pid=7 code=1 run_ms=300\n",
            p = a.package
        ));
        let o = Observation::from_lines(&a.package, &log);
        let mut r = AppResult::new(&a);
        for s in ["fetched", "inspected", "installed", "compiled"] {
            r.set(s, Status::Reached, "");
        }
        record_start(
            &mut r,
            &o,
            Some("HostStartFailed: the framework entry is not available"),
            Duration::from_millis(400),
            Duration::from_secs(10),
            Stage::Window,
        );
        r.finish(Stage::Window, "earlier");
        assert_eq!(r.host_pid, Some(7));
        let st = |n: &str| r.step(n).unwrap().status;
        assert_eq!(st("process_started"), Status::Reached);
        assert_eq!(r.step("process_started").unwrap().ms, Some(200.0));
        assert_eq!(st("application_created"), Status::NotReached);
        assert!(
            r.step("activity_resumed")
                .unwrap()
                .detail
                .contains("framework entry is not available")
        );
        assert_eq!(st("first_frame"), Status::NotReached);
        assert_eq!(st("survived"), Status::Failed);
        assert_eq!(st("interacted"), Status::NotAttempted);
        let f = r.first_failure.as_ref().unwrap();
        assert_eq!(
            (f.step, f.kind.as_str()),
            ("application_created", "refused")
        );
        let md = Report {
            generated: "t".into(),
            commit: "c".into(),
            arch: "x64".into(),
            stage: Stage::Window,
            survive_s: 10,
            runtime: "r".into(),
            locales: "en-US".into(),
            apps: vec![r],
        }
        .markdown();
        assert!(md.contains("| yes | not reached |"), "{md}");
    }

    #[test]
    fn a_resumed_app_that_stays_up() {
        let a = app();
        let p = &a.package;
        let log = lines(&format!(
            "ts=2026-11-29T10:00:00.000Z level=info pid=1 event=host_exited package={p} pid=3 code=0 run_ms=9\n\
             ts=2026-11-29T10:00:01.000Z level=info pid=1 event=host_created package={p} pid=8\n\
             ts=2026-11-29T10:00:01.010Z level=info pid=1 event=host_hello package={p} pid=8\n\
             ts=2026-11-29T10:00:01.500Z level=info pid=1 event=app_attached package={p} pid=8 seq=1\n\
             ts=2026-11-29T10:00:02.000Z level=info pid=1 event=activity_resumed package={p} component={p}/.Main pid=8\n\
             ts=2026-11-29T10:00:02.100Z level=info pid=1 event=first_frame package={p} pid=8 width=800 height=600 ms=5\n"
        ));
        let o = Observation::from_lines(p, &log);
        assert!(
            o.exited.is_none(),
            "the exit of an earlier start does not count"
        );
        let mut r = AppResult::new(&a);
        record_start(
            &mut r,
            &o,
            None,
            Duration::from_secs(11),
            Duration::from_secs(10),
            Stage::Window,
        );
        r.finish(Stage::Window, "x");
        for s in [
            "process_started",
            "application_created",
            "activity_resumed",
            "first_frame",
            "survived",
        ] {
            assert_eq!(r.step(s).unwrap().status, Status::Reached, "{s}");
        }
        assert_eq!(r.step("first_frame").unwrap().ms, Some(1100.0));
        assert!(r.first_failure.is_none());
    }

    #[test]
    fn a_crash_stops_the_later_steps() {
        let a = app();
        let p = &a.package;
        let log = lines(&format!(
            "ts=2026-11-29T10:00:01.000Z level=info pid=1 event=host_created package={p} pid=9\n\
             ts=2026-11-29T10:00:01.010Z level=info pid=1 event=host_hello package={p} pid=9\n\
             ts=2026-11-29T10:00:01.020Z level=info pid=1 event=app_output package={p} pid=9 stream=stderr line=\"[andruna-linker]   #0 0x1 a.so+0x1\"\n\
             ts=2026-11-29T10:00:01.030Z level=warn pid=1 event=app_crashed package={p} pid=9 kind=NativeFault summary=\"SIGSEGV\"\n\
             ts=2026-11-29T10:00:01.040Z level=info pid=1 event=host_exited package={p} pid=9 code=2 run_ms=40\n"
        ));
        let o = Observation::from_lines(p, &log);
        assert!(o.has_native_frames());
        let mut r = AppResult::new(&a);
        record_start(
            &mut r,
            &o,
            None,
            Duration::from_secs(1),
            Duration::from_secs(10),
            Stage::Start,
        );
        r.finish(Stage::Start, "x");
        let f = r.first_failure.as_ref().unwrap();
        assert_eq!(f.kind, "crash:NativeFault");
        assert_eq!(r.step("survived").unwrap().status, Status::Failed);
        assert_eq!(
            r.step("activity_resumed").unwrap().status,
            Status::NotAttempted
        );
    }

    #[test]
    fn on_resume_from_the_event_log_and_the_window_crash_after_it() {
        let a = app();
        let p = &a.package;
        let out = |t: &str| {
            format!(
                "ts=2026-12-01T10:00:01.{t} level=info pid=1 event=app_output package={p} pid=9 stream=stderr line="
            )
        };
        let log = lines(&format!(
            "ts=2026-12-01T10:00:01.000Z level=info pid=1 event=host_created package={p} pid=9\n\
             ts=2026-12-01T10:00:01.010Z level=info pid=1 event=host_hello package={p} pid=9\n\
             ts=2026-12-01T10:00:01.300Z level=info pid=1 event=app_attached package={p} pid=9 seq=1\n\
             ts=2026-12-01T10:00:01.400Z level=info pid=1 event=application_created package={p} pid=9 seq=1\n\
             {}\"I/event(9): 30057 [5,{p}.Main,LAUNCH_ACTIVITY,20]\"\n\
             {}\"I/event(9): 30022 [5,{p}.Main,RESUME_ACTIVITY,1]\"\n\
             {}\"E/AndroidRuntime(9): FATAL EXCEPTION: main\"\n\
             {}\"E/AndroidRuntime(9): Process: {p}, PID: 9\"\n\
             {}\"E/AndroidRuntime(9): java.lang.RuntimeException: Unable to resume activity\"\n\
             {}\"E/AndroidRuntime(9): \\tat android.app.ActivityThread.handleResumeActivity(ActivityThread.java:6059)\"\n\
             {}\"E/AndroidRuntime(9): Caused by: java.lang.UnsatisfiedLinkError: No implementation found for long android.view.DisplayEventReceiver.nativeInit(java.lang.ref.WeakReference) (tried Java_x)\"\n\
             {}\"E/AndroidRuntime(9): \\tat android.view.DisplayEventReceiver.nativeInit(Native Method)\"\n\
             {}\"E/AndroidRuntime(9): \\tat android.view.Choreographer.<init>(Choreographer.java:1)\"\n\
             {}\"E/AndroidRuntime(9): \\t... 12 more\"\n\
             ts=2026-12-01T10:00:01.900Z level=info pid=1 event=host_exited package={p} pid=9 code=1 run_ms=900\n",
            out("500Z"),
            out("600Z"),
            out("700Z"),
            out("700Z"),
            out("700Z"),
            out("700Z"),
            out("700Z"),
            out("700Z"),
            out("700Z"),
            out("700Z"),
        ));
        let mut o = Observation::from_lines(p, &log);
        o.t0_ms = parse_ts_ms("2026-12-01T10:00:00.500Z");
        let j = o.java_crash.clone().unwrap();
        assert_eq!(j.thread, "main");
        assert_eq!(j.throwables.len(), 2);
        assert_eq!(
            j.blocker(),
            "native long android.view.DisplayEventReceiver.nativeInit(java.lang.ref.WeakReference)"
        );
        let mut r = AppResult::new(&a);
        record_start(
            &mut r,
            &o,
            None,
            Duration::from_secs(2),
            Duration::from_secs(10),
            Stage::Resume,
        );
        r.finish(Stage::Resume, "x");
        let st = |n: &str| r.step(n).unwrap().status;
        assert_eq!(st("application_created"), Status::Reached);
        assert_eq!(r.step("application_created").unwrap().ms, Some(900.0));
        assert_eq!(st("activity_resumed"), Status::Reached);
        assert_eq!(r.step("activity_resumed").unwrap().ms, Some(1100.0));
        assert_eq!(st("survived"), Status::Failed);
        let f = r.first_failure.as_ref().unwrap();
        assert_eq!((f.step, f.kind.as_str()), ("survived", "exception"));
        assert!(f.blocker.as_deref().unwrap().starts_with("native "));
        assert!(f.trace.iter().any(|t| t.contains("Caused by")));
    }

    #[test]
    fn blockers_of_other_exceptions() {
        let c = |h: &str, f: &[&str]| JavaCrash {
            thread: "main".into(),
            throwables: vec![(h.into(), f.iter().map(|s| s.to_string()).collect())],
        };
        assert_eq!(
            c(
                "java.lang.UnsupportedOperationException: Andruna: not built: android.media.AudioManager.<init>",
                &[]
            )
            .blocker(),
            "not built: android.media.AudioManager.<init>"
        );
        assert_eq!(
            c("java.lang.NoClassDefFoundError: Landroid/x/Y;", &[]).blocker(),
            "class android.x.Y"
        );
        assert_eq!(
            c("java.lang.NullPointerException: boom", &["a.B.c(B.java:3)"]).blocker(),
            "java.lang.NullPointerException at a.B.c"
        );
        assert_eq!(
            parse_event_line("I/event(12): 30022 [1,a.Main,R,0]"),
            Some((
                30022,
                vec!["1".into(), "a.Main".into(), "R".into(), "0".into()]
            ))
        );
        assert_eq!(parse_event_line("W/x(1): y"), None);
    }

    #[test]
    fn every_issue_is_listed_once() {
        let lines = [
            "W/x(1): Landroid/view/SurfaceControl; failed initialization: java.lang.UnsatisfiedLinkError: No implementation found for long android.view.SurfaceControl.nativeGetNativeSurfaceControlFinalizer() (tried Java_a)",
            "E/y(1): java.lang.UnsatisfiedLinkError: No implementation found for long android.view.SurfaceControl.nativeGetNativeSurfaceControlFinalizer() (tried Java_a)",
            "E/y(1): java.lang.UnsatisfiedLinkError: dlopen failed: library \"libframework-connectivity-jni.so\" not found",
            "W/SystemServiceRegistry(1): No service published for: netstats",
            "E/y(1): Caused by: java.lang.ClassNotFoundException: android.os.ext.SdkExtensions",
            "E/y(1): java.lang.UnsupportedOperationException: Andruna: not built: android.media.AudioManager.<init>",
        ];
        assert_eq!(
            issues(&lines),
            [
                "native long android.view.SurfaceControl.nativeGetNativeSurfaceControlFinalizer()",
                "library libframework-connectivity-jni.so",
                "service netstats",
                "class android.os.ext.SdkExtensions",
                "not built: android.media.AudioManager.<init>",
            ]
        );
    }

    #[test]
    fn required_steps_grow_with_the_stage() {
        assert_eq!(required_steps(Stage::Install).len(), 4);
        assert!(required_steps(Stage::Start).contains(&"process_started"));
        assert!(!required_steps(Stage::Start).contains(&"survived"));
        assert!(required_steps(Stage::Window).contains(&"survived"));
    }

    #[test]
    fn differences_are_listed() {
        let a = app();
        let mut i = Inspected {
            version_code: a.version_code,
            version_name: a.version_name.clone(),
            min_sdk: a.min_sdk,
            target_sdk: a.target_sdk,
            permissions: a.permissions.clone(),
            ..Default::default()
        };
        assert!(differences(&a, &i, &a.package).is_empty());
        i.permissions.push("android.permission.CAMERA".into());
        i.target_sdk += 1;
        let d = differences(&a, &i, &a.package);
        assert_eq!(d.len(), 2, "{d:?}");
    }
}
