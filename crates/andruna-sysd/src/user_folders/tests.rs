use super::*;
use std::fs;
use std::io::Write as _;

struct World {
    root: PathBuf,
    folders: UserFolders,
}

impl World {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "andruna-user-folders-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let folders = Self::open(&root);
        Self { root, folders }
    }

    fn open(root: &Path) -> UserFolders {
        UserFolders::new(Base::Below(root.join("user")), &root.join("system"))
    }

    fn data(&self, package: &str) -> PathBuf {
        self.root.join("data").join(package)
    }

    fn downloads(&self, name: &str) -> PathBuf {
        self.root.join("user/Downloads/Andruna").join(name)
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// A container SID; any will do, the profile need not exist.
fn sid(n: u32) -> Sid {
    Sid::parse(&format!("S-1-15-2-1-2-3-4-5-6-{n}")).unwrap()
}

fn never(_: &[String]) -> bool {
    false
}

fn app<'a>(w: &World, package: &'a str, label: &'a str, sid: &'a Sid) -> App<'a> {
    App {
        package,
        label,
        sid,
        signers: vec!["aa".into()],
        rotated_from: &never,
        data: w.data(package),
    }
}

fn write(place: &Place, data: &[u8]) {
    place.open("w").unwrap().0.write_all(data).unwrap();
}

/// Whether the container `sid` has access to `path`.
fn granted(path: &Path, sid: &Sid) -> bool {
    appcontainer::entry_security(path)
        .unwrap()
        .unwrap()
        .allowed
        .iter()
        .any(|a| a.sid == *sid)
}

#[test]
fn names_are_made_safe() {
    for (label, name) in [
        ("Waze", "Waze"),
        ("a/b: c", "a b c"),
        ("..\\..\\x", "x"),
        (" Notes. ", "Notes"),
        ("בנק", "בנק"),
        ("x\u{202e}gpj", "x gpj"),
        ("", "org.a"),
        ("CON", "org.a"),
        ("WHATSA~1", "WHATSA 1"),
        ("???", "org.a"),
    ] {
        assert_eq!(folder_name(label, "org.a"), name, "{label:?}");
    }
    assert_eq!(folder_name(&"x".repeat(200), "org.a").len(), MAX_NAME);
    for package in [
        "con.example.app",
        "nul.x",
        &format!("a.{}", "b".repeat(250)),
    ] {
        let name = folder_name("???", package);
        assert!(kept_name_ok(&name), "{package}: {name}");
        assert!(kept_name_ok(&format!("{name} (999)")), "{package}: {name}");
    }
}

#[test]
fn files_are_in_the_users_folders_and_empty_folders_go() {
    let w = World::new("files");
    let s = sid(1);
    let a = app(&w, "org.a", "App", &s);
    let (mounts, hold) = w.folders.prepare(&a);
    let of = |guest: &str| {
        mounts
            .iter()
            .find(|(g, _)| g == guest)
            .map(|(_, h)| h.clone())
    };
    assert_eq!(of("/sdcard/Download"), Some(w.downloads("App")));
    assert_eq!(of("/storage/emulated/0/Download"), Some(w.downloads("App")));
    assert_eq!(
        of("/sdcard/DCIM"),
        Some(w.root.join("user/Pictures/Andruna/App - Camera"))
    );
    assert_eq!(of("/sdcard/Android"), None);
    assert_eq!(mounts.len(), MAPPED.len() * 2);
    let p = w.folders.place(&a, "Download/sub/x.txt").unwrap();
    write(&p, b"1");
    assert_eq!(format!("{}{}", p.prefix, p.path), "Download/sub/x.txt");
    drop(p);
    let file = w.downloads("App").join("sub/x.txt");
    assert_eq!(fs::read(&file).unwrap(), b"1");
    assert!(granted(&w.downloads("App"), &s));
    assert!(granted(&file, &s));
    // Neither the user's folder nor the one of all apps is opened to it.
    assert!(!granted(&w.root.join("user/Downloads/Andruna"), &s));
    assert!(!granted(&w.root.join("user/Downloads"), &s));
    // What is not in a user folder is in the app's data.
    for path in ["Android/data/org.a/x", "x.txt", "Podcasts/x.mp3"] {
        let p = w.folders.place(&a, path).unwrap();
        assert_eq!(p.root, w.data("org.a").join("sdcard"), "{path}");
        assert_eq!(p.path, path);
    }
    assert!(w.root.join("user/Music/Andruna/App").is_dir());
    drop(hold);
    assert!(file.is_file());
    assert!(!w.root.join("user/Music/Andruna").exists());
    assert!(w.root.join("user/Music").exists());
}

