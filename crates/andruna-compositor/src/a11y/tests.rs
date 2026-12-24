//! A [`Tree`] with a scripted app on the other end.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;

use andruna_ipc::accessibility::{can, flag};

use super::*;

type Script = dyn Fn(&Request) -> Option<Update> + Send + Sync;

/// A tree whose app answers with `script` on another thread, as the window
/// channel does.
struct App {
    tree: Arc<Tree>,
    asked: Arc<Mutex<Vec<Request>>>,
}

fn app_with(patience: Duration, wait: bool, script: Arc<Script>) -> App {
    let (tx, rx) = mpsc::channel::<Request>();
    let asked: Arc<Mutex<Vec<Request>>> = Arc::default();
    let mut tree = Tree::new(
        move |r| {
            let _ = tx.send(r);
        },
        move || wait,
    );
    tree.patience = patience;
    let tree = Arc::new(tree);
    let (weak, log) = (Arc::downgrade(&tree), asked.clone());
    std::thread::spawn(move || {
        for r in rx {
            log.lock().unwrap().push(r.clone());
            let answer = script(&r);
            let Some(t) = weak.upgrade() else { break };
            if let Some(u) = answer {
                t.update(u);
            }
        }
    });
    App { tree, asked }
}

fn n(id: i64, parent: i64, text: &str, children: &[i64]) -> Node {
    Node {
        id,
        parent,
        text: text.into(),
        class: "android.widget.TextView".into(),
        children: children.to_vec(),
        flags: flag::VISIBLE | flag::ENABLED,
        bounds: Bounds {
            left: 0,
            top: 0,
            right: 100,
            bottom: 50,
        },
        ..Node::default()
    }
}

/// One window 3 with a root 1 over a row 2 of two texts.
fn answer(r: &Request) -> Option<Update> {
    let row = Node {
        flags: flag::VISIBLE | flag::CLICKABLE,
        actions: can::CLICK,
        class: "android.widget.LinearLayout".into(),
        ..n(2, 1, "", &[4, 5])
    };
    let mut right = n(5, 2, "Two", &[]);
    right.bounds.left = 60;
    let all = [n(1, 0, "", &[2]), row, n(4, 2, "One", &[]), right];
    match r {
        Request::Listen { .. } => None,
        Request::Windows { seq } => Some(Update::Windows {
            seq: *seq,
            windows: vec![Window {
                id: 3,
                title: "Notes".into(),
                bounds: Bounds {
                    left: 0,
                    top: 0,
                    right: 100,
                    bottom: 100,
                },
                main: true,
                modal: false,
                focused: true,
            }],
        }),
        Request::Nodes { seq, window, node } => {
            let from = if *node == ROOT_NODE { 1 } else { *node };
            Some(Update::Nodes {
                seq: *seq,
                window: *window,
                nodes: all
                    .iter()
                    .position(|x| x.id == from)
                    .map(|i| vec![all[i].clone()])
                    .unwrap_or_default(),
            })
        }
        Request::Focus { seq } => Some(Update::Focus {
            seq: *seq,
            window: 3,
            nodes: vec![all[3].clone()],
        }),
        Request::Act { seq, node, .. } => Some(Update::Acted {
            seq: *seq,
            done: *node == 2,
        }),
    }
}

fn app() -> App {
    app_with(Duration::from_secs(20), true, Arc::new(answer))
}

#[test]
fn a_client_reads_the_tree() {
    let a = app();
    let t = &a.tree;
    let _events = t.wake().expect("the first look");
    assert!(t.wake().is_none(), "told once");
    let w = t.windows().unwrap();
    assert_eq!((w.len(), w[0].id), (1, 3));
    let root = (3, ROOT_NODE);
    assert_eq!(t.children(root), Ok(vec![(3, 2)]));
    assert_eq!(t.children((3, 2)), Ok(vec![(3, 4), (3, 5)]));
    assert_eq!(t.parent((3, 5)), Ok(Some((3, 2))));
    assert_eq!(t.parent((3, 2)), Ok(Some(root)));
    assert_eq!(t.parent(root), Ok(None));
    let name = |k| t.name(k, &t.node(k).unwrap());
    assert_eq!(name((3, 4)), "One");
    assert_eq!(name((3, 2)), "One, Two");
    assert_eq!(name(root), "Notes");
    assert_eq!(t.node((3, 99)), Err(Fault::Gone));
    assert_eq!(a.asked.lock().unwrap()[0], Request::Listen { on: true });
}

