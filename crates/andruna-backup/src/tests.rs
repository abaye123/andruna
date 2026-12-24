//! Backups and restores on real files.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use andruna_pkg::backup_rules::Rules;

use crate::archive::{ArchiveReader, ArchiveWriter, Entry, Meta, Record, Root};
use crate::backup::{Request, Saved, Temporary, backup, is_file_path};
use crate::restore::{self, Restored};
use crate::stream::{CHUNK, HEADER, Kdf, OpenReader, SealWriter};
use crate::swap::{Settled, Step, is_unsettled, settle, settle_all};
use crate::walk::Choice;
use crate::{Error, NoObserver, Observer, Result, Stage, win};

const APP: &str = "com.example.app";
const OTHER: &str = "com.example.other";
const PASSWORD: &[u8] = b"correct horse battery";
const FAST: Kdf = Kdf {
    m_kib: 64,
    passes: 1,
    lanes: 1,
};

/// A directory of test apps' data, deleted at the end.
struct Pc(PathBuf);

impl Pc {
    fn new(name: &str) -> Self {
        let d = Path::new(env!("CARGO_MANIFEST_DIR"))
            .canonicalize()
            .unwrap()
            .join("../../target/tmp");
        let d = PathBuf::from(
            std::path::absolute(d)
                .unwrap()
                .to_str()
                .unwrap()
                .trim_start_matches(r"\\?\"),
        )
        .join(format!("backup-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("data")).unwrap();
        Self(d)
    }

    fn root(&self) -> PathBuf {
        self.0.join("data")
    }

    fn app(&self, package: &str) -> PathBuf {
        self.root().join(package)
    }

    fn user(&self, package: &str) -> PathBuf {
        self.app(package)
            .join("data")
            .join("user")
            .join("0")
            .join(package)
    }

    fn put(&self, at: PathBuf, bytes: &[u8]) -> PathBuf {
        fs::create_dir_all(at.parent().unwrap()).unwrap();
        fs::write(&at, bytes).unwrap();
        at
    }

    fn file(&self) -> PathBuf {
        self.0.join("app.andbackup")
    }

    fn save_as(&self, package: &str, to: &Path, rules: &Rules) -> Result<Saved> {
        self.save_observed(package, to, rules, &NoObserver)
    }

    fn save_observed(
        &self,
        package: &str,
        to: &Path,
        rules: &Rules,
        observer: &dyn Observer,
    ) -> Result<Saved> {
        backup(
            Request {
                data: &self.app(package),
                choice: Choice { package, rules },
                meta: Meta {
                    package: package.into(),
                    version_code: 7,
                    version_name: "7.0".into(),
                    signers: vec!["ab".repeat(32)],
                    ..Meta::default()
                },
                target: to,
                password: PASSWORD,
                kdf: FAST,
            },
            observer,
        )
    }

    fn save(&self) -> Saved {
        self.save_as(APP, &self.file(), &Rules::default()).unwrap()
    }

    fn restore_with(
        &self,
        file: &Path,
        password: &[u8],
        rules: &Rules,
        observer: &dyn Observer,
        step: &dyn Fn(Step) -> Result<()>,
    ) -> Result<Restored> {
        let opened = restore::open(file, password)?;
        let package = opened.meta().package.clone();
        opened.restore_with(
            &restore::Request {
                data_root: &self.root(),
                choice: Choice {
                    package: &package,
                    rules,
                },
                make_dir: &|p| fs::create_dir(p),
            },
            observer,
            step,
        )
    }

    fn restore(&self, file: &Path, password: &[u8]) -> Result<Restored> {
        self.restore_with(file, password, &Rules::default(), &NoObserver, &|_| Ok(()))
    }

    /// Everything below the data directories: contents, modes and times.
    fn look(&self) -> BTreeMap<String, String> {
        look(&self.root(), true)
    }
}

impl Drop for Pc {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn mode_of(p: &Path) -> Option<u32> {
    let f = fs::OpenOptions::new()
        .read(true)
        .custom_flags(0x0200_0000)
        .open(p)
        .unwrap();
    win::mode(&f).unwrap()
}

fn set_mode(p: &Path, mode: u32) {
    let f = fs::OpenOptions::new()
        .access_mode(0x4000_0000)
        .custom_flags(0x0200_0000)
        .open(p)
        .unwrap();
    win::set_mode(&f, mode).unwrap();
}

fn look(base: &Path, times: bool) -> BTreeMap<String, String> {
    fn go(base: &Path, d: &Path, times: bool, out: &mut BTreeMap<String, String>) {
        for e in fs::read_dir(d).unwrap().flatten() {
            let p = e.path();
            let name = p.strip_prefix(base).unwrap().to_str().unwrap().to_string();
            let m = fs::symlink_metadata(&p).unwrap();
            if m.is_symlink() {
                out.insert(name, "link".into());
                continue;
            }
            let mode = mode_of(&p);
            if m.is_dir() {
                out.insert(name, format!("dir {mode:?}"));
                go(base, &p, times, out);
            } else {
                let mut h = 0xcbf2_9ce4_8422_2325u64;
                let b = fs::read(&p).unwrap();
                for x in &b {
                    h = (h ^ u64::from(*x)).wrapping_mul(0x100_0000_01b3);
                }
                let t = if times { m.last_write_time() } else { 0 };
                out.insert(name, format!("file {mode:?} {} {h:x} {t}", b.len()));
            }
        }
    }
    let mut out = BTreeMap::new();
    go(base, base, times, &mut out);
    out
}

/// A junction needs no privilege, so an app could make one.
fn junction(at: &Path, to: &Path) {
    let o = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(at.to_str().unwrap().replace('/', "\\"))
        .arg(to)
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
}

/// An app with files in every place.
fn fill(pc: &Pc, package: &str) {
    let app = pc.app(package);
    let user = pc.user(package);
    pc.put(user.join("files/token"), b"secret of the user");
    pc.put(user.join("files/empty"), b"");
    pc.put(user.join("databases/main.db"), &vec![7u8; CHUNK * 2 + 5]);
    pc.put(user.join("shared_prefs/prefs.xml"), b"<map/>");
    pc.put(user.join("app_x/a\u{f03a}b"), b"escaped name");
    fs::create_dir_all(user.join("files/empty dir")).unwrap();
    pc.put(
        app.join("data/user_de/0").join(package).join("files/d"),
        b"de",
    );
    pc.put(app.join("sdcard/Notes/n.txt"), b"shared");
    pc.put(
        app.join("sdcard/Android/data")
            .join(package)
            .join("files/e"),
        b"external",
    );
    pc.put(app.join("storage/emulated/0/f"), b"fixed");
    pc.put(
        app.join("webview2/EBWebView/Default/Local Storage/x"),
        b"site data",
    );
    set_mode(&user, 0o040_700);
    set_mode(&user.join("files/token"), 0o100_600);
    set_mode(&user.join("files"), 0o040_771);
}

/// What an app has that no backup holds.
fn fill_caches(pc: &Pc, package: &str) {
    let app = pc.app(package);
    let user = pc.user(package);
    for p in [
        user.join("cache/c"),
        user.join("code_cache/c"),
        user.join("no_backup/c"),
        app.join("sdcard/Android/data")
            .join(package)
            .join("cache/c"),
        app.join("webview2/EBWebView/Default/Cache/c"),
        app.join("webview2/EBWebView/GPUCache/c"),
        app.join("tmp/c"),
        app.join("data/system/c"),
    ] {
        pc.put(p, b"cache");
    }
}

#[test]
fn a_restore_brings_back_what_was_saved_here_and_on_another_pc() {
    let pc = Pc::new("round");
    fill(&pc, APP);
    let saved = pc.look();
    fill_caches(&pc, APP);
    let before = pc.look();
    let s = pc.save();
    assert_eq!(pc.look(), before, "a backup changes nothing");
    assert_eq!((s.totals.files, s.skipped), (10, 0));
    assert_eq!(s.length, fs::metadata(pc.file()).unwrap().len());
    // No name and no content is readable in the file.
    let raw = fs::read(pc.file()).unwrap();
    for clear in [&b"secret of the user"[..], b"files", APP.as_bytes()] {
        assert!(!raw.windows(clear.len()).any(|w| w == clear));
    }

    // The app went on.
    fs::write(pc.user(APP).join("files/token"), b"later").unwrap();
    pc.put(pc.user(APP).join("files/new"), b"new");
    // The same backup twice.
    for _ in 0..2 {
        let r = pc.restore(&pc.file(), PASSWORD).unwrap();
        assert_eq!(r.totals, s.totals);
        assert_eq!(pc.look(), saved);
    }
    assert_eq!(mode_of(&pc.user(APP).join("files/token")), Some(0o100_600));

    let other = Pc::new("round-other");
    other.restore(&pc.file(), PASSWORD).unwrap();
    assert_eq!(other.look(), saved);
    // Only the app is there, nothing of the work.
    assert_eq!(fs::read_dir(other.root()).unwrap().count(), 1);
}

#[test]
fn no_file_and_one_file() {
    let pc = Pc::new("few");
    // Not even a data directory: installed, never started.
    let s = pc.save();
    assert_eq!((s.totals.files, s.totals.dirs), (0, 0));
    pc.put(pc.user(APP).join("files/a"), b"x");
    let one = pc.0.join("one");
    let s = pc.save_as(APP, &one, &Rules::default()).unwrap();
    assert_eq!((s.totals.files, s.totals.bytes), (1, 1));
    pc.restore(&pc.file(), PASSWORD).unwrap();
    assert_eq!(fs::read_dir(pc.app(APP)).unwrap().count(), 0);
    pc.restore(&one, PASSWORD).unwrap();
    assert_eq!(fs::read(pc.user(APP).join("files/a")).unwrap(), b"x");
}

#[test]
fn many_files_and_a_large_one() {
    let pc = Pc::new("many");
    for i in 0..1500 {
        pc.put(
            pc.user(APP).join(format!("files/{}/{i}", i % 37)),
            format!("{i}").repeat(i % 50).as_bytes(),
        );
    }
    let large = pc.put(pc.user(APP).join("databases/large"), b"start");
    let mut f = fs::OpenOptions::new().write(true).open(&large).unwrap();
    f.set_len(80 << 20).unwrap();
    for at in [CHUNK as u64 - 1, 10 << 20, (80 << 20) - 3] {
        f.seek(SeekFrom::Start(at)).unwrap();
        f.write_all(b"abc").unwrap();
    }
    drop(f);
    let saved = pc.look();
    let s = pc.save();
    assert_eq!(s.totals.files, 1501);
    fs::remove_dir_all(pc.app(APP)).unwrap();
    pc.restore(&pc.file(), PASSWORD).unwrap();
    assert_eq!(pc.look(), saved);
}

#[test]
fn a_file_as_long_as_a_chunk_ends_well() {
    // Lengths around the chunk's, so that the last chunk is full or empty.
    for add in 0..3 {
        let mut out = Vec::new();
        let mut w = SealWriter::new(&mut out, PASSWORD, FAST).unwrap();
        let data = vec![5u8; CHUNK - 1 + add];
        w.write(&data).unwrap();
        let (_, n) = w.finish().unwrap();
        assert_eq!(n as usize, out.len());
        let mut r = OpenReader::new(&out[..], PASSWORD).unwrap();
        let mut back = vec![0; data.len()];
        r.read_exact(&mut back).unwrap();
        assert_eq!(back, data);
        assert_eq!(r.read(&mut [0; 9]).unwrap(), 0);
    }
}

#[test]
fn two_backups_of_the_same_data_have_nothing_in_common() {
    let seal = || {
        let mut out = Vec::new();
        let mut w = SealWriter::new(&mut out, PASSWORD, FAST).unwrap();
        w.write(&[0; 1000]).unwrap();
        w.finish().unwrap();
        out
    };
    let (a, b) = (seal(), seal());
    assert_eq!(a[..24], b[..24]);
    for part in [24..56, 56..63, 68..100, HEADER..HEADER + 16] {
        assert_ne!(a[part.clone()], b[part]);
    }
}

#[test]
fn the_other_app_keeps_its_data() {
    let pc = Pc::new("two");
    fill(&pc, APP);
    fill(&pc, OTHER);
    pc.put(pc.user(OTHER).join("files/own"), b"other's");
    let before = pc.look();
    pc.save();
    let theirs = pc.0.join("theirs");
    pc.save_as(OTHER, &theirs, &Rules::default()).unwrap();
    fs::remove_dir_all(pc.app(APP)).unwrap();
    pc.restore(&pc.file(), PASSWORD).unwrap();
    assert_eq!(pc.look(), before);
    // A backup goes only to the app it is of.
    let opened = restore::open(&theirs, PASSWORD).unwrap();
    assert_eq!(opened.meta().package, OTHER);
    let e = opened
        .restore(
            &restore::Request {
                data_root: &pc.root(),
                choice: Choice {
                    package: APP,
                    rules: &Rules::default(),
                },
                make_dir: &|p| fs::create_dir(p),
            },
            &NoObserver,
        )
        .unwrap_err();
    assert!(matches!(e, Error::Data(_)), "{e}");
    assert_eq!(pc.look(), before);
}

#[test]
fn a_wrong_password_and_every_changed_file_change_nothing() {
    let pc = Pc::new("altered");
    pc.put(pc.user(APP).join("files/a"), &vec![1; CHUNK]);
    pc.put(pc.user(APP).join("files/b"), &vec![2; CHUNK]);
    pc.save();
    let good = fs::read(pc.file()).unwrap();
    fs::write(pc.user(APP).join("files/a"), b"present").unwrap();
    let before = pc.look();
    let bad = pc.0.join("bad");
    let fails = |bytes: &[u8], what: &str| {
        fs::write(&bad, bytes).unwrap();
        let e = pc.restore(&bad, PASSWORD).expect_err(what);
        assert_eq!(pc.look(), before, "{what}");
        e
    };
    for wrong in [&b""[..], b"correct horse batterz", b"Correct horse battery"] {
        let e = pc.restore(&pc.file(), wrong).unwrap_err();
        assert!(matches!(e, Error::WrongPassword), "{e}");
        assert_eq!(pc.look(), before);
    }
    // Cut off anywhere: in the header, between chunks and in one.
    let chunk = CHUNK + 16;
    for n in [
        0,
        7,
        8,
        50,
        HEADER,
        HEADER + 1,
        HEADER + 16,
        HEADER + chunk,
        HEADER + chunk + 16,
        HEADER + 2 * chunk,
        good.len() - 17,
        good.len() - 1,
    ] {
        let e = fails(&good[..n], &format!("cut at {n}"));
        assert!(
            matches!(e, Error::Damaged(_)) || (n < 8 && matches!(e, Error::NotABackup)),
            "{n}: {e}"
        );
    }
    // One bit anywhere.
    let step = good.len() / 60;
    for at in (0..HEADER).chain((HEADER..good.len()).step_by(step)) {
        let mut b = good.clone();
        b[at] ^= 1;
        let e = fails(&b, &format!("bit at {at}"));
        assert!(
            matches!(
                e,
                Error::NotABackup | Error::NewerFormat | Error::Damaged(_) | Error::WrongPassword
            ),
            "{at}: {e}"
        );
    }
    // Chunks in another order, twice, left out; something after the end.
    let (head, body) = good.split_at(HEADER);
    let parts: Vec<&[u8]> = body.chunks(chunk).collect();
    assert_eq!(parts.len(), 3);
    for order in [
        &[1, 0, 2][..],
        &[0, 0, 1, 2],
        &[0, 2],
        &[0, 1, 2, 2],
        &[0, 1],
        &[2],
    ] {
        let mut b = head.to_vec();
        order.iter().for_each(|i| b.extend(parts[*i]));
        let e = fails(&b, &format!("{order:?}"));
        assert!(matches!(e, Error::Damaged(_)), "{order:?}: {e}");
    }
    let mut b = good.clone();
    b.push(0);
    fails(&b, "a byte more");
    // The part of another backup of the same password.
    pc.save_as(APP, &pc.0.join("second"), &Rules::default())
        .unwrap();
    let second = fs::read(pc.0.join("second")).unwrap();
    let mut b = good.clone();
    b[HEADER..HEADER + chunk].copy_from_slice(&second[HEADER..HEADER + chunk]);
    fails(&b, "a chunk of another file");
    pc.restore(&pc.file(), PASSWORD).unwrap();
}

#[test]
fn a_header_cannot_ask_for_more_than_the_bounds() {
    let mut out = Vec::new();
    SealWriter::new(&mut out, PASSWORD, FAST)
        .unwrap()
        .finish()
        .unwrap();
    for (at, value) in [
        (12, 512 * 1024 + 1),
        (12, u32::MAX),
        (12, 0),
        (16, 11),
        (16, 0),
        (20, 17),
        (20, 0),
        (64, 0),
        (64, CHUNK as u32 * 2),
    ] {
        let mut b = out.clone();
        b[at..at + 4].copy_from_slice(&u32::to_le_bytes(value));
        let e = OpenReader::new(&b[..], PASSWORD).err().unwrap();
        assert!(matches!(e, Error::Damaged(_)), "{at} {value}: {e}");
    }
    let mut b = out.clone();
    b[8] = 2;
    let e = OpenReader::new(&b[..], PASSWORD).err().unwrap();
    assert!(matches!(e, Error::NewerFormat), "{e}");
}

/// What a test does at a step of the swap.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Ends {
    /// Something fails.
    Fails,
    /// The process dies: nothing after it runs.
    Dies,
}

#[test]
fn a_restore_that_ends_at_any_step_is_all_or_nothing() {
    for had_data in [true, false] {
        for ends in [Ends::Fails, Ends::Dies] {
            for at in [
                Step::Staged,
                Step::Journaled,
                Step::Aside,
                Step::InPlace,
                Step::Done,
            ] {
                let case = format!("{at:?} {ends:?} {had_data}");
                let pc = Pc::new(&format!("step-{at:?}-{ends:?}-{had_data}"));
                fill(&pc, OTHER);
                fill(&pc, APP);
                pc.save();
                let restored = pc.look();
                if had_data {
                    fs::write(pc.user(APP).join("files/token"), b"present").unwrap();
                    fill_caches(&pc, APP);
                } else {
                    fs::remove_dir_all(pc.app(APP)).unwrap();
                }
                let before = pc.look();
                let r = catch_unwind(AssertUnwindSafe(|| {
                    pc.restore_with(&pc.file(), PASSWORD, &Rules::default(), &NoObserver, &|s| {
                        match ends {
                            _ if s != at => Ok(()),
                            Ends::Fails => Err(Error::NoSpace),
                            Ends::Dies => std::panic::resume_unwind(Box::new(())),
                        }
                    })
                }));
                let counts = at == Step::Done;
                match (ends, r) {
                    (Ends::Fails, Ok(r)) => assert_eq!(r.is_ok(), counts, "{case}"),
                    (Ends::Dies, Err(_)) => {
                        assert!(is_unsettled(&pc.root(), APP), "{case}");
                        let found = settle_all(&pc.root());
                        assert_eq!(found.len(), 1, "{case}");
                        assert_eq!(found[0].0, APP);
                        let want = if counts {
                            Settled::Finished
                        } else {
                            Settled::Undone
                        };
                        assert_eq!(*found[0].1.as_ref().unwrap(), want, "{case}");
                    }
                    _ => panic!("{case}"),
                }
                let want = if counts { &restored } else { &before };
                assert_eq!(&pc.look(), want, "{case}");
                assert!(!is_unsettled(&pc.root(), APP), "{case}");
                assert_eq!(settle(&pc.root(), APP).unwrap(), Settled::Nothing);
                // And it can be done again.
                pc.restore(&pc.file(), PASSWORD).unwrap();
                assert_eq!(pc.look(), restored, "{case}");
            }
        }
    }
}

/// Every state the disk can be in when a restore, or the settling of one,
/// was cut off, made by hand; settling cut off after each of its renames.
#[test]
fn settling_can_be_cut_off_too() {
    // What is there: data (old, new or none), old, new; the journal.
    for (data, old, new, journal, want) in [
        (Some("old"), false, true, "swap 1\n", Some("old")),
        (None, true, true, "swap 1\n", Some("old")),
        (Some("new"), true, false, "swap 1\n", Some("old")),
        // The journal went first, the rest did not.
        (Some("old"), false, true, "", Some("old")),
        (Some("old"), false, false, "", Some("old")),
        (Some("old"), false, false, "swap 1\n", Some("old")),
        // Something wrote for the app between the two renames.
        (Some("stray"), true, true, "swap 1\n", Some("old")),
        // The app had no data.
        (None, false, true, "swap 0\n", None),
        (Some("new"), false, false, "swap 0\n", None),
        (Some("new"), true, false, "done\n", Some("new")),
        (Some("new"), false, false, "done\n", Some("new")),
    ] {
        let case = format!("{data:?} {old} {new} {journal:?}");
        let pc = Pc::new("settle");
        let dir = pc.root().join(format!(".restore-{APP}"));
        fs::create_dir_all(&dir).unwrap();
        if let Some(d) = data {
            pc.put(pc.app(APP).join("is"), d.as_bytes());
        }
        if old {
            pc.put(dir.join("old/is"), b"old");
        }
        if new {
            pc.put(dir.join("new/is"), b"new");
        }
        if !journal.is_empty() {
            fs::write(dir.join("journal"), journal).unwrap();
        }
        settle(&pc.root(), APP).unwrap();
        let is = fs::read_to_string(pc.app(APP).join("is")).ok();
        assert_eq!(is.as_deref(), want, "{case}");
        assert!(!is_unsettled(&pc.root(), APP), "{case}");
        assert_eq!(settle(&pc.root(), APP).unwrap(), Settled::Nothing);
    }
    // A journal that says nothing blocks, and deletes nothing.
    let pc = Pc::new("settle-bad");
    let dir = pc.root().join(format!(".restore-{APP}"));
    pc.put(dir.join("old/is"), b"old");
    fs::write(dir.join("journal"), "?").unwrap();
    assert!(settle(&pc.root(), APP).is_err());
    assert!(is_unsettled(&pc.root(), APP));
    assert!(dir.join("old/is").exists());
}

#[test]
fn data_that_is_in_use_stays() {
    let pc = Pc::new("in-use");
    fill(&pc, APP);
    pc.save();
    let before = pc.look();
    // Read by another program, which does not let it be moved.
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(pc.user(APP).join("files/token"))
        .unwrap();
    let e = pc.restore(&pc.file(), PASSWORD).unwrap_err();
    assert!(matches!(e, Error::InUse(_)), "{e}");
    drop(held);
    assert_eq!(pc.look(), before);

    // Written by another program: what is read would not be one state.
    let old = fs::read(pc.file()).unwrap();
    let held = fs::OpenOptions::new()
        .write(true)
        .open(pc.user(APP).join("files/token"))
        .unwrap();
    let e = pc.save_as(APP, &pc.file(), &Rules::default()).unwrap_err();
    assert!(matches!(e, Error::InUse(_)), "{e}");
    drop(held);
    assert_eq!(fs::read(pc.file()).unwrap(), old);
    assert_eq!(fs::read_dir(&pc.0).unwrap().count(), 2);
}

/// Cancels at the `n`th question.
struct CancelAt(Cell<u32>);

impl Observer for CancelAt {
    fn progress(&self, _: Stage, _: u64, _: u64) {}
    fn cancelled(&self) -> bool {
        self.0.set(self.0.get().saturating_sub(1));
        self.0.get() == 0
    }
}

#[test]
fn a_cancel_at_any_point_leaves_everything_as_it_was() {
    let pc = Pc::new("cancel");
    fill(&pc, APP);
    pc.save();
    let old = fs::read(pc.file()).unwrap();
    let before = pc.look();
    let (mut backups, mut restores) = (0, 0);
    for n in 1..200 {
        let o = CancelAt(Cell::new(n));
        match pc.save_observed(APP, &pc.file(), &Rules::default(), &o) {
            Err(Error::Cancelled) => backups += 1,
            r => {
                r.unwrap();
                break;
            }
        }
        assert_eq!(fs::read(pc.file()).unwrap(), old, "{n}");
        assert_eq!(fs::read_dir(&pc.0).unwrap().count(), 2, "{n}");
    }
    for n in 1..200 {
        let o = CancelAt(Cell::new(n));
        match pc.restore_with(&pc.file(), PASSWORD, &Rules::default(), &o, &|_| Ok(())) {
            Err(Error::Cancelled) => restores += 1,
            r => {
                r.unwrap();
                break;
            }
        }
        assert_eq!(pc.look(), before, "{n}");
    }
    assert!(backups > 20 && restores > 10, "{backups} {restores}");
}

/// While a program that holds the target is waited for, the complete file is
/// still one that goes with the process: nothing else can open it.
#[test]
fn a_backup_that_waits_for_its_target_is_still_deleted_with_the_process() {
    let pc = Pc::new("waits");
    let target = pc.put(pc.0.join("target"), b"earlier");
    let lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&target)
        .unwrap();
    let temporary = Temporary::create(&target).unwrap();
    let path = fs::read_dir(&pc.0)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|e| e == "tmp"))
        .unwrap();
    let to = target.clone();
    let commit = std::thread::spawn(move || temporary.commit(&to));
    // Windows refuses to open a file that is to be deleted as "denied", and
    // one that is only open here as "shared".
    let (mut deleted, mut kept) = (0, 0);
    while !commit.is_finished() {
        match fs::File::open(&path).map_err(|e| e.raw_os_error()) {
            Err(Some(5)) => deleted += 1,
            Err(Some(2)) => {}
            _ => kept += 1,
        }
    }
    assert!(matches!(commit.join().unwrap(), Err(Error::ChosenFile(_))));
    // Kept for the renames alone.
    assert!(deleted > 100 && kept * 5 < deleted, "{deleted} {kept}");
    assert!(!path.exists());
    assert_eq!(fs::read(&target).unwrap(), b"earlier");
    // Once it is free the file takes its place.
    let temporary = Temporary::create(&target).unwrap();
    let to = target.clone();
    let commit = std::thread::spawn(move || temporary.commit(&to));
    std::thread::sleep(std::time::Duration::from_millis(60));
    drop(lock);
    commit.join().unwrap().unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"");
    assert_eq!(fs::read_dir(&pc.0).unwrap().count(), 2);
}

