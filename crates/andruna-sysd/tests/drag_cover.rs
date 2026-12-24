//! The drop target sysd puts over an app's window while Windows drags
//! something (ADR 0241, `andruna_sysd::drag::win`), with a real OLE drag
//! from another process: sysd's part sees the drag begin by itself, takes
//! it over the window's content, learns who drags from COM, and goes away
//! when the drag ends. The app's window is a plain one of this process.
//!
//! It runs on a desktop of its own, so nothing is seen and the user's
//! mouse is not used: the messages of a mouse at 100, 100 are posted to the
//! drag source, which drops by itself.

use std::process::Command;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use andruna_ipc::broker::{DragStep, Notice};
use andruna_sysd::dialogs::Dialogs;
use andruna_sysd::documents::Documents;
use andruna_sysd::drag::win::{Target, run};
use andruna_sysd::drag::{Drags, HOLDER};
use andruna_sysd::processes::ProcessKey;
use andruna_sysd::task_windows::WindowKey;

#[path = "common/contained.rs"]
mod contained;
#[path = "common/ole.rs"]
mod ole;

const APP: &str = "com.example.notes";
const SOURCE: &str = "ANDRUNA_TEST_DRAG_FILE";
/// How long the source takes to give the file, in ms: before the drop, at
/// it; and how long it hangs by itself.
const SLOW: &str = "ANDRUNA_TEST_DRAG_SLOW";

/// Not a test of its own: the program that drags, started by the test.
#[test]
fn drag_source() {
    if let Ok(file) = std::env::var(SOURCE) {
        let slow = std::env::var(SLOW).unwrap_or_default();
        let mut slow = slow
            .split(',')
            .map(|n| Duration::from_millis(n.parse().unwrap_or(0)));
        ole::source(ole::Data {
            slow: [(); 2].map(|()| slow.next().unwrap_or_default()),
            hang: slow.next().unwrap_or_default(),
            ..ole::Data::files(&[&file])
        });
    }
}

/// Runs a whole drag of `file` in another process.
fn drag(file: &str) {
    drag_slowly(file, [0, 0, 0]);
}

fn drag_slowly(file: &str, slow: [u32; 3]) {
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "drag_source", "--nocapture"])
        .env(SOURCE, file)
        .env(SLOW, slow.map(|n| n.to_string()).join(","))
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    // Seen when the test fails.
    println!("{text}");
    assert!(text.contains("DoDragDrop"), "the drag did not run: {text}");
}

fn steps(rx: &Receiver<DragStep>) -> Vec<DragStep> {
    std::iter::from_fn(|| rx.recv_timeout(Duration::from_millis(500)).ok()).collect()
}

