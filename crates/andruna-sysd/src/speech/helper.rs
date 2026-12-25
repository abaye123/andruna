//! The processes in which Windows' voices speak (ADR 0287). A voice is code
//! of its maker's that Windows loads into the process that uses it: one
//! that crashes or never returns ends or holds up a process of its own, not
//! sysd and with it every app.
//!
//! The process is this program again (`--speech`), as the watcher of ADR
//! 0267 is, in a job that ends it with sysd. It gets one end of a pipe,
//! whose handle value is the only line of its standard input, and answers
//! one [`Request`] after another on it:
//!
//! | first byte | to sysd | rest |
//! | --- | --- | --- |
//! | 1 | a [`Frame`]; `End` is the last | the frame |
//! | 2 | some of the voices; none ends the list | a [`Response::Voices`] |
//! | 3 | it failed; the last | `i32` error code |
//!
//! A message with nothing but a 0 asks it to stop the request it is at.
//! One process has one request at a time.

use std::io::{self, BufRead, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use andruna_ipc::speech::{Frame, MAX_TEXT, Request, Response, Voice};
use andruna_seqpacket::{Error as PacketError, Send as How, SeqPacket};
use windows::Win32::Foundation::{ERROR_BUSY, ERROR_CANCELLED, ERROR_INVALID_DATA, ERROR_TIMEOUT};

use super::{Failed, LIMIT, Synthesizer, Utterance};
use crate::appcontainer::spawn_lock;
use crate::sys::Job;
use crate::{info, warn};

/// The program's argument that makes it such a process.
pub const ARGUMENT: &str = "--speech";

/// This program, for its other processes: the running one, or for a test
/// that has a supervisor of its own the one beside the app host.
pub fn sysd(app_host: &Path) -> PathBuf {
    const NAME: &str = "andruna-sysd.exe";
    std::env::current_exe()
        .ok()
        .filter(|p| p.file_name().is_some_and(|n| n.eq_ignore_ascii_case(NAME)))
        .unwrap_or_else(|| app_host.with_file_name(NAME))
}

const CANCEL: u8 = 0;
const FRAME: u8 = 1;
const VOICES: u8 = 2;
const FAILED: u8 = 3;

/// How many voices are in one message.
const VOICES_IN_ONE: usize = 32;
/// How often a wait looks whether the app still listens.
const SLICE: Duration = Duration::from_millis(20);
/// The most memory one process may commit.
const MEMORY: u64 = 1 << 30;
/// The most sound of one utterance: the longest text at half the speed is a
/// fifth of it.
const MAX_SOUND: usize = 128 << 20;

/// How many processes there may be, and how long each step may take.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Utterances at the same time, of all apps. The list of voices may
    /// have one process more, so that it never waits for them.
    pub speaking: usize,
    /// The list of voices, with the start of a process.
    pub voices: Duration,
    /// One utterance; more than [`LIMIT`], which the process keeps itself.
    pub speak: Duration,
    /// The end of an utterance nobody hears any more.
    pub stop: Duration,
    /// How long a process without work is kept.
    pub idle: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            speaking: 6,
            voices: Duration::from_secs(10),
            speak: LIMIT + Duration::from_secs(5),
            stop: Duration::from_secs(1),
            idle: Duration::from_secs(60),
        }
    }
}

/// Makes the command that starts a process.
pub type Program = Box<dyn Fn() -> io::Result<Command> + Send + Sync>;

/// A [`Synthesizer`] in processes of its own.
pub struct Helpers(Arc<Pool>);

struct Pool {
    program: Program,
    limits: Limits,
    state: Mutex<State>,
    freed: Condvar,
}

#[derive(Default)]
struct State {
    /// The processes, also those without work and those being started.
    count: usize,
    /// Those that speak, or are taken for it.
    speaking: usize,
    /// Those without work, and since when; the last used is the last.
    idle: Vec<(Instant, Helper)>,
    /// A thread ends those that are idle too long.
    watched: bool,
    /// The voices of the last list.
    known: Vec<String>,
}

/// One process; it ends when this is dropped.
struct Helper {
    pipe: SeqPacket,
    child: Child,
    /// Kills the process when it closes.
    _job: Job,
}

