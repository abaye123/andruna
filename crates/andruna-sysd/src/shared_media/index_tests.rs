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

/// A picture of 40x30 with this EXIF orientation, taken 2026-12-22 18:04:05
/// at +02:00.
fn jpeg_file(orientation: u8) -> Vec<u8> {
    [
        &b"\xFF\xD8\xFF\xE1\0\x67Exif\0\0MM\0\x2A\0\0\0\x08"[..],
        b"\0\x02\x01\x12\0\x03\0\0\0\x01\0",
        &[orientation],
        b"\0\0\x87\x69\0\x04\0\0\0\x01\0\0\0\x26\0\0\0\0",
        b"\0\x02\x90\x03\0\x02\0\0\0\x14\0\0\0\x44",
        b"\x90\x11\0\x02\0\0\0\x07\0\0\0\x58\0\0\0\0",
        b"2026:12:22 18:04:05\0+02:00\0",
        b"\xFF\xC0\0\x0B\x08\0\x1E\0\x28\x01\x01\x11\0\xFF\xD9",
    ]
    .concat()
}

#[test]
fn the_index_follows_the_files() {
    let w = World::new("index");
    w.put("Pictures", "Camera/.hidden/h.jpg", b"h");
    w.put("Pictures", "Notes/quiet/.nomedia", b"");
    w.put("Pictures", "Notes/quiet/q.jpg", b"q");
    let picture = jpeg_file(6);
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
    let picture = jpeg_file(1);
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
        b"{\"version\":3,\"files\":[[1,2],{}]}",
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

/// An index without its thread, whose watch holds the folders.
fn still(w: &World) -> Arc<Index> {
    let system = w.host.root.join("system");
    fs::create_dir_all(&system).unwrap();
    let i = Index::new(w.host.clone(), &system);
    i.lock().running = true;
    i
}

fn read_all(i: &Index) {
    let places = i.lock().folders.clone();
    let places = places
        .iter()
        .map(|f| ((f.name.clone(), f.dir.to_string()), f.path.clone()))
        .collect();
    while i.read_some(&places) {}
}

fn told(i: &Arc<Index>) -> Vec<MediaItem> {
    match i.sync(0, 0).unwrap() {
        Response::Items { items, .. } => items,
        r => panic!("{r:?}"),
    }
}

const AS_BEFORE: Scan = Scan {
    changed: false,
    whole: false,
};

/// A drive that is away, or a folder that cannot be read: nothing is gone.
#[test]
fn what_cannot_be_seen_is_not_gone() {
    let w = World::new("away");
    let i = still(&w);
    assert!(i.scan(&HashMap::new()).unwrap().whole);
    read_all(&i);
    i.keep().unwrap();
    let before = i.lock().last;
    let user = w.host.root.join("user");
    let away = w.host.root.join("away");
    fs::create_dir_all(&away).unwrap();
    let all = ["Music", "Pictures"];
    for d in all {
        fs::rename(user.join(d), away.join(d)).unwrap();
    }
    assert_eq!(i.scan(&HashMap::new()).unwrap(), AS_BEFORE);
    assert_eq!(i.lock().last, before);
    assert_eq!(i.lock().entries.len(), 5);
    // Another run, while it is still away: also whose they are.
    let i = still(&w);
    let kept = i.kept();
    assert_eq!(kept.len(), 5);
    i.scan(&kept).unwrap();
    let items = told(&i);
    assert_eq!(items.len(), 5);
    for m in items {
        let owner = match &*m.folder {
            "Camera" => "org.cam",
            "Notes" => "org.notes",
            _ => "",
        };
        assert_eq!(m.owner, owner, "{}", m.path);
    }
    // Back, and without the file.
    for d in all {
        fs::rename(away.join(d), user.join(d)).unwrap();
    }
    fs::remove_file(w.host.path("Music", "Mine/song.mp3")).unwrap();
    assert!(i.scan(&kept).unwrap().whole);
    assert_eq!(i.lock().entries.len(), 4);
}

/// What was listed and not read yet is kept too, and read when it can be.
#[test]
fn what_was_not_read_is_kept() {
    use std::os::windows::fs::OpenOptionsExt;
    let w = World::new("unread");
    let picture = jpeg_file(1);
    w.put("Pictures", "Camera/a.jpg", &picture);
    let key = ("Camera".to_string(), "Pictures/a.jpg".to_string());
    let path = w.host.path("Pictures", "Camera/a.jpg");
    let used = fs::File::options()
        .read(true)
        .share_mode(0)
        .open(&path)
        .unwrap();
    let i = still(&w);
    i.scan(&HashMap::new()).unwrap();
    // Ends, though the file cannot be read.
    read_all(&i);
    assert_eq!(i.lock().entries[&key].info, None);
    i.keep().unwrap();
    // The next run, with its drive away.
    let user = w.host.root.join("user/Pictures");
    let away = w.host.root.join("away");
    drop(used);
    fs::rename(&user, &away).unwrap();
    let i = still(&w);
    let kept = i.kept();
    assert_eq!(kept.len(), 5);
    i.scan(&kept).unwrap();
    read_all(&i);
    assert_eq!(i.lock().entries[&key].info, None);
    fs::rename(&away, &user).unwrap();
    i.scan(&kept).unwrap();
    read_all(&i);
    let info = i.lock().entries[&key].info.clone();
    assert_eq!(info.unwrap().width, 40);
}

/// Lets everybody list `path`, or nobody.
fn listable(path: &Path, yes: bool) {
    let mut c = std::process::Command::new("icacls");
    c.arg(path);
    if yes {
        c.args(["/remove:d", "*S-1-1-0"]);
    } else {
        c.args(["/deny", "*S-1-1-0:(RD)"]);
    }
    let out = c.output().unwrap();
    assert!(out.status.success(), "{out:?}");
}

/// Windows refuses to list a folder: that is no link, and its files are
/// there.
#[test]
fn a_folder_without_access_keeps_its_files() {
    let w = World::new("refused");
    let i = still(&w);
    i.scan(&HashMap::new()).unwrap();
    for folder in ["Camera/sub", "Camera"] {
        let path = w.host.path("Pictures", folder);
        listable(&path, false);
        let refused = fs::read_dir(&path).is_err();
        let scan = i.scan(&HashMap::new());
        listable(&path, true);
        assert!(refused, "the test can refuse nothing here");
        assert_eq!(scan.unwrap(), AS_BEFORE, "{folder}");
        assert_eq!(i.lock().entries.len(), 5, "{folder}");
    }
    // A link in its place is nobody's file, and one that went is gone.
    fs::remove_dir_all(w.host.path("Pictures", "Camera/sub")).unwrap();
    let scan = i.scan(&HashMap::new()).unwrap();
    assert!(scan.changed && scan.whole);
    assert_eq!(i.lock().entries.len(), 4);
}

/// A drive that does not answer stops the walk, not the apps' questions.
#[test]
fn questions_do_not_wait_for_the_disk() {
    let w = World::new("hangs");
    let first = sync_all(&w, 0, 0);
    assert_eq!(keys(&first.items).len(), 5);
    w.host.says().hangs = true;
    w.media.index().poke();
    // The walk hangs by now.
    std::thread::sleep(Duration::from_secs(2));
    let index = w.media.index().clone();
    let (tell, answer) = std::sync::mpsc::channel();
    std::thread::spawn(move || tell.send(index.sync(0, 0).is_ok()));
    let got = answer.recv_timeout(Duration::from_secs(5));
    w.host.says().hangs = false;
    assert_eq!(got, Ok(true));
}

/// A first walk that failed is tried again without a change.
#[test]
fn a_failed_walk_is_tried_again() {
    let w = World::new("again");
    let system = w.host.root.join("system-again");
    fs::create_dir_all(&system).unwrap();
    w.host.says().broken = true;
    let i = Index::with(w.host.clone(), &system, Duration::from_millis(300));
    assert!(i.sync(0, 0).is_err());
    w.host.says().broken = false;
    until(|| i.sync(0, 0).is_ok(), |ok| *ok);
    assert_eq!(told(&i).len(), 5);
}

/// The directories of one app are bounded as its files are.
#[test]
fn too_many_directories_end_the_walk() {
    let w = World::new("dirs");
    let folders = w.host.folders().unwrap().folders;
    let camera = folders.iter().find(|f| f.name == "Camera").unwrap();
    let walked = |dirs| {
        let mut count = Count { files: 0, dirs };
        let mut out = BTreeMap::new();
        let whole = walk(camera, &mut count, &mut out, &mut HashSet::new());
        (whole, out.len())
    };
    assert_eq!(walked(0), (true, 2));
    assert_eq!(walked(MAX_DIRS - 1), (false, 1));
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