/// The focus is known before what is above it is.
#[test]
fn the_focus_leads_up_to_the_window() {
    let a = app();
    let _events = a.tree.wake();
    assert_eq!(a.tree.focus(), Ok(Some((3, 5))));
    assert_eq!(a.tree.parent((3, 5)), Ok(Some((3, 2))));
    assert_eq!(a.tree.parent((3, 2)), Ok(Some((3, ROOT_NODE))));
}

#[test]
fn an_action_says_whether_it_was_done() {
    let a = app();
    let _events = a.tree.wake();
    assert_eq!(a.tree.act((3, 2), Action::Click), Ok(true));
    assert_eq!(a.tree.act((3, 4), Action::Click), Ok(false));
}

#[test]
fn a_point_finds_the_top_node() {
    let a = app();
    let _events = a.tree.wake();
    a.tree.set_content(Rect::new(10, 30, 210, 230), 2.0);
    assert_eq!(a.tree.hit(10 + 130, 40), Ok(Some((3, 5))));
    assert_eq!(a.tree.hit(20, 40), Ok(Some((3, 4))));
    assert_eq!(a.tree.hit(20, 200), Ok(Some((3, ROOT_NODE))));
    assert_eq!(a.tree.hit(5, 5), Ok(None));
    let b = Bounds {
        left: i32::MIN,
        top: 5,
        right: i32::MAX,
        bottom: 0,
    };
    let r = a.tree.to_client(b);
    assert!(r.left < r.right && r.top == r.bottom);
}

