//! What apps print, given to a Windows printer (ADR 0242).
//!
//! The system server asks for Windows' print dialog ([`Print::open`])
//! before the app lays its document out, so the app gets the paper the user
//! chose. The app's own process then turns its PDF into pictures of the
//! pages; each is written into a file that [`Print::page`] creates and goes
//! to the printer with [`Print::draw`]. sysd never reads a PDF of an app's.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use andruna_ipc::broker::{Caller, ErrorCode, PrintOutcome, PrintSetup, Reply};

use crate::{info, warn};

mod win;

pub use win::WindowsPrinter;

/// Most jobs of one app at a time, the dialog included.
const MAX_OPEN: usize = 4;
/// How long a job waits for the app's next page before it is given up.
pub const IDLE: Duration = Duration::from_secs(15 * 60);
/// The finest pages asked for.
const MAX_DPI: u32 = 300;
/// The most pixels of a page.
const MAX_PIXELS: u64 = 40_000_000;
/// Bytes of a pixel.
const PIXEL: u64 = 4;
/// The longest title given to the printer's queue.
const TITLE_CHARS: usize = 120;

/// What the dialog starts with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    /// The name of the job in the printer's queue.
    pub title: String,
    /// The paper the app asks for, in mils as it lies; 0: none.
    pub width: u32,
    pub height: u32,
    pub mono: bool,
}

/// How a page went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Drawn {
    Done,
    /// The user gave up a question of the printer's own.
    Canceled,
}

/// A job of a printer the user chose.
pub trait Sheets: Send {
    /// Prints one page: `pixel_width` x `pixel_height` pixels of the setup.
    fn draw(&mut self, pixels: Vec<u8>) -> Result<Drawn, String>;
    /// Ends the job: with all its pages, or given up.
    fn end(self: Box<Self>, finished: bool) -> Result<(), String>;
}

/// The setup the user chose and the job, or `None` when they closed the
/// dialog.
pub type Opened = Option<(PrintSetup, Box<dyn Sheets>)>;

/// Windows' printers. [`WindowsPrinter`] in sysd; tests may give another
/// one to exercise the service without a person or a printer.
pub trait Printer: Send + Sync {
    /// Shows the print dialog over the window `hwnd` and waits for the user.
    fn open(&self, hwnd: isize, request: &Request) -> Result<Opened, String>;
}

/// What the service asks of the supervisor.
pub struct Hooks {
    /// The app's task window, with the right to the foreground.
    pub window_of: crate::hello::WindowLookup,
    /// Tells the user that the app's document was not printed.
    pub failed: Box<dyn Fn(&str) + Send + Sync>,
}

/// A job after its dialog.
struct Job {
    setup: PrintSetup,
    sheets: Box<dyn Sheets>,
    /// The page being written.
    page: Option<PathBuf>,
    drawn: u32,
    /// A page of it did not get to the printer.
    failed: bool,
}

/// A job, and since when nothing was asked of it. `None` in it: its dialog
/// is open.
struct Entry {
    job: Arc<Mutex<Option<Job>>>,
    used: Instant,
}

type Key = (String, u32);

pub struct Print {
    dir: PathBuf,
    hooks: Hooks,
    printer: Mutex<Arc<dyn Printer>>,
    jobs: Mutex<HashMap<Key, Entry>>,
}

fn locked<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The size of the pages asked for on paper of `width` x `height` mils for
/// a printer of `dpi`: their dots per inch, and the paper in them.
fn page_pixels(width: u32, height: u32, dpi: u32) -> (u32, u32, u32) {
    let at = |dpi: u32| {
        let px = |mils: u32| ((u64::from(mils) * u64::from(dpi)).div_ceil(1000)).max(1);
        (px(width), px(height))
    };
    let mut dpi = dpi.clamp(1, MAX_DPI);
    loop {
        let (w, h) = at(dpi);
        if w * h <= MAX_PIXELS || dpi == 1 {
            return (dpi, w as u32, h as u32);
        }
        dpi -= 1;
    }
}

/// The name of the job in the printer's queue.
fn title(asked: &str) -> String {
    let t: String = asked
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(TITLE_CHARS)
        .collect();
    match t.trim() {
        "" => "Andruna".into(),
        t => t.into(),
    }
}