/// A file system that refuses to rename an open file, whatever it calls that:
/// the file gets there by its name.
#[test]
fn a_backup_goes_where_no_open_file_can_be_renamed() {
    let pc = Pc::new("no-open-rename");
    for code in [5, 50, 87] {
        let target = pc.put(pc.0.join("target"), b"earlier");
        let refuse = |_: &fs::File, _: &Path| Err(std::io::Error::from_raw_os_error(code));
        let temporary = Temporary::create(&target).unwrap();
        temporary.commit_by(&target, &refuse).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"", "{code}");
        assert_eq!(fs::read_dir(&pc.0).unwrap().count(), 2, "{code}");
    }
}

/// The swap fails and cannot be undone at once: the error is not one that
/// leaves the present data in its place, and the data comes back later.
#[test]
fn a_restore_that_cannot_be_undone_says_so() {
    let pc = Pc::new("not-settled");
    fill(&pc, APP);
    pc.save();
    fs::write(pc.user(APP).join("files/token"), b"present").unwrap();
    let before = pc.look();
    let journal = pc.root().join(format!(".restore-{APP}")).join("journal");
    let fail = |s| {
        if s != Step::Aside {
            return Ok(());
        }
        fs::write(&journal, "?").unwrap();
        Err(Error::NoSpace)
    };
    let r = pc.restore_with(&pc.file(), PASSWORD, &Rules::default(), &NoObserver, &fail);
    assert!(matches!(r, Err(Error::NotSettled(_))), "{:?}", r.err());
    // Nor does another restore touch it.
    let r = pc.restore(&pc.file(), PASSWORD);
    assert!(matches!(r, Err(Error::NotSettled(_))), "{:?}", r.err());
    fs::write(&journal, "swap 1\n").unwrap();
    assert_eq!(settle(&pc.root(), APP).unwrap(), Settled::Undone);
    assert_eq!(pc.look(), before);
}

