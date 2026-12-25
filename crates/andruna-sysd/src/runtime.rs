//! The runtime files in the install directory: `andruna-app.exe` and the
//! ART root `art\` next to sysd (installer/README.md).
//!
//! Two things are prepared once per install and checked again at every sysd
//! start ([ADR 0036](../../../docs/decisions/0036-appcontainer-file-access-and-sysd-channel.md),
//! [ADR 0043](../../../docs/decisions/0043-runtime-in-the-installer-and-boot-image-at-install.md)):
//!
//! - the inheritable read-and-execute ACE for the `andrunaRuntime`
//!   capability on the install directory, so that app containers can load
//!   the runtime;
//! - the boot image (`art\javalib\<isa>\boot.art` and its companions),
//!   written by `andruna-app --compile-boot` on the user's PC, and, when the
//!   ART root holds the framework, the framework's boot image extension
//!   (`art\framework\<isa>\boot-framework.art` and its companions, written
//!   by `andruna-app --framework --compile-boot`). The installer
//!   runs `andruna-sysd --prepare-runtime`, which does both and waits; a sysd
//!   that starts and finds no boot image (a failed or interrupted install
//!   step) builds it in the background.
//!
//! Every compilation is bounded ([ADR 0221](../../../docs/decisions/0221-bounded-boot-image-compilation.md)):
//! it starts only with enough free disk space and commit, runs in a job
//! that limits the memory it may commit, keeps a capped part of its output,
//! and is stopped when it runs too long, writes too much or the disk runs
//! low. A compilation that crashed runs once more at once. The background
//! retries a failed preparation of one runtime build at most
//! [`MAX_BACKGROUND_ATTEMPTS`] times. Each step is logged to
//! `sysd.log` with its timing and sizes.

use std::collections::VecDeque;
use std::fmt;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_pkg::store::Store;

use crate::{Layout, appcontainer, info, sys, warn};

/// Upper bound for writing one boot image (the boot image, or the
/// framework's extension). Measured: 2.8 s and 8.9 s on the development
/// PC (docs/plan/phase4/e2e.md).
pub const BOOT_IMAGE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// `CREATE_NO_WINDOW`: andruna-app is a console program; sysd has no
/// console, and the user must not see one appear.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;

/// The bounds of one compilation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Stopped after this long.
    pub timeout: Duration,
    /// Most memory its processes may commit together (a job limit).
    pub memory: u64,
    /// Most bytes in the image's directory and the scratch root together.
    pub max_written: u64,
    /// Free space a volume keeps, beyond the image, for it to start.
    pub min_free_before: u64,
    /// Free space below which a running compilation is stopped.
    pub min_free_during: u64,
    /// Commit (memory and page file) that must be available for it to
    /// start.
    pub min_commit: u64,
    /// Bytes kept of each output stream: the first ones and the last ones.
    pub log_head: usize,
    pub log_tail: usize,
}

/// The bounds every compilation runs with. The images are 45.4 MiB and
/// 164.1 MiB (x64, docs/plan/phase4/e2e.md); the memory limit is not
/// measured yet (docs/plan/quality-debt.md).
pub const LIMITS: Limits = Limits {
    timeout: BOOT_IMAGE_TIMEOUT,
    memory: 4 * GIB,
    max_written: GIB,
    min_free_before: GIB,
    min_free_during: 512 * MIB,
    min_commit: GIB,
    log_head: 256 << 10,
    log_tail: 64 << 10,
};

/// What one image is expected to take on disk, for the check before it
/// is written (about one and a half times the measured size).
const BOOT_IMAGE_BYTES: u64 = 64 * MIB;
const FRAMEWORK_BOOT_IMAGE_BYTES: u64 = 256 * MIB;

/// How often a running compilation's sizes and free space are looked at.
const WATCH_EVERY: Duration = Duration::from_secs(1);

/// Failed preparations of one runtime build after which sysd stops
/// trying in the background (the installer always tries, and starts the
/// count again).
pub const MAX_BACKGROUND_ATTEMPTS: u32 = 3;

/// The file in the data root that counts failed preparations:
/// `<runtime id> <count>`.
const ATTEMPTS_FILE: &str = "boot-image-attempts";

/// Why the runtime was not prepared.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrepareError {
    /// Too little free disk space, before or during a compilation.
    NoSpace(String),
    /// Too little memory to start a compilation.
    NoMemory(String),
    /// Another process prepares the same runtime now.
    Busy,
    /// The background tried [`MAX_BACKGROUND_ATTEMPTS`] times already.
    GaveUp(u32),
    /// The compiler ended with a crash (a signal or a Windows exception),
    /// not for lack of space or memory.
    Crashed(String),
    /// Anything else.
    Failed(String),
}

impl fmt::Display for PrepareError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSpace(m) => write!(f, "not enough disk space: {m}"),
            Self::NoMemory(m) => write!(f, "not enough memory: {m}"),
            Self::Busy => f.write_str("another process prepares the runtime now"),
            Self::GaveUp(n) => write!(
                f,
                "not tried again in the background after {n} failures; reinstall to try again"
            ),
            Self::Crashed(m) | Self::Failed(m) => f.write_str(m),
        }
    }
}

/// Where a preparation was started from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// `--prepare-runtime`, run by the installer.
    Installer,
    /// sysd's start, on a thread of its own.
    Background,
}

impl Origin {
    fn as_str(self) -> &'static str {
        match self {
            Self::Installer => "installer",
            Self::Background => "background",
        }
    }
}

/// A written image.
#[derive(Clone, Copy, Debug)]
pub struct Compiled {
    pub took: Duration,
    /// Bytes and files in the image's directory.
    pub bytes: u64,
    pub files: u64,
    /// The most memory the compilation committed, when Windows tells.
    pub peak_memory: Option<u64>,
    /// Output bytes left out of the logs ([`Limits::log_head`],
    /// [`Limits::log_tail`]).
    pub log_dropped: u64,
}

/// The runtime as installed next to sysd.
#[derive(Clone, Debug)]
pub struct Runtime {
    /// The install directory (where sysd, andruna-app and `art\` are).
    pub install_dir: PathBuf,
    pub app_exe: PathBuf,
    pub art_root: PathBuf,
}

