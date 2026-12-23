//! Windows' print dialog and printers (GDI) for a desktop process.
//!
//! A job lives on a thread of its own: the dialog, its window and the
//! printer's device context belong to that thread from the question to the
//! last page.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};

use andruna_ipc::broker::PrintSetup;
use windows::Win32::Foundation::{ERROR_CANCELLED, GetLastError, GlobalFree, HGLOBAL, HWND};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, DEVMODEW, DIB_RGB_COLORS, DeleteDC, GetDeviceCaps, HDC,
    HORZRES, LOGPIXELSX, LOGPIXELSY, PHYSICALHEIGHT, PHYSICALOFFSETX, PHYSICALOFFSETY,
    PHYSICALWIDTH, SRCCOPY, StretchDIBits, VERTRES,
};
use windows::Win32::Storage::Xps::{AbortDoc, DOCINFOW, EndDoc, EndPage, StartDocW, StartPage};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::UI::Controls::Dialogs::{
    DEVNAMES, PD_NOCURRENTPAGE, PD_NOSELECTION, PD_PAGENUMS, PD_RESULT_PRINT, PD_RETURNDC,
    PD_RETURNDEFAULT, PD_USEDEVMODECOPIESANDCOLLATE, PRINTDLGEX_FLAGS, PRINTDLGEXW, PRINTPAGERANGE,
    PrintDlgExW, START_PAGE_GENERAL,
};
use windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow;
use windows::core::{HSTRING, PCWSTR};

use super::{Drawn, IDLE, Opened, Printer, Request, Sheets, page_pixels};
use crate::share::Stand;

/// The ranges of pages a user may give in the dialog.
const MAX_RANGES: usize = 16;
/// The highest page number the dialog takes.
const MAX_PAGE: u32 = 9999;

// DEVMODEW's fields and values (wingdi.h).
const DM_ORIENTATION: u32 = 0x1;
const DM_PAPERSIZE: u32 = 0x2;
const DM_COLOR: u32 = 0x800;
const DMORIENT_PORTRAIT: i16 = 1;
const DMORIENT_LANDSCAPE: i16 = 2;
const DMCOLOR_MONOCHROME: i16 = 1;

/// Windows' own dialog and printers.
pub struct WindowsPrinter;

/// What the job's thread is asked.
enum Ask {
    Draw(Vec<u8>, Sender<Result<Drawn, String>>),
    End(bool, Sender<Result<(), String>>),
}

struct Job(Sender<Ask>);

fn gone<E>(_: E) -> String {
    "the print job ended".into()
}

impl Sheets for Job {
    fn draw(&mut self, pixels: Vec<u8>) -> Result<Drawn, String> {
        let (tell, answer) = channel();
        self.0.send(Ask::Draw(pixels, tell)).map_err(gone)?;
        answer.recv().map_err(gone)?
    }

    fn end(self: Box<Self>, finished: bool) -> Result<(), String> {
        let (tell, answer) = channel();
        self.0.send(Ask::End(finished, tell)).map_err(gone)?;
        answer.recv().map_err(gone)?
    }
}

impl Printer for WindowsPrinter {
    fn open(&self, hwnd: isize, request: &Request) -> Result<Opened, String> {
        let request = request.clone();
        let title = request.title.clone();
        spawn(title, None, move || dialog(HWND(hwnd as *mut _), &request))
    }
}

/// Runs a job on a thread of its own with the device context `choose`
/// gives; `output` is a file the printer writes to in place of asking.
fn spawn(
    title: String,
    output: Option<String>,
    choose: impl FnOnce() -> Result<Option<Chosen>, String> + Send + 'static,
) -> Result<Opened, String> {
    let (tell, answer) = channel();
    let (ask, asked) = channel();
    std::thread::Builder::new()
        .name("windows-print".into())
        .spawn(move || {
            // SAFETY: balanced below, on this thread.
            let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            if com.is_err() {
                let _ = tell.send(Err(format!("COM: {com:?}")));
                return;
            }
            match choose() {
                Ok(Some(chosen)) => {
                    let setup = chosen.setup.clone();
                    if tell.send(Ok(Some(setup))).is_ok() {
                        run(&chosen, &title, output.as_deref(), &asked);
                    }
                }
                Ok(None) => {
                    let _ = tell.send(Ok(None));
                }
                Err(e) => {
                    let _ = tell.send(Err(e));
                }
            }
            // SAFETY: pairs with CoInitializeEx.
            unsafe { CoUninitialize() };
        })
        .map_err(|e| e.to_string())?;
    let setup = answer.recv().map_err(gone)??;
    Ok(setup.map(|s| (s, Box::new(Job(ask)) as Box<dyn Sheets>)))
}

