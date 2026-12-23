//! The journal of an install: what makes the change of one package, or of
//! several together, all or nothing even when the process ends in the
//! middle.
//!
//! Before the first file of an installed package moves, the store writes
//! `app\.transaction.json`: which packages change, the files each has and
//! gets, and where the previous ones go. The one write of the package
//! database that records the new versions also records the journal's id.
//! So at any moment the database tells which side of the change is true:
//!
//! - it does not have the id: [`Journal::undo`] puts every file back;
//! - it has the id: the packages are installed, and only the desktop
//!   entries and the previous files are left to deal with.
//!
//! A failed install runs the same undo as the next start after a crash.
//! The undo looks at the disk only, never at how far the change came, so it
//! can itself be interrupted and run again.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::db::PackageRecord;
use crate::error::{Code, Error, Result};
use crate::held::{self, HeldDir};
use crate::tree;

/// The journal in the directory of the packages.
pub const FILE_NAME: &str = ".transaction.json";
/// A journal that could not be read, kept for a look at it.
pub const DAMAGED_NAME: &str = ".transaction.damaged";

const VERSION: u32 = 1;

/// One expansion file that moves into an app's OBB directory.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct ObbMove {
    pub from: PathBuf,
    pub to: PathBuf,
    /// Where the file of that name goes that is there already.
    pub aside: Option<PathBuf>,
}

/// One package of the change.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Entry {
    /// The new version's record.
    pub record: PackageRecord,
    pub update: bool,
    /// Where the new files are until they move, and the previous ones after.
    pub staging: PathBuf,
    pub old_dir: PathBuf,
    pub app_dir: PathBuf,
    pub data_dir: PathBuf,
    pub had_dir: bool,
    pub had_data: bool,
    /// Relative to `app_dir`.
    pub old_files: Vec<PathBuf>,
    pub new_files: Vec<PathBuf>,
    pub obbs: Vec<ObbMove>,
    /// The previous version's Start menu shortcuts.
    pub old_shortcuts: Vec<PathBuf>,
    pub old_uninstall_key: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Journal {
    version: u32,
    pub id: String,
    pub packages: Vec<Entry>,
}

fn io_err(what: &Path) -> impl Fn(std::io::Error) -> Error + '_ {
    move |e| Error::new(Code::Io, format!("{}: {e}", what.display()))
}

/// Moves `from` to `to`, making its directory.
fn move_file(from: &Path, to: &Path) -> std::io::Result<()> {
    if let Some(p) = to.parent() {
        std::fs::create_dir_all(p)?;
    }
    tree::rename_file(from, to).map_err(|e| {
        std::io::Error::new(
            e.kind(),
            format!("{} -> {}: {e}", from.display(), to.display()),
        )
    })
}

/// Whether there is something at `path` itself. That it cannot be told is
/// an error, not a no.
fn there(path: &Path) -> std::io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(false)
        }
        Err(e) => Err(e),
    }
}

impl Journal {
    pub fn new(id: String, packages: Vec<Entry>) -> Self {
        Self {
            version: VERSION,
            id,
            packages,
        }
    }

    /// The journal in `app_root`; `None` when no change was cut off. One
    /// that cannot be read is an error.
    pub fn read(app_root: &Path) -> Result<Option<Self>> {
        let path = app_root.join(FILE_NAME);
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io_err(&path)(e)),
        };
        let bad = |e: String| Error::new(Code::Database, format!("{}: {e}", path.display()));
        let j: Self = serde_json::from_slice(&bytes).map_err(|e| bad(e.to_string()))?;
        if j.version != VERSION {
            return Err(bad(format!("format version {}", j.version)));
        }
        Ok(Some(j))
    }

    /// Writes the journal and waits until it is on the disk.
    pub fn write(&self, app_root: &Path) -> Result<()> {
        let path = app_root.join(FILE_NAME);
        let tmp = app_root.join(format!("{FILE_NAME}.new"));
        let bytes =
            serde_json::to_vec(self).map_err(|e| Error::new(Code::Database, e.to_string()))?;
        let mut f = std::fs::File::create(&tmp).map_err(io_err(&tmp))?;
        f.write_all(&bytes)
            .and_then(|()| f.sync_all())
            .map_err(io_err(&tmp))?;
        drop(f);
        tree::rename_file(&tmp, &path).map_err(io_err(&path))
    }

    /// The change is settled: the journal goes. No journal is not an error.
    pub fn remove(app_root: &Path) -> Result<()> {
        let path = app_root.join(FILE_NAME);
        match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(io_err(&path)(e)),
            _ => Ok(()),
        }
    }

    /// Puts back every file as it was before the change, whatever part of
    /// it happened. An error names the first file that could not be moved;
    /// the others are back, and another call goes on with it.
    pub fn undo(&self) -> std::io::Result<()> {
        let mut failed = None;
        for e in self.packages.iter().rev() {
            if let Err(x) = e.undo() {
                failed.get_or_insert(x);
            }
        }
        failed.map_or(Ok(()), Err)
    }
}