impl Helper {
    fn start(program: &Program) -> io::Result<Self> {
        let mut cmd = program()?;
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        crate::sys::no_console_window(&mut cmd);
        // Not while another process's handles can be inherited.
        let spawning = spawn_lock();
        let spawned = cmd.spawn();
        drop(spawning);
        let mut child = spawned?;
        // It waits for its standard input, so nothing of a voice's runs
        // before it is in the job; without sysd it reads the end and ends.
        let ready = || -> io::Result<(SeqPacket, Job)> {
            let job = Job::with_memory_limit(MEMORY)?;
            job.assign(&child)?;
            let (pipe, theirs) = SeqPacket::pair()?;
            let handle = theirs.duplicate_into(child.as_raw_handle(), false)?;
            let mut stdin = child.stdin.take().ok_or(io::ErrorKind::BrokenPipe)?;
            writeln!(stdin, "{handle}")?;
            Ok((pipe, job))
        }();
        match ready {
            Ok((pipe, job)) => Ok(Self {
                pipe,
                child,
                _job: job,
            }),
            Err(e) => {
                let _ = child.kill();
                Err(e)
            }
        }
    }

    /// Whether it waits for a request.
    fn waits(&self) -> bool {
        matches!(self.pipe.has_message(), Ok(false))
    }

