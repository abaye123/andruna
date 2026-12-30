//! Several apps over real files below a test root, never the user's own
//! folders.

use super::*;
use andruna_ipc::media::MediaItem;
use std::fs;
use std::io::{Read as _, Write as _};
use std::sync::atomic::{AtomicUsize, Ordering};

pub(super) const READ_MEDIA: u32 = access::IMAGES | access::VIDEO | access::AUDIO;
pub(super) const ALL: u32 = READ_MEDIA | access::OTHER | access::WRITE;

#[derive(Default)]
pub(super) struct Says {
    pub access: HashMap<String, u32>,
    /// Those that may know where pictures were taken.
    pub locations: HashSet<String>,
    /// The signer of each installed app.
    pub installed: HashMap<String, String>,
    pub answer: bool,
    /// The processes; 1 for an app that is not here.
    pub running: HashMap<String, Option<u32>>,
    /// The app ends while the user is asked.
    pub ends: bool,
    /// The folders' names cannot be read.
    pub broken: bool,
    /// The drive does not answer.
    pub hangs: bool,
    pub asked: Vec<(String, MediaAction, Vec<String>)>,
}

pub(super) struct FakeHost {
    pub root: PathBuf,
    pub says: Mutex<Says>,
    pub changes: AtomicUsize,
    /// (folder name, directory, package or empty).
    pub made: Mutex<Vec<(String, &'static str, String)>>,
}

impl FakeHost {
    pub fn says(&self) -> MutexGuard<'_, Says> {
        self.says.lock().unwrap()
    }
    pub fn path(&self, dir: &str, name: &str) -> PathBuf {
        self.root.join("user").join(dir).join("Andruna").join(name)
    }
}

impl Host for FakeHost {
    fn folders(&self) -> io::Result<Listing> {
        while self.says().hangs {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if self.says().broken {
            return Err(io::Error::other("the names cannot be read"));
        }
        let mut l = Listing::default();
        for (name, dir, package) in self.made.lock().unwrap().iter() {
            let f = SharedFolder {
                name: name.clone(),
                dir,
                path: self.path(dir, name),
                // Every app here was made for the signer "aa".
                made_for: (!package.is_empty()).then(|| (package.clone(), vec!["aa".into()])),
            };
            if self.root.join("user").join(dir).is_dir() {
                l.folders.push(f);
            } else {
                l.unseen.push(dir);
                // Whose a folder of the user's own is, nobody knows.
                l.away.extend(f.made_for.is_some().then_some(f));
            }
        }
        Ok(l)
    }
    fn parents(&self) -> Vec<PathBuf> {
        ["Pictures", "Music", "Download"]
            .map(|d| self.root.join("user").join(d).join("Andruna"))
            .into()
    }
    fn running(&self, package: &str) -> Option<u32> {
        self.says().running.get(package).copied().unwrap_or(Some(1))
    }
    fn owner(&self, f: &SharedFolder) -> Option<(String, u32)> {
        let (package, signers) = f.made_for.as_ref()?;
        let same = self.says().installed.get(package) == signers.first();
        same.then(|| (package.clone(), 10_000 + package.len() as u32))
    }
    fn access(&self, package: &str) -> u32 {
        self.says().access.get(package).copied().unwrap_or(0)
    }
    fn sees_locations(&self, package: &str) -> bool {
        self.says().locations.contains(package)
    }
    fn first_use(&self, _: &str) {}
    fn own(&self, package: &str, path: &str) -> Result<Place, DocError> {
        Ok(Place::new(self.root.join("data").join(package), path))
    }
    fn ask(&self, package: &str, action: MediaAction, names: &[String]) -> bool {
        let mut s = self.says();
        s.asked.push((package.into(), action, names.to_vec()));
        if s.ends {
            s.running.insert(package.into(), None);
        }
        s.answer
    }
    fn changed(&self) {
        self.changes.fetch_add(1, Ordering::SeqCst);
    }
}

pub(super) struct World {
    pub host: Arc<FakeHost>,
    pub media: SharedMedia,
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.host.root);
    }
}

