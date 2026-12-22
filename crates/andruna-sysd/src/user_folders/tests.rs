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
        ("???", "org.a"),
    ] {
        assert_eq!(folder_name(label, "org.a"), name, "{label:?}");
    }
    assert_eq!(folder_name(&"x".repeat(200), "org.a").len(), MAX_NAME);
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
    assert_eq!(of("/sdcard/download"), Some(w.downloads("App")));
    assert_eq!(of("/storage/emulated/0/Download"), Some(w.downloads("App")));
    assert_eq!(
        of("/sdcard/DCIM"),
        Some(w.root.join("user/Pictures/Andruna/App - Camera"))
    );
    assert_eq!(of("/sdcard/Android"), None);
    assert_eq!(mounts.len(), MAPPED.len() * 4);
    // The usual name is the last one of each folder.
    let last = mounts.iter().rfind(|(_, h)| *h == w.downloads("App"));
    assert_eq!(last.unwrap().0, "/sdcard/Download");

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
    // Before its start has moved them, sysd finds them where they are.
    let p = w.folders.place(&a, "Download/a.txt").unwrap();
    assert_eq!(p.root, w.data("org.a").join("sdcard"));
    assert_eq!(p.open("r").unwrap().1, 5);
    drop(p);
    let (_, hold) = w.folders.prepare(&a);
    let new = w.downloads("App");
    for f in ["a.txt", "b.txt", "sub/c.txt"] {
        assert_eq!(fs::read_to_string(new.join(f)).unwrap(), f);
        assert!(granted(&new.join(f), &s), "{f}");
    }
    assert!(is_empty(&old));
    drop(hold);
    // Files of the same name: both stay, a directory's others move.
    fs::create_dir_all(old.join("sub")).unwrap();
    fs::write(old.join("a.txt"), "other").unwrap();
    fs::write(old.join("sub/d.txt"), "d").unwrap();
    let (_, _hold) = w.folders.prepare(&a);
    assert_eq!(fs::read_to_string(new.join("a.txt")).unwrap(), "a.txt");
    assert_eq!(fs::read_to_string(old.join("a.txt")).unwrap(), "other");
    assert_eq!(fs::read_to_string(new.join("sub/d.txt")).unwrap(), "d");
    assert!(!old.join("sub").exists());
}

#[test]
fn a_file_the_user_puts_there_is_the_apps_to_read() {
    let w = World::new("put");
    let s = sid(1);
    let a = app(&w, "org.a", "App", &s);
    write(&w.folders.place(&a, "Download/x").unwrap(), b"1");
    let own = w.root.join("own.txt");
    fs::write(&own, b"own").unwrap();
    let put = w.downloads("App").join("own.txt");
    // A move keeps the file's access.
    fs::rename(&own, &put).unwrap();
    assert!(!granted(&put, &s));
    let (_, _hold) = w.folders.prepare(&a);
    assert!(granted(&put, &s));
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
        .arg(w.downloads("App"))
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
    for text in [
        "{",
        r#"{"apps":{"org.a":{"name":"..","signers":["aa"]}}}"#,
        r#"{"apps":{"org.a":{"name":"a\\b","signers":["aa"]}}}"#,
    ] {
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
}