/// A printer's device context.
struct Dc(HDC);

impl Drop for Dc {
    fn drop(&mut self) {
        // SAFETY: owned here, deleted once.
        let _ = unsafe { DeleteDC(self.0) };
    }
}

/// Global memory the dialog gives back.
struct Memory(HGLOBAL);

impl Drop for Memory {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: owned here (PrintDlgEx leaves it to the caller), freed once.
            let _ = unsafe { GlobalFree(Some(self.0)) };
        }
    }
}

impl Memory {
    /// Lets `f` at the block when it has at least `size` bytes.
    fn with<R>(&self, size: usize, f: impl FnOnce(*mut u8, usize) -> R) -> Option<R> {
        if self.0.is_invalid() {
            return None;
        }
        // SAFETY: a live block; it is unlocked after its last use.
        unsafe {
            let len = GlobalSize(self.0);
            let p = GlobalLock(self.0).cast::<u8>();
            if p.is_null() {
                return None;
            }
            let r = (len >= size).then(|| f(p, len));
            let _ = GlobalUnlock(self.0);
            r
        }
    }
}

struct Chosen {
    dc: Dc,
    setup: PrintSetup,
    caps: Caps,
}

/// What a printer says of its paper, in its own dots.
#[derive(Clone, Copy, Debug)]
struct Caps {
    dpi_x: i32,
    dpi_y: i32,
    /// The whole paper.
    width: i32,
    height: i32,
    /// Where the part it prints on starts, and its size.
    offset_x: i32,
    offset_y: i32,
    printable_x: i32,
    printable_y: i32,
}

impl Caps {
    fn of(dc: &Dc) -> Result<Self, String> {
        // SAFETY: a live device context; the call only reads it.
        let get = |i| unsafe { GetDeviceCaps(Some(dc.0), i) };
        let c = Self {
            dpi_x: get(LOGPIXELSX),
            dpi_y: get(LOGPIXELSY),
            width: get(PHYSICALWIDTH),
            height: get(PHYSICALHEIGHT),
            offset_x: get(PHYSICALOFFSETX),
            offset_y: get(PHYSICALOFFSETY),
            printable_x: get(HORZRES),
            printable_y: get(VERTRES),
        };
        if c.dpi_x <= 0 || c.dpi_y <= 0 || c.width <= 0 || c.height <= 0 {
            return Err(format!("the printer has no paper: {c:?}"));
        }
        Ok(c)
    }

    fn setup(&self, printer: String, color: bool, ranges: Vec<(u32, u32)>) -> PrintSetup {
        let mils = |dots: i32, dpi: i32| {
            ((i64::from(dots.max(0)) * 1000 + i64::from(dpi) / 2) / i64::from(dpi)) as u32
        };
        let (width, height) = (mils(self.width, self.dpi_x), mils(self.height, self.dpi_y));
        let (dpi, pixel_width, pixel_height) =
            page_pixels(width, height, self.dpi_x.min(self.dpi_y) as u32);
        PrintSetup {
            printer,
            width,
            height,
            left: mils(self.offset_x, self.dpi_x),
            top: mils(self.offset_y, self.dpi_y),
            right: mils(self.width - self.offset_x - self.printable_x, self.dpi_x),
            bottom: mils(self.height - self.offset_y - self.printable_y, self.dpi_y),
            dpi,
            pixel_width,
            pixel_height,
            color,
            ranges,
        }
    }
}

/// The paper of `width` x `height` mils in Windows' numbers, for the sizes
/// apps ask for: either way it lies.
fn paper(width: u32, height: u32) -> Option<i16> {
    let (short, long) = (width.min(height), width.max(height));
    // DMPAPER_* and Android's MediaSize of the same paper.
    [
        (1, 8_500, 11_000),  // Letter
        (5, 8_500, 14_000),  // Legal
        (3, 11_000, 17_000), // Tabloid
        (8, 11_690, 16_540), // A3
        (9, 8_270, 11_690),  // A4
        (11, 5_830, 8_270),  // A5
        (70, 4_130, 5_830),  // A6
    ]
    .into_iter()
    .find(|&(_, w, h)| short.abs_diff(w) <= 30 && long.abs_diff(h) <= 30)
    .map(|(n, _, _)| n)
}

/// Puts what the app asks for into the printer's settings.
fn prefer(mode: &mut DEVMODEW, r: &Request) {
    // SAFETY: the printer's member of the union, the one a printer's
    // DEVMODEW has; all of its values are plain numbers.
    let p = unsafe { &mut mode.Anonymous1.Anonymous1 };
    if r.width != 0 && r.height != 0 {
        p.dmOrientation = if r.width > r.height {
            DMORIENT_LANDSCAPE
        } else {
            DMORIENT_PORTRAIT
        };
        mode.dmFields.0 |= DM_ORIENTATION;
        if let Some(n) = paper(r.width, r.height) {
            p.dmPaperSize = n;
            mode.dmFields.0 |= DM_PAPERSIZE;
        }
    }
    if r.mono {
        mode.dmColor.0 = DMCOLOR_MONOCHROME;
        mode.dmFields.0 |= DM_COLOR;
    }
}