impl World {
    /// "Camera" of `org.cam`, "Notes" of `org.notes` and "Mine", which the
    /// user made.
    pub fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "andruna-shared-media-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let host = Arc::new(FakeHost {
            root,
            says: Mutex::default(),
            changes: AtomicUsize::new(0),
            made: Mutex::new(vec![
                ("Camera".into(), "Pictures", "org.cam".into()),
                ("Notes".into(), "Pictures", "org.notes".into()),
                ("Notes".into(), "Download", "org.notes".into()),
                ("Mine".into(), "Music", String::new()),
            ]),
        });
        for (name, dir, _) in host.made.lock().unwrap().iter() {
            fs::create_dir_all(host.path(dir, name)).unwrap();
        }
        for p in ["org.cam", "org.notes", "org.view"] {
            host.says().installed.insert(p.into(), "aa".into());
        }
        let w = Self {
            media: SharedMedia::new(host.clone(), &host.root.join("system")),
            host,
        };
        w.put("Pictures", "Camera/a.jpg", b"picture");
        w.put("Pictures", "Camera/sub/clip.mp4", b"video");
        w.put("Pictures", "Notes/n.png", b"note");
        w.put("Download", "Notes/plan.pdf", b"plan");
        w.put("Music", "Mine/song.mp3", b"song");
        w
    }

    pub fn put(&self, dir: &str, path: &str, data: &[u8]) {
        let p = self.host.path(dir, path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, data).unwrap();
    }

    pub fn allow(&self, package: &str, bits: u32) {
        self.host.says().access.insert(package.into(), bits);
    }

    fn read(&self, package: &str, path: &str) -> Result<Vec<u8>, i32> {
        let (mut f, _) = self
            .media
            .open_mode(package, package, path, "r")
            .map_err(|e| errno(&e))?;
        let mut b = Vec::new();
        f.read_to_end(&mut b).unwrap();
        Ok(b)
    }

    fn write(&self, package: &str, path: &str) -> Result<(), i32> {
        let (mut f, _) = self
            .media
            .open_mode(package, package, path, "w")
            .map_err(|e| errno(&e))?;
        f.write_all(b"new").unwrap();
        Ok(())
    }

    fn file(&self, package: &str, r: FileRequest) -> FileReply {
        self.media.file(package, r, |_| Ok(7))
    }

    fn list(&self, package: &str, path: &str) -> Vec<String> {
        let r = FileRequest::List {
            path: path.into(),
            from: 0,
        };
        match self.file(package, r) {
            FileReply::Entries { entries, .. } => entries.into_iter().map(|e| e.name).collect(),
            r => panic!("{path}: {r:?}"),
        }
    }

    fn ask(&self, package: &str, action: MediaAction, paths: &[&str]) -> Result<bool, i32> {
        let r = Request::Ask {
            action,
            paths: paths.iter().map(|p| p.to_string()).collect(),
        };
        match self.media.answer(package, r) {
            Ok(Response::Answer(a)) => Ok(a),
            Ok(r) => panic!("{r:?}"),
            Err(e) => Err(errno(&e)),
        }
    }
}

const PIC: &str = "Andruna/Camera/Pictures/a.jpg";
const CLIP: &str = "Andruna/Camera/Pictures/sub/clip.mp4";
const PLAN: &str = "Andruna/Notes/Download/plan.pdf";
const SONG: &str = "Andruna/Mine/Music/song.mp3";
const V: &str = "org.view";

/// Invariant: without the permission the tree is not there.
#[test]
fn nothing_is_shown_without_the_permission() {
    let w = World::new("nothing");
    for p in [
        PIC,
        CLIP,
        PLAN,
        SONG,
        "Andruna",
        "Andruna/Camera",
        "Andruna/Camera/Pictures",
    ] {
        assert_eq!(w.read(V, p), Err(2), "{p}");
        assert_eq!(w.write(V, p), Err(2), "{p}");
        assert!(
            matches!(w.media.delete(V, p), Err(DocError::NotFound)),
            "{p}"
        );
        for r in [
            FileRequest::Stat { path: p.into() },
            FileRequest::List {
                path: p.into(),
                from: 0,
            },
            FileRequest::Delete { path: p.into() },
        ] {
            assert_eq!(w.file(V, r), FileReply::Error(2), "{p}");
        }
    }
    assert_eq!(w.ask(V, MediaAction::Delete, &[PIC]), Err(2));
    // Neither for the app that owns the folder: its files are elsewhere.
    assert_eq!(w.read("org.cam", PIC), Err(2));
    assert!(w.host.says().asked.is_empty());
    assert!(w.host.path("Pictures", "Camera/a.jpg").exists());
}

