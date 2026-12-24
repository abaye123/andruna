//! The rules of drags from Windows, without Windows' part of them.

use std::sync::mpsc;

use super::*;
use crate::dialogs::Dialogs;
use crate::processes::ProcessKey;

const APP: &str = "com.example.notes";
fn app() -> WindowKey {
    WindowKey::first(ProcessKey::new(APP, APP))
}

const USER: Option<Source> = Some(Source {
    app_container: false,
    integrity: 0x2000,
});

struct Fixture {
    drags: Arc<Drags>,
    documents: Arc<Documents>,
    notices: mpsc::Receiver<(u64, String, DragStep)>,
    dir: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("andruna-drag-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let documents = Arc::new(Documents::new(
            dir.join("state"),
            Arc::new(Dialogs::new(Box::new(|_| true))),
        ));
        let drags = Drags::new(documents.clone());
        let (tx, notices) = mpsc::channel();
        let tx = Mutex::new(tx);
        drags.set_sink(Some(Arc::new(move |n| {
            if let Notice::Drag {
                drag,
                package,
                step,
                ..
            } = n
            {
                let _ = tx.lock().unwrap().send((drag, package, step));
            }
        })));
        Self {
            drags,
            documents,
            notices,
            dir,
        }
    }

    fn file(&self, name: &str, text: &str) -> PathBuf {
        let p = self.dir.join(name);
        std::fs::write(&p, text).unwrap();
        p
    }

    fn next(&self) -> (u64, String, DragStep) {
        self.notices.recv_timeout(Duration::from_secs(5)).unwrap()
    }

    fn step(&self) -> DragStep {
        self.next().2
    }

    fn quiet(&self) {
        let n = self.notices.recv_timeout(Duration::from_millis(100));
        assert!(n.is_err(), "{n:?}");
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn text(t: &str) -> Offer {
    Offer {
        text: Some(t.into()),
        ..Offer::default()
    }
}

fn of(files: &[&PathBuf]) -> Offer {
    Offer {
        files: files.iter().map(|p| p.to_path_buf()).collect(),
        ..Offer::default()
    }
}

#[test]
fn only_a_program_with_the_users_rights_may_name_files() {
    let s = |app_container, integrity| Source {
        app_container,
        integrity,
    };
    assert!(s(false, 0x2000).trusted());
    assert!(s(false, 0x3000).trusted());
    assert!(!s(true, 0x1000).trusted());
    assert!(!s(true, 0x2000).trusted());
    assert!(!s(false, 0x1000).trusted());

    let f = Fixture::new("source");
    let file = f.file("a.txt", "a");
    for who in [Some(s(true, 0x1000)), Some(s(false, 0x1000)), None] {
        assert!(!f.drags.enter(&app(), who, &of(&[&file]), (1, 1)));
        assert!(!f.drags.drop_at(&app(), who, &of(&[&file]), (1, 1)));
    }
    f.quiet();
    // One program enters, another drops.
    assert!(f.drags.enter(&app(), USER, &of(&[&file]), (1, 1)));
    assert!(!f.drags.drop_at(&app(), None, &of(&[&file]), (1, 1)));
    assert!(matches!(f.step(), DragStep::Enter { .. }));
    assert_eq!(f.step(), DragStep::End);
    f.quiet();
}

#[test]
fn nothing_but_the_types_is_told_before_the_drop() {
    let f = Fixture::new("types");
    let files = [
        f.file("one.png", "1"),
        f.file("two.png", "2"),
        f.file("three.txt", "3"),
    ];
    let offer = of(&[&files[0], &files[1], &files[2]]);
    assert!(f.drags.enter(&app(), USER, &offer, (3, 4)));
    let (id, package, step) = f.next();
    assert_eq!(package, APP);
    let DragStep::Enter { x: 3, y: 4, clip } = step else {
        panic!("{step:?}");
    };
    assert_eq!(clip.mime_types, ["image/png", "text/plain"]);
    assert!(clip.items.is_empty() && clip.label.is_empty() && clip.source.is_empty());

    assert!(f.drags.drop_at(&app(), USER, &offer, (5, 6)));
    let (dropped, _, step) = f.next();
    let DragStep::Drop { x: 5, y: 6, clip } = step else {
        panic!("{step:?}");
    };
    assert_eq!(dropped, id);
    assert_eq!(clip.items.len(), 3);
    for (item, want) in clip.items.iter().zip(["1", "2", "3"]) {
        let uri = item.uri.as_deref().unwrap();
        assert!(!uri.contains("one"), "no name in {uri}");
        // The system holds it, for reading; the app itself does not.
        let (mut file, _) = f.documents.open(HOLDER, uri, "r").unwrap();
        let mut got = String::new();
        std::io::Read::read_to_string(&mut file, &mut got).unwrap();
        assert_eq!(got, want);
        assert!(f.documents.open(HOLDER, uri, "rw").is_err());
        assert!(f.documents.open(APP, uri, "r").is_err());
    }
    // The app ends its drag itself, with the drop's answer.
    f.drags.end();
    f.quiet();
}

#[test]
fn text_and_html() {
    let f = Fixture::new("text");
    let offer = Offer {
        text: Some("bold".into()),
        html: Some(crate::clipboard::html::encode("<b>bold</b>")),
        ..Offer::default()
    };
    assert!(f.drags.enter(&app(), USER, &offer, (0, 0)));
    let DragStep::Enter { clip, .. } = f.step() else {
        panic!()
    };
    assert_eq!(clip.mime_types, ["text/plain", "text/html"]);
    assert!(clip.items.is_empty());
    assert!(f.drags.drop_at(&app(), USER, &offer, (0, 0)));
    let DragStep::Drop { clip, .. } = f.step() else {
        panic!()
    };
    assert_eq!(clip.items.len(), 1);
    assert_eq!(clip.items[0].text.as_deref(), Some("bold"));
    assert!(
        clip.items[0]
            .html
            .as_deref()
            .unwrap()
            .contains("<b>bold</b>")
    );
}

#[test]
fn what_is_not_taken() {
    let f = Fixture::new("refused");
    let file = f.file("a.txt", "a");
    let folder = f.dir.join("folder");
    std::fs::create_dir(&folder).unwrap();
    let many = Offer {
        files: vec![file.clone(); MAX_FILES + 1],
        ..Offer::default()
    };
    for (offer, why) in [
        (Offer::default(), "nothing"),
        (of(&[&folder]), "a folder"),
        (of(&[&file, &folder]), "a folder beside a file"),
        (of(&[&PathBuf::from("a.txt")]), "a relative path"),
        (many, "too many files"),
        (text(&"x".repeat(MAX_TEXT + 1)), "too long a text"),
    ] {
        assert!(!f.drags.enter(&app(), USER, &offer, (0, 0)), "{why}");
    }
    f.quiet();
    assert!(
        f.drags
            .enter(&app(), USER, &text(&"x".repeat(MAX_TEXT)), (0, 0))
    );
    // A file that is gone at the drop fails it whole.
    assert!(f.drags.enter(&app(), USER, &of(&[&file]), (0, 0)));
    let gone = f.dir.join("gone.txt");
    assert!(!f.drags.drop_at(&app(), USER, &of(&[&file, &gone]), (0, 0)));
    f.drags.end();
    let steps: Vec<DragStep> = std::iter::from_fn(|| {
        f.notices
            .recv_timeout(Duration::from_millis(300))
            .ok()
            .map(|n| n.2)
    })
    .collect();
    assert!(
        !steps.iter().any(|s| matches!(s, DragStep::Drop { .. })),
        "no part of a drop: {steps:?}"
    );
    assert_eq!(steps.last(), Some(&DragStep::End));
}

#[test]
fn the_views_answer_decides_what_windows_shows() {
    let f = Fixture::new("answer");
    let offer = text("t");
    assert!(f.drags.enter(&app(), USER, &offer, (0, 0)));
    let id = f.next().0;
    assert!(
        f.drags.over(&app(), (0, 0)),
        "taken until the app can have answered"
    );
    f.quiet();
    f.drags.accept(APP, id, false);
    assert!(!f.drags.over(&app(), (1, 0)));
    assert_eq!(f.step(), DragStep::Move { x: 1, y: 0 });
    f.drags.accept(APP, id, true);
    assert!(f.drags.over(&app(), (1, 0)));
    // Another app, or another drag, does not answer for it.
    f.drags.accept("com.example.notes:mail", id, false);
    f.drags.accept(APP, id + 1, false);
    assert!(f.drags.over(&app(), (1, 0)));
    // The answer goes with the window: back over it, the views are asked
    // again; and no answer in time is none.
    f.drags.leave(&app());
    assert!(!f.drags.over(&app(), (1, 0)));
    assert!(f.drags.enter(&app(), USER, &offer, (0, 0)));
    std::thread::sleep(ANSWER + Duration::from_millis(50));
    assert!(!f.drags.over(&app(), (0, 0)));
}

#[test]
fn every_app_the_drag_came_over_hears_its_end_once() {
    let f = Fixture::new("apps");
    let offer = text("t");
    let other = "com.example.notes:mail";
    let second = WindowKey::first(ProcessKey::new(other, other));
    assert!(!f.drags.is_over());
    assert!(f.drags.enter(&app(), USER, &offer, (0, 0)));
    assert!(f.drags.is_over());
    // Without a leave in between.
    assert!(f.drags.enter(&second, USER, &offer, (0, 0)));
    assert!(f.drags.enter(&app(), USER, &offer, (0, 0)));
    f.drags.leave(&app());
    f.drags.end();
    f.drags.end();
    let id = f.next();
    let mut heard = vec![(id.1.clone(), id.2.clone())];
    for _ in 0..7 {
        let n = f.next();
        assert_eq!(n.0, id.0, "one drag");
        heard.push((n.1, n.2));
    }
    f.quiet();
    let ends: Vec<&str> = heard
        .iter()
        .filter(|(_, s)| *s == DragStep::End)
        .map(|(p, _)| p.as_str())
        .collect();
    assert_eq!(ends, [APP, other]);
    let leaves = heard.iter().filter(|(_, s)| *s == DragStep::Leave).count();
    assert_eq!(leaves, 3);
    // The next one has another number.
    assert!(f.drags.enter(&app(), USER, &offer, (0, 0)));
    assert!(f.next().0 > id.0);
}

#[test]
fn what_is_over_one_window_does_not_reach_another() {
    let f = Fixture::new("other");
    let file = f.file("a.txt", "a");
    let offer = of(&[&file]);
    // Another window of the same app (ADR 0262).
    let second = WindowKey::first(ProcessKey::new(APP, "com.example.notes:mail"));
    assert!(f.drags.enter(&app(), USER, &offer, (0, 0)));
    assert!(matches!(f.step(), DragStep::Enter { .. }));
    // A late call of another window's drop target.
    assert!(!f.drags.over(&second, (1, 1)));
    assert!(!f.drags.drop_at(&second, USER, &offer, (1, 1)));
    f.drags.leave(&second);
    f.quiet();
    assert!(f.drags.drop_at(&app(), USER, &offer, (0, 0)));
    let (_, package, step) = f.next();
    assert_eq!(package, APP);
    assert!(matches!(step, DragStep::Drop { .. }));
}

#[test]
fn without_a_system_server_nothing_is_taken() {
    let f = Fixture::new("none");
    f.drags.set_sink(None);
    assert!(!f.drags.enter(&app(), USER, &text("t"), (0, 0)));
    assert!(!f.drags.over(&app(), (0, 0)));
    assert!(!f.drags.drop_at(&app(), USER, &text("t"), (0, 0)));
}

#[test]
fn of_moves_in_a_row_the_last_is_sent() {
    let (tx, rx) = channel();
    let n = |step| Notice::Drag {
        drag: 1,
        package: APP.into(),
        process: APP.into(),
        window: 1,
        step,
    };
    for s in [
        DragStep::Move { x: 1, y: 1 },
        DragStep::Move { x: 2, y: 2 },
        DragStep::Leave,
        DragStep::Move { x: 3, y: 3 },
    ] {
        tx.send(n(s)).unwrap();
    }
    drop(tx);
    let mut ahead = None;
    let got: Vec<Notice> = std::iter::from_fn(|| next(&rx, &mut ahead)).collect();
    assert_eq!(
        got,
        [
            n(DragStep::Move { x: 2, y: 2 }),
            n(DragStep::Leave),
            n(DragStep::Move { x: 3, y: 3 }),
        ]
    );
}

/// The windows of apps that drag: every drag starts at its picture's
/// pixel, but those of the device 9.
#[derive(Default)]
struct Dragging(Mutex<Vec<String>>);

impl Dragging {
    fn log(&self) -> Vec<String> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

impl Windows for Dragging {
    fn start_drag(&self, process: &WindowKey, drag: u64, d: &OwnDrag) -> Option<(i32, i32)> {
        let n = drag - OWN_DRAG;
        self.0.lock().unwrap().push(format!("{process} starts {n}"));
        (d.device != 9).then_some(d.hot)
    }

    fn end_drag(&self, drag: u64) {
        let n = drag - OWN_DRAG;
        self.0.lock().unwrap().push(format!("end {n}"));
    }

    fn end_drags(&self) {
        self.0.lock().unwrap().push("end all".into());
    }
}

#[test]
fn an_apps_own_drag_is_started_in_its_window_and_told_of_by_its_number() {
    let f = Fixture::new("own");
    let own = |device| OwnDrag {
        device,
        pointer: 0,
        shadow: 3,
        hot: (4, 5),
        per_mille: 707,
    };
    // Without windows there is no drag.
    assert_eq!(f.drags.start(&app(), OWN_DRAG + 1, &own(2)), None);
    let windows = Arc::new(Dragging::default());
    let weak: Weak<Dragging> = Arc::downgrade(&windows);
    f.drags.set_windows(weak);
    // A number of a drag from Windows.
    assert_eq!(f.drags.start(&app(), 7, &own(2)), None);
    assert!(windows.log().is_empty());
    assert_eq!(f.drags.start(&app(), OWN_DRAG + 1, &own(9)), None);
    assert_eq!(f.drags.start(&app(), OWN_DRAG + 2, &own(2)), Some((4, 5)));
    f.drags
        .own(OWN_DRAG + 2, &app(), DragStep::Move { x: 1, y: 2 });
    f.drags.own(OWN_DRAG + 2, &app(), DragStep::End);
    let package = APP.to_string();
    assert_eq!(
        f.next(),
        (OWN_DRAG + 2, package.clone(), DragStep::Move { x: 1, y: 2 })
    );
    assert_eq!(f.next(), (OWN_DRAG + 2, package, DragStep::End));
    f.drags.finish(OWN_DRAG + 2);
    assert_eq!(
        windows.log(),
        [
            format!("{APP} starts 1"),
            format!("{APP} starts 2"),
            "end 2".into()
        ]
    );
    // The system server that asked for the drags is gone.
    f.drags.set_sink(None);
    assert_eq!(windows.log(), ["end all"]);
}

#[test]
fn moves_are_joined_within_one_drag_only() {
    let (tx, rx) = channel();
    let n = |drag, process: &str, step| Notice::Drag {
        drag,
        package: APP.into(),
        process: process.into(),
        window: 1,
        step,
    };
    let at = |x| DragStep::Move { x, y: 0 };
    for m in [
        n(1, APP, at(1)),
        n(1, APP, at(2)),
        n(2, APP, at(3)),
        n(2, "com.example.notes:mail", at(4)),
        n(2, "com.example.notes:mail", at(5)),
        n(2, "com.example.notes:mail", DragStep::Leave),
        n(2, "com.example.notes:mail", at(6)),
    ] {
        tx.send(m).unwrap();
    }
    drop(tx);
    let mut ahead = None;
    let mut got = Vec::new();
    while let Some(m) = next(&rx, &mut ahead) {
        got.push(m);
    }
    assert_eq!(
        got,
        [
            n(1, APP, at(2)),
            n(2, APP, at(3)),
            n(2, "com.example.notes:mail", at(5)),
            n(2, "com.example.notes:mail", DragStep::Leave),
            n(2, "com.example.notes:mail", at(6)),
        ]
    );
}