impl Print {
    /// Keeps the pages being printed under `dir` (emptied now).
    pub fn new(dir: PathBuf, printer: Box<dyn Printer>, hooks: Hooks) -> Self {
        let _ = std::fs::remove_dir_all(&dir);
        Self {
            dir,
            hooks,
            printer: Mutex::new(printer.into()),
            jobs: Mutex::default(),
        }
    }

    /// Prints with `printer` from now on: a guest test has nobody to answer
    /// Windows' dialog.
    pub fn set_printer(&self, printer: Box<dyn Printer>) {
        *locked(&self.printer) = printer.into();
    }

    /// Gives up the jobs nothing was asked of for [`IDLE`]: the system
    /// server they came from is gone.
    fn sweep(&self) {
        let old: Vec<Entry> = {
            let mut jobs = locked(&self.jobs);
            let keys: Vec<Key> = jobs
                .iter()
                // A dialog or a page under way holds the lock.
                .filter(|(_, e)| {
                    e.used.elapsed() >= IDLE && e.job.try_lock().is_ok_and(|j| j.is_some())
                })
                .map(|(k, _)| k.clone())
                .collect();
            keys.iter().filter_map(|k| jobs.remove(k)).collect()
        };
        for e in old {
            if let Some(job) = locked(&e.job).take() {
                let _ = close(job, false);
            }
        }
    }

    /// Gives up every job: the system server they came from is gone, and the
    /// next one counts its jobs from the start. A dialog that is open stays
    /// until the user closes it; nothing is printed then.
    pub fn reset(&self) {
        let all: Vec<Entry> = locked(&self.jobs).drain().map(|(_, e)| e).collect();
        for e in all {
            if let Ok(mut slot) = e.job.try_lock()
                && let Some(job) = slot.take()
            {
                let _ = close(job, false);
            }
        }
    }

    /// `PrintOpen`: Windows' print dialog over the caller's window.
    pub fn open(&self, caller: &Caller, id: u32, request: Request) -> Reply {
        self.sweep();
        let package = &caller.package;
        let key = (package.clone(), id);
        let slot = Arc::new(Mutex::new(None));
        // Held while the dialog is open.
        let mut open = locked(&slot);
        {
            let mut jobs = locked(&self.jobs);
            if jobs.contains_key(&key) {
                return Reply::error(ErrorCode::Invalid, "the print job is open already");
            }
            if jobs.keys().filter(|k| k.0 == *package).count() >= MAX_OPEN {
                return Reply::error(ErrorCode::Io, "too many print jobs");
            }
            jobs.insert(
                key.clone(),
                Entry {
                    job: slot.clone(),
                    used: Instant::now(),
                },
            );
        }
        let printer = locked(&self.printer).clone();
        let request = Request {
            title: title(&request.title),
            ..request
        };
        let opened = match (self.hooks.window_of)(package) {
            Some(hwnd) => printer.open(hwnd, &request),
            None => {
                locked(&self.jobs).remove(&key);
                return Reply::error(ErrorCode::NoDialogHost, "the app has no window");
            }
        };
        match opened {
            Ok(Some((setup, sheets))) => {
                // The document and the printer's name are the user's.
                info!(
                    "print_opened",
                    package = package,
                    width = setup.width,
                    height = setup.height,
                    dpi = setup.dpi
                );
                *open = Some(Job {
                    setup: setup.clone(),
                    sheets,
                    page: None,
                    drawn: 0,
                    failed: false,
                });
                if let Some(e) = locked(&self.jobs).get_mut(&key) {
                    e.used = Instant::now();
                }
                Reply::PrintSetup(setup)
            }
            Ok(None) => {
                locked(&self.jobs).remove(&key);
                info!("print_closed", package = package);
                Reply::Done
            }
            Err(e) => {
                locked(&self.jobs).remove(&key);
                warn!("print_dialog_failed", package = package, error = e);
                (self.hooks.failed)(package);
                Reply::error(ErrorCode::Io, e)
            }
        }
    }

    fn job(&self, caller: &Caller, id: u32) -> Option<Arc<Mutex<Option<Job>>>> {
        let mut jobs = locked(&self.jobs);
        let e = jobs.get_mut(&(caller.package.clone(), id))?;
        e.used = Instant::now();
        Some(e.job.clone())
    }

    fn path(&self, package: &str, id: u32) -> PathBuf {
        self.dir.join(package).join(format!("{id:08x}.page"))
    }