#[test]
fn a_drag_from_another_process_reaches_the_window_it_is_over() {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("drag-cover-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("dragged.txt");
    std::fs::write(&file, "dragged").unwrap();
    let file = file.to_str().unwrap();

    // What sysd's part logged, printed when the test fails.
    struct Log(std::path::PathBuf);
    impl Drop for Log {
        fn drop(&mut self) {
            let log = std::fs::read_to_string(self.0.join("cover.log"));
            println!("log: {}", log.unwrap_or_default());
        }
    }
    andruna_sysd::log::init(&dir, "cover").unwrap();
    let _log = Log(dir.clone());

    ole::make_desktop();
    // Whether Windows gives a drag to another process's plain drop target
    // here at all, without any of sysd's part. The CI's Windows Server is
    // asked this way.
    let plain = ole::Plain::open(400, 300, true);
    drag(file);
    plain.close();
    if ole::ENTERS.load(Ordering::Relaxed) == 0 {
        eprintln!("SKIPPED: OLE delivers no drag between processes here");
        return;
    }

    let documents = Arc::new(Documents::new(
        dir.join("state"),
        Arc::new(Dialogs::new(Box::new(|_| true))),
    ));
    let drags = Drags::new(documents.clone());
    let targets: Arc<Mutex<Vec<Target>>> = Arc::default();
    let takes = Arc::new(Mutex::new(true));
    let (tx, rx) = channel();
    {
        let tx = Mutex::new(tx);
        let takes = takes.clone();
        let app = Arc::downgrade(&drags);
        drags.set_sink(Some(Arc::new(move |n| {
            if let Notice::Drag { drag, step, .. } = n {
                // The app answers at once.
                if let (DragStep::Enter { .. }, Some(d)) = (&step, app.upgrade()) {
                    d.accept(APP, drag, *takes.lock().unwrap());
                }
                let _ = tx.lock().unwrap().send(step);
            }
        })));
    }
    let (ready_tx, ready) = channel();
    {
        let drags = drags.clone();
        let targets = targets.clone();
        std::thread::spawn(move || {
            ole::enter_desktop();
            let list = Box::new(move || targets.lock().unwrap().clone());
            run(drags, list, move || ready_tx.send(()).unwrap()).unwrap();
        });
    }
    ready.recv_timeout(Duration::from_secs(10)).unwrap();
    let target = |hwnd| Target {
        window: WindowKey::first(ProcessKey::new(APP, APP)),
        hwnd,
        content: [20, 40, 400, 300],
        scale: 2.0,
    };

    // No window of an app: nothing of sysd's appears.
    let window = ole::Plain::open(400, 300, false);
    drag(file);
    assert_eq!(steps(&rx), []);

    // Over the content, whose corner is at 20, 40: in the app's pixels.
    *targets.lock().unwrap() = vec![target(window.hwnd)];
    drag(file);
    let s = steps(&rx);
    let [
        DragStep::Enter { x: 40, y: 30, clip },
        ..,
        DragStep::Drop {
            x: 40,
            y: 30,
            clip: got,
        },
    ] = s.as_slice()
    else {
        panic!("{s:?}");
    };
    assert_eq!(clip.mime_types, ["text/plain"]);
    assert!(clip.items.is_empty());
    let uri = got.items[0].uri.as_deref().unwrap();
    let (mut f, _) = documents.open(HOLDER, uri, "r").unwrap();
    let mut text = String::new();
    std::io::Read::read_to_string(&mut f, &mut text).unwrap();
    assert_eq!(text, "dragged");
    // The mouse belongs to the app's window again.
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(ole::window_at(100, 100), window.hwnd, "the cover is gone");

    // No view takes it: OLE makes no drop, the app hears it left and ended.
    *takes.lock().unwrap() = false;
    drag(file);
    let s = steps(&rx);
    assert!(matches!(s.first(), Some(DragStep::Enter { .. })), "{s:?}");
    assert_eq!(s[s.len() - 2..], [DragStep::Leave, DragStep::End], "{s:?}");
    *takes.lock().unwrap() = true;

    // A program in a container: no cover at any time, which it could keep
    // over other apps with a drag that never ends.
    {
        let pkg = contained::Pkg::new();
        let args = ["--exact", "drag_source", "--nocapture"].map(String::from);
        let source = pkg.start(&args, &[format!("{SOURCE}={file}")]);
        let mut done = false;
        while let Ok(l) = source
            .lines
            .recv_timeout(Duration::from_millis(20))
            .or_else(|e| {
                assert_eq!(ole::window_at(100, 100), window.hwnd, "a cover");
                match e {
                    RecvTimeoutError::Timeout => Ok(String::new()),
                    e => Err(e),
                }
            })
        {
            done |= l.contains("DoDragDrop");
        }
        assert!(done, "the contained drag did not run");
        assert_eq!(steps(&rx), []);
    }

    // A window with a region shows nothing at most of its rectangle.
    ole::clip(window.hwnd, true);
    drag(file);
    assert_eq!(steps(&rx), []);
    ole::clip(window.hwnd, false);

    // The program takes long to give the file at the drop, and meanwhile
    // another one drags (OLE refuses that with E_FAIL, seen on Windows 11):
    // the app's window has the mouse, and the drop is the first one's.
    let other = dir.join("other.txt");
    std::fs::write(&other, "other").unwrap();
    std::thread::scope(|s| {
        s.spawn(|| drag_slowly(file, [0, 4000, 0]));
        let mut seen = Vec::new();
        while !seen.iter().any(|s| matches!(s, DragStep::Enter { .. })) {
            seen.push(rx.recv_timeout(Duration::from_secs(10)).unwrap());
        }
        // It lets go 800 ms after it began.
        std::thread::sleep(Duration::from_millis(1500));
        assert_eq!(ole::window_at(100, 100), window.hwnd, "still covered");
        drag(other.to_str().unwrap());
        assert_eq!(ole::window_at(100, 100), window.hwnd, "covered again");
    });
    let s = steps(&rx);
    let drops: Vec<_> = s
        .iter()
        .filter_map(|s| match s {
            DragStep::Drop { clip, .. } => clip.items[0].uri.as_deref(),
            _ => None,
        })
        .collect();
    let [uri] = drops.as_slice() else {
        panic!("{s:?}");
    };
    let (mut f, _) = documents.open(HOLDER, uri, "r").unwrap();
    let mut text = String::new();
    std::io::Read::read_to_string(&mut f, &mut text).unwrap();
    assert_eq!(text, "dragged");

    // A program that hangs does not keep the mouse, neither when it is asked
    // what it drags nor in its own code.
    for slow in [[8_000, 0, 0], [0, 0, 10_000]] {
        std::thread::scope(|s| {
            s.spawn(move || drag_slowly(file, slow));
            let covered = |on: bool, within| {
                let end = Instant::now() + Duration::from_secs(within);
                while (ole::window_at(100, 100) != window.hwnd) != on {
                    assert!(Instant::now() < end, "{slow:?}: covered is not {on}");
                    std::thread::sleep(Duration::from_millis(50));
                }
            };
            covered(true, 10);
            covered(false, 7);
        });
        steps(&rx);
        assert_eq!(ole::window_at(100, 100), window.hwnd, "covered again");
    }

    // Beside the content (its title bar) it is not over the app.
    *targets.lock().unwrap() = vec![Target {
        content: [0, 150, 400, 300],
        ..target(window.hwnd)
    }];
    drag(file);
    assert_eq!(steps(&rx), []);
    window.close();

    // A page with a drop target of its own keeps its drags.
    let window = ole::Plain::open(400, 300, true);
    *targets.lock().unwrap() = vec![target(window.hwnd)];
    drag(file);
    assert_eq!(steps(&rx), []);

    let _ = std::fs::remove_dir_all(&dir);
}