#[test]
fn a_failed_backup_leaves_no_file() {
    let pc = Pc::new("failed");
    fill(&pc, APP);
    // The target cannot be replaced: a directory, and a read-only file.
    let dir = pc.0.join("dir");
    fs::create_dir(&dir).unwrap();
    assert!(pc.save_as(APP, &dir, &Rules::default()).is_err());
    let held = pc.put(pc.0.join("held"), b"mine");
    let lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&held)
        .unwrap();
    assert!(matches!(
        pc.save_as(APP, &held, &Rules::default()),
        Err(Error::ChosenFile(_))
    ));
    drop(lock);
    assert_eq!(fs::read(&held).unwrap(), b"mine");
    let missing = pc.0.join("no such directory").join("x");
    assert!(pc.save_as(APP, &missing, &Rules::default()).is_err());
    let mut left: Vec<_> = fs::read_dir(&pc.0)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    left.sort();
    assert_eq!(left, ["data", "dir", "held"]);
    for bad in [
        "relative",
        r"\\.\PhysicalDrive0",
        r"C:x",
        r"C:\a:stream",
        r"C:\a\..\b",
        r"C:\",
        r"C:\a\con",
        r"\\?\GLOBALROOT\x",
        "",
    ] {
        assert!(!is_file_path(Path::new(bad)), "{bad}");
    }
    for good in [r"C:\a b\c.andbackup", r"\\server\share\x", r"\\?\C:\x"] {
        assert!(is_file_path(Path::new(good)), "{good}");
    }
}