impl Entry {
    /// Every move of the change, in order: the previous files aside, then
    /// the new ones in, then the expansion files.
    fn moves(&self) -> Vec<(PathBuf, PathBuf)> {
        let mut v = Vec::new();
        for rel in &self.old_files {
            v.push((self.app_dir.join(rel), self.old_dir.join(rel)));
        }
        for rel in &self.new_files {
            v.push((self.staging.join(rel), self.app_dir.join(rel)));
        }
        for o in &self.obbs {
            if let Some(aside) = &o.aside {
                v.push((o.to.clone(), aside.clone()));
            }
            v.push((o.from.clone(), o.to.clone()));
        }
        v
    }

    /// Moves the package's files into place; the caller undoes a failure.
    pub fn apply(&self) -> Result<()> {
        let obbs = self.hold_obbs().map_err(io_err(&self.data_dir))?;
        for (i, (from, to)) in self.moves().iter().enumerate() {
            if i == self.old_files.len() {
                tree::remove_empty_dirs(&self.app_dir);
            }
            move_file(from, to).map_err(|x| {
                let what = if i < self.old_files.len() {
                    format!(
                        "cannot replace {} (is the app running?): {x}",
                        self.app_dir.display()
                    )
                } else {
                    x.to_string()
                };
                Error::new(Code::Io, what)
            })?;
        }
        drop(obbs);
        std::fs::create_dir_all(&self.data_dir).map_err(io_err(&self.data_dir))
    }

    /// The directory of the expansion files, which the app can write to,
    /// held (and made) while files move into it and out of it.
    fn hold_obbs(&self) -> std::io::Result<Option<HeldDir>> {
        let dir = self.obbs.first().and_then(|o| o.to.parent());
        dir.map(|d| HeldDir::create(&self.data_dir, d)).transpose()
    }