fn blank(owner: HWND, flags: PRINTDLGEX_FLAGS) -> PRINTDLGEXW {
    PRINTDLGEXW {
        lStructSize: size_of::<PRINTDLGEXW>() as u32,
        hwndOwner: owner,
        Flags: flags,
        nMinPage: 1,
        nMaxPage: MAX_PAGE,
        nCopies: 1,
        nStartPage: START_PAGE_GENERAL,
        ..Default::default()
    }
}

/// The name of the printer in `DEVNAMES`.
fn printer_name(names: &Memory) -> String {
    names
        .with(size_of::<DEVNAMES>(), |p, len| {
            // SAFETY: the block has a DEVNAMES at least; it may be unaligned.
            let n = unsafe { p.cast::<DEVNAMES>().read_unaligned() };
            let start = usize::from(n.wDeviceOffset);
            let units = (len / 2).saturating_sub(start);
            // SAFETY: `units` u16 after `start` lie within the block of `len`.
            let all = unsafe { std::slice::from_raw_parts(p.cast::<u16>().add(start), units) };
            let end = all.iter().position(|&c| c == 0).unwrap_or(all.len());
            String::from_utf16_lossy(&all[..end])
        })
        .unwrap_or_default()
}

/// The ranges as they are asked of the app: from 0, in order, each once.
fn ranges(given: &[PRINTPAGERANGE]) -> Vec<(u32, u32)> {
    let mut all: Vec<(u32, u32)> = given
        .iter()
        .map(|r| (r.nFromPage.min(r.nToPage), r.nFromPage.max(r.nToPage)))
        .filter(|&(_, last)| last > 0)
        .map(|(first, last)| (first.max(1) - 1, last - 1))
        .collect();
    all.sort_unstable();
    let mut out: Vec<(u32, u32)> = Vec::new();
    for (first, last) in all {
        match out.last_mut() {
            Some(l) if first <= l.1 + 1 => l.1 = l.1.max(last),
            _ => out.push((first, last)),
        }
    }
    out
}

/// Asks the user for the printer and the paper.
fn dialog(app: HWND, request: &Request) -> Result<Option<Chosen>, String> {
    // The dialog takes only a window of the calling process as its owner.
    let stand = Stand::over(app).map_err(|e| e.to_string())?;
    // The default printer's settings, changed to what the app asks for.
    // Without a default printer the dialog starts with none.
    let mut start = blank(stand.0, PD_RETURNDEFAULT);
    // SAFETY: a filled structure of this thread's window.
    let _ = unsafe { PrintDlgExW(&mut start) };
    let (mode, names) = (start.hDevMode, start.hDevNames);
    prefer_in(mode, request);

    let mut found = [PRINTPAGERANGE::default(); MAX_RANGES];
    let mut d = blank(
        stand.0,
        PD_RETURNDC | PD_USEDEVMODECOPIESANDCOLLATE | PD_NOSELECTION | PD_NOCURRENTPAGE,
    );
    d.hDevMode = mode;
    d.hDevNames = names;
    d.nMaxPageRanges = MAX_RANGES as u32;
    d.lpPageRanges = found.as_mut_ptr();
    // SAFETY: a window of this thread; without the right Windows decides.
    let _ = unsafe { SetForegroundWindow(stand.0) };
    // SAFETY: a filled structure; `found` outlives the call.
    let shown = unsafe { PrintDlgExW(&mut d) };
    // The dialog may have replaced both blocks and freed the old ones.
    let (mode, names) = (Memory(d.hDevMode), Memory(d.hDevNames));
    let dc = (!d.hDC.is_invalid()).then(|| Dc(d.hDC));
    shown.map_err(|e| format!("Windows' print dialog: {e}"))?;
    if d.dwResultAction != PD_RESULT_PRINT {
        return Ok(None);
    }
    let dc = dc.ok_or("Windows gave no printer")?;
    let pages = if d.Flags.contains(PD_PAGENUMS) {
        ranges(&found[..(d.nPageRanges as usize).min(MAX_RANGES)])
    } else {
        Vec::new()
    };
    let color = mode
        .with(size_of::<DEVMODEW>(), |p, _| {
            // SAFETY: a printer's DEVMODEW, as Windows gave it.
            let m = unsafe { p.cast::<DEVMODEW>().read_unaligned() };
            m.dmFields.0 & DM_COLOR == 0 || m.dmColor.0 != DMCOLOR_MONOCHROME
        })
        .unwrap_or(true);
    let caps = Caps::of(&dc)?;
    Ok(Some(Chosen {
        setup: caps.setup(printer_name(&names), color, pages),
        dc,
        caps,
    }))
}

