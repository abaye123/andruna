use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

const APP: &str = "org.example.notes";

/// What a printer was given.
#[derive(Default)]
struct Paper {
    asked: Vec<(isize, Request)>,
    pages: Vec<Vec<u8>>,
    ended: Vec<bool>,
}

type Shared = Arc<Mutex<Paper>>;

/// How the printer behaves.
#[derive(Clone, Copy, PartialEq)]
enum Way {
    Prints,
    Closed,
    Broken,
    /// Its own question is given up at the first page.
    GivesUp,
    /// The queue refuses the end of the document.
    EndFails,
}

struct Fake(Shared, Way);

struct FakeSheets(Shared, Way);

impl Printer for Fake {
    fn open(&self, hwnd: isize, request: &Request) -> Result<Opened, String> {
        locked(&self.0).asked.push((hwnd, request.clone()));
        match self.1 {
            Way::Closed => Ok(None),
            Way::Broken => Err("no printer".into()),
            w => Ok(Some((
                PrintSetup {
                    pixel_width: 2,
                    pixel_height: 1,
                    ..Default::default()
                },
                Box::new(FakeSheets(self.0.clone(), w)),
            ))),
        }
    }
}

impl Sheets for FakeSheets {
    fn draw(&mut self, pixels: Vec<u8>) -> Result<Drawn, String> {
        if self.1 == Way::GivesUp {
            return Ok(Drawn::Canceled);
        }
        locked(&self.0).pages.push(pixels);
        Ok(Drawn::Done)
    }

    fn end(self: Box<Self>, finished: bool) -> Result<(), String> {
        locked(&self.0).ended.push(finished);
        if self.1 == Way::EndFails {
            return Err("the queue is gone".into());
        }
        Ok(())
    }
}

struct Rig {
    print: Print,
    paper: Shared,
    told: Arc<AtomicUsize>,
    dir: PathBuf,
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn rig(name: &str, way: Way) -> Rig {
    let dir = std::env::temp_dir().join(format!("andruna-printing-{}-{name}", std::process::id()));
    let paper = Shared::default();
    let told = Arc::new(AtomicUsize::new(0));
    let t = told.clone();
    let print = Print::new(
        dir.clone(),
        Box::new(Fake(paper.clone(), way)),
        Hooks {
            window_of: Box::new(|p| p.starts_with("org.example.").then_some(7)),
            failed: Box::new(move |_| {
                t.fetch_add(1, Ordering::SeqCst);
            }),
        },
    );
    Rig {
        print,
        paper,
        told,
        dir,
    }
}

fn caller(package: &str) -> Caller {
    Caller {
        uid: 10_001,
        package: package.into(),
        pid: 0,
    }
}

fn request() -> Request {
    Request {
        title: " My\nnotes ".into(),
        width: 0,
        height: 0,
        mono: false,
    }
}

impl Rig {
    fn open(&self, package: &str, id: u32) -> Reply {
        self.print.open(&caller(package), id, request())
    }

    fn put(&self, package: &str, id: u32, data: &[u8]) -> Reply {
        let c = caller(package);
        match self.print.page(&c, id) {
            Ok((mut f, 0)) => f.write_all(data).unwrap(),
            Ok(_) => panic!("a page that is not empty"),
            Err(r) => return r,
        }
        self.print.draw(&c, id)
    }

    fn end(&self, package: &str, id: u32, outcome: PrintOutcome) -> Reply {
        self.print.end(&caller(package), id, outcome)
    }

