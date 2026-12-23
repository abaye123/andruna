use super::super::tests::{World, sync_all};
use super::*;
use std::fs;
use std::sync::atomic::Ordering;

/// Asks until `ok`; what came last.
fn until<T>(mut f: impl FnMut() -> T, ok: impl Fn(&T) -> bool) -> T {
    let end = Instant::now() + Duration::from_secs(60);
    loop {
        let v = f();
        if ok(&v) {
            return v;
        }
        assert!(Instant::now() < end, "not within 60 s");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn keys(items: &[MediaItem]) -> Vec<(String, String)> {
    let mut v: Vec<_> = items
        .iter()
        .map(|i| (i.folder.clone(), i.path.clone()))
        .collect();
    v.sort();
    v.dedup();
    v
}

#[test]
fn the_index_follows_the_files() {
    let w = World::new("index");
    w.put("Pictures", "Camera/.hidden/h.jpg", b"h");
    w.put("Pictures", "Notes/quiet/.nomedia", b"");
    w.put("Pictures", "Notes/quiet/q.jpg", b"q");
    let picture = super::super::meta::tests::jpeg_file(40, 30, 6, true);
    w.put("Pictures", "Camera/real.jpg", &picture);
    let first = sync_all(&w, 0, 0);
    assert!(first.reset && first.removed.is_empty());
    assert_eq!(keys(&first.items).len(), 9);
    let find = |items: &[MediaItem], path: &str| items.iter().rfind(|i| i.path == path).cloned();
    let real = until(
        || find(&sync_all(&w, 0, 0).items, "Pictures/real.jpg").unwrap(),
        |i| i.info.width != 0,
    );
    assert_eq!((real.info.width, real.info.height), (40, 30));
    assert_eq!(real.info.orientation, 90);
    assert_eq!(real.info.taken_ms, 1_797_962_645_000 - 2 * 3_600_000);
    assert_eq!((&*real.owner, real.owner_uid), ("org.cam", 10_007));
    assert_eq!((&*real.folder, real.kind), ("Camera", MediaKind::Image));
    assert_eq!(real.size, picture.len() as u64);
    let song = find(&first.items, "Music/song.mp3").unwrap();
    assert_eq!((&*song.owner, song.owner_uid), ("", 0));
    // In hidden folders there are files, but no media.
    for p in ["Pictures/.hidden/h.jpg", "Pictures/quiet/q.jpg"] {
        assert_eq!(find(&first.items, p).unwrap().kind, MediaKind::None, "{p}");
    }

    // Later only what changed: a new file, one gone, one changed.
    let now = until(
        || sync_all(&w, 0, 0),
        |s| sync_all(&w, s.session, s.upto).items.is_empty(),
    );
    let told = w.host.changes.load(Ordering::SeqCst);
    w.put("Pictures", "Camera/new.jpg", b"n");
    w.put("Pictures", "Notes/n.png", b"longer note");
    fs::remove_file(w.host.path("Pictures", "Camera/a.jpg")).unwrap();
    let diff = until(
        || sync_all(&w, now.session, now.upto),
        |s| s.removed.len() == 1 && keys(&s.items).len() == 2,
    );
    assert!(!diff.reset);
    assert_eq!(diff.removed, [("Camera".into(), "Pictures/a.jpg".into())]);
    assert!(w.host.changes.load(Ordering::SeqCst) > told);

    // An app that is gone: its files stay, without an owner.
    w.host.says().installed.remove("org.cam");
    let diff = sync_all(&w, diff.session, diff.upto);
    assert!(diff.removed.is_empty());
    assert_eq!(keys(&diff.items).len(), 4);
    assert!(diff.items.iter().all(|i| i.owner.is_empty()));
    // Another run, or a number of the future: from the beginning.
    assert!(sync_all(&w, 1, diff.upto).reset);
    assert!(sync_all(&w, diff.session, diff.upto + 1000).reset);
}

/// 0 files; and many, in pages, quickly the second time.
#[test]
fn none_and_many() {
    let w = World::new("many");
    let made = std::mem::take(&mut *w.host.made.lock().unwrap());
    let none = sync_all(&w, 0, 0);
    assert!(none.items.is_empty() && none.reset);
    *w.host.made.lock().unwrap() = made;
    let n = 10_000;
    for i in 0..n {
        w.put("Pictures", &format!("Camera/{}/{i}.jpg", i % 10), b"x");
    }
    w.media.index().poke();
    let t = Instant::now();
    let all = until(|| sync_all(&w, 0, 0), |s| keys(&s.items).len() == n + 5);
    eprintln!("{n} files indexed after {:?}", t.elapsed());
    let settled = until(
        || sync_all(&w, all.session, all.upto),
        |s| sync_all(&w, s.session, s.upto).items.is_empty(),
    );
    let t = Instant::now();
    assert!(sync_all(&w, settled.session, settled.upto).items.is_empty());
    eprintln!("no change: {:?}", t.elapsed());
}

/// The metadata survives a restart; a damaged file does no harm.
#[test]
fn what_is_kept_is_used_again() {
    let w = World::new("kept");
    let picture = super::super::meta::tests::jpeg_file(40, 30, 1, true);
    w.put("Pictures", "Camera/real.jpg", &picture);
    let file = w.host.root.join("system/shared-media.json");
    let width = |w: &World| {
        let s = sync_all(w, 0, 0);
        let i = s.items.iter().find(|i| i.path.ends_with("real.jpg"));
        i.unwrap().info.width
    };
    until(|| width(&w), |v| *v == 40);
    until(|| file.exists(), |e| *e);
    let index = Index::new(w.host.clone(), &w.host.root.join("system"));
    let kept = index.kept();
    let key = ("Camera".to_string(), "Pictures/real.jpg".to_string());
    assert_eq!(kept[&key].info.as_ref().unwrap().width, 40);
    let host: Arc<dyn Host> = w.host.clone();
    index.scan(&kept).unwrap();
    assert_eq!(index.lock().entries[&key].info, kept[&key].info);
    // One whose size changed is read again.
    w.put("Pictures", "Camera/real.jpg", b"other");
    index.scan(&kept).unwrap();
    assert_eq!(index.lock().entries[&key].info, None);
    for (n, bad) in [
        &b"{"[..],
        b"",
        b"[]",
        b"{\"version\":2,\"files\":[[1,2],{}]}",
    ]
    .into_iter()
    .enumerate()
    {
        // Not where another index writes meanwhile.
        let other = w.host.root.join(format!("other-{n}"));
        fs::create_dir_all(&other).unwrap();
        fs::write(other.join("shared-media.json"), bad).unwrap();
        let i = Index::new(host.clone(), &other);
        assert!(i.kept().is_empty());
        i.sync(0, 0).unwrap();
    }
}

#[test]
fn old_changes_are_forgotten_not_lost() {
    let mut s = State::default();
    let key = |i: usize| ("a".to_string(), format!("{i}"));
    let e = Entry {
        kind: MediaKind::None,
        size: 0,
        modified_ms: 0,
        info: None,
        here: true,
        seq: 0,
    };
    s.put(key(0), e.clone());
    for i in 1..=MAX_FILES + 5 {
        s.put(key(i), e.clone());
        s.remove(&key(i));
    }
    s.trim();
    assert_eq!(s.changes.len(), 1 + MAX_FILES);
    assert!(s.forgotten > 0 && s.entries.len() == 1);
    // One number for each file.
    assert_eq!(s.changes.values().filter(|k| **k == key(0)).count(), 1);
}

/// A drive that is away, or a folder that cannot be read: nothing is gone.
#[test]
fn what_cannot_be_seen_is_not_gone() {
    let w = World::new("away");
    // Without the thread, whose watch holds the folders.
    let system = w.host.root.join("system");
    fs::create_dir_all(&system).unwrap();
    let new = || Index::new(w.host.clone(), &system);
    let i = new();
    i.scan(&HashMap::new()).unwrap();
    let places = w.host.folders().unwrap().into_iter();
    let places = places
        .map(|f| ((f.name, f.dir.to_string()), f.path))
        .collect();
    while i.read_some(&places) {}
    i.keep().unwrap();
    let before = i.lock().last;
    let (music, away) = (w.host.root.join("user/Music"), w.host.root.join("away"));
    fs::rename(&music, &away).unwrap();
    assert!(!i.scan(&HashMap::new()).unwrap());
    assert_eq!(i.lock().last, before);
    assert_eq!(i.lock().entries.len(), 5);
    // Another run, while it is still away.
    let i = new();
    let kept = i.kept();
    assert_eq!(kept.len(), 5);
    i.scan(&kept).unwrap();
    assert_eq!(i.lock().entries.len(), 5);
    // Back, and without the file.
    fs::rename(&away, &music).unwrap();
    fs::remove_file(w.host.path("Music", "Mine/song.mp3")).unwrap();
    i.scan(&kept).unwrap();
    assert_eq!(i.lock().entries.len(), 4);
}

/// One app with very many files takes no place of the others.
#[test]
fn the_limit_is_shared_fairly() {
    assert_eq!(share(vec![], 100), usize::MAX);
    assert_eq!(share(vec![100], 100), usize::MAX);
    assert_eq!(share(vec![101], 100), 100);
    assert_eq!(share(vec![500, 3, 7], 100), 90);
    assert_eq!(share(vec![500, 3, 400], 100), 48);
}