#[test]
fn a_download_after_the_app_ended_has_its_folder() {
    let w = World::new("ended");
    let s = sid(1);
    let a = app(&w, "org.a", "App", &s);
    let (_, hold) = w.folders.prepare(&a);
    let p = w.folders.place(&a, "Download/x").unwrap();
    drop(hold);
    assert!(p.root.is_dir(), "kept while it is used");
    write(&p, b"1");
    drop(p);
    let p = w.folders.place(&a, "Download/y").unwrap();
    write(&p, b"2");
    drop(p);
    assert_eq!(fs::read_dir(w.downloads("App")).unwrap().count(), 2);
    assert!(granted(&w.downloads("App").join("y"), &s));
}

#[test]
fn apps_do_not_get_each_others_folders() {
    let w = World::new("others");
    let (s1, s2, s3) = (sid(1), sid(2), sid(3));
    // The user's own folder of that name.
    fs::create_dir_all(w.downloads("App")).unwrap();
    fs::write(w.downloads("App").join("own.txt"), b"own").unwrap();
    let a = app(&w, "org.a", "App", &s1);
    let b = app(&w, "org.b", "APP", &s2);
    // Its folder would be the camera folder of the first one.
    let c = app(&w, "org.c", "App (2) - Camera", &s3);
    let pa = w.folders.place(&a, "Download/x").unwrap();
    let pb = w.folders.place(&b, "Download/x").unwrap();
    let pc = w.folders.place(&c, "Pictures/x").unwrap();
    assert_eq!(pa.root, w.downloads("App (2)"));
    assert_eq!(pb.root, w.downloads("APP (3)"));
    assert_eq!(
        pc.root,
        w.root.join("user/Pictures/Andruna/App (2) - Camera (2)")
    );
    assert!(!granted(&w.downloads("App"), &s1));
    assert!(!granted(&pa.root, &s2));
    assert!(!granted(&pb.root, &s1));
    // Kept for the next run of sysd.
    write(&pa, b"1");
    drop((pa, pb, pc));
    let again = World::open(&w.root);
    let pa = again.place(&a, "Download/x").unwrap();
    assert_eq!(pa.root, w.downloads("App (2)"));
}

#[test]
fn an_app_installed_again_has_its_files_and_another_developers_does_not() {
    let w = World::new("again");
    let (s1, s2, s3) = (sid(1), sid(2), sid(3));
    let mut a = app(&w, "org.a", "App", &s1);
    write(&w.folders.place(&a, "Download/x").unwrap(), b"1");
    // A new install has a new container, and maybe another name.
    a.sid = &s2;
    a.label = "App 2";
    let (_, hold) = w.folders.prepare(&a);
    let dir = w.downloads("App");
    for p in [dir.clone(), dir.join("x")] {
        assert!(granted(&p, &s2), "{}", p.display());
        assert!(!granted(&p, &s1), "{}", p.display());
    }
    drop(hold);
    // A rotated key is the same developer's.
    a.signers = vec!["bb".into()];
    let rotated = |s: &[String]| s == ["aa".to_string()];
    a.rotated_from = &rotated;
    assert_eq!(w.folders.place(&a, "Download/x").unwrap().root, dir);
    // Another developer's app of the same package name and label.
    a.signers = vec!["cc".into()];
    a.sid = &s3;
    a.label = "App";
    a.rotated_from = &never;
    assert_eq!(
        w.folders.place(&a, "Download/x").unwrap().root,
        w.downloads("App (2)")
    );
    assert!(!granted(&dir.join("x"), &s3));
}