/// Invariant: each permission shows its kind of files and no other; none of
/// them lets the app change one.
#[test]
fn each_permission_shows_its_files() {
    let w = World::new("kinds");
    let all = [
        (PIC, access::IMAGES),
        (CLIP, access::VIDEO),
        (SONG, access::AUDIO),
        (PLAN, access::OTHER),
    ];
    for bits in [
        access::IMAGES,
        access::VIDEO,
        access::AUDIO,
        READ_MEDIA,
        READ_MEDIA | access::OTHER,
    ] {
        w.allow(V, bits);
        for (path, bit) in all {
            let shown = bits & bit != 0;
            assert_eq!(w.read(V, path).is_ok(), shown, "{bits} {path}");
            assert_eq!(w.write(V, path), Err(if shown { 13 } else { 2 }));
            assert!(w.media.delete(V, path).is_err());
            let stat = w.file(V, FileRequest::Stat { path: path.into() });
            assert_eq!(stat == FileReply::Handle(7), shown);
        }
        assert_eq!(w.write(V, "Andruna/Camera/Pictures/new.jpg"), Err(2));
    }
    w.allow(V, access::IMAGES);
    assert_eq!(w.list(V, "Andruna"), ["Camera", "Mine", "Notes"]);
    assert_eq!(w.list(V, "andruna/NOTES"), ["Download", "Pictures"]);
    assert_eq!(w.list(V, "Andruna/Camera/Pictures"), ["a.jpg", "sub"]);
    assert!(w.list(V, "Andruna/Camera/Pictures/sub").is_empty());
    assert!(w.list(V, "Andruna/Notes/Download").is_empty());
}

/// Invariant: a permission taken back counts at the next call, also for a
/// file whose permission goes while it is being opened.
#[test]
fn taken_back_is_gone_at_once() {
    let w = World::new("revoked");
    w.allow(V, ALL);
    assert_eq!(w.read(V, PIC).unwrap(), b"picture");
    w.allow(V, 0);
    assert_eq!(w.read(V, PIC), Err(2));
    let folder = &w.host.folders().unwrap().folders[0];
    let at = w.host.path("Pictures", "Camera/a.jpg");
    let f = File::open(&at).unwrap();
    assert!(matches!(
        w.media.check(V, folder, false, &f, &at),
        Err(DocError::NotFound)
    ));
}

#[test]
fn write_access_changes_makes_and_deletes() {
    let w = World::new("write");
    w.allow(V, ALL);
    w.write(V, PIC).unwrap();
    assert_eq!(w.read(V, PIC).unwrap(), b"new");
    w.write(V, "Andruna/Camera/Pictures/sub/more.txt").unwrap();
    // Not a folder for the asking, and nothing beside the apps' folders.
    assert_eq!(w.write(V, "Andruna/Camera/Pictures/no/x.jpg"), Err(2));
    assert_eq!(w.write(V, "Andruna/Camera/x.jpg"), Err(2));
    assert_eq!(w.write(V, "Andruna/x.jpg"), Err(2));
    let open = |new| FileRequest::Open {
        path: "Andruna/Camera/Pictures/once.jpg".into(),
        read: false,
        write: true,
        append: false,
        create: true,
        new,
        truncate: false,
    };
    assert_eq!(w.file(V, open(true)), FileReply::Handle(7));
    assert_eq!(w.file(V, open(true)), FileReply::Error(17));
    assert_eq!(w.file(V, open(false)), FileReply::Handle(7));
    w.media.delete(V, PIC).unwrap();
    // The same call again.
    assert!(matches!(w.media.delete(V, PIC), Err(DocError::NotFound)));
}

