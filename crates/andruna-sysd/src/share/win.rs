//! Windows' share sheet (`DataTransferManager`) for a desktop process.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use windows::ApplicationModel::DataTransfer::{
    DataPackage, DataPackageOperation, DataRequestedEventArgs, DataTransferManager,
    ShareCompletedEventArgs, TargetApplicationChosenEventArgs,
};
use windows::Foundation::TypedEventHandler;
use windows::Storage::{IStorageItem, StorageFile};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::System::WinRT::{RO_INIT_SINGLETHREADED, RoInitialize, RoUninitialize};
use windows::Win32::UI::Shell::IDataTransferManagerInterop;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, GetForegroundWindow, GetWindowRect, IsWindow,
    MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, QS_ALLINPUT,
    SetForegroundWindow, TranslateMessage, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE,
};
use windows::core::{AgileReference, HSTRING, Interface, Result, w};
use windows_collections::IIterable;

use super::{Content, Outcome, Sheet};

/// How long the sheet may wait for the user.
const LIMIT: Duration = Duration::from_secs(10 * 60);
/// How long after the choice the content stays for the target to fetch.
const FETCH_LIMIT: Duration = Duration::from_secs(2 * 60);
/// How long the app's window is in front again before the sheet counts as
/// closed: Windows before 11 does not say that it was.
const BACK: Duration = Duration::from_millis(1500);

/// Windows shows one sheet at a time: a later one closes the one before.
static LATEST: AtomicU64 = AtomicU64::new(0);

/// Windows' own share sheet.
pub struct WindowsSheet;

enum Event {
    Chosen(String),
    /// The target has what it needs.
    Completed(String),
    Canceled,
    Failed(String),
}

impl Sheet for WindowsSheet {
    fn show(&self, hwnd: isize, content: &Content) -> std::result::Result<Outcome, String> {
        let (tell, answer) = channel();
        let content = content.clone();
        // A thread of its own: it has a window and goes on after the
        // choice, while the target fetches the content.
        std::thread::Builder::new()
            .name("windows-share".into())
            .spawn(move || {
                // SAFETY: balanced below, on this thread.
                if let Err(e) = unsafe { RoInitialize(RO_INIT_SINGLETHREADED) } {
                    let _ = tell.send(Err(e.to_string()));
                    return;
                }
                if let Err(e) = run(hwnd, content, &tell) {
                    let _ = tell.send(Err(format!("Windows' share sheet: {e}")));
                }
                // SAFETY: pairs with RoInitialize; `run` dropped its objects.
                unsafe { RoUninitialize() };
            })
            .map_err(|e| e.to_string())?;
        answer
            .recv()
            .unwrap_or_else(|_| Err("the share ended without an answer".into()))
    }
}

/// The files as Windows' storage items.
pub(super) fn storage_files(files: &[PathBuf]) -> Result<Vec<AgileReference<StorageFile>>> {
    files
        .iter()
        .map(|f| {
            let path = HSTRING::from(f.as_path());
            AgileReference::new(&StorageFile::GetFileFromPathAsync(&path)?.join()?)
        })
        .collect()
}

/// Puts `content` into the package Windows hands to the target.
pub(super) fn fill(
    data: &DataPackage,
    content: &Content,
    files: &[AgileReference<StorageFile>],
) -> Result<()> {
    let p = data.Properties()?;
    p.SetTitle(&HSTRING::from(&content.title))?;
    if !content.source.is_empty() {
        p.SetApplicationName(&HSTRING::from(&content.source))?;
    }
    if !content.text.is_empty() {
        data.SetText(&HSTRING::from(&content.text))?;
    }
    if !files.is_empty() {
        let items = files
            .iter()
            .map(|f| f.resolve()?.cast().map(Some))
            .collect::<Result<Vec<Option<IStorageItem>>>>()?;
        let items: IIterable<IStorageItem> = items.into();
        data.SetStorageItemsReadOnly(&items)?;
    }
    data.SetRequestedOperation(DataPackageOperation::Copy)
}

/// The manager of the window `hwnd`.
pub(super) fn manager(hwnd: HWND) -> Result<(IDataTransferManagerInterop, DataTransferManager)> {
    let interop = windows::core::factory::<DataTransferManager, IDataTransferManagerInterop>()?;
    // SAFETY: Windows checks the window handle and fails for a wrong one.
    let manager = unsafe { interop.GetForWindow(hwnd) }?;
    Ok((interop, manager))
}

/// An invisible window of this thread over the app's window: the sheet
/// takes only a window of the calling process, and the app's window may
/// belong to the app's own process (ADR 0172).
pub(super) struct Stand(pub(super) HWND);

impl Stand {
    pub(super) fn over(app: HWND) -> Result<Self> {
        let mut r = RECT::default();
        // SAFETY: a valid out pointer; a window that is gone is an error.
        unsafe { GetWindowRect(app, &mut r) }?;
        // SAFETY: the predefined STATIC class, no parameters kept. A
        // layered window without attributes is never drawn.
        unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_LAYERED,
                w!("STATIC"),
                w!("Andruna"),
                WS_POPUP | WS_VISIBLE,
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                None,
                None,
                None,
                None,
            )
        }
        .map(Self)
    }
}