impl Runtime {
    /// The runtime in `dir`, when `andruna-app.exe` and `art\` are there.
    pub fn in_dir(dir: &Path) -> Option<Self> {
        let r = Self {
            install_dir: dir.to_path_buf(),
            app_exe: dir.join("andruna-app.exe"),
            art_root: dir.join("art"),
        };
        (r.app_exe.is_file() && r.art_root.join("lib64").join("libart.so").is_file()).then_some(r)
    }

    /// The runtime next to this executable.
    pub fn beside_exe() -> Option<Self> {
        let exe = std::env::current_exe().ok()?;
        Self::in_dir(exe.parent()?)
    }

    /// The boot image directory, `art\javalib\<isa>`.
    pub fn boot_image_dir(&self) -> PathBuf {
        self.art_root
            .join("javalib")
            .join(andruna_pkg::compile::isa())
    }

    /// The primary boot image file.
    pub fn boot_image(&self) -> PathBuf {
        self.boot_image_dir().join("boot.art")
    }

    pub fn has_boot_image(&self) -> bool {
        self.boot_image().is_file()
    }

    /// Whether the ART root holds the framework and the system server's
    /// code ([`crate::framework_files`]).
    pub fn has_framework(&self) -> bool {
        crate::framework_files(&self.art_root).is_ok()
    }

    /// The boot image extension's directory, `art\framework\<isa>`.
    pub fn framework_boot_image_dir(&self) -> PathBuf {
        self.art_root
            .join("framework")
            .join(andruna_pkg::compile::isa())
    }

    /// The first file of the framework's boot image extension.
    pub fn framework_boot_image(&self) -> PathBuf {
        self.framework_boot_image_dir().join("boot-framework.art")
    }

    /// The boot image, and the framework's extension when the framework is
    /// installed.
    pub fn is_prepared(&self) -> bool {
        self.has_boot_image() && (!self.has_framework() || self.framework_boot_image().is_file())
    }

    /// Lets every Andruna container read and execute the install directory
    /// (idempotent).
    pub fn grant(&self) -> Result<(), String> {
        appcontainer::grant_runtime(&self.install_dir).map_err(|e| e.to_string())
    }

    /// Writes the boot image with `andruna-app --compile-boot`, using
    /// `scratch` as the guest root, within `limits`. A failed or stopped
    /// run leaves no partial image.
    pub fn compile_boot_image(
        &self,
        scratch: &Path,
        limits: &Limits,
    ) -> Result<Compiled, PrepareError> {
        self.compile(scratch, false, limits)
    }

    /// Writes the framework's boot image extension with `andruna-app
    /// --framework --compile-boot` (on top of the boot image), within
    /// `limits`. A failed or stopped run leaves no partial extension.
    pub fn compile_framework_boot_image(
        &self,
        scratch: &Path,
        limits: &Limits,
    ) -> Result<Compiled, PrepareError> {
        self.compile(scratch, true, limits)
    }

    fn compile(
        &self,
        scratch: &Path,
        framework: bool,
        limits: &Limits,
    ) -> Result<Compiled, PrepareError> {
        let (image, dir, need) = if framework {
            (
                self.framework_boot_image(),
                self.framework_boot_image_dir(),
                FRAMEWORK_BOOT_IMAGE_BYTES,
            )
        } else {
            (self.boot_image(), self.boot_image_dir(), BOOT_IMAGE_BYTES)
        };
        let what = if framework {
            "--framework --compile-boot"
        } else {
            "--compile-boot"
        };

        // Before anything is written: the space and the memory it needs.
        let free_install = sys::disk_free(&self.art_root).ok();
        let free_data = sys::disk_free(scratch).ok();
        let mem = sys::memory_status();
        info!(
            "boot_image_check",
            framework = framework,
            need_mib = need / MIB,
            free_install_mib = mib(free_install),
            free_data_mib = mib(free_data),
            avail_phys_mib = mib(mem.map(|m| m.avail_phys)),
            avail_commit_mib = mib(mem.map(|m| m.avail_commit)),
            memory_limit_mib = limits.memory / MIB
        );
        check_space(need, free_install, free_data, limits)?;
        check_memory(mem, limits)?;

        std::fs::create_dir_all(scratch).map_err(|e| {
            PrepareError::Failed(format!("cannot create {}: {e}", scratch.display()))
        })?;
        let out_log = scratch.join("compile-boot.log");
        let err_log = scratch.join("compile-boot.err.log");
        let job = sys::Job::with_memory_limit(limits.memory)
            .map_err(|e| PrepareError::Failed(format!("cannot create the compile job: {e}")))?;
        let start = Instant::now();
        let mut child = {
            use std::os::windows::process::CommandExt as _;
            let mut c = Command::new(&self.app_exe);
            c.arg("--art-root")
                .arg(&self.art_root)
                .arg("--data")
                .arg(scratch);
            if framework {
                c.arg("--framework");
            }
            c.arg("--compile-boot")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .map_err(|e| {
                    PrepareError::Failed(format!("cannot start {}: {e}", self.app_exe.display()))
                })?
        };
        // The child runs for a few milliseconds outside the job; it starts
        // the guest only after that (docs/plan/quality-debt.md).
        if let Err(e) = job.assign(&child) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(PrepareError::Failed(format!(
                "cannot put andruna-app into the compile job: {e}"
            )));
        }
        let readers = [
            child
                .stdout
                .take()
                .map(|s| drain(s, &out_log, limits.log_head, limits.log_tail)),
            child
                .stderr
                .take()
                .map(|s| drain(s, &err_log, limits.log_head, limits.log_tail)),
        ];