/// Invariant: no path leads out of the apps' folders.
#[test]
fn path_tricks_lead_nowhere() {
    let w = World::new("tricks");
    w.allow(V, ALL);
    let secret = w.host.root.join("secret");
    fs::create_dir_all(&secret).unwrap();
    fs::write(secret.join("s.jpg"), b"secret").unwrap();
    fs::write(w.host.root.join("user/Pictures/own.jpg"), b"own").unwrap();
    fs::write(w.host.path("Pictures", "loose.jpg"), b"loose").unwrap();
    // A junction needs no privilege, so an app could have made it.
    let link = w.host.path("Pictures", "Camera/link");
    let made = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        // A slash would begin an option.
        .arg(link.to_str().unwrap().replace('/', "\\"))
        .arg(secret.to_str().unwrap().replace('/', "\\"))
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    for p in [
        "Andruna/Camera/Pictures/link/s.jpg",
        "Andruna/Camera/Pictures/../../own.jpg",
        "Andruna/Camera/Pictures/..\\..\\..\\own.jpg",
        "Andruna/../own.jpg",
        "Andruna/loose.jpg/Pictures",
        "Andruna/Camera/Pictures/a.jpg:x",
        "Andruna/Camera/Pictures/a.jpg.",
        "Andruna/Camera/Pictures//a.jpg",
        "Andruna/Camera/Pictures/C:/Windows/win.ini",
        "Andruna/Camera/Android/data",
        "Andruna//Camera",
        "Andruna/",
        "/Andruna/Camera/Pictures/a.jpg",
        "Andruna/Camera/Pictures/NUL",
    ] {
        assert!(w.read(V, p).is_err(), "read {p}");
        assert!(w.write(V, p).is_err(), "write {p}");
        assert!(w.media.delete(V, p).is_err(), "delete {p}");
        assert!(w.ask(V, MediaAction::Write, &[p]).is_err(), "ask {p}");
        let list = FileRequest::List {
            path: p.into(),
            from: 0,
        };
        assert!(matches!(w.file(V, list), FileReply::Error(_)), "list {p}");
    }
    let list = FileRequest::List {
        path: "Andruna/Camera/Pictures/link".into(),
        from: 0,
    };
    assert!(matches!(w.file(V, list), FileReply::Error(_)));
    assert!(
        !w.list(V, "Andruna/Camera/Pictures")
            .contains(&"link".into())
    );
    for (from, to) in [
        (PIC, "Andruna/Camera/Pictures/link/x.jpg"),
        (PIC, "Andruna/Notes/Pictures/x.jpg"),
        (PIC, "Pictures/x.jpg"),
        ("Pictures/x.jpg", "Andruna/Camera/Pictures/x.jpg"),
        (
            "Andruna/Camera/Pictures/link/s.jpg",
            "Andruna/Camera/Pictures/s.jpg",
        ),
    ] {
        assert!(w.media.rename(V, from, to).is_err(), "{from} {to}");
    }
    assert_eq!(fs::read(secret.join("s.jpg")).unwrap(), b"secret");
    assert_eq!(fs::read_dir(&secret).unwrap().count(), 1);
    assert_eq!(w.read(V, PIC).unwrap(), b"picture");
    fs::remove_dir(&link).unwrap();
}

/// Invariant: what counts is the file, not how the path calls it. Windows'
/// short name of a document can end in `.JPG`.
#[test]
fn a_short_name_does_not_change_the_kind() {
    let w = World::new("short");
    w.put("Pictures", "Camera/secret plans.jpg_list", b"list");
    w.allow(V, access::IMAGES);
    assert!(w.read(V, "Andruna/Camera/Pictures/SECRET~1.JPG").is_err());
    assert!(
        w.read(V, "Andruna/Camera/Pictures/secret plans.jpg_list")
            .is_err()
    );
}