impl Drop for Stand {
    fn drop(&mut self) {
        // SAFETY: created by this thread, destroyed once.
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

fn target_name(args: &ShareCompletedEventArgs) -> String {
    let t = args.ShareTarget();
    t.and_then(|t| {
        t.AppUserModelId()
            .or_else(|_| t.ShareProvider().and_then(|p| p.Title()))
    })
    .map(|s| s.to_string_lossy())
    .unwrap_or_default()
}

fn subscribe(
    manager: &DataTransferManager,
    content: Content,
    files: Vec<AgileReference<StorageFile>>,
    events: &Sender<Event>,
) -> Result<()> {
    let tx = events.clone();
    manager.TargetApplicationChosen(&TypedEventHandler::new(
        move |_, args: windows::core::Ref<TargetApplicationChosenEventArgs>| {
            let name = args
                .ok()
                .and_then(|a| a.ApplicationName())
                .map(|n| n.to_string_lossy())
                .unwrap_or_default();
            let _ = tx.send(Event::Chosen(name));
            Ok(())
        },
    ))?;
    let tx = events.clone();
    manager.DataRequested(&TypedEventHandler::new(
        move |_, args: windows::core::Ref<DataRequestedEventArgs>| {
            let data = args.ok()?.Request()?.Data()?;
            if let Err(e) = fill(&data, &content, &files) {
                let _ = tx.send(Event::Failed(e.to_string()));
                return Err(e);
            }
            let done = tx.clone();
            data.ShareCompleted(&TypedEventHandler::new(
                move |_, args: windows::core::Ref<ShareCompletedEventArgs>| {
                    let name = args.ok().map(target_name).unwrap_or_default();
                    let _ = done.send(Event::Completed(name));
                    Ok(())
                },
            ))?;
            let closed = tx.clone();
            // Missing on Windows 10; see `BACK`.
            let _ = data.ShareCanceled(&TypedEventHandler::new(move |_, _| {
                let _ = closed.send(Event::Canceled);
                Ok(())
            }));
            Ok(())
        },
    ))?;
    Ok(())
}

/// Handles this thread's messages for a moment.
fn pump() {
    let mut msg = MSG::default();
    // SAFETY: waits on this thread's queue only and dispatches its
    // messages; `msg` is a valid out pointer.
    unsafe {
        MsgWaitForMultipleObjectsEx(None, 50, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

type Answer = std::result::Result<Outcome, String>;

fn run(hwnd: isize, content: Content, tell: &Sender<Answer>) -> Result<()> {
    let app = HWND(hwnd as *mut _);
    let mine = LATEST.fetch_add(1, Ordering::SeqCst) + 1;
    let files = storage_files(&content.files)?;
    let stand = Stand::over(app)?;
    let (interop, manager) = manager(stand.0)?;
    let (tx, events) = channel();
    subscribe(&manager, content, files, &tx)?;
    // SAFETY: a window of this thread. It needs the foreground for the
    // sheet to open in front; without the right to it Windows decides.
    let _ = unsafe { SetForegroundWindow(stand.0) };
    // SAFETY: as above.
    unsafe { interop.ShowShareUIForWindow(stand.0) }?;
    wait(app, stand.0, mine, &events, tell);
    Ok(())
}

/// Waits for the user, answers, and stays while the target fetches.
fn wait(app: HWND, stand: HWND, mine: u64, events: &Receiver<Event>, tell: &Sender<Answer>) {
    let mut deadline = Instant::now() + LIMIT;
    let mut answered = false;
    // Whether something else than our windows was in front (the sheet),
    // and since when one of ours is again.
    let mut left = false;
    let mut back: Option<Instant> = None;
    loop {
        pump();
        while let Ok(event) = events.try_recv() {
            let (answer, over) = match event {
                Event::Chosen(name) => (Ok(Outcome::Shared(name)), false),
                Event::Completed(name) => (Ok(Outcome::Shared(name)), true),
                Event::Canceled => (Ok(Outcome::Closed), true),
                Event::Failed(e) => (Err(e), true),
            };
            if !answered {
                let _ = tell.send(answer);
                answered = true;
                deadline = Instant::now() + FETCH_LIMIT;
            }
            if over {
                return;
            }
        }
        if Instant::now() >= deadline {
            break;
        }
        if answered {
            continue;
        }
        // SAFETY: both take any handle, also of a window that is gone.
        let (front, gone) = unsafe { (GetForegroundWindow(), !IsWindow(Some(app)).as_bool()) };
        if gone || LATEST.load(Ordering::SeqCst) != mine {
            break;
        }
        if front == stand || front == app {
            if left && back.get_or_insert_with(Instant::now).elapsed() >= BACK {
                break;
            }
        } else if !front.is_invalid() {
            left = true;
            back = None;
        }
    }
    if !answered {
        let _ = tell.send(Ok(Outcome::Closed));
    }
}
