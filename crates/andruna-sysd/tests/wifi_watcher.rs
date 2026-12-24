//! The process that puts the PC back on its own Wi-Fi network when sysd is
//! gone (`andruna-sysd --settle-wifi`, ADR 0267): it stays while sysd has
//! it, and ends when sysd does. The journals here name no adapter of a PC,
//! so no Wi-Fi connection is touched; what is put back and when is tested
//! in andruna-wifi on a synthetic radio.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use andruna_sysd::wifi_join::{journal, start_watcher};
use andruna_wifi::journal::Entry;

fn root(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn exe() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_andruna-sysd"))
}

/// A way back on an adapter that is not there.
fn unplugged(root: &Path) {
    let e = Entry {
        adapter: "{00000000-0000-0000-0000-00000000dead}".into(),
        back_to: Some("Home".into()),
        temporary: vec![],
    };
    journal(root).write(&e).unwrap();
}

#[test]
fn it_waits_for_sysd_and_then_settles() {
    let root = root("wifi-settle");
    unplugged(&root);
    let w = start_watcher(exe(), &root).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    assert!(journal(&root).exists(), "not while sysd runs");
    assert!(w.finish().unwrap().success());
    assert!(!journal(&root).exists());
}

#[test]
fn it_ends_without_a_journal() {
    let root = root("wifi-none");
    let w = start_watcher(exe(), &root).unwrap();
    let from = Instant::now();
    assert!(w.finish().unwrap().success());
    assert!(from.elapsed() < Duration::from_secs(20));
}

/// sysd has the journal in hand: the watcher does nothing beside it.
#[test]
fn it_leaves_a_journal_that_is_in_hand() {
    let root = root("wifi-hand");
    unplugged(&root);
    let j = journal(&root);
    let lock = j.lock().unwrap().unwrap();
    let w = start_watcher(exe(), &root).unwrap();
    let ends = std::thread::spawn(move || w.finish().unwrap());
    std::thread::sleep(Duration::from_millis(700));
    assert!(j.exists() && !ends.is_finished());
    drop(lock);
    assert!(ends.join().unwrap().success());
    assert!(!j.exists());
}

#[test]
fn a_program_that_is_not_there() {
    let root = root("wifi-gone");
    assert!(start_watcher(&root.join("nothing.exe"), &root).is_err());
}