        let mut last_watch: Option<Instant> = None;
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break Ok(s),
                Ok(None) => {}
                Err(e) => {
                    // Ended, so the output readers see the end of their pipes.
                    job.terminate(1);
                    let _ = child.wait();
                    break Err(e.to_string());
                }
            }
            if last_watch.is_none_or(|t| t.elapsed() >= WATCH_EVERY) {
                last_watch = Some(Instant::now());
                let written = dir_size(&dir).0 + dir_size(scratch).0;
                let fi = sys::disk_free(&self.art_root).ok();
                let fd = sys::disk_free(scratch).ok();
                if let Some(stop) = verdict(start.elapsed(), written, fi, fd, limits) {
                    job.terminate(1);
                    let _ = child.wait();
                    let dropped = join_readers(readers);
                    let peak = job.peak_memory();
                    remove_dir(&dir);
                    warn!(
                        "boot_image_stopped",
                        framework = framework,
                        reason = stop.as_str(),
                        ms = start.elapsed().as_millis(),
                        written_mib = written / MIB,
                        free_install_mib = mib(fi),
                        free_data_mib = mib(fd),
                        peak_memory_mib = mib(peak),
                        log_dropped = dropped
                    );
                    return Err(stop.error(what, start.elapsed(), written, limits));
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        let took = start.elapsed();
        // Read before the job ends; then nothing it started outlives it or
        // holds the output pipes open.
        let peak_memory = job.peak_memory();
        job.terminate(0);
        let log_dropped = join_readers(readers);
        drop(job);
        let status = match status {
            Ok(s) => s,
            Err(e) => {
                remove_dir(&dir);
                return Err(PrepareError::Failed(e));
            }
        };
        if status.success() && image.is_file() {
            let (bytes, files) = dir_size(&dir);
            return Ok(Compiled {
                took,
                bytes,
                files,
                peak_memory,
                log_dropped,
            });
        }
        remove_dir(&dir);
        let log = std::fs::read_to_string(&err_log).unwrap_or_default();
        let mut text = format!(
            "andruna-app {what} exited with {status}: {}",
            failure_lines(&log).join(" | ")
        );
        let at_memory_limit = peak_memory.is_some_and(|p| p + 64 * MIB >= limits.memory);
        if at_memory_limit {
            text.push_str(&format!(
                " (it reached the memory limit of {} MiB)",
                limits.memory / MIB
            ));
        }
        // A disk that filled up during the run is the cause, whatever the
        // compiler printed.
        let fi = sys::disk_free(&self.art_root).ok();
        let fd = sys::disk_free(scratch).ok();
        if [fi, fd]
            .iter()
            .flatten()
            .any(|&f| f < limits.min_free_during)
        {
            return Err(PrepareError::NoSpace(text));
        }
        if !at_memory_limit && status.code().is_some_and(is_crash) {
            return Err(PrepareError::Crashed(text));
        }
        Err(PrepareError::Failed(text))
    }
}

/// Whether andruna-app's exit code says that it crashed: a signal the
/// process raises itself, or an exception in host code. An ordinary exit
/// (the compiler refused its input) and a termination from outside are not
/// crashes; neither is a program that Windows ended as the console closed or
/// could not start as the session ended.
fn is_crash(code: i32) -> bool {
    use andruna_lx::signal::{ExitStatus, decode_exit_code};
    /// `STATUS_CONTROL_C_EXIT` and `STATUS_DLL_INIT_FAILED`.
    const ENDED_BY_WINDOWS: [u32; 2] = [0xC000_013A, 0xC000_0142];
    match decode_exit_code(code as u32) {
        ExitStatus::Signaled { core, .. } => core,
        ExitStatus::Other(c) if ENDED_BY_WINDOWS.contains(&c) => false,
        ExitStatus::Other(c) => (0xC000_0000..0xFFFF_FFFF).contains(&c),
        ExitStatus::Exited(_) => false,
    }
}

fn mib(bytes: Option<u64>) -> String {
    bytes.map_or_else(|| "unknown".to_string(), |b| (b / MIB).to_string())
}

/// Whether the volumes have room for an image of `need` bytes: the install
/// volume for the image and [`Limits::min_free_before`], the data volume
/// (the scratch root) for [`Limits::min_free_before`]. A volume whose free
/// space is unknown is not held against it.
fn check_space(
    need: u64,
    free_install: Option<u64>,
    free_data: Option<u64>,
    limits: &Limits,
) -> Result<(), PrepareError> {
    let want_install = need + limits.min_free_before;
    if let Some(f) = free_install
        && f < want_install
    {
        return Err(PrepareError::NoSpace(format!(
            "the install folder's drive has {} MiB free, {} MiB are needed",
            f / MIB,
            want_install / MIB
        )));
    }
    if let Some(f) = free_data
        && f < limits.min_free_before
    {
        return Err(PrepareError::NoSpace(format!(
            "the data folder's drive has {} MiB free, {} MiB are needed",
            f / MIB,
            limits.min_free_before / MIB
        )));
    }
    Ok(())
}

/// Whether Windows can commit [`Limits::min_commit`] more. Unknown memory
/// is not held against it.
fn check_memory(mem: Option<sys::MemoryStatus>, limits: &Limits) -> Result<(), PrepareError> {
    match mem {
        Some(m) if m.avail_commit < limits.min_commit => Err(PrepareError::NoMemory(format!(
            "{} MiB can be committed, {} MiB are needed",
            m.avail_commit / MIB,
            limits.min_commit / MIB
        ))),
        _ => Ok(()),
    }
}

/// Why a running compilation was stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stop {
    Timeout,
    TooMuchWritten,
    DiskLow,
}

impl Stop {
    fn as_str(self) -> &'static str {
        match self {
            Self::Timeout => "timeout",
            Self::TooMuchWritten => "too_much_written",
            Self::DiskLow => "disk_low",
        }
    }

    fn error(self, what: &str, took: Duration, written: u64, limits: &Limits) -> PrepareError {
        match self {
            Self::Timeout => PrepareError::Failed(format!(
                "andruna-app {what} did not finish in {} s",
                limits.timeout.as_secs()
            )),
            Self::TooMuchWritten => PrepareError::Failed(format!(
                "andruna-app {what} wrote {} MiB in {} s, more than the {} MiB allowed",
                written / MIB,
                took.as_secs(),
                limits.max_written / MIB
            )),
            Self::DiskLow => PrepareError::NoSpace(format!(
                "less than {} MiB were left on the disk while andruna-app {what} ran",
                limits.min_free_during / MIB
            )),
        }
    }
}