/// One wait, then answers at once; and the tree again when the app does.
#[test]
fn an_app_that_hangs_costs_one_wait() {
    let hangs = Arc::new(AtomicBool::new(false));
    let h = hangs.clone();
    let a = app_with(
        Duration::from_millis(300),
        true,
        Arc::new(move |r| {
            let of_app = !matches!(r, Request::Windows { .. });
            (!of_app || !h.load(Ordering::SeqCst))
                .then(|| answer(r))
                .flatten()
        }),
    );
    let t = &a.tree;
    let _events = t.wake();
    t.windows().unwrap();
    t.children((3, ROOT_NODE)).unwrap();
    hangs.store(true, Ordering::SeqCst);
    let from = Instant::now();
    assert_eq!(t.node((3, 4)), Err(Fault::Timeout));
    assert!(from.elapsed() >= Duration::from_millis(300));
    let from = Instant::now();
    for _ in 0..50 {
        assert_eq!(t.node((3, 5)), Err(Fault::Timeout));
        assert_eq!(t.act((3, 2), Action::Click), Err(Fault::Timeout));
        // What is known is said, and the windows still are.
        assert!(t.node((3, ROOT_NODE)).is_ok());
        assert!(t.windows().is_ok());
    }
    assert!(from.elapsed() < Duration::from_millis(250));
    hangs.store(false, Ordering::SeqCst);
    let until = Instant::now() + Duration::from_secs(10);
    while t.node((3, 5)).is_err() {
        assert!(Instant::now() < until, "it answers again");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(t.act((3, 2), Action::Click), Ok(true));
}

/// So does one that hangs inside a call which asks several things: the
/// name of a node (its label's), and a step in the tree.
#[test]
fn an_app_that_hangs_costs_one_wait_inside_a_call() {
    const PATIENCE: Duration = Duration::from_millis(300);
    let named = Node {
        labeled_by: 5,
        ..n(4, 2, "", &[])
    };
    let name = |t: &Tree| assert_eq!(t.name((3, 4), &named), "");
    let up = |t: &Tree| assert_eq!(t.parent((3, 4)), Err(Fault::Timeout));
    let down = |t: &Tree| {
        let _within = Within::new(PATIENCE);
        assert_eq!(t.children((3, 4)), Err(Fault::Timeout));
        assert_eq!(t.node((3, 5)), Err(Fault::Timeout));
    };
    type Call<'a> = (&'a str, &'a dyn Fn(&Tree));
    let calls: [Call; 3] = [("name", &name), ("up", &up), ("down", &down)];
    let mut waited = Vec::new();
    for (what, call) in calls {
        let a = app_with(
            PATIENCE,
            true,
            Arc::new(|r| {
                matches!(r, Request::Windows { .. })
                    .then(|| answer(r))
                    .flatten()
            }),
        );
        let _events = a.tree.wake();
        a.tree.windows().unwrap();
        let from = Instant::now();
        call(&a.tree);
        assert!(from.elapsed() >= PATIENCE, "{what}: {:?}", from.elapsed());
        let from = Instant::now();
        for _ in 0..10 {
            call(&a.tree);
        }
        if from.elapsed() >= PATIENCE {
            waited.push((what, from.elapsed()));
        }
    }
    assert!(waited.is_empty(), "{waited:?}");
}

/// A question that had little of its call's time left says nothing about
/// the app.
#[test]
fn a_late_question_does_not_make_the_app_silent() {
    let hangs = Arc::new(AtomicBool::new(true));
    let h = hangs.clone();
    let a = app_with(
        Duration::from_millis(600),
        true,
        Arc::new(move |r| {
            let of_app = !matches!(r, Request::Windows { .. });
            (!of_app || !h.load(Ordering::SeqCst))
                .then(|| answer(r))
                .flatten()
        }),
    );
    let _events = a.tree.wake();
    a.tree.windows().unwrap();
    {
        let _within = Within::new(Duration::from_millis(100));
        assert_eq!(a.tree.node((3, 4)), Err(Fault::Timeout));
    }
    hangs.store(false, Ordering::SeqCst);
    assert!(a.tree.node((3, 5)).is_ok());
}

#[test]
fn a_window_that_ends_ends_the_waits() {
    let a = app_with(Duration::from_secs(60), true, Arc::new(|_| None));
    let _events = a.tree.wake();
    let t = a.tree.clone();
    let waits = std::thread::spawn(move || t.windows());
    while a.asked.lock().unwrap().len() < 2 {
        std::thread::sleep(Duration::from_millis(5));
    }
    a.tree.close();
    assert_eq!(waits.join().unwrap(), Err(Fault::Gone));
    assert_eq!(a.tree.node((3, 1)), Err(Fault::Gone));
    assert!(a.tree.wake().is_none());
    assert!(a.tree.rest(true));
}

/// The window's own thread never waits, and writes nothing.
#[test]
fn a_thread_that_may_not_wait_does_not() {
    let a = app_with(Duration::from_secs(60), false, Arc::new(answer));
    let from = Instant::now();
    assert!(a.tree.wake().is_none());
    assert_eq!(a.tree.windows(), Err(Fault::Timeout));
    assert!(from.elapsed() < Duration::from_secs(10));
    assert!(a.asked.lock().unwrap().is_empty());
}

/// An app that answers each question just in time does not add them up.
#[test]
fn one_call_has_one_time_for_all_it_asks() {
    let slow = Arc::new(AtomicBool::new(false));
    let s = slow.clone();
    let a = app_with(
        Duration::from_millis(400),
        true,
        Arc::new(move |r| {
            if s.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(250));
            }
            let mut u = answer(r)?;
            if let Update::Nodes { nodes, .. } = &mut u
                && nodes.first().is_some_and(|n| n.id == 1)
            {
                nodes[0].children = (100..1000).collect();
            }
            Some(u)
        }),
    );
    let _events = a.tree.wake();
    a.tree.windows().unwrap();
    slow.store(true, Ordering::SeqCst);
    let from = Instant::now();
    let _ = a.tree.hit(10, 10);
    assert!(
        from.elapsed() < Duration::from_secs(3),
        "{:?}",
        from.elapsed()
    );
}