#[test]
fn files_of_earlier_versions_move_once_and_none_is_lost() {
    let w = World::new("move");
    let s = sid(1);
    let a = app(&w, "org.a", "App", &s);
    let old = w.data("org.a").join("sdcard/Download");
    fs::create_dir_all(old.join("sub")).unwrap();
    for f in ["a.txt", "b.txt", "sub/c.txt"] {
        fs::write(old.join(f), f).unwrap();
    }
    let fixed = w.data("org.a").join("storage/emulated/0/Download");
    fs::create_dir_all(&fixed).unwrap();
    fs::write(fixed.join("e.txt"), "e.txt").unwrap();
    // sysd finds them also before the app's start.
    let p = w.folders.place(&a, "Download/a.txt").unwrap();
    assert_eq!(p.root, w.downloads("App"));
    assert_eq!(p.open("r").unwrap().1, 5);
    drop(p);
    let (_, hold) = w.folders.prepare(&a);
    let new = w.downloads("App");
    for f in ["a.txt", "b.txt", "sub/c.txt", "e.txt"] {
        assert_eq!(fs::read_to_string(new.join(f)).unwrap(), f);
        assert!(granted(&new.join(f), &s), "{f}");
    }
    assert!(is_empty(&old));
    drop(hold);
    // Files of the same name: both are there, one with a number.
    fs::create_dir_all(old.join("sub")).unwrap();
    fs::write(old.join("a.txt"), "other").unwrap();
    fs::write(old.join("sub/d.txt"), "d").unwrap();
    let (_, _hold) = w.folders.prepare(&a);
    assert_eq!(fs::read_to_string(new.join("a.txt")).unwrap(), "a.txt");
    assert_eq!(fs::read_to_string(new.join("a (1).txt")).unwrap(), "other");
    assert!(is_empty(&old));
    assert_eq!(fs::read_to_string(new.join("sub/d.txt")).unwrap(), "d");
    assert!(!old.join("sub").exists());
}

#[test]
fn a_file_the_user_puts_there_is_the_apps_to_read() {
    let w = World::new("put");
    let s = sid(1);
    let a = app(&w, "org.a", "App", &s);
    write(&w.folders.place(&a, "Download/x").unwrap(), b"1");
    // A move keeps the file's access, whether the file has it as its own or
    // as one inherited from the folder it came from.
    let from = w.root.join("from");
    fs::create_dir_all(from.join("dir")).unwrap();
    fs::write(from.join("dir/in.txt"), b"in").unwrap();
    fs::write(from.join("inherited.txt"), b"1").unwrap();
    let user = appcontainer::current_user_sid().unwrap();
    appcontainer::set_descriptor(&from, &appcontainer::user_folder_sddl(&user, &sid(9))).unwrap();
    fs::write(w.root.join("own.txt"), b"own").unwrap();
    let put = w.downloads("App");
    fs::rename(w.root.join("own.txt"), put.join("own.txt")).unwrap();
    fs::rename(from.join("inherited.txt"), put.join("inherited.txt")).unwrap();
    fs::rename(from.join("dir"), put.join("dir")).unwrap();
    let all = ["own.txt", "inherited.txt", "dir", "dir/in.txt"];
    assert!(all.iter().all(|f| !granted(&put.join(f), &s)));
    let (_, _hold) = w.folders.prepare(&a);
    for f in all {
        assert!(granted(&put.join(f), &s), "{f}");
        assert!(!granted(&put.join(f), &sid(9)), "{f}");
    }
}