/// Whether a compilation that ran for `elapsed`, has `written` bytes in its
/// directories and leaves the given free space must be stopped.
fn verdict(
    elapsed: Duration,
    written: u64,
    free_install: Option<u64>,
    free_data: Option<u64>,
    limits: &Limits,
) -> Option<Stop> {
    if [free_install, free_data]
        .iter()
        .flatten()
        .any(|&f| f < limits.min_free_during)
    {
        Some(Stop::DiskLow)
    } else if written > limits.max_written {
        Some(Stop::TooMuchWritten)
    } else if elapsed > limits.timeout {
        Some(Stop::Timeout)
    } else {
        None
    }
}

/// Bytes and files under `dir` (0 when it does not exist). Unreadable
/// entries are skipped.
fn dir_size(dir: &Path) -> (u64, u64) {
    let mut bytes = 0;
    let mut files = 0;
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let Ok(t) = e.file_type() else { continue };
            if t.is_dir() {
                todo.push(e.path());
            } else if let Ok(m) = e.metadata() {
                bytes += m.len();
                files += 1;
            }
        }
    }
    (bytes, files)
}

/// Removes `dir` and logs what could not be removed.
fn remove_dir(dir: &Path) {
    if !dir.exists() {
        return;
    }
    if let Err(e) = std::fs::remove_dir_all(dir) {
        let (bytes, files) = dir_size(dir);
        warn!(
            "runtime_cleanup_failed",
            dir = dir.display(),
            error = e,
            left_mib = bytes / MIB,
            left_files = files
        );
    }
}

/// A log that keeps the first `head` bytes written to it in `out` and the
/// last `tail` bytes in memory, which [`CappedLog::finish`] appends after a
/// note of what was left out. Writes never fail: once `out` refuses one
/// (a full disk), the rest is only counted, so the writer keeps draining.
struct CappedLog<W: Write> {
    out: W,
    out_failed: bool,
    head_left: usize,
    tail: VecDeque<u8>,
    tail_cap: usize,
    total: u64,
    dropped: u64,
}

impl<W: Write> CappedLog<W> {
    fn new(out: W, head: usize, tail: usize) -> Self {
        Self {
            out,
            out_failed: false,
            head_left: head,
            tail: VecDeque::new(),
            tail_cap: tail,
            total: 0,
            dropped: 0,
        }
    }

    fn put(&mut self, buf: &[u8]) {
        self.total += buf.len() as u64;
        let n = buf.len().min(self.head_left);
        if n > 0 {
            self.head_left -= n;
            if !self.out_failed && self.out.write_all(&buf[..n]).is_err() {
                self.out_failed = true;
            }
        }
        let rest = &buf[n..];
        if rest.len() >= self.tail_cap {
            self.dropped += (self.tail.len() + rest.len() - self.tail_cap) as u64;
            self.tail.clear();
            self.tail.extend(&rest[rest.len() - self.tail_cap..]);
        } else {
            self.tail.extend(rest);
            let over = self.tail.len().saturating_sub(self.tail_cap);
            self.tail.drain(..over);
            self.dropped += over as u64;
        }
    }

    /// Writes the kept tail; returns `out` and the bytes left out.
    fn finish(mut self) -> (W, u64) {
        if !self.out_failed {
            if self.dropped > 0 {
                let _ = write!(
                    self.out,
                    "\n[andruna-sysd] {} of {} bytes of output left out\n",
                    self.dropped, self.total
                );
            }
            let (a, b) = self.tail.as_slices();
            let _ = self.out.write_all(a);
            let _ = self.out.write_all(b);
            let _ = self.out.flush();
        }
        (self.out, self.dropped)
    }
}