/// Puts what the app asks for into the printer's settings `mode`, which
/// stay the caller's.
fn prefer_in(mode: HGLOBAL, request: &Request) {
    let mode = std::mem::ManuallyDrop::new(Memory(mode));
    mode.with(size_of::<DEVMODEW>(), |p, _| {
        let p = p.cast::<DEVMODEW>();
        // SAFETY: a DEVMODEW as Windows gave it, copied out and back.
        unsafe {
            let mut m = p.read_unaligned();
            prefer(&mut m, request);
            p.write_unaligned(m);
        }
    });
}

/// Prints the pages asked for, until the end or [`IDLE`] without one.
fn run(chosen: &Chosen, title: &str, output: Option<&str>, asked: &Receiver<Ask>) {
    let dc = chosen.dc.0;
    let mut started = false;
    loop {
        match asked.recv_timeout(IDLE) {
            Ok(Ask::Draw(pixels, tell)) => {
                // The document starts with its first page: one that could
                // not be laid out leaves nothing in the queue.
                let r = if started {
                    Ok(Drawn::Done)
                } else {
                    start(dc, title, output)
                };
                let r = match r {
                    Ok(Drawn::Done) => {
                        started = true;
                        draw(chosen, &pixels).map(|()| Drawn::Done)
                    }
                    other => other,
                };
                let _ = tell.send(r);
            }
            Ok(Ask::End(finished, tell)) => {
                let r = match (started, finished) {
                    (false, _) => Ok(()),
                    // SAFETY: a document of this device context is open.
                    (true, true) => check(unsafe { EndDoc(dc) }, "EndDoc"),
                    (true, false) => {
                        // SAFETY: as above.
                        unsafe { AbortDoc(dc) };
                        Ok(())
                    }
                };
                let _ = tell.send(r);
                return;
            }
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
                if started {
                    // SAFETY: as above.
                    unsafe { AbortDoc(dc) };
                }
                return;
            }
        }
    }
}

fn check(r: i32, what: &str) -> Result<(), String> {
    if r > 0 {
        return Ok(());
    }
    // SAFETY: reads this thread's last error.
    let e = unsafe { GetLastError() };
    Err(format!("{what}: {}", e.to_hresult().message()))
}

fn start(dc: HDC, title: &str, output: Option<&str>) -> Result<Drawn, String> {
    let title = HSTRING::from(title);
    let output = output.map(HSTRING::from);
    let info = DOCINFOW {
        cbSize: size_of::<DOCINFOW>() as i32,
        lpszDocName: PCWSTR(title.as_ptr()),
        lpszOutput: output
            .as_ref()
            .map_or(PCWSTR::null(), |o| PCWSTR(o.as_ptr())),
        ..Default::default()
    };
    // SAFETY: a live device context; the strings outlive the call.
    if unsafe { StartDocW(dc, &info) } > 0 {
        return Ok(Drawn::Done);
    }
    // SAFETY: reads this thread's last error.
    let e = unsafe { GetLastError() };
    if e == ERROR_CANCELLED {
        // The user closed the printer's question for a file.
        return Ok(Drawn::Canceled);
    }
    Err(format!("StartDoc: {}", e.to_hresult().message()))
}

fn draw(chosen: &Chosen, pixels: &[u8]) -> Result<(), String> {
    let (dc, c, s) = (chosen.dc.0, &chosen.caps, &chosen.setup);
    if pixels.len() as u64 != u64::from(s.pixel_width) * u64::from(s.pixel_height) * 4 {
        return Err("a page of another size".into());
    }
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: s.pixel_width as i32,
            // Negative: the first row is the top one.
            biHeight: -(s.pixel_height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: a document is open; the pixels are as many as the header says.
    unsafe {
        check(StartPage(dc), "StartPage")?;
        // The pixels cover the whole paper; what the printer cannot print
        // on starts left of and above its first dot.
        let rows = StretchDIBits(
            dc,
            -c.offset_x,
            -c.offset_y,
            c.width,
            c.height,
            0,
            0,
            s.pixel_width as i32,
            s.pixel_height as i32,
            Some(pixels.as_ptr().cast()),
            &info,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
        let drawn = check(rows, "StretchDIBits");
        let ended = check(EndPage(dc), "EndPage");
        drawn.and(ended)
    }
}

#[cfg(test)]
mod tests;