#[test]
fn a_link_in_the_folders_place_is_not_used() {
    let w = World::new("link");
    let s = sid(1);
    let a = app(&w, "org.a", "App", &s);
    write(&w.folders.place(&a, "Pictures/x").unwrap(), b"1");
    let outside = w.root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::create_dir_all(w.root.join("user/Downloads/Andruna")).unwrap();
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        // A slash would begin an option.
        .arg(w.downloads("App").to_str().unwrap().replace('/', "\\"))
        .arg(&outside)
        .output()
        .is_ok_and(|o| o.status.success());
    if !made {
        eprintln!("skipped: no junction");
        return;
    }
    let (mounts, _hold) = w.folders.prepare(&a);
    assert!(mounts.iter().all(|(g, _)| !g.ends_with("/Download")));
    assert!(mounts.iter().any(|(g, _)| g == "/sdcard/Pictures"));
    assert!(!granted(&outside, &s));
    assert_eq!(
        w.folders.place(&a, "Download/x").unwrap().root,
        w.data("org.a").join("sdcard")
    );
    fs::remove_dir(w.downloads("App")).unwrap();
}

#[test]
fn damaged_names_give_no_folder() {
    let w = World::new("damaged");
    let s = sid(1);
    let a = app(&w, "org.a", "App", &s);
    fs::create_dir_all(w.root.join("system")).unwrap();
    for text in ["{", "{}", r#"{"apps":[]}"#] {
        fs::write(w.root.join("system/user-folders.json"), text).unwrap();
        let f = World::open(&w.root);
        let (mounts, _hold) = f.prepare(&a);
        assert!(mounts.is_empty(), "{text}");
        assert_eq!(
            f.place(&a, "Download/x").unwrap().root,
            w.data("org.a").join("sdcard")
        );
    }
    assert!(!w.root.join("user").exists());
    // A bad name is refused alone.
    for bad in ["..", r"a\\b", "CON", "WHATSA~1"] {
        let text = format!(
            r#"{{"apps":{{"org.a":{{"name":"{bad}","signers":["aa"]}},"org.b":{{"name":"Bee","signers":["aa"]}}}}}}"#
        );
        fs::write(w.root.join("system/user-folders.json"), text).unwrap();
        let f = World::open(&w.root);
        let b = app(&w, "org.b", "B", &s);
        assert_eq!(f.place(&b, "Download/x").unwrap().root, w.downloads("Bee"));
        let e = f.0.state.lock().unwrap().entries.clone().unwrap();
        assert!(!e.contains_key("org.a"), "{bad}");
    }
}

#[test]
fn a_short_name_does_not_open_another_apps_folder() {
    let w = World::new("short");
    let (s1, s2) = (sid(1), sid(2));
    let long = w.downloads("WhatsApp Messenger");
    appcontainer::secure_user_folder(&long, &s1).unwrap();
    let short = w.downloads("WHATSA~1");
    if !short.exists() {
        eprintln!("skipped: the volume has no short names");
        return;
    }
    assert!(appcontainer::secure_user_folder(&short, &s2).is_err());
    assert!(granted(&long, &s1));
    assert!(!granted(&long, &s2));
}

#[test]
fn a_folder_in_use_stays() {
    let w = World::new("stays");
    let s = sid(1);
    let a = app(&w, "org.a", "App", &s);
    let (_, hold) = w.folders.prepare(&a);
    let dir = w.downloads("App");
    assert!(fs::remove_dir(&dir).is_err());
    assert!(fs::rename(&dir, w.downloads("Other")).is_err());
    fs::write(dir.join("x"), b"1").unwrap();
    fs::remove_file(dir.join("x")).unwrap();
    drop(hold);
    assert!(!dir.exists());
}