/// Reads `r` to its end on a thread of its own into a [`CappedLog`] at
/// `path`; the thread returns the bytes left out.
fn drain(
    mut r: impl Read + Send + 'static,
    path: &Path,
    head: usize,
    tail: usize,
) -> std::thread::JoinHandle<u64> {
    let file: Box<dyn Write + Send> = match std::fs::File::create(path) {
        Ok(f) => Box::new(std::io::BufWriter::new(f)),
        Err(_) => Box::new(std::io::sink()),
    };
    std::thread::spawn(move || {
        let mut log = CappedLog::new(file, head, tail);
        let mut buf = vec![0u8; 64 << 10];
        loop {
            match r.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => log.put(&buf[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        log.finish().1
    })
}

/// Waits for the output readers; returns the bytes they left out.
fn join_readers(readers: [Option<std::thread::JoinHandle<u64>>; 2]) -> u64 {
    readers
        .into_iter()
        .flatten()
        .map(|h| h.join().unwrap_or(0))
        .sum()
}

/// The lines of a failed compilation's error output worth reporting: the
/// crash report from its first line (`guest fault` or `host fault`, which
/// name where the fault happened; a frame walk alone does not), at most
/// [`CRASH_LINES`] of it, then the last five lines.
fn failure_lines(log: &str) -> Vec<&str> {
    let lines: Vec<&str> = log.lines().collect();
    let tail_from = lines.len().saturating_sub(5);
    let mut out: Vec<&str> = Vec::new();
    if let Some(start) = lines
        .iter()
        .position(|l| {
            l.contains("[andruna-linker] guest fault") || l.contains("[andruna-linker] host fault")
        })
        .filter(|&s| s < tail_from)
    {
        out.extend(
            lines[start..tail_from.min(start + CRASH_LINES)]
                .iter()
                .copied(),
        );
        if start + CRASH_LINES < tail_from {
            out.push("...");
        }
    }
    out.extend(lines[tail_from..].iter().copied());
    out
}

/// Most lines of a crash report kept by [`failure_lines`].
const CRASH_LINES: usize = 24;

/// Scratch guest root for the boot image compilation.
fn scratch(layout: &Layout) -> PathBuf {
    layout.root.join("tmp").join("boot-image")
}

/// The name of the mutex that one preparation of the runtime in
/// `install_dir` holds, so that the installer's and a starting sysd's
/// never run at once. Case-insensitive, as Windows paths are.
fn lock_name(install_dir: &Path) -> String {
    // FNV-1a over the lower-cased path: mutex names allow no backslash
    // after the namespace.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in install_dir.to_string_lossy().to_lowercase().bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("Local\\AndrunaPrepareRuntime-{h:016x}")
}

/// What tells one runtime build from another: the size and time of
/// `andruna-app.exe` and `libart.so`.
fn runtime_id(rt: &Runtime) -> String {
    let stamp = |p: &Path| {
        std::fs::metadata(p)
            .map(|m| {
                let t = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_secs());
                format!("{}.{t}", m.len())
            })
            .unwrap_or_else(|_| "none".into())
    };
    format!(
        "{}-{}",
        stamp(&rt.app_exe),
        stamp(&rt.art_root.join("lib64").join("libart.so"))
    )
}

/// The failures counted in an attempts file's `text` for runtime `id`
/// (0 for another build or text that does not parse).
fn parse_attempts(text: &str, id: &str) -> u32 {
    let mut it = text.split_whitespace();
    match (it.next(), it.next().and_then(|n| n.parse().ok())) {
        (Some(i), Some(n)) if i == id => n,
        _ => 0,
    }
}

fn format_attempts(id: &str, n: u32) -> String {
    format!("{id} {n}\n")
}

fn read_attempts(file: &Path, id: &str) -> u32 {
    std::fs::read_to_string(file)
        .map(|t| parse_attempts(&t, id))
        .unwrap_or(0)
}

/// Grants the runtime capability and writes the boot image (and the
/// framework's extension) when missing; returns why when either fails.
/// Used by `--prepare-runtime` (the installer) and, in a background
/// thread, at sysd start.
pub fn prepare(rt: &Runtime, layout: &Layout, origin: Origin) -> Result<(), PrepareError> {
    prepare_with(rt, layout, origin, &LIMITS)
}

fn prepare_with(
    rt: &Runtime,
    layout: &Layout,
    origin: Origin,
    limits: &Limits,
) -> Result<(), PrepareError> {
    let t = Instant::now();
    info!(
        "prepare_runtime_started",
        origin = origin.as_str(),
        dir = rt.install_dir.display(),
        version = env!("CARGO_PKG_VERSION"),
        prepared = rt.is_prepared()
    );
    rt.grant().map_err(|e| {
        PrepareError::Failed(format!(
            "granting {}: {e}",
            appcontainer::RUNTIME_CAPABILITY
        ))
    })?;
    info!(
        "runtime_granted",
        dir = rt.install_dir.display(),
        ms = t.elapsed().as_millis()
    );
    if rt.is_prepared() {
        return Ok(());
    }
    let Some(_lock) = sys::create_single_instance_mutex(&lock_name(&rt.install_dir))
        .map_err(|e| PrepareError::Failed(format!("cannot create the preparation lock: {e}")))?
    else {
        warn!("prepare_runtime_busy", origin = origin.as_str());
        return Err(PrepareError::Busy);
    };

    let id = runtime_id(rt);
    let attempts_file = layout.root.join(ATTEMPTS_FILE);
    match origin {
        // A new install deserves a try of its own.
        Origin::Installer => {
            let _ = std::fs::remove_file(&attempts_file);
        }
        Origin::Background => {
            let n = read_attempts(&attempts_file, &id);
            if n >= MAX_BACKGROUND_ATTEMPTS {
                warn!("boot_image_not_retried", attempts = n, runtime = id);
                return Err(PrepareError::GaveUp(n));
            }
        }
    }

    let r = compile_missing(rt, &scratch(layout), limits);
    match &r {
        Ok(()) => {
            let _ = std::fs::remove_file(&attempts_file);
            info!(
                "prepare_runtime_finished",
                origin = origin.as_str(),
                ms = t.elapsed().as_millis()
            );
        }
        Err(e) => {
            let n = read_attempts(&attempts_file, &id) + 1;
            if let Some(p) = attempts_file.parent() {
                let _ = std::fs::create_dir_all(p);
            }
            let _ = std::fs::write(&attempts_file, format_attempts(&id, n));
            warn!(
                "prepare_runtime_failed",
                origin = origin.as_str(),
                ms = t.elapsed().as_millis(),
                attempts = n,
                error = e
            );
        }
    }
    r
}

/// Writes the boot image and the framework's extension that are missing,
/// one after the other, removing the scratch root after each.
fn compile_missing(rt: &Runtime, dir: &Path, limits: &Limits) -> Result<(), PrepareError> {
    if !rt.has_boot_image() {
        info!("boot_image_started", art_root = rt.art_root.display());
        let c = compile_again_after_a_crash("boot_image_failed", || {
            let r = rt.compile_boot_image(dir, limits);
            remove_dir(dir);
            r
        })?;
        log_written("boot_image_written", &c);
    }
    // The framework's extension, on top of the boot image (ADR 0043):
    // without it a framework process opens the framework's jars without an
    // image, which is slower.
    if rt.has_framework() && !rt.framework_boot_image().is_file() {
        info!(
            "framework_boot_image_started",
            art_root = rt.art_root.display()
        );
        let c = compile_again_after_a_crash("framework_boot_image_failed", || {
            let r = rt.compile_framework_boot_image(dir, limits);
            remove_dir(dir);
            r
        })?;
        log_written("framework_boot_image_written", &c);
    }
    Ok(())
}

/// Runs `compile`, and once more at once when the compiler crashed: the
/// same files can compile on the next run, and without the images an app is
/// not compiled when it is installed. Any other failure (too little space
/// or memory, a stopped run, a refused input) would only repeat. Every
/// failure is logged as `failed`, so that a retry that works hides nothing.
fn compile_again_after_a_crash(
    failed: &str,
    mut compile: impl FnMut() -> Result<Compiled, PrepareError>,
) -> Result<Compiled, PrepareError> {
    let first = match compile() {
        Ok(c) => return Ok(c),
        Err(e) => e,
    };
    let again = matches!(first, PrepareError::Crashed(_));
    warn!(failed, run = 1, again = again, error = first);
    if !again {
        return Err(first);
    }
    compile().inspect_err(|e| warn!(failed, run = 2, again = false, error = e))
}

fn log_written(event: &str, c: &Compiled) {
    info!(
        event,
        ms = c.took.as_millis(),
        files = c.files,
        kib = c.bytes >> 10,
        peak_memory_mib = mib(c.peak_memory),
        log_dropped = c.log_dropped
    );
}

/// At sysd start: the same as [`prepare`], in the background, when the
/// runtime is installed next to sysd. Installs report the compile step as
/// unavailable until the boot image exists.
pub fn prepare_in_background(layout: &Layout, store: &Arc<Store>) {
    let Some(rt) = Runtime::beside_exe() else {
        return;
    };
    if rt.is_prepared() {
        // Granting again keeps the capability on files a repair or an
        // update added; it is quick.
        if let Err(e) = rt.grant() {
            warn!("runtime_grant_failed", error = e);
        }
        // Before any app starts: compiled code that does not fit the
        // runtime is removed now, and written again in the background.
        let stale = remove_stale_code(store);
        recompile_in_background(store, stale);
        return;
    }
    let layout = layout.clone();
    let store = store.clone();
    // Without a boot image no app runs compiled code yet; its code is
    // checked once the runtime is prepared.
    let _ = std::thread::Builder::new()
        .name("prepare-runtime".into())
        .spawn(move || {
            if prepare(&rt, &layout, Origin::Background).is_ok() {
                let stale = remove_stale_code(&store);
                recompile(&store, &stale);
            }
        });
}

/// Removes the compiled code of every installed app whose code does not
/// fit the runtime ([`andruna_pkg::compile::stale_reason`]): code compiled
/// by an earlier build against another boot class path or boot image. The
/// app runs with the JIT until [`recompile`] writes new code. Returns the
/// packages whose code was removed.
pub fn remove_stale_code(store: &Store) -> Vec<String> {
    let mut removed = Vec::new();
    for (package, reason) in store.stale_code() {
        match store.remove_code(&package) {
            Ok(()) => {
                info!("app_code_stale", package = package, reason = reason);
                removed.push(package);
            }
            Err(e) => warn!(
                "app_code_remove_failed",
                package = package,
                reason = reason,
                error = e
            ),
        }
    }
    removed
}

/// Compiles the code of `packages` again (dex2oat), one after another.
pub fn recompile(store: &Store, packages: &[String]) {
    for package in packages {
        let t = Instant::now();
        let out = store.recompile(package);
        if out == andruna_pkg::compile::Outcome::Compiled {
            info!(
                "app_recompiled",
                package = package,
                ms = t.elapsed().as_millis()
            );
        } else {
            warn!(
                "app_recompile_failed",
                package = package,
                outcome = out.as_str(),
                error = out.message()
            );
        }
    }
}

/// [`recompile`] on a thread of its own (nothing when `packages` is empty).
pub fn recompile_in_background(store: &Arc<Store>, packages: Vec<String>) {
    if packages.is_empty() {
        return;
    }
    let store = store.clone();
    let _ = std::thread::Builder::new()
        .name("recompile-apps".into())
        .spawn(move || recompile(&store, &packages));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_lines_keep_the_crash_report_head() {
        let mut log = vec!["dex2oat: starting".to_string()];
        log.push("[andruna-linker] guest fault 0xc0000005 at 0x10 libart.so+0x10".into());
        log.push("[andruna-linker]   read from address 0x0".into());
        for i in 0..40 {
            log.push(format!("[andruna-linker]   #{i} frame"));
        }
        log.push("[andruna-lx] process terminated by signal 11".into());
        let l = failure_lines(&log.join("\n")).join("\n");
        assert!(l.starts_with("[andruna-linker] guest fault"), "{l}");
        assert!(l.contains("read from address 0x0"));
        assert!(l.contains("\n...\n"));
        assert!(l.ends_with("process terminated by signal 11"));
        // Without a crash report: the last five lines.
        assert_eq!(failure_lines("a\nb\nc\nd\ne\nf"), ["b", "c", "d", "e", "f"]);
    }

    #[test]
    fn runtime_needs_app_and_art_root() {
        let d = std::env::temp_dir().join(format!("andruna-sysd-rt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("art").join("lib64")).unwrap();
        assert!(Runtime::in_dir(&d).is_none());
        std::fs::write(d.join("andruna-app.exe"), b"").unwrap();
        assert!(Runtime::in_dir(&d).is_none());
        std::fs::write(d.join("art").join("lib64").join("libart.so"), b"").unwrap();
        let rt = Runtime::in_dir(&d).unwrap();
        assert!(!rt.has_boot_image());
        assert!(!rt.has_framework() && !rt.is_prepared());
        assert!(
            rt.framework_boot_image().ends_with(
                Path::new("framework")
                    .join(andruna_pkg::compile::isa())
                    .join("boot-framework.art")
            )
        );
        assert!(
            rt.boot_image().ends_with(
                Path::new("javalib")
                    .join(andruna_pkg::compile::isa())
                    .join("boot.art")
            )
        );
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// A runtime whose andruna-app is cmd.exe: it exits with an error and
    /// writes no image.
    fn failing_runtime(d: &Path) -> Runtime {
        let _ = std::fs::remove_dir_all(d);
        std::fs::create_dir_all(d.join("art").join("lib64")).unwrap();
        std::fs::write(d.join("art").join("lib64").join("libart.so"), b"").unwrap();
        let cmd =
            std::env::var("ComSpec").unwrap_or_else(|_| r"C:\Windows\System32\cmd.exe".into());
        std::fs::copy(cmd, d.join("andruna-app.exe")).unwrap();
        Runtime::in_dir(d).unwrap()
    }

    #[test]
    fn only_a_crash_is_a_crash() {
        // SIGSEGV, SIGABRT, an access violation and a fail-fast in host code.
        for code in [0xE0A0_008B_u32, 0xE0A0_0086, 0xC000_0005, 0xC000_0409] {
            assert!(is_crash(code as i32), "{code:#x}");
        }
        // Exits, SIGKILL, SIGTERM, a terminated job, Ctrl+C or a closed
        // console, a start while the session ends.
        for code in [
            0_u32,
            1,
            2,
            255,
            0xE0A0_0009,
            0xE0A0_000F,
            u32::MAX,
            0xC000_013A,
            0xC000_0142,
        ] {
            assert!(!is_crash(code as i32), "{code:#x}");
        }
    }

    #[test]
    fn a_crashed_compile_runs_once_more_and_no_other_does() {
        let image = Compiled {
            took: Duration::ZERO,
            bytes: 1,
            files: 1,
            peak_memory: None,
            log_dropped: 0,
        };
        let crash = |n: u32| PrepareError::Crashed(format!("crash {n}"));
        // The results of the runs in order; returns the last error, if any,
        // and how many ran.
        let run = |results: Vec<Result<Compiled, PrepareError>>| {
            let mut left = results.into_iter();
            let mut runs = 0;
            let r = compile_again_after_a_crash("boot_image_failed", || {
                runs += 1;
                left.next().expect("no further run")
            });
            (r.err(), runs)
        };
        assert_eq!(run(vec![Ok(image)]), (None, 1));
        assert_eq!(run(vec![Err(crash(1)), Ok(image)]), (None, 2));
        assert_eq!(run(vec![Err(crash(1)), Err(crash(2))]), (Some(crash(2)), 2));
        let space = PrepareError::NoSpace("full".into());
        assert_eq!(
            run(vec![Err(crash(1)), Err(space.clone())]),
            (Some(space.clone()), 2)
        );
        for e in [
            space,
            PrepareError::NoMemory("full".into()),
            PrepareError::Failed("refused".into()),
        ] {
            assert_eq!(run(vec![Err(e.clone())]), (Some(e), 1));
        }
    }

    #[test]
    fn failed_compile_leaves_no_image() {
        let d = std::env::temp_dir().join(format!("andruna-sysd-rt-fail-{}", std::process::id()));
        let rt = failing_runtime(&d);
        std::fs::create_dir_all(rt.boot_image_dir()).unwrap();
        std::fs::write(rt.boot_image_dir().join("boot.oat"), b"partial").unwrap();
        let e = rt
            .compile_boot_image(&d.join("scratch"), &LIMITS)
            .unwrap_err();
        assert!(matches!(e, PrepareError::Failed(_)), "{e}");
        assert!(e.to_string().contains("--compile-boot"), "{e}");
        assert!(!rt.boot_image_dir().exists());
        std::fs::create_dir_all(rt.framework_boot_image_dir()).unwrap();
        std::fs::write(
            rt.framework_boot_image_dir().join("boot-framework.oat"),
            b"partial",
        )
        .unwrap();
        let e = rt
            .compile_framework_boot_image(&d.join("scratch"), &LIMITS)
            .unwrap_err();
        assert!(e.to_string().contains("--framework --compile-boot"), "{e}");
        assert!(!rt.framework_boot_image_dir().exists());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn compile_refuses_to_start_without_space() {
        let d = std::env::temp_dir().join(format!("andruna-sysd-rt-space-{}", std::process::id()));
        let rt = failing_runtime(&d);
        // No disk has this much free: the check refuses before andruna-app
        // starts, so nothing is written.
        let limits = Limits {
            min_free_before: u64::MAX / 4,
            ..LIMITS
        };
        let scratch = d.join("scratch");
        let e = rt.compile_boot_image(&scratch, &limits).unwrap_err();
        assert!(matches!(e, PrepareError::NoSpace(_)), "{e}");
        assert!(!scratch.exists());
        assert!(!rt.boot_image_dir().exists());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn compile_refuses_to_start_without_commit() {
        let d = std::env::temp_dir().join(format!("andruna-sysd-rt-mem-{}", std::process::id()));
        let rt = failing_runtime(&d);
        let limits = Limits {
            min_commit: u64::MAX,
            ..LIMITS
        };
        let scratch = d.join("scratch");
        let e = rt.compile_boot_image(&scratch, &limits).unwrap_err();
        assert!(matches!(e, PrepareError::NoMemory(_)), "{e}");
        assert!(!scratch.exists());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn background_gives_up_after_the_bounded_attempts() {
        let d = std::env::temp_dir().join(format!("andruna-sysd-rt-tries-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let rt = failing_runtime(&d.join("install"));
        let layout = Layout::new(d.join("data"));
        let file = layout.root.join(ATTEMPTS_FILE);
        let id = runtime_id(&rt);
        for n in 1..=MAX_BACKGROUND_ATTEMPTS {
            let e = prepare_with(&rt, &layout, Origin::Background, &LIMITS).unwrap_err();
            assert!(matches!(e, PrepareError::Failed(_)), "{e}");
            assert_eq!(read_attempts(&file, &id), n);
            // Nothing stays in the scratch root.
            assert!(!scratch(&layout).exists());
        }
        let e = prepare_with(&rt, &layout, Origin::Background, &LIMITS).unwrap_err();
        assert_eq!(e, PrepareError::GaveUp(MAX_BACKGROUND_ATTEMPTS));
        // The installer tries again and counts from the start.
        let e = prepare_with(&rt, &layout, Origin::Installer, &LIMITS).unwrap_err();
        assert!(matches!(e, PrepareError::Failed(_)), "{e}");
        assert_eq!(read_attempts(&file, &id), 1);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_second_preparation_of_one_runtime_is_busy() {
        let d = std::env::temp_dir().join(format!("andruna-sysd-rt-busy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let rt = failing_runtime(&d.join("install"));
        let layout = Layout::new(d.join("data"));
        let held = sys::create_single_instance_mutex(&lock_name(&rt.install_dir))
            .unwrap()
            .unwrap();
        let e = prepare_with(&rt, &layout, Origin::Background, &LIMITS).unwrap_err();
        assert_eq!(e, PrepareError::Busy);
        // Busy is not a failure of the runtime: nothing is counted.
        assert!(!layout.root.join(ATTEMPTS_FILE).exists());
        drop(held);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn lock_name_is_per_folder_and_ignores_case() {
        let a = lock_name(Path::new(r"C:\Users\x\AppData\Local\Programs\Andruna"));
        let b = lock_name(Path::new(r"c:\users\X\appdata\local\programs\andruna"));
        let c = lock_name(Path::new(r"C:\Other\Andruna"));
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert!(a.starts_with("Local\\AndrunaPrepareRuntime-"));
        assert_eq!(a.matches('\\').count(), 1);
    }

    #[test]
    fn attempts_belong_to_one_runtime_build() {
        assert_eq!(
            parse_attempts(&format_attempts("10.1-20.2", 2), "10.1-20.2"),
            2
        );
        // Another build starts from 0.
        assert_eq!(
            parse_attempts(&format_attempts("10.1-20.2", 2), "11.1-20.2"),
            0
        );
        assert_eq!(parse_attempts("", "a"), 0);
        assert_eq!(parse_attempts("a x", "a"), 0);
    }

    #[test]
    fn space_check_wants_the_image_and_a_reserve() {
        let l = &LIMITS;
        let need = BOOT_IMAGE_BYTES;
        assert!(
            check_space(
                need,
                Some(need + l.min_free_before),
                Some(l.min_free_before),
                l
            )
            .is_ok()
        );
        assert!(matches!(
            check_space(need, Some(need + l.min_free_before - 1), Some(u64::MAX), l),
            Err(PrepareError::NoSpace(m)) if m.contains("install folder")
        ));
        assert!(matches!(
            check_space(need, Some(u64::MAX), Some(l.min_free_before - 1), l),
            Err(PrepareError::NoSpace(m)) if m.contains("data folder")
        ));
        // Unknown free space is not held against it.
        assert!(check_space(need, None, None, l).is_ok());
    }

    #[test]
    fn memory_check_wants_available_commit() {
        let l = &LIMITS;
        let m = |c| {
            Some(sys::MemoryStatus {
                total_phys: 8 * GIB,
                avail_phys: GIB,
                avail_commit: c,
            })
        };
        assert!(check_memory(m(l.min_commit), l).is_ok());
        assert!(matches!(
            check_memory(m(l.min_commit - 1), l),
            Err(PrepareError::NoMemory(_))
        ));
        assert!(check_memory(None, l).is_ok());
    }

    #[test]
    fn verdict_stops_a_runaway() {
        let l = &LIMITS;
        let ok = Some(100 * GIB);
        let s = Duration::from_secs(1);
        assert_eq!(verdict(s, 0, ok, ok, l), None);
        assert_eq!(verdict(s, l.max_written, ok, ok, l), None);
        assert_eq!(
            verdict(s, l.max_written + 1, ok, ok, l),
            Some(Stop::TooMuchWritten)
        );
        assert_eq!(verdict(l.timeout + s, 0, ok, ok, l), Some(Stop::Timeout));
        let low = Some(l.min_free_during - 1);
        assert_eq!(verdict(s, 0, low, ok, l), Some(Stop::DiskLow));
        assert_eq!(verdict(s, 0, ok, low, l), Some(Stop::DiskLow));
        assert_eq!(verdict(s, 0, None, None, l), None);
        // A full disk is named as such, so the installer can say so.
        assert!(matches!(
            Stop::DiskLow.error("--compile-boot", s, 0, l),
            PrepareError::NoSpace(_)
        ));
    }

    #[test]
    fn capped_log_keeps_small_output_whole() {
        let mut log = CappedLog::new(Vec::new(), 8, 4);
        log.put(b"abc");
        log.put(b"def");
        let (out, dropped) = log.finish();
        assert_eq!(out, b"abcdef");
        assert_eq!(dropped, 0);
    }

    #[test]
    fn capped_log_keeps_head_and_tail_of_a_flood() {
        let mut log = CappedLog::new(Vec::new(), 4, 3);
        log.put(b"0123");
        for _ in 0..1000 {
            log.put(b"xxxxxxxxxx");
        }
        log.put(b"ab");
        log.put(b"c");
        let (out, dropped) = log.finish();
        let text = String::from_utf8(out).unwrap();
        assert!(text.starts_with("0123\n[andruna-sysd] "), "{text}");
        assert!(text.ends_with("abc"), "{text}");
        assert_eq!(dropped, 10_000);
        assert!(text.contains("10000 of 10007 bytes"), "{text}");
        // One write larger than the tail.
        let mut log = CappedLog::new(Vec::new(), 2, 3);
        log.put(b"0123456789");
        let (out, dropped) = log.finish();
        assert!(String::from_utf8(out).unwrap().ends_with("789"));
        assert_eq!(dropped, 5);
    }

    #[test]
    fn capped_log_keeps_counting_after_the_disk_refuses() {
        struct Full;
        impl Write for Full {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("disk full"))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut log = CappedLog::new(Full, 4, 4);
        log.put(b"0123456789");
        log.put(b"0123456789");
        let (_, dropped) = log.finish();
        assert_eq!(dropped, 12);
    }

    #[test]
    fn dir_size_counts_nested_files() {
        let d = std::env::temp_dir().join(format!("andruna-sysd-rt-size-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("a").join("b")).unwrap();
        std::fs::write(d.join("x"), [0u8; 10]).unwrap();
        std::fs::write(d.join("a").join("b").join("y"), [0u8; 5]).unwrap();
        assert_eq!(dir_size(&d), (15, 2));
        assert_eq!(dir_size(&d.join("missing")), (0, 0));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn prepared_needs_the_extension_only_with_the_framework() {
        let d = std::env::temp_dir().join(format!("andruna-sysd-rt-fw-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let art = d.join("art");
        std::fs::create_dir_all(art.join("lib64")).unwrap();
        std::fs::write(art.join("lib64").join("libart.so"), b"").unwrap();
        std::fs::write(d.join("andruna-app.exe"), b"").unwrap();
        let rt = Runtime::in_dir(&d).unwrap();
        std::fs::create_dir_all(rt.boot_image_dir()).unwrap();
        std::fs::write(rt.boot_image(), b"").unwrap();
        assert!(rt.is_prepared());
        for f in [
            r"bin\andruna_app_process",
            r"lib64\libandroid_runtime.so",
            r"framework\framework.jar",
            r"framework\framework-location.jar",
            r"framework\framework-telecom.jar",
            r"framework\framework-res.apk",
            r"framework\andruna-services.jar",
        ] {
            let p = art.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b"").unwrap();
        }
        assert!(rt.has_framework());
        assert!(!rt.is_prepared());
        std::fs::create_dir_all(rt.framework_boot_image_dir()).unwrap();
        std::fs::write(rt.framework_boot_image(), b"").unwrap();
        assert!(rt.is_prepared());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