/// Invariant: the user's answer is for these files of this app, and ends
/// with the process.
#[test]
fn an_answer_is_for_the_asked_files() {
    let w = World::new("answer");
    w.allow(V, READ_MEDIA);
    w.allow("org.notes", READ_MEDIA);
    // No, none, too many, one it may not see.
    assert_eq!(w.ask(V, MediaAction::Write, &[PIC]), Ok(false));
    assert_eq!(w.write(V, PIC), Err(13));
    assert_eq!(w.ask(V, MediaAction::Write, &[]), Err(22));
    assert_eq!(
        w.ask(V, MediaAction::Write, &vec![PIC; MAX_ASKED + 1]),
        Err(22)
    );
    w.host.says().answer = true;
    assert_eq!(w.ask(V, MediaAction::Write, &[PIC, PLAN]), Err(2));
    assert_eq!(w.write(V, PIC), Err(13));
    assert_eq!(w.host.says().asked.len(), 1);
    // Several, twice.
    for _ in 0..2 {
        assert_eq!(w.ask(V, MediaAction::Delete, &[PIC, CLIP]), Ok(true));
    }
    assert_eq!(
        w.host.says().asked[1],
        (
            V.into(),
            MediaAction::Delete,
            vec!["a.jpg".into(), "clip.mp4".into()]
        )
    );
    w.write(V, PIC).unwrap();
    assert_eq!(w.write(V, SONG), Err(13));
    assert_eq!(w.write("org.notes", PIC), Err(13));
    // Another file in its place is not the one that was asked about.
    let at = w.host.path("Pictures", "Camera/a.jpg");
    fs::remove_file(&at).unwrap();
    fs::write(&at, b"another").unwrap();
    assert_eq!(w.write(V, PIC), Err(13));
    // Not without the permission to read, and not after the process.
    w.allow(V, 0);
    assert_eq!(w.write(V, CLIP), Err(2));
    w.allow(V, READ_MEDIA);
    w.media.forget(V);
    assert!(matches!(w.media.delete(V, CLIP), Err(DocError::Denied)));
    assert_eq!(w.read(V, CLIP).unwrap(), b"video");
}

/// Invariant: a folder is the app's only with the signer it was made for.
#[test]
fn another_signers_app_is_not_the_owner() {
    let w = World::new("signer");
    w.allow("org.cam", READ_MEDIA);
    w.write("org.cam", PIC).unwrap();
    w.host
        .says()
        .installed
        .insert("org.cam".into(), "bb".into());
    assert_eq!(w.write("org.cam", PIC), Err(13));
    assert_eq!(w.read("org.cam", PIC).unwrap(), b"new");
    w.allow("org.cam", access::AUDIO);
    assert_eq!(w.read("org.cam", PIC), Err(2));
}

#[test]
fn files_are_renamed_within_their_app() {
    let w = World::new("rename");
    let to = "Andruna/Camera/Pictures/New/b.jpg";
    let go = |p: &str, from: &str, to: &str| {
        let r = Request::Move {
            from: from.into(),
            to: to.into(),
        };
        w.media.answer(p, r).map(|_| ()).map_err(|e| errno(&e))
    };
    assert_eq!(go(V, PIC, to), Err(2));
    w.allow(V, READ_MEDIA);
    assert_eq!(go(V, PIC, to), Err(13));
    w.allow(V, ALL);
    assert_eq!(go(V, PIC, to), Ok(()));
    assert_eq!(go(V, PIC, to), Err(2));
    assert_eq!(w.read(V, to).unwrap(), b"picture");
    assert_eq!(go(V, CLIP, to), Err(17));
    // Its own files need no permission.
    let own = w.host.root.join("data").join(V);
    fs::create_dir_all(own.join("DCIM")).unwrap();
    fs::write(own.join("DCIM/x.jpg"), b"x").unwrap();
    w.allow(V, 0);
    assert_eq!(go(V, "DCIM/x.jpg", "Pictures/y.jpg"), Ok(()));
    assert_eq!(fs::read(own.join("Pictures/y.jpg")).unwrap(), b"x");
}

/// Two at once: a file is deleted once, and each call has an answer.
#[test]
fn two_at_once() {
    let w = World::new("race");
    w.allow(V, ALL);
    for i in 0..40 {
        let path = format!("Andruna/Camera/Pictures/r{i}.jpg");
        w.put("Pictures", &format!("Camera/r{i}.jpg"), b"x");
        let done = std::thread::scope(|s| {
            let t: Vec<_> = (0..2)
                .map(|_| s.spawn(|| w.media.delete(V, &path).is_ok()))
                .collect();
            t.into_iter()
                .map(|t| t.join().unwrap())
                .filter(|d| *d)
                .count()
        });
        assert!(done >= 1, "{i}");
        assert!(
            !w.host
                .path("Pictures", &format!("Camera/r{i}.jpg"))
                .exists()
        );
    }
}