    /// Its exit code, when it ended by itself.
    fn ended(&mut self) -> Option<i32> {
        // Its pipe closes a little before it counts as ended.
        let until = Instant::now() + Duration::from_millis(500);
        while Instant::now() < until {
            if let Ok(Some(s)) = self.child.try_wait() {
                return s.code();
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        None
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

/// One of the pool's processes while it works.
struct Lease {
    pool: Arc<Pool>,
    speaks: bool,
    helper: Option<Helper>,
}

impl Lease {
    /// Its work is done: it may get other work.
    fn give_back(mut self) {
        let Some(h) = self.helper.take() else { return };
        let speaks = std::mem::take(&mut self.speaks);
        let mut s = self.pool.lock();
        s.speaking -= usize::from(speaks);
        s.idle.push((Instant::now(), h));
        let watch = !std::mem::replace(&mut s.watched, true);
        drop(s);
        self.pool.freed.notify_all();
        if watch {
            let pool = Arc::downgrade(&self.pool);
            let started = std::thread::Builder::new()
                .name("speech-idle".into())
                .spawn(move || watch_idle(pool));
            if started.is_err() {
                // The next one tries again.
                self.pool.lock().watched = false;
            }
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let ended = self.helper.take().map(drop).is_some();
        if ended || self.speaks {
            let mut s = self.pool.lock();
            s.count -= usize::from(ended);
            s.speaking -= usize::from(self.speaks);
            drop(s);
            self.pool.freed.notify_all();
        }
    }
}

/// Ends the processes that are idle too long, until none is idle.
fn watch_idle(pool: Weak<Pool>) {
    let mut pause = Duration::ZERO;
    loop {
        std::thread::sleep(pause);
        let Some(p) = pool.upgrade() else { return };
        let limit = p.limits.idle;
        let mut s = p.lock();
        let old: Vec<_> = s
            .idle
            .extract_if(.., |(since, _)| since.elapsed() >= limit)
            .collect();
        s.count -= old.len();
        match s.idle.iter().map(|(since, _)| *since).min() {
            Some(since) => pause = limit.saturating_sub(since.elapsed()),
            None => {
                s.watched = false;
                drop(s);
                drop(old);
                return;
            }
        }
    }
}

/// Takes a message, by its kind; whether it was the last.
type Each<'a> = dyn FnMut(u8, &[u8]) -> Result<bool, Failed> + 'a;

/// What came instead of the next message.
enum NoMessage {
    /// Nobody listens any more.
    Gone,
    /// Too late, or nothing a synthesizer says.
    Bad(Failed),
    /// The process ended.
    Ended,
}

fn failed(e: windows::Win32::Foundation::WIN32_ERROR) -> Failed {
    Failed(e.to_hresult().0)
}

impl Pool {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// An idle process, or a new one while there is a place for it. Speech
    /// never has them all: one place is the list's, also when its process
    /// is idle.
    fn take(
        self: &Arc<Self>,
        speaks: bool,
        until: Instant,
        gone: &dyn Fn() -> bool,
    ) -> Result<Lease, Failed> {
        let mut s = self.lock();
        loop {
            // Dropped without the lock.
            let mut dead = Vec::new();
            let mut idle = None;
            let allowed = !speaks || s.speaking < self.limits.speaking;
            while allowed && let Some((_, h)) = s.idle.pop() {
                if h.waits() {
                    idle = Some(h);
                    break;
                }
                s.count -= 1;
                dead.push(h);
            }
            let start = allowed && idle.is_none() && s.count <= self.limits.speaking;
            if start {
                s.count += 1;
            }
            if start || idle.is_some() {
                s.speaking += usize::from(speaks);
                drop(s);
                drop(dead);
                let mut lease = Lease {
                    pool: self.clone(),
                    speaks,
                    helper: idle,
                };
                if start {
                    let t = Instant::now();
                    match Helper::start(&self.program) {
                        Ok(h) => {
                            info!(
                                "speech_helper_started",
                                pid = h.child.id(),
                                ms = t.elapsed().as_millis()
                            );
                            lease.helper = Some(h);
                        }
                        Err(e) => {
                            self.lock().count -= 1;
                            self.freed.notify_all();
                            warn!("speech_helper_not_started", error = e);
                            return Err(Failed(e.raw_os_error().unwrap_or(-1)));
                        }
                    }
                }
                return Ok(lease);
            }
            if gone() {
                return Err(failed(ERROR_CANCELLED));
            }
            if Instant::now() >= until {
                return Err(failed(ERROR_BUSY));
            }
            s = self
                .freed
                .wait_timeout(s, SLICE)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

impl Helpers {
    /// Processes of `sysd`, this program.
    pub fn of(sysd: &Path) -> Self {
        let exe = sysd.to_path_buf();
        Self::with(
            Box::new(move || {
                let mut c = Command::new(&exe);
                c.arg(ARGUMENT);
                Ok(c)
            }),
            Limits::default(),
        )
    }

    pub fn with(program: Program, limits: Limits) -> Self {
        Self(Arc::new(Pool {
            program,
            limits,
            state: Mutex::default(),
            freed: Condvar::new(),
        }))
    }

    /// The processes there are, and how many of them have no work.
    pub fn count(&self) -> (usize, usize) {
        let s = self.0.lock();
        (s.count, s.idle.len())
    }

    /// The next message of `h`, never empty.
    fn next(h: &Helper, until: Instant, gone: &dyn Fn() -> bool) -> Result<Vec<u8>, NoMessage> {
        loop {
            // Not after a message: that may be the last one.
            if gone() {
                return Err(NoMessage::Gone);
            }
            match h.pipe.recv(Some(SLICE)) {
                Ok(m) if !m.is_empty() => return Ok(m),
                Err(PacketError::Timeout) if Instant::now() < until => {}
                Err(PacketError::Timeout) => {
                    return Err(NoMessage::Bad(failed(ERROR_TIMEOUT)));
                }
                Err(PacketError::Closed) => return Err(NoMessage::Ended),
                Ok(_) | Err(_) => return Err(NoMessage::Bad(failed(ERROR_INVALID_DATA))),
            }
        }
    }

    /// Sends `request` and gives what is answered to `each`, which says
    /// whether that was the last; ends too when nobody listens any more. The
    /// process is used again only after an answer without a failure.
    fn ask(
        &self,
        what: &str,
        request: &Request,
        speaks: bool,
        limit: Duration,
        gone: &dyn Fn() -> bool,
        each: &mut Each<'_>,
    ) -> Result<(), Failed> {
        let mut lease = match self.0.take(speaks, Instant::now() + limit, gone) {
            Ok(l) => l,
            Err(_) if gone() => return Ok(()),
            Err(e) => return Err(e),
        };
        let until = Instant::now() + limit;
        let Some(h) = lease.helper.as_mut() else {
            return Err(failed(ERROR_BUSY));
        };
        // One message, smaller than the pipe's buffer: it does not wait. An
        // error is the end of the process, which the first receive says.
        let _ = h.pipe.send(request.encode().expose(), How::Block);
        loop {
            match Self::next(h, until, gone) {
                Ok(m) if m[0] == FAILED => {
                    let code = m[1..].try_into().map_or(-1, i32::from_le_bytes);
                    return Err(Failed(code));
                }
                Ok(m) => {
                    if each(m[0], &m[1..])? {
                        lease.give_back();
                        return Ok(());
                    }
                }
                Err(NoMessage::Gone) => {
                    if Self::stop(h, Instant::now() + self.0.limits.stop) {
                        lease.give_back();
                    }
                    return Ok(());
                }
                Err(NoMessage::Bad(e)) => {
                    warn!("speech_helper_given_up", pid = h.child.id(), at = what);
                    return Err(e);
                }
                Err(NoMessage::Ended) => {
                    let code = h.ended().unwrap_or(-1);
                    warn!(
                        "speech_helper_ended",
                        pid = h.child.id(),
                        at = what,
                        code = format!("{code:#010x}")
                    );
                    return Err(Failed(code));
                }
            }
        }
    }

    /// Stops an utterance; whether the process waits for the next.
    fn stop(h: &Helper, until: Instant) -> bool {
        let _ = h.pipe.send(&[CANCEL], How::Block);
        let end = Frame::End.encode();
        loop {
            match Self::next(h, until, &|| false) {
                Ok(m) if m[0] == FAILED || m[1..] == end => return true,
                Ok(_) => {}
                Err(_) => return false,
            }
        }
    }
}

impl Synthesizer for Helpers {
    fn voices(&self) -> Result<(String, Vec<Voice>), Failed> {
        let l = &self.0.limits;
        let (mut default, mut voices) = (String::new(), Vec::new());
        self.ask(
            "voices",
            &Request::Voices,
            false,
            l.voices,
            &|| false,
            &mut |kind, m| match (kind, Response::decode(m)) {
                (
                    VOICES,
                    Ok(Response::Voices {
                        default: d,
                        voices: v,
                    }),
                ) => {
                    default = d;
                    let last = v.is_empty();
                    voices.extend(v);
                    Ok(last)
                }
                _ => Err(failed(ERROR_INVALID_DATA)),
            },
        )?;
        self.0.lock().known = voices.iter().map(|v| v.id.clone()).collect();
        Ok((default, voices))
    }

    fn has(&self, voice: &str) -> Result<bool, Failed> {
        if self.0.lock().known.iter().any(|k| k == voice) {
            return Ok(true);
        }
        Ok(self.voices()?.1.iter().any(|v| v.id == voice))
    }

    /// A thread of its own receives, whatever the app does: one that does not
    /// read holds up its own thread, never a process.
    fn speak(
        &self,
        u: &Utterance,
        gone: &dyn Fn() -> bool,
        out: &mut dyn FnMut(Frame) -> bool,
    ) -> Result<(), Failed> {
        let percent = |f: f64| (f * 100.0).round() as u32;
        let request = Request::Speak {
            voice: u.voice.into(),
            text: u.text.into(),
            rate: percent(u.rate),
            pitch: percent(u.pitch),
        };
        let stop = AtomicBool::new(false);
        let (tx, rx) = mpsc::channel();
        let r = std::thread::scope(|s| {
            let receiver = std::thread::Builder::new()
                .name("speech-receive".into())
                .spawn_scoped(s, || self.receive(&request, &stop, tx))
                .map_err(|e| Failed(e.raw_os_error().unwrap_or(-1)))?;
            loop {
                let open = match rx.recv_timeout(SLICE) {
                    Ok(f) => out(f),
                    Err(RecvTimeoutError::Timeout) => !gone(),
                    Err(RecvTimeoutError::Disconnected) => break,
                };
                if !open {
                    stop.store(true, Ordering::Relaxed);
                    break;
                }
            }
            receiver
                .join()
                .unwrap_or_else(|_| Err(failed(ERROR_INVALID_DATA)))
        });
        if r.is_err() {
            // The voice may be gone: the next request looks.
            self.0.lock().known.clear();
        }
        r
    }
}

impl Helpers {
    /// Gives `to` what one process answers to `request`, until `stop`.
    fn receive(
        &self,
        request: &Request,
        stop: &AtomicBool,
        to: mpsc::Sender<Frame>,
    ) -> Result<(), Failed> {
        let l = &self.0.limits;
        let mut size = 0;
        self.ask(
            "speak",
            request,
            true,
            l.speak,
            &|| stop.load(Ordering::Relaxed),
            &mut |kind, m| match (kind, Frame::decode(m)) {
                (FRAME, Ok(Frame::End)) => Ok(true),
                (FRAME, Ok(f)) if size <= MAX_SOUND => {
                    size += m.len();
                    // Nobody takes it when it is being stopped.
                    let _ = to.send(f);
                    Ok(false)
                }
                _ => Err(failed(ERROR_INVALID_DATA)),
            },
        )
    }
}

/// The process's side: answers requests with `synthesizer` until sysd
/// closes the pipe. The exit code.
pub fn serve(synthesizer: &dyn Synthesizer) -> i32 {
    crate::sys::end_quietly_on_a_crash();
    let mut line = String::new();
    let handle = match io::stdin().lock().read_line(&mut line) {
        Ok(_) => line.trim().parse::<usize>(),
        Err(_) => return crate::EXIT_STARTUP_FAILED,
    };
    let Ok(handle) = handle else {
        return crate::EXIT_USAGE;
    };
    if !andruna_seqpacket::is_seqpacket(handle as *mut _) {
        return crate::EXIT_USAGE;
    }
    // SAFETY: the handle sysd made in this process for this pipe, checked
    // above; nothing else here knows it.
    let handle = unsafe { OwnedHandle::from_raw_handle(handle as *mut _) };
    let Ok(pipe) = SeqPacket::from_handle(handle) else {
        return crate::EXIT_STARTUP_FAILED;
    };
    loop {
        let m = match pipe.recv(None) {
            Ok(m) => m,
            Err(PacketError::Closed) => return crate::EXIT_OK,
            Err(_) => return crate::EXIT_STARTUP_FAILED,
        };
        if m == [CANCEL] {
            // What it stopped was done already.
            continue;
        }
        let Ok(request) = Request::decode(&m) else {
            return crate::EXIT_USAGE;
        };
        if !answer(synthesizer, request, &pipe) {
            return crate::EXIT_OK;
        }
    }
}

/// Answers one request; whether sysd still listens.
fn answer(synthesizer: &dyn Synthesizer, request: Request, pipe: &SeqPacket) -> bool {
    let send = |kind: u8, body: &[u8]| {
        let mut m = Vec::with_capacity(1 + body.len());
        m.push(kind);
        m.extend(body);
        pipe.send(&m, How::Block).is_ok()
    };
    let r = match request {
        Request::Voices => synthesizer.voices().map(|(default, voices)| {
            voices.chunks(VOICES_IN_ONE).chain([&[][..]]).all(|some| {
                let r = Response::Voices {
                    default: default.clone(),
                    voices: some.to_vec(),
                };
                send(VOICES, r.encode().expose())
            })
        }),
        Request::Speak { ref text, .. } if text.encode_utf16().count() > MAX_TEXT => {
            Err(failed(ERROR_INVALID_DATA))
        }
        Request::Speak {
            voice,
            text,
            rate,
            pitch,
        } => {
            let u = Utterance {
                voice: &voice,
                text: &text,
                rate: f64::from(rate) / 100.0,
                pitch: f64::from(pitch) / 100.0,
            };
            // A message is the wish to stop.
            let gone = || !matches!(pipe.has_message(), Ok(false));
            let mut open = true;
            synthesizer
                .speak(&u, &gone, &mut |f| {
                    open = open && !gone() && send(FRAME, &f.encode());
                    open
                })
                .map(|()| send(FRAME, &Frame::End.encode()))
        }
    };
    r.unwrap_or_else(|Failed(code)| send(FAILED, &code.to_le_bytes()))
}