/// However many clients ask, the window's budget of messages holds.
#[test]
fn questions_are_paced() {
    let a = app();
    let _events = a.tree.wake();
    let from = Instant::now();
    let clients: Vec<_> = (0..4)
        .map(|c| {
            let t = a.tree.clone();
            std::thread::spawn(move || {
                for i in 0..75 {
                    let _ = t.node((3, 1000 + c * 100 + i));
                }
            })
        })
        .collect();
    for c in clients {
        c.join().unwrap();
    }
    let asked = a.asked.lock().unwrap().len() as u32;
    assert!(asked >= 300);
    assert!(from.elapsed() >= PACE * (asked - 1 - BURST - 1));
}

/// An element a client keeps does not keep the window channel open.
#[test]
fn a_closed_window_lets_go_of_its_channel() {
    for woken in [false, true] {
        let held = Arc::new(());
        let h = held.clone();
        let t = Tree::new(
            move |_| {
                let _ = &h;
            },
            || true,
        );
        let _events = woken.then(|| t.wake());
        t.close();
        let until = Instant::now() + Duration::from_secs(10);
        while Arc::strong_count(&held) > 1 {
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// Whatever kind of view says it is a password, its text is not kept.
#[test]
fn a_password_is_not_kept() {
    let a = app_with(
        Duration::from_secs(20),
        true,
        Arc::new(|r| {
            let mut u = answer(r)?;
            if let Update::Nodes { nodes, .. } = &mut u {
                for n in nodes {
                    if n.id == 4 {
                        n.flags |= flag::PASSWORD;
                        (n.selection_start, n.selection_end) = (1, 3);
                    }
                }
            }
            Some(u)
        }),
    );
    let _events = a.tree.wake();
    let n = a.tree.node((3, 4)).unwrap();
    assert_eq!((&n.text[..], n.selection_start), ("", -1));
    assert_eq!(a.tree.name((3, 4), &n), "");
    let row = a.tree.node((3, 2)).unwrap();
    assert_eq!(a.tree.name((3, 2), &row), "Two");
}

#[test]
fn an_event_makes_the_tree_ask_again() {
    let count = Arc::new(AtomicUsize::new(0));
    let c = count.clone();
    let a = app_with(
        Duration::from_secs(20),
        true,
        Arc::new(move |r| {
            let mut u = answer(r)?;
            if let Update::Nodes { nodes, .. } = &mut u {
                let i = c.fetch_add(1, Ordering::SeqCst);
                if nodes.first().is_some_and(|n| n.id == 4) {
                    nodes[0].text = format!("One {i}");
                }
            }
            Some(u)
        }),
    );
    let t = &a.tree;
    let events = t.wake().unwrap();
    t.windows().unwrap();
    t.children((3, ROOT_NODE)).unwrap();
    t.children((3, 2)).unwrap();
    let old = t.node((3, 4)).unwrap();
    t.update(Update::Event {
        kind: EventKind::Content,
        window: 3,
        node: 2,
        text: String::new(),
    });
    let e = events.recv().unwrap();
    assert_eq!((e.kind, e.key), (EventKind::Content, Some((3, 2))));
    // A client reads the new text before the event is raised.
    let new = t.node((3, 4)).unwrap();
    let told = |t: &Tree| t.told_below((3, 2)).into_iter().find(|(k, _)| *k == (3, 4));
    assert_eq!(told(t), Some(((3, 4), old.clone())));
    t.set_told((3, 4), new.clone());
    assert_eq!(told(t), Some(((3, 4), new.clone())));
    assert_eq!(changes(&old, &new), [Change::Name]);
    assert_eq!(changes(&new, &new), []);
}

/// The app is told that nobody listens; then its events go nowhere.
#[test]
fn nobody_listens_any_more() {
    let a = app();
    let events = a.tree.wake().unwrap();
    a.tree.windows().unwrap();
    assert!(!a.tree.rest(false));
    a.tree.state().used = Instant::now() - IDLE;
    a.tree.handler(true);
    assert!(!a.tree.rest(true), "a client has a handler");
    a.tree.handler(false);
    assert!(a.tree.rest(true));
    assert!(events.recv().is_err());
    let until = Instant::now() + Duration::from_secs(10);
    while a.asked.lock().unwrap().last() != Some(&Request::Listen { on: false }) {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(a.tree.wake().is_some(), "and again");
}