/// Everything there is to know of the index, as the media store asks.
pub(super) fn sync_all(w: &World, session: u64, after: u64) -> Synced {
    let mut out = Synced {
        session,
        upto: after,
        reset: false,
        items: Vec::new(),
        removed: Vec::new(),
    };
    loop {
        let r = Request::Sync {
            session: out.session,
            after: out.upto,
        };
        match w.media.answer(V, r).unwrap() {
            Response::Items {
                session,
                upto,
                more,
                reset,
                items,
                removed,
            } => {
                out.reset |= reset;
                (out.session, out.upto) = (session, upto);
                out.items.extend(items);
                out.removed.extend(removed);
                if !more {
                    return out;
                }
            }
            r => panic!("{r:?}"),
        }
    }
}

pub(super) struct Synced {
    pub session: u64,
    pub upto: u64,
    pub reset: bool,
    pub items: Vec<MediaItem>,
    pub removed: Vec<(String, String)>,
}

/// The user's yes is for the process that asked, and for no later one.
#[test]
fn a_yes_ends_with_the_process_that_asked() {
    let w = World::new("process");
    let p = "Andruna/Camera/Pictures/a.jpg";
    let ask = || {
        w.media
            .ask("org.view", MediaAction::Write, &[p.to_string()])
    };
    let writes = || w.media.open_mode("org.view", "org.view", p, "rw").is_ok();
    w.host.says().access.insert("org.view".into(), READ_MEDIA);
    w.host.says().answer = true;
    // Its request, which another app kept, when it does not run: not asked.
    w.host.says().running.insert("org.view".into(), None);
    assert!(matches!(ask(), Err(DocError::Denied)));
    assert!(w.host.says().asked.is_empty());
    // It ends while the user is asked.
    w.host.says().running.clear();
    w.host.says().ends = true;
    assert!(!ask().unwrap());
    assert!(!writes());
    w.host.says().ends = false;
    w.host.says().running.clear();
    assert!(ask().unwrap());
    assert!(writes());
    w.media.forget("org.view");
    assert!(!writes());
    // A mark of the media store's is no right to change the file.
    assert!(
        w.media
            .ask("org.view", MediaAction::Favorite, &[p.to_string()])
            .unwrap()
    );
    assert!(!writes());
}

#[test]
fn a_deleted_file_leaves_the_index_at_once() {
    let w = World::new("deleted");
    w.host.says().access.insert("org.view".into(), ALL);
    let now = sync_all(&w, 0, 0);
    let p = "Andruna/Notes/Download/plan.pdf";
    w.media.delete("org.view", p).unwrap();
    let then = sync_all(&w, now.session, now.upto);
    assert_eq!(
        then.removed,
        [("Notes".to_string(), "Download/plan.pdf".to_string())]
    );
    assert!(matches!(
        w.media.delete("org.view", p),
        Err(DocError::NotFound)
    ));
}

/// Whatever is wrong with a hidden file, it is not there.
#[test]
fn errors_do_not_tell_of_hidden_files() {
    use std::os::windows::fs::OpenOptionsExt;
    let w = World::new("errors");
    w.host
        .says()
        .access
        .insert("org.view".into(), access::IMAGES);
    let hidden = "Andruna/Notes/Download/plan.pdf";
    let file = |r| w.media.file("org.view", r, |_| Ok(1));
    let list = |path: &str| {
        file(FileRequest::List {
            path: path.into(),
            from: 0,
        })
    };
    assert_eq!(list(hidden), FileReply::Error(2));
    assert_eq!(list("Andruna/Notes/Download/no.pdf"), FileReply::Error(2));
    // Locked by a Windows program.
    let real = w.host.path("Download", "Notes/plan.pdf");
    let lock = File::options()
        .read(true)
        .share_mode(0)
        .open(&real)
        .unwrap();
    for mode in ["r", "rw", "wt"] {
        let r = w.media.open_mode("org.view", "org.view", hidden, mode);
        assert!(matches!(r, Err(DocError::NotFound)), "{mode}: {r:?}");
    }
    let r = w.media.delete("org.view", hidden);
    assert!(matches!(r, Err(DocError::NotFound)), "{r:?}");
    drop(lock);
    assert_eq!(fs::read(&real).unwrap(), b"plan");
}