    /// See [`Journal::undo`]. The previous files all moved aside before the
    /// first new one came: one that is aside says that what has its name in
    /// the package's directory is new, one that is not never moved.
    fn undo(&self) -> std::io::Result<()> {
        let mut failed = None;
        let mut keep = |r: std::io::Result<()>| {
            if let Err(e) = r {
                failed.get_or_insert(e);
            }
        };
        let undo_obb = |o: &ObbMove| -> std::io::Result<()> {
            match &o.aside {
                Some(a) if there(a)? => move_file(a, &o.to),
                // Back, not deleted: a file of that name that comes after
                // this is the app's own, and another undo leaves it.
                None if !there(&o.from)? && there(&o.to)? => move_file(&o.to, &o.from),
                _ => Ok(()),
            }
        };
        match self.hold_obbs() {
            Ok(_held) => {
                for o in self.obbs.iter().rev() {
                    keep(undo_obb(o));
                }
            }
            // The app replaced the directory, and what was in it is gone.
            // It cannot keep the other files from coming back.
            Err(e) if held::leads_out(&e) => {}
            Err(e) => keep(Err(e)),
        }
        for rel in &self.new_files {
            let at = self.app_dir.join(rel);
            if !self.old_files.contains(rel) {
                // Aside, not deleted: a file another program holds can move.
                keep(there(&at).and_then(|is| match is {
                    true => move_file(&at, &self.staging.join(rel)),
                    false => Ok(()),
                }));
            }
        }
        for rel in &self.old_files {
            let aside = self.old_dir.join(rel);
            keep(there(&aside).and_then(|is| match is {
                true => move_file(&aside, &self.app_dir.join(rel)),
                false => Ok(()),
            }));
        }
        if let Some(e) = failed {
            return Err(e);
        }
        tree::remove_empty_dirs(&self.app_dir);
        if !self.had_dir {
            let _ = std::fs::remove_dir_all(&self.app_dir);
        }
        let _ = std::fs::remove_dir_all(&self.old_dir);
        if !self.had_data {
            let _ = std::fs::remove_dir_all(&self.data_dir);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn write(p: &Path, text: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    fn contents(dir: &Path) -> BTreeMap<PathBuf, String> {
        tree::files(dir)
            .unwrap()
            .into_iter()
            .map(|f| (f.clone(), std::fs::read_to_string(dir.join(&f)).unwrap()))
            .collect()
    }

    /// An update, with an expansion file replaced and one added, and a new
    /// package, below `d`.
    fn two(d: &Path) -> Journal {
        let app = |p: &str| d.join("app").join(p);
        let data = |p: &str| d.join("data").join(p);
        write(&app("a.b").join("base.apk"), "old base");
        write(&app("a.b").join("split_x.apk"), "old x");
        write(&app("a.b").join("oat").join("base.odex"), "old oat");
        write(&data("a.b").join("obb").join("main.obb"), "old obb");
        write(&data("a.b").join("notes"), "the user's");
        write(&app(".s1").join("base.apk"), "new base");
        write(&app(".s1").join("split_y.apk"), "new y");
        write(&app(".s1").join("oat").join("base.odex"), "new oat");
        write(&data(".s1").join("main.obb"), "new obb");
        write(&data(".s1").join("patch.obb"), "new patch");
        write(&app(".s2").join("base.apk"), "second base");
        let entry = |p: &str, uid, staging: &str, old: &str, update| Entry {
            record: crate::db::tests::rec(p, uid),
            update,
            staging: app(staging),
            old_dir: app(old),
            app_dir: app(p),
            data_dir: data(p),
            had_dir: update,
            had_data: update,
            old_files: tree::files(&app(p)).unwrap(),
            new_files: tree::files(&app(staging)).unwrap(),
            obbs: Vec::new(),
            old_shortcuts: Vec::new(),
            old_uninstall_key: None,
        };
        let mut first = entry("a.b", 10_000, ".s1", ".o1", true);
        let obb = |name: &str, aside: Option<&str>| ObbMove {
            from: data(".s1").join(name),
            to: data("a.b").join("obb").join(name),
            aside: aside.map(|a| data(".s1").join("old").join(a)),
        };
        first.obbs = vec![obb("main.obb", Some("0.old")), obb("patch.obb", None)];
        Journal::new(
            "id".into(),
            vec![first, entry("c.d", 10_001, ".s2", ".o2", false)],
        )
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("andruna-pkg-txn-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_change_cut_off_after_any_move_is_undone() {
        let total = {
            let d = tmp("count");
            let n = two(&d).packages.iter().map(|e| e.moves().len()).sum();
            std::fs::remove_dir_all(&d).unwrap();
            n
        };
        assert_eq!(total, 3 + 3 + 3 + 1);
        for cut in 0..=total {
            let d = tmp(&format!("cut{cut}"));
            let j = two(&d);
            let app = d.join("app").join("a.b");
            let data = d.join("data").join("a.b");
            let before = (contents(&app), contents(&data));
            for (from, to) in j.packages.iter().flat_map(Entry::moves).take(cut) {
                move_file(&from, &to).unwrap();
            }
            // A second time too: the undo can be cut off as well.
            for _ in 0..2 {
                j.undo().unwrap();
                assert_eq!((contents(&app), contents(&data)), before, "after {cut}");
                assert!(!d.join("app").join("c.d").exists(), "after {cut}");
                assert!(!d.join("app").join(".o1").exists(), "after {cut}");
            }
            std::fs::remove_dir_all(&d).unwrap();
        }
    }

    #[test]
    fn an_undo_cut_off_after_any_move_goes_on() {
        // What an undo does is moves again: each file that is back already
        // leaves the others to do.
        for back in 0..3 {
            let d = tmp(&format!("undo{back}"));
            let j = two(&d);
            let app = d.join("app").join("a.b");
            let before = contents(&app);
            for e in &j.packages {
                e.apply().unwrap();
            }
            assert_ne!(contents(&app), before);
            let e = &j.packages[0];
            for rel in e.old_files.iter().take(back) {
                move_file(&e.old_dir.join(rel), &app.join(rel)).unwrap();
            }
            j.undo().unwrap();
            assert_eq!(contents(&app), before, "{back}");
            std::fs::remove_dir_all(&d).unwrap();
        }
    }

    #[test]
    fn a_file_that_cannot_come_back_fails_the_undo_and_stays_aside() {
        use std::os::windows::fs::OpenOptionsExt;
        let d = tmp("held");
        let j = two(&d);
        let app = d.join("app").join("a.b");
        let before = contents(&app);
        for e in &j.packages {
            e.apply().unwrap();
        }
        let aside = d.join("app").join(".o1").join("split_x.apk");
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&aside)
            .unwrap();
        assert!(j.undo().is_err());
        assert!(aside.is_file());
        drop(held);
        j.undo().unwrap();
        assert_eq!(contents(&app), before);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn an_expansion_file_that_comes_after_an_undo_stays() {
        let d = tmp("later");
        let j = two(&d);
        for e in &j.packages {
            e.apply().unwrap();
        }
        j.undo().unwrap();
        let patch = d.join("data").join("a.b").join("obb").join("patch.obb");
        assert!(!patch.exists());
        // The journal could not go, and the app downloaded the file.
        write(&patch, "the app's");
        j.undo().unwrap();
        assert_eq!(std::fs::read_to_string(&patch).unwrap(), "the app's");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_link_in_the_place_of_the_expansion_files_is_not_followed() {
        let d = tmp("obb-link");
        let j = two(&d);
        let e = &j.packages[0];
        let (app, data) = (d.join("app").join("a.b"), d.join("data").join("a.b"));
        let before = contents(&app);
        let other = d.join("other");
        write(&other.join("main.obb"), "the user's");
        write(&other.join("patch.obb"), "the user's too");
        let others = contents(&other);
        let obb = data.join("obb");
        let link = || crate::held::tests::junction(&obb, &other);

        // Before the change: nothing moves at all.
        std::fs::remove_dir_all(&obb).unwrap();
        link();
        assert!(e.apply().is_err());
        assert_eq!(
            (contents(&app), contents(&other)),
            (before.clone(), others.clone())
        );
        j.undo().unwrap();
        assert_eq!(contents(&other), others);

        // Between the change and its undo: the package comes back.
        std::fs::remove_dir(&obb).unwrap();
        write(&obb.join("main.obb"), "old obb");
        for e in &j.packages {
            e.apply().unwrap();
        }
        std::fs::remove_dir_all(&obb).unwrap();
        link();
        j.undo().unwrap();
        assert_eq!((contents(&app), contents(&other)), (before, others));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_journal_is_read_back_and_a_damaged_one_is_an_error() {
        let d = tmp("journal");
        let app = d.join("app");
        let j = two(&d);
        assert!(Journal::read(&app).unwrap().is_none());
        Journal::remove(&app).unwrap();
        j.write(&app).unwrap();
        let again = Journal::read(&app).unwrap().unwrap();
        assert_eq!(again.id, "id");
        assert_eq!(again.packages.len(), 2);
        assert_eq!(again.packages[0].new_files, j.packages[0].new_files);
        let text = std::fs::read(app.join(FILE_NAME)).unwrap();
        std::fs::write(app.join(FILE_NAME), &text[..text.len() / 2]).unwrap();
        assert_eq!(Journal::read(&app).unwrap_err().code, Code::Database);
        Journal::remove(&app).unwrap();
        assert!(Journal::read(&app).unwrap().is_none());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