#[test]
fn all_folders_say_whose_they_are() {
    let w = World::new("all");
    let none = w.folders.all().unwrap();
    assert!(none.folders.is_empty());
    let (s1, s2) = (sid(1), sid(2));
    let a = app(&w, "org.a", "App", &s1);
    write(&w.folders.place(&a, "Download/x").unwrap(), b"1");
    write(&w.folders.place(&a, "DCIM/Camera/y.jpg").unwrap(), b"1");
    // The same package of another developer has another folder.
    let mut b = app(&w, "org.a", "App", &s2);
    b.signers = vec!["bb".into()];
    write(&w.folders.place(&b, "Download/x").unwrap(), b"2");
    fs::create_dir_all(w.downloads("My own")).unwrap();
    fs::write(w.downloads("loose.txt"), b"x").unwrap();
    let outside = w.root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    let link = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(w.downloads("Link").to_str().unwrap().replace('/', "\\"))
        .arg(&outside)
        .output()
        .unwrap();
    assert!(link.status.success(), "{link:?}");

    let mut all: Vec<_> = w
        .folders
        .all()
        .unwrap()
        .folders
        .into_iter()
        .map(|f| {
            assert!(f.path.is_dir());
            let signer = f.made_for.map(|(p, s)| format!("{p} {}", s.join(",")));
            (f.name, f.dir, signer.unwrap_or_default())
        })
        .collect();
    all.sort();
    let of = |name: &str, dir, who: &str| (name.to_string(), dir, who.to_string());
    assert_eq!(all.len(), 4, "{all:?}");
    // The first folder is nobody's now, or still the first developer's:
    // never the second's.
    assert!(
        all.contains(&of("App (2)", "Download", "org.a bb")),
        "{all:?}"
    );
    assert!(all.contains(&of("My own", "Download", "")), "{all:?}");
    assert!(
        all.iter()
            .filter(|f| !f.0.starts_with("App (2)"))
            .all(|f| f.2 != "org.a bb"),
        "{all:?}"
    );
    let parents = w.folders.parents();
    assert_eq!(parents.len(), 5, "{parents:?}");
    assert!(parents.iter().all(|p| p.ends_with("Andruna")));

    // Names that cannot be read: whose they are is not guessed.
    fs::write(w.root.join("system/user-folders.json"), "{").unwrap();
    assert!(World::open(&w.root).all().is_err());
    fs::remove_dir(w.downloads("Link")).unwrap();
}

/// While the user's folder or its drive is away, nobody can say that a file
/// is gone: not to who asks for it, and not to who deletes it.
#[test]
fn a_file_of_a_drive_that_is_away_is_not_gone() {
    let w = World::new("place-away");
    let s = sid(1);
    let a = app(&w, "org.a", "App", &s);
    write(&w.folders.place(&a, "Download/x").unwrap(), b"1");
    let gone = |p: &Place| matches!(p.open("r"), Err(DocError::NotFound));
    // One that never was, with the folder there.
    let none = w.folders.place(&a, "Download/none").unwrap();
    assert!(gone(&none));
    none.delete().unwrap();
    drop(none);

    // The drive is away, and another run of sysd.
    let (user, away) = (w.root.join("user"), w.root.join("away"));
    fs::rename(&user, &away).unwrap();
    fs::write(&user, b"no folder can be made here").unwrap();
    let folders = World::open(&w.root);
    let x = folders.place(&a, "Download/x").unwrap();
    assert!(!gone(&x));
    assert!(matches!(x.delete(), Err(DocError::Io(_))));
    let to = folders.place(&a, "Download/y").unwrap();
    let moved = shared::rename_checked(&x, &to, &|_, _| Ok(()));
    assert!(matches!(moved, Err(DocError::Io(_))), "{moved:?}");
    drop((x, to));
    // Its owner is known also now.
    let l = folders.all().unwrap();
    assert!(l.folders.is_empty());
    assert_eq!(l.unseen.len(), MAPPED.len());
    assert_eq!(l.away.len(), MAPPED.len());
    assert!(
        l.away.iter().all(|f| f.name == "App"
            && f.made_for == Some(("org.a".to_string(), vec!["aa".to_string()])))
    );

    // Back: the file is there, and can be deleted; twice is no error.
    fs::remove_file(&user).unwrap();
    fs::rename(&away, &user).unwrap();
    let folders = World::open(&w.root);
    assert!(folders.all().unwrap().unseen.is_empty());
    let x = folders.place(&a, "Download/x").unwrap();
    assert!(!gone(&x) && x.open("r").is_ok());
    x.delete().unwrap();
    x.delete().unwrap();
    assert!(gone(&x));
    drop(x);

    // It goes while it is used.
    let lost = Place::mapped(
        w.downloads("No such folder"),
        "Download",
        "x",
        InUse {
            folders: folders.clone(),
            package: "none".into(),
        },
    );
    assert!(!gone(&lost));
    assert!(matches!(lost.delete(), Err(DocError::Io(_))));
}