    /// `PrintPage`: an empty file for the next page.
    pub fn page(&self, caller: &Caller, id: u32) -> Result<(File, u64), Reply> {
        let none = || Reply::error(ErrorCode::Invalid, "no such print job");
        let slot = self.job(caller, id).ok_or_else(none)?;
        let mut job = locked(&slot);
        let job = job.as_mut().ok_or_else(none)?;
        let path = self.path(&caller.package, id);
        let io = |e: std::io::Error| Reply::error(ErrorCode::Io, format!("cannot print: {e}"));
        std::fs::create_dir_all(path.parent().unwrap_or(&self.dir)).map_err(io)?;
        // A new file: the app may still hold the one before.
        remove(&path);
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(io)?;
        job.page = Some(path);
        Ok((file, 0))
    }

    /// `PrintDraw`: the page written last goes to the printer.
    pub fn draw(&self, caller: &Caller, id: u32) -> Reply {
        let none = || Reply::error(ErrorCode::Invalid, "no such print job or page");
        let Some(slot) = self.job(caller, id) else {
            return none();
        };
        let mut job = locked(&slot);
        let Some(job) = job.as_mut() else {
            return none();
        };
        let Some(path) = job.page.take() else {
            return none();
        };
        let bytes = u64::from(job.setup.pixel_width) * u64::from(job.setup.pixel_height) * PIXEL;
        let pixels = read(&path, bytes);
        remove(&path);
        let drawn = pixels.and_then(|p| job.sheets.draw(p));
        // The printer may have asked the user something.
        let _ = self.job(caller, id);
        match drawn {
            Ok(Drawn::Done) => {
                job.drawn += 1;
                Reply::PrintDrawn { drawn: true }
            }
            Ok(Drawn::Canceled) => {
                job.failed = true;
                Reply::PrintDrawn { drawn: false }
            }
            Err(e) => {
                job.failed = true;
                warn!("print_page_failed", package = caller.package, error = e);
                Reply::error(ErrorCode::Io, e)
            }
        }
    }

    /// `PrintEnd`: the job is over.
    pub fn end(&self, caller: &Caller, id: u32, outcome: PrintOutcome) -> Reply {
        let entry = locked(&self.jobs).remove(&(caller.package.clone(), id));
        let job = entry.and_then(|e| locked(&e.job).take());
        let Some(job) = job else {
            return Reply::Done;
        };
        let pages = job.drawn;
        // Pages of a document without the others are not that document.
        let whole = pages > 0 && !job.failed;
        let ended = close(job, outcome == PrintOutcome::Finished && whole).and_then(|()| {
            if outcome == PrintOutcome::Finished && !whole {
                return Err("not all pages were printed".into());
            }
            Ok(())
        });
        info!(
            "print_ended",
            package = caller.package,
            pages = pages,
            outcome = match outcome {
                PrintOutcome::Finished => "finished",
                PrintOutcome::Canceled => "canceled",
                PrintOutcome::Failed => "failed",
            }
        );
        if let Err(e) = &ended {
            warn!("print_end_failed", package = caller.package, error = e);
        }
        if outcome == PrintOutcome::Failed || outcome == PrintOutcome::Finished && ended.is_err() {
            (self.hooks.failed)(&caller.package);
        }
        match (outcome, ended) {
            (PrintOutcome::Finished, Err(e)) => Reply::error(ErrorCode::Io, e),
            _ => Reply::Done,
        }
    }
}

fn close(job: Job, finished: bool) -> Result<(), String> {
    if let Some(p) = &job.page {
        remove(p);
    }
    job.sheets.end(finished)
}

fn remove(path: &Path) {
    if let Err(e) = std::fs::remove_file(path)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        warn!("print_page_not_deleted", error = e);
    }
}

/// The `bytes` of a page; one that is shorter or longer is no page.
fn read(path: &Path, bytes: u64) -> Result<Vec<u8>, String> {
    let f = File::open(path).map_err(|e| e.to_string())?;
    let len = f.metadata().map_err(|e| e.to_string())?.len();
    if len != bytes {
        return Err(format!("a page of {len} bytes in place of {bytes}"));
    }
    let mut out = Vec::with_capacity(bytes as usize);
    f.take(bytes)
        .read_to_end(&mut out)
        .map_err(|e| e.to_string())?;
    if out.len() as u64 != bytes {
        return Err("the page became shorter".into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