#[test]
fn a_full_drive_has_its_own_error() {
    struct Full(usize);
    impl Write for Full {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            if self.0 < b.len() {
                return Err(std::io::Error::from_raw_os_error(112));
            }
            self.0 -= b.len();
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    assert!(matches!(
        SealWriter::new(Full(10), PASSWORD, FAST).err(),
        Some(Error::NoSpace)
    ));
    let mut w = SealWriter::new(Full(HEADER + 10), PASSWORD, FAST).unwrap();
    w.write(b"x").unwrap();
    assert!(matches!(w.finish().err(), Some(Error::NoSpace)));
}

#[test]
fn a_link_is_never_followed() {
    let pc = Pc::new("links");
    fill(&pc, APP);
    let saved = pc.look();
    let outside = pc.0.join("outside");
    pc.put(outside.join("theirs"), b"not the app's");
    junction(&pc.user(APP).join("files/link"), &outside);
    junction(&pc.app(APP).join("sdcard/link"), &outside);
    let s = pc.save();
    assert_eq!(s.skipped, 2);
    // The links go with the data they were in, not what they lead to.
    pc.restore(&pc.file(), PASSWORD).unwrap();
    assert_eq!(pc.look(), saved);
    assert_eq!(fs::read(outside.join("theirs")).unwrap(), b"not the app's");

    // A link in the place of a directory that is looked for.
    let elsewhere = pc.0.join("elsewhere");
    for at in [
        pc.app(APP).join("data"),
        pc.app(APP).join("sdcard"),
        pc.user(APP),
        pc.app(APP).join("storage/emulated"),
        pc.app(APP),
    ] {
        fs::rename(&at, &elsewhere).unwrap();
        junction(&at, &elsewhere);
        let e = pc
            .save_as(APP, &pc.0.join("bad"), &Rules::default())
            .expect_err(&at.display().to_string());
        assert!(matches!(e, Error::Data(_)), "{e}");
        assert!(!pc.0.join("bad").exists());
        fs::remove_dir(&at).unwrap();
        fs::rename(&elsewhere, &at).unwrap();
    }

    // The data directory itself is one: a restore ends that, and what it
    // led to stays.
    fs::rename(pc.app(APP), &elsewhere).unwrap();
    junction(&pc.app(APP), &elsewhere);
    let theirs = look(&elsewhere, true);
    let e = pc.restore(&pc.file(), PASSWORD).unwrap_err();
    assert!(matches!(e, Error::Data(_)), "{e}");
    assert_eq!(look(&elsewhere, true), theirs);
}

#[test]
fn expansion_files_stay_and_are_not_saved() {
    let pc = Pc::new("obb");
    fill(&pc, APP);
    let obb = pc
        .app(APP)
        .join("storage/emulated/0/Android/obb")
        .join(APP)
        .join("main.obb");
    pc.put(obb.clone(), b"expansion");
    let saved = pc.look();
    let s = pc.save();
    assert_eq!(s.totals.files, 10);
    pc.restore(&pc.file(), PASSWORD).unwrap();
    assert_eq!(pc.look(), saved);
    // A restore that is undone leaves them as well.
    let r = pc.restore_with(&pc.file(), PASSWORD, &Rules::default(), &NoObserver, &|s| {
        if s == Step::InPlace {
            Err(Error::NoSpace)
        } else {
            Ok(())
        }
    });
    assert!(matches!(r, Err(Error::NoSpace)));
    assert_eq!(pc.look(), saved);
}

/// A backup with the plaintext `body` after a description that says
/// `files`, `dirs` and `bytes`.
fn crafted(pc: &Pc, counts: (u64, u64, u64), body: &[u8]) -> PathBuf {
    let meta = Meta {
        package: APP.into(),
        files: counts.0,
        dirs: counts.1,
        bytes: counts.2,
        ..Meta::default()
    };
    crafted_raw(pc, &serde_json::to_vec(&meta).unwrap(), body)
}

fn crafted_raw(pc: &Pc, meta: &[u8], body: &[u8]) -> PathBuf {
    let p = pc.0.join("crafted");
    let mut w = SealWriter::new(fs::File::create(&p).unwrap(), PASSWORD, FAST).unwrap();
    w.write(&(meta.len() as u32).to_le_bytes()).unwrap();
    w.write(meta).unwrap();
    w.write(body).unwrap();
    w.finish().unwrap();
    p
}

fn entry(kind: u8, root: u8, path: &str, content: &[u8]) -> Vec<u8> {
    let mut b = vec![kind, root];
    b.extend((path.len() as u16).to_le_bytes());
    b.extend(path.as_bytes());
    b.extend(0o600u32.to_le_bytes());
    b.extend(0u64.to_le_bytes());
    if kind == 2 {
        b.extend((content.len() as u64).to_le_bytes());
        b.extend(content);
    }
    b
}

fn end(files: u64, dirs: u64, bytes: u64) -> Vec<u8> {
    let mut b = vec![0];
    for n in [files, dirs, bytes] {
        b.extend(n.to_le_bytes());
    }
    b
}

#[test]
fn a_backup_someone_wrote_by_hand_cannot_leave_the_data_directory() {
    let pc = Pc::new("crafted");
    fill(&pc, APP);
    let before = pc.look();
    let cat = |parts: &[Vec<u8>]| parts.concat();
    let root = || entry(1, 0, "", b"");
    // The form is right: this one is taken.
    let ok = crafted(
        &pc,
        (1, 1, 1),
        &cat(&[root(), entry(2, 0, "a", b"x"), end(1, 1, 1)]),
    );
    let there = Pc::new("crafted-ok");
    there.restore(&ok, PASSWORD).unwrap();
    assert_eq!(fs::read(there.user(APP).join("a")).unwrap(), b"x");

    let refused = |file: PathBuf, what: &str| {
        let e = pc.restore(&file, PASSWORD).expect_err(what);
        assert!(matches!(e, Error::Damaged(_)), "{what}: {e}");
        assert_eq!(pc.look(), before, "{what}");
        assert!(!is_unsettled(&pc.root(), APP), "{what}");
    };
    for name in [
        "..",
        "../x",
        "a/../../x",
        "/x",
        "x/",
        "a//b",
        "C:",
        "C:/x",
        "a\\b",
        "..\\x",
        "a:s",
        "nul",
        "a/con.txt",
        "a.",
        "a ",
        ".",
        "a\0",
    ] {
        for kind in [1, 2] {
            let (f, d) = if kind == 2 { (1, 1) } else { (0, 2) };
            refused(
                crafted(
                    &pc,
                    (f, d, 0),
                    &cat(&[root(), entry(kind, 0, name, b""), end(f, d, 0)]),
                ),
                name,
            );
        }
    }
    let deep = vec!["d"; 65].join("/");
    let long = "n".repeat(256);
    for name in [&deep, &long] {
        refused(
            crafted(
                &pc,
                (1, 1, 0),
                &cat(&[root(), entry(2, 0, name, b""), end(1, 1, 0)]),
            ),
            "too deep or too long",
        );
    }
    let two =
        |a: Vec<u8>, b: Vec<u8>, f, d| crafted(&pc, (f, d, 0), &cat(&[root(), a, b, end(f, d, 0)]));
    let (file, dir) = (|n| entry(2, 0, n, b""), |n| entry(1, 0, n, b""));
    refused(two(file("a"), file("a"), 2, 1), "one name twice");
    refused(two(file("a"), file("A"), 2, 1), "one name to Windows");
    refused(
        two(dir("\u{e9}"), dir("\u{c9}"), 0, 3),
        "one name to Windows",
    );
    refused(two(dir("a"), file("A"), 1, 2), "a file and a directory");
    refused(two(file("a"), file("a/b"), 2, 1), "a file in a file");
    refused(two(file("a"), file("d/b"), 2, 1), "a file in no directory");
    refused(two(root(), file("a"), 1, 2), "a root twice");
    refused(
        crafted(&pc, (1, 0, 0), &cat(&[file("a"), end(1, 0, 0)])),
        "no root",
    );
    refused(
        crafted(
            &pc,
            (1, 1, 0),
            &cat(&[root(), entry(2, 5, "a", b""), end(1, 1, 0)]),
        ),
        "root 5",
    );
    refused(
        crafted(
            &pc,
            (1, 1, 0),
            &cat(&[root(), entry(2, 0, "", b""), end(1, 1, 0)]),
        ),
        "a file as root",
    );
    refused(
        crafted(
            &pc,
            (1, 1, 0),
            &cat(&[root(), entry(3, 0, "a", b""), end(1, 1, 0)]),
        ),
        "kind 3",
    );

    // The counts.
    let one = |counts, e: Vec<u8>| crafted(&pc, counts, &cat(&[root(), entry(2, 0, "a", b"x"), e]));
    refused(one((1, 1, 1), end(1, 1, 2)), "bytes at the end");
    refused(one((2, 1, 1), end(1, 1, 1)), "a file less than said");
    refused(one((0, 1, 1), end(1, 1, 1)), "a file more than said");
    refused(one((1, 1, 0), end(1, 1, 1)), "more bytes than said");
    refused(one((1, 1, 1), vec![]), "no end");
    refused(
        one((1, 1, 1), cat(&[end(1, 1, 1), vec![0]])),
        "more after the end",
    );
    refused(
        one((1, 1, 1 << 40), end(1, 1, 1)),
        "more bytes than the file has",
    );
    refused(one((1 << 30, 1, 1), end(1, 1, 1)), "too many files");
    // A size that the file does not have.
    let mut huge = entry(2, 0, "a", b"");
    let n = huge.len();
    huge[n - 8..].copy_from_slice(&u64::MAX.to_le_bytes());
    refused(
        crafted(&pc, (1, 1, 1), &cat(&[root(), huge, end(1, 1, 1)])),
        "a huge size",
    );
    let mut mode = entry(2, 0, "a", b"");
    mode[5..9].copy_from_slice(&0o4777u32.to_le_bytes());
    refused(
        crafted(&pc, (1, 1, 0), &cat(&[root(), mode, end(1, 1, 0)])),
        "setuid",
    );
    for meta in [&b"{}"[..], b"", b"[]", br#"{"package":"a","unknown":1}"#] {
        refused(crafted_raw(&pc, meta, b""), "description");
    }
}

#[test]
fn what_the_app_leaves_out_is_neither_saved_nor_put_back() {
    use andruna_pkg::testkit::apk::{ApkSpec, BackupSpec};
    use andruna_pkg::testkit::axmlw::{XmlAttr, XmlElement};
    use andruna_pkg::testkit::sign::{KeyKind, SignConfig, TestKey};
    let pc = Pc::new("rules");
    let rule = |domain: &str, path: &str| {
        XmlElement::new("exclude")
            .attr(XmlAttr::plain_str("domain", domain))
            .attr(XmlAttr::plain_str("path", path))
    };
    let mut spec = ApkSpec::new(APP);
    spec.backup = BackupSpec {
        full_backup_rules: Some(
            XmlElement::new("full-backup-content")
                .child(rule("file", "token"))
                .child(rule("root", "app_webview"))
                .child(rule("external", "big")),
        ),
        ..Default::default()
    };
    let apk = pc.0.join("a.apk");
    let key = SignConfig::new(TestKey::generate(KeyKind::P256, "backup"));
    fs::write(&apk, spec.build(&key)).unwrap();
    let rules = andruna_pkg::backup_rules::of_apk(&apk).unwrap().rules;
    fill(&pc, APP);
    let external = pc
        .app(APP)
        .join("sdcard/Android/data")
        .join(APP)
        .join("files");
    pc.put(external.join("big/x"), b"x");
    pc.put(external.join("small"), b"x");
    let left_out = [
        pc.user(APP).join("files/token"),
        pc.app(APP).join("webview2"),
        external.join("big"),
    ];
    let all = pc.0.join("all");
    pc.save_as(APP, &all, &Rules::default()).unwrap();
    pc.save_as(APP, &pc.file(), &rules).unwrap();
    for (file, rules) in [(pc.file(), Rules::default()), (all, rules)] {
        pc.restore_with(&file, PASSWORD, &rules, &NoObserver, &|_| Ok(()))
            .unwrap();
        assert!(left_out.iter().all(|p| !p.exists()));
        assert!(external.join("small").exists());
        assert!(pc.user(APP).join("files/empty").exists());
    }
}

/// xorshift64, so that a failure can be run again.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

fn mutate(r: &mut Random, b: &mut Vec<u8>) {
    for _ in 0..=r.below(4) {
        if b.is_empty() {
            return;
        }
        let at = r.below(b.len());
        match r.below(6) {
            0 => b[at] ^= 1 << r.below(8),
            1 => b[at] = [0, 1, 2, 0x7f, 0xff, b'/', b'.', b':'][r.below(8)],
            2 => b.truncate(at),
            3 => {
                b.remove(at);
            }
            4 => {
                let n = r.below(9);
                b.splice(at..at, (0..n).map(|_| 0xff));
            }
            _ => {
                let end = (at + r.below(64)).min(b.len());
                let part = b[at..end].to_vec();
                let to = r.below(b.len());
                b.splice(to..to, part);
            }
        }
    }
}

/// Reads any bytes as a backup's contents to the first error: no panic, no
/// more bytes than there are, and only names that stay in their directory.
#[test]
fn fuzz_the_contents_of_a_backup() {
    let n: u64 = std::env::var("ANDRUNA_FUZZ_ITERATIONS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3000);
    let mut plain = Vec::new();
    {
        // The contents without the encryption around them.
        let mut sealed = Vec::new();
        let w = SealWriter::new(&mut sealed, PASSWORD, FAST).unwrap();
        let meta = Meta {
            package: APP.into(),
            signers: vec!["ab".repeat(32)],
            keys: Some(vec!["cd".repeat(32)]),
            files: 2,
            dirs: 2,
            bytes: 300,
            ..Meta::default()
        };
        let mut a = ArchiveWriter::new(w, &meta).unwrap();
        let e = |path: &[&str]| Entry {
            root: Root::Credential,
            path: path.iter().map(|s| s.to_string()).collect(),
            mode: Some(0o600),
            modified: 1,
        };
        a.dir(&e(&[])).unwrap();
        a.dir(&e(&["files"])).unwrap();
        for f in ["a", "b"] {
            a.file(
                &e(&["files", f]),
                150,
                &mut std::io::repeat(3).take(150),
                &mut |_| Ok(()),
            )
            .unwrap();
        }
        a.finish().unwrap();
        let mut r = OpenReader::new(&sealed[..], PASSWORD).unwrap();
        let mut b = [0; 512];
        loop {
            match r.read(&mut b).unwrap() {
                0 => break,
                n => plain.extend(&b[..n]),
            }
        }
    }
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    let mut taken = 0;
    for i in 0..n {
        let mut b = plain.clone();
        if i > 0 {
            mutate(&mut random, &mut b);
        }
        let mut sealed = Vec::new();
        let mut w = SealWriter::new(&mut sealed, PASSWORD, FAST).unwrap();
        w.write(&b).unwrap();
        w.finish().unwrap();
        let length = sealed.len() as u64;
        let input = OpenReader::new(&sealed[..], PASSWORD).unwrap();
        let Ok(mut a) = ArchiveReader::new(input, length) else {
            continue;
        };
        let (mut got, mut records) = (0u64, 0u64);
        let mut buf = [0; 97];
        loop {
            match a.record() {
                Ok(Record::End(t)) => {
                    assert_eq!(t.bytes, got);
                    taken += 1;
                    break;
                }
                Ok(Record::Dir(e) | Record::File(e, _)) => {
                    assert!(e.path.iter().all(|n| crate::names::is_safe(n)));
                    records += 1;
                    assert!(records <= length);
                }
                Err(_) => break,
            }
            while let Ok(n @ 1..) = a.content(&mut buf) {
                got += n as u64;
            }
            assert!(got <= length);
        }
    }
    assert!(taken > 0);
}

/// Reads any bytes as a backup file.
#[test]
fn fuzz_the_encrypted_stream() {
    let n: u64 = std::env::var("ANDRUNA_FUZZ_ITERATIONS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3000);
    let mut good = Vec::new();
    let mut w = SealWriter::new(&mut good, PASSWORD, FAST).unwrap();
    w.write(&[9; 500]).unwrap();
    w.finish().unwrap();
    let mut random = Random(0x2545_f491_4f6c_dd1d);
    for _ in 0..n {
        let mut b = good.clone();
        mutate(&mut random, &mut b);
        // Costs that are allowed but slow are not this test's matter.
        if b.len() >= 24 && (b[12..24] != good[12..24]) {
            b[12..24].copy_from_slice(&good[12..24]);
        }
        let same = b == good;
        let read = OpenReader::new(&b[..], PASSWORD).and_then(|mut r| {
            let mut out: Vec<u8> = Vec::new();
            let mut buf = [0; 100];
            loop {
                match r.read(&mut buf)? {
                    0 => return Ok(out),
                    n => out.extend(&buf[..n]),
                }
            }
        });
        match read {
            Ok(out) => assert!(same && out == [9; 500]),
            Err(_) => assert!(!same),
        }
    }
}

/// The file format does not change unnoticed: a file written once is read
/// by every later version.
#[test]
fn a_file_of_the_first_version_opens() {
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/v1.andbackup");
    if std::env::var_os("ANDRUNA_BLESS").is_some() {
        let pc = Pc::new("golden");
        fill(&pc, APP);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let out = pc.0.join("v1");
        pc.save_as(APP, &out, &Rules::default()).unwrap();
        fs::copy(&out, &file).unwrap();
    }
    let pc = Pc::new("golden-read");
    let like = Pc::new("golden-like");
    fill(&like, APP);
    // The path of the file in the repository can be any.
    let here = pc.0.join("v1");
    fs::copy(&file, &here).unwrap();
    pc.restore(&here, PASSWORD).unwrap();
    assert_eq!(look(&pc.root(), false), look(&like.root(), false));
}

#[test]
fn a_backup_that_is_not_finished_goes_with_its_process() {
    let pc = Pc::new("dies");
    let p = pc.0.join("t.tmp");
    let f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .access_mode(0x4000_0000 | 0x0001_0000)
        .share_mode(0)
        .open(&p)
        .unwrap();
    win::delete_on_close(&f, true).unwrap();
    (&f).write_all(b"part").unwrap();
    // As the process's end closes it.
    drop(f);
    assert!(!p.exists());
}