    fn files(&self) -> usize {
        std::fs::read_dir(self.dir.join(APP)).map_or(0, |d| d.count())
    }
}

fn is(r: &Reply, code: ErrorCode) -> bool {
    matches!(r, Reply::Error { code: c, .. } if *c == code)
}

const DRAWN: Reply = Reply::PrintDrawn { drawn: true };

#[test]
fn pages_go_to_the_printer_in_order() {
    let r = rig("order", Way::Prints);
    assert!(matches!(r.open(APP, 1), Reply::PrintSetup(_)));
    for page in [b"aaaabbbb", b"ccccdddd", b"eeeeffff"] {
        assert_eq!(r.put(APP, 1, page), DRAWN);
    }
    assert_eq!(r.files(), 0, "no page stays on the disk");
    assert_eq!(r.end(APP, 1, PrintOutcome::Finished), Reply::Done);
    // Ending twice is harmless, and nothing prints afterwards.
    assert_eq!(r.end(APP, 1, PrintOutcome::Finished), Reply::Done);
    assert!(is(&r.put(APP, 1, b"aaaabbbb"), ErrorCode::Invalid));
    let p = locked(&r.paper);
    assert_eq!(
        p.asked,
        [(
            7,
            Request {
                title: "My notes".into(),
                ..request()
            }
        )]
    );
    assert_eq!(p.pages, [b"aaaabbbb", b"ccccdddd", b"eeeeffff"]);
    assert_eq!(p.ended, [true]);
    assert_eq!(r.told.load(Ordering::SeqCst), 0);
}

#[test]
fn a_job_without_a_page_is_given_up() {
    let r = rig("empty", Way::Prints);
    r.open(APP, 1);
    assert!(is(&r.end(APP, 1, PrintOutcome::Finished), ErrorCode::Io));
    assert_eq!(locked(&r.paper).ended, [false]);
    assert_eq!(r.told.load(Ordering::SeqCst), 1);
}

#[test]
fn a_document_that_lacks_a_page_is_given_up() {
    let r = rig("lacks", Way::Prints);
    r.open(APP, 1);
    assert_eq!(r.put(APP, 1, b"aaaabbbb"), DRAWN);
    assert!(is(&r.put(APP, 1, b"short"), ErrorCode::Io));
    assert!(is(&r.end(APP, 1, PrintOutcome::Finished), ErrorCode::Io));
    assert_eq!(locked(&r.paper).ended, [false]);
    assert_eq!(r.told.load(Ordering::SeqCst), 1);
}

#[test]
fn the_jobs_of_a_system_server_end_with_it() {
    let r = rig("reset", Way::Prints);
    let other = "org.example.other";
    r.open(APP, 1);
    r.put(APP, 1, b"aaaabbbb");
    r.open(other, 2);
    r.print.reset();
    assert_eq!(locked(&r.paper).ended, [false, false]);
    assert!(is(&r.put(APP, 1, b"aaaabbbb"), ErrorCode::Invalid));
    // The next one's numbers are free.
    assert!(matches!(r.open(APP, 1), Reply::PrintSetup(_)));
    assert_eq!(r.put(APP, 1, b"aaaabbbb"), DRAWN);
    assert_eq!(r.end(APP, 1, PrintOutcome::Finished), Reply::Done);
}

#[test]
fn jobs_belong_to_their_app() {
    let r = rig("apps", Way::Prints);
    let other = "org.example.other";
    r.open(APP, 1);
    assert!(is(&r.put(other, 1, b"aaaabbbb"), ErrorCode::Invalid));
    assert_eq!(r.end(other, 1, PrintOutcome::Canceled), Reply::Done);
    assert!(
        is(&r.open(APP, 1), ErrorCode::Invalid),
        "the same number again"
    );
    // The same number of another app is another job.
    assert!(matches!(r.open(other, 1), Reply::PrintSetup(_)));
    assert_eq!(r.put(other, 1, b"11112222"), DRAWN);
    assert_eq!(r.put(APP, 1, b"aaaabbbb"), DRAWN);
    r.end(other, 1, PrintOutcome::Canceled);
    r.end(APP, 1, PrintOutcome::Finished);
    assert_eq!(locked(&r.paper).ended, [false, true]);
}

#[test]
fn a_page_of_another_size_is_refused() {
    let r = rig("size", Way::Prints);
    r.open(APP, 1);
    for page in [&b""[..], b"aaaabbb", b"aaaabbbbc"] {
        assert!(is(&r.put(APP, 1, page), ErrorCode::Io));
    }
    // Drawing without a page.
    assert!(is(&r.print.draw(&caller(APP), 1), ErrorCode::Invalid));
    assert!(locked(&r.paper).pages.is_empty());
    r.end(APP, 1, PrintOutcome::Failed);
    assert_eq!(locked(&r.paper).ended, [false]);
    assert_eq!(r.told.load(Ordering::SeqCst), 1, "the user is told once");
}

#[test]
fn a_closed_dialog_and_a_missing_window_leave_no_job() {
    let r = rig("closed", Way::Closed);
    assert_eq!(r.open(APP, 1), Reply::Done);
    assert_eq!(r.open(APP, 1), Reply::Done, "and may be asked again");
    assert!(is(&r.open("com.background", 1), ErrorCode::NoDialogHost));
    assert!(locked(&r.print.jobs).is_empty());
    assert_eq!(r.told.load(Ordering::SeqCst), 0);
}

#[test]
fn a_dialog_that_fails_is_told() {
    let r = rig("broken", Way::Broken);
    assert!(is(&r.open(APP, 1), ErrorCode::Io));
    assert_eq!(r.told.load(Ordering::SeqCst), 1);
    assert!(locked(&r.print.jobs).is_empty());
}

#[test]
fn the_printer_s_own_question_given_up_and_a_failed_end() {
    let r = rig("gives-up", Way::GivesUp);
    r.open(APP, 1);
    assert_eq!(
        r.put(APP, 1, b"aaaabbbb"),
        Reply::PrintDrawn { drawn: false }
    );
    r.end(APP, 1, PrintOutcome::Canceled);
    assert_eq!(r.told.load(Ordering::SeqCst), 0);

    let r = rig("end-fails", Way::EndFails);
    r.open(APP, 1);
    r.put(APP, 1, b"aaaabbbb");
    assert!(is(&r.end(APP, 1, PrintOutcome::Finished), ErrorCode::Io));
    assert_eq!(r.told.load(Ordering::SeqCst), 1);
}

#[test]
fn an_app_has_few_jobs_at_a_time() {
    let r = rig("many", Way::Prints);
    for id in 0..MAX_OPEN as u32 {
        assert!(matches!(r.open(APP, id), Reply::PrintSetup(_)));
    }
    assert!(is(&r.open(APP, 99), ErrorCode::Io));
    assert!(matches!(
        r.open("org.example.other", 99),
        Reply::PrintSetup(_)
    ));
    r.end(APP, 0, PrintOutcome::Canceled);
    assert!(matches!(r.open(APP, 99), Reply::PrintSetup(_)));
}

#[test]
fn page_sizes_stay_within_the_limit() {
    assert_eq!(page_pixels(8270, 11_690, 600), (300, 2481, 3507));
    assert_eq!(page_pixels(0, 0, 0), (1, 1, 1));
    // A poster is asked for in fewer dots.
    let (dpi, w, h) = page_pixels(33_110, 46_810, 1200);
    assert!(dpi < 300 && u64::from(w) * u64::from(h) <= MAX_PIXELS);
    let (_, w, h) = page_pixels(u32::MAX, 1, 300);
    assert!(w > 0 && h > 0);
}