#[test]
fn a_file_is_shortened_and_appended_to() {
    let w = World::new("append");
    w.host.says().access.insert("org.view".into(), ALL);
    let how = How {
        write: true,
        append: true,
        truncate: true,
        ..How::default()
    };
    let p = "Andruna/Camera/Pictures/a.jpg";
    let (mut f, n) = w.media.open("org.view", "org.view", p, how).unwrap();
    assert_eq!(n, 0);
    f.write_all(b"new").unwrap();
    drop(f);
    let real = w.host.path("Pictures", "Camera/a.jpg");
    assert_eq!(fs::read(real).unwrap(), b"new");
}

/// Where a picture was taken stays with its owner and with who may know it,
/// however it is opened.
#[test]
fn a_location_is_only_for_who_may_know_it() {
    let w = World::new("location");
    w.allow("org.view", READ_MEDIA | access::WRITE);
    let place = b"31.7767N";
    let picture = |place: &[u8]| {
        // An XMP packet with a GPS property.
        let xmp = [
            &b"http://ns.adobe.com/xap/1.0/\0<x exif:GPSLatitude='"[..],
            place,
            b"'/>",
        ]
        .concat();
        let n = (xmp.len() as u16 + 2).to_be_bytes();
        [&[0xFF, 0xD8, 0xFF, 0xE1][..], &n, &xmp, &[0xFF, 0xD9]].concat()
    };
    let whole = picture(place);
    let without = picture(b"        ");
    let path = "Andruna/Camera/Pictures/a.jpg";
    let file = w.host.path("Pictures", "Camera/a.jpg");
    w.put("Pictures", "Camera/a.jpg", &whole);
    let modified = fs::metadata(&file).unwrap().modified().unwrap();
    let copies = || {
        fs::read_dir(w.host.root.join("system").join("media-copies"))
            .map(|d| d.count())
            .unwrap_or(0)
    };

    let (mut a, n) = w
        .media
        .open_mode("org.view", "org.view", path, "r")
        .unwrap();
    let (mut b, _) = w
        .media
        .open_mode("org.view", "org.view", path, "r")
        .unwrap();
    assert_eq!(n, whole.len() as u64);
    let md = a.metadata().unwrap();
    assert_eq!((md.len(), md.modified().unwrap()), (n, modified));
    for f in [&mut a, &mut b] {
        let mut got = Vec::new();
        f.read_to_end(&mut got).unwrap();
        assert!(got == without, "{}", got.escape_ascii());
        // Nothing but to read: another reader's copy, or this one's.
        assert!(f.write_all(b"x").is_err());
    }
    drop((a, b));
    assert_eq!(copies(), 0, "a copy is gone with its handle");
    // By path, as an app's process opens it.
    let got = Mutex::new(Vec::new());
    let r = FileRequest::Open {
        path: path.into(),
        read: true,
        write: false,
        append: false,
        create: false,
        new: false,
        truncate: false,
    };
    let r = w.media.file("org.view", r, |mut f| {
        f.read_to_end(&mut got.lock().unwrap())?;
        Ok(7)
    });
    assert_eq!(r, FileReply::Handle(7));
    assert!(*got.lock().unwrap() == without);
    // It reaches the file itself only to write, and nothing changed there.
    assert!(
        w.media
            .open_mode("org.view", "org.view", path, "rw")
            .is_err()
    );
    assert!(
        w.media
            .open_mode("org.view", "org.view", path, "wa")
            .is_ok()
    );
    assert_eq!(fs::read(&file).unwrap(), whole);

    // The owner, and who may know it. A grant gives no more than the one who
    // reads may know.
    w.allow("org.cam", READ_MEDIA);
    assert_eq!(w.read("org.cam", path).unwrap(), whole);
    let mine = || (File::open(&file).unwrap(), whole.len() as u64);
    let read = |(mut f, _): (File, u64)| {
        let mut got = Vec::new();
        f.read_to_end(&mut got).unwrap();
        got
    };
    let granted = || {
        let tree = w.media.open_mode("org.cam", "org.view", path, "r");
        let own = w.media.for_reader("org.view", "r", mine());
        [read(tree.unwrap()), read(own.unwrap())]
    };
    assert_eq!(granted(), [without.clone(), without]);
    w.host.says().locations.insert("org.view".into());
    assert_eq!(w.read("org.view", path).unwrap(), whole);
    assert_eq!(granted(), [whole.clone(), whole.clone()]);
    assert!(
        w.media
            .open_mode("org.view", "org.view", path, "rw")
            .is_ok()
    );
}
