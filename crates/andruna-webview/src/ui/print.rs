//! A page as a PDF, for the app's `PrintDocumentAdapter` (ADR 0242).

use windows::Win32::System::Com::{STATFLAG_NONAME, STATSTG, STREAM_SEEK_SET};

use super::*;
use crate::pdf;
// Not webview2_com's.
use std::result::Result;

/// What a `pdf` command asks for, in inches.
pub(super) struct Paper {
    pub(super) width: f64,
    pub(super) height: f64,
    /// Left, top, right, bottom.
    pub(super) margins: [f64; 4],
    /// The pages, as "1-3,5"; empty for all.
    pub(super) pages: String,
}

/// Answers the request `token`: its PDF is ready ([`pdf::read`]) or there
/// is none.
pub(super) fn answer(token: u64, r: Result<Vec<u8>, String>) {
    match r {
        Ok(bytes) => {
            pdf::put(token, bytes);
            emit("pdf", json!({"token": token, "ok": true}));
        }
        Err(e) => {
            log(format_args!("the page has no PDF: {e}"));
            emit("pdf", json!({"token": token, "ok": false}));
        }
    }
}

/// Prints the page of `wv` to a PDF for the request `token`.
pub(super) fn to_pdf(wv: &ICoreWebView2, token: u64, paper: &Paper) {
    if let Err(e) = start(wv, token, paper) {
        answer(token, Err(e.to_string()));
    }
}

fn start(wv: &ICoreWebView2, token: u64, paper: &Paper) -> windows::core::Result<()> {
    let env = with_ui(|ui| ui.env.clone())
        .flatten()
        .ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_UNEXPECTED))?;
    // SAFETY: COM calls on this thread with arguments that live across each
    // call.
    unsafe {
        let s = env
            .cast::<ICoreWebView2Environment6>()?
            .CreatePrintSettings()?;
        s.SetPageWidth(paper.width)?;
        s.SetPageHeight(paper.height)?;
        s.SetMarginLeft(paper.margins[0])?;
        s.SetMarginTop(paper.margins[1])?;
        s.SetMarginRight(paper.margins[2])?;
        s.SetMarginBottom(paper.margins[3])?;
        s.SetShouldPrintBackgrounds(true)?;
        s.SetShouldPrintHeaderAndFooter(false)?;
        if !paper.pages.is_empty() {
            s.cast::<ICoreWebView2PrintSettings2>()?
                .SetPageRanges(&hs(&paper.pages))?;
        }
        let done = PrintToPdfStreamCompletedHandler::create(Box::new(move |hr, stream| {
            let r = hr
                .and_then(|()| {
                    stream.ok_or_else(|| windows::Win32::Foundation::E_UNEXPECTED.into())
                })
                .map_err(|e| e.to_string())
                .and_then(|s| bytes(&s));
            answer(token, r);
            Ok(())
        }));
        wv.cast::<ICoreWebView2_16>()?.PrintToPdfStream(&s, &done)
    }
}

/// The whole content of `stream`.
fn bytes(stream: &IStream) -> Result<Vec<u8>, String> {
    let mut stat = STATSTG::default();
    // SAFETY: COM calls on this thread; `stat` lives across the call.
    unsafe {
        stream
            .Stat(&mut stat, STATFLAG_NONAME)
            .and_then(|()| stream.Seek(0, STREAM_SEEK_SET, None))
            .map_err(|e| e.to_string())?;
    }
    let size = usize::try_from(stat.cbSize).unwrap_or(usize::MAX);
    if size == 0 || size > pdf::LIMIT {
        return Err(format!("{size} bytes"));
    }
    let mut out = vec![0u8; size];
    let mut at = 0;
    while at < size {
        let mut n = 0u32;
        let left = &mut out[at..];
        // SAFETY: the buffer has at least the bytes asked for; `n` lives
        // across the call.
        unsafe {
            stream
                .Read(
                    left.as_mut_ptr().cast(),
                    left.len().min(1 << 20) as u32,
                    Some(&mut n),
                )
                .ok()
                .map_err(|e| e.to_string())?;
        }
        if n == 0 {
            return Err(format!("it ends after {at} of {size} bytes"));
        }
        at += n as usize;
    }
    Ok(out)
}
