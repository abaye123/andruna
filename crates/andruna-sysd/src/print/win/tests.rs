use std::time::{Duration, Instant};

use windows::Win32::Graphics::Gdi::CreateDCW;

use super::*;

const CAPS: Caps = Caps {
    dpi_x: 600,
    dpi_y: 600,
    width: 4960,
    height: 7016,
    offset_x: 100,
    offset_y: 120,
    printable_x: 4760,
    printable_y: 6776,
};

#[test]
fn a_printer_s_paper_in_mils_and_pixels() {
    let s = CAPS.setup("Office".into(), true, vec![(0, 2)]);
    assert_eq!((s.width, s.height), (8267, 11693));
    assert_eq!((s.left, s.top, s.right, s.bottom), (167, 200, 167, 200));
    // Pages are asked for in at most 300 dots per inch.
    assert_eq!((s.dpi, s.pixel_width, s.pixel_height), (300, 2481, 3508));
    assert_eq!((s.color, s.ranges), (true, vec![(0, 2)]));
}

#[test]
fn a_coarse_printer_gets_its_own_dots() {
    let c = Caps {
        dpi_x: 203,
        dpi_y: 203,
        width: 812,
        height: 1218,
        offset_x: 0,
        offset_y: 0,
        // More than the paper has, as some drivers say.
        printable_x: 820,
        printable_y: 1218,
    };
    let s = c.setup(String::new(), false, Vec::new());
    assert_eq!((s.width, s.height, s.dpi), (4000, 6000, 203));
    assert_eq!((s.right, s.bottom), (0, 0));
}

#[test]
fn page_ranges_from_the_dialog() {
    let r = |f, t| PRINTPAGERANGE {
        nFromPage: f,
        nToPage: t,
    };
    assert_eq!(ranges(&[]), []);
    assert_eq!(ranges(&[r(1, 1)]), [(0, 0)]);
    // Backwards, touching, twice and out of order.
    assert_eq!(
        ranges(&[r(9, 7), r(1, 2), r(3, 3), r(2, 2), r(0, 0)]),
        [(0, 2), (6, 8)]
    );
}

#[test]
fn papers_apps_ask_for() {
    assert_eq!(paper(8270, 11_690), Some(9));
    assert_eq!(paper(11_690, 8270), Some(9));
    assert_eq!(paper(8500, 11_000), Some(1));
    assert_eq!(paper(4000, 6000), None);
}

#[test]
fn the_app_s_wishes_go_into_the_printer_s_settings() {
    let mut m = DEVMODEW::default();
    prefer(
        &mut m,
        &Request {
            title: String::new(),
            width: 11_690,
            height: 8270,
            mono: true,
        },
    );
    // SAFETY: the member `prefer` wrote.
    let p = unsafe { m.Anonymous1.Anonymous1 };
    assert_eq!((p.dmOrientation, p.dmPaperSize), (DMORIENT_LANDSCAPE, 9));
    assert_eq!(m.dmFields.0, DM_ORIENTATION | DM_PAPERSIZE | DM_COLOR);
    let mut m = DEVMODEW::default();
    prefer(
        &mut m,
        &Request {
            title: String::new(),
            width: 0,
            height: 0,
            mono: false,
        },
    );
    assert_eq!(m.dmFields.0, 0);
}

/// Prints `pages` of one color each with Windows' PDF printer into a file,
/// which asks nobody anything. `None` when this PC has no such printer.
fn to_pdf(name: &str, pages: &[[u8; 4]], finished: bool) -> Option<Vec<u8>> {
    let file =
        std::env::temp_dir().join(format!("andruna-print-{}-{name}.pdf", std::process::id()));
    let _ = std::fs::remove_file(&file);
    let choose = || {
        let printer = HSTRING::from("Microsoft Print to PDF");
        // SAFETY: the strings outlive the call.
        let dc = unsafe {
            CreateDCW(
                PCWSTR::null(),
                PCWSTR(printer.as_ptr()),
                PCWSTR::null(),
                None,
            )
        };
        if dc.is_invalid() {
            return Ok(None);
        }
        let dc = Dc(dc);
        let caps = Caps::of(&dc)?;
        Ok(Some(Chosen {
            setup: caps.setup("PDF".into(), true, Vec::new()),
            dc,
            caps,
        }))
    };
    let opened = spawn("Test".into(), Some(file.display().to_string()), choose).unwrap();
    let Some((setup, mut sheets)) = opened else {
        eprintln!("skipped: no Microsoft Print to PDF");
        return None;
    };
    let n = (setup.pixel_width * setup.pixel_height) as usize;
    for color in pages {
        assert_eq!(sheets.draw(color.repeat(n)), Ok(Drawn::Done));
    }
    sheets.end(finished).unwrap();
    // The spooler writes the file after the job was given to it.
    let end =
        Instant::now() + Duration::from_secs(if finished && !pages.is_empty() { 60 } else { 3 });
    let mut out = Vec::new();
    while Instant::now() < end {
        out = std::fs::read(&file).unwrap_or_default();
        if out.trim_ascii_end().ends_with(b"%%EOF") {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = std::fs::remove_file(&file);
    Some(out)
}

#[test]
fn pages_reach_windows_pdf_printer() {
    let Some(pdf) = to_pdf("two", &[[0, 0, 255, 0], [255, 0, 0, 0]], true) else {
        return;
    };
    assert!(pdf.starts_with(b"%PDF"), "{} bytes", pdf.len());
    let count = pdf
        .windows(11)
        .filter(|w| *w == b"/Type /Page" || *w == b"/Type/Page/")
        .count();
    assert!(count >= 2, "two pages, {count} in {} bytes", pdf.len());
}

#[test]
fn a_job_without_a_page_prints_nothing() {
    if let Some(pdf) = to_pdf("none", &[], true) {
        assert_eq!(pdf.len(), 0);
    }
}
