//! The package database: `system\packages.json`.
//!
//! One JSON document with a format version. Writes are atomic: the new
//! document goes to `packages.json.tmp`, is flushed to disk, then replaces
//! the old file in one rename. A reader sees the old or the new database,
//! never a mix. A database of a newer format version is not touched (the
//! error says so), so a downgrade of Andruna cannot damage it.
//!
//! Whoever changes the database waits for the disk, one change after
//! another; whoever reads it does not (ADR 0206): the packages in memory are
//! replaced, in one step, once the file has the change. So readers see what
//! the file has, and a change that cannot be written changes nothing.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};

use crate::error::{Code, Error, Result};
use crate::protection::{DeclaredPermission, Registry};
use crate::sig::SigningDetails;

/// The format version this crate reads and writes.
pub const DB_VERSION: u32 = 1;

/// The first Android uid given to an app (`Process.FIRST_APPLICATION_UID`).
pub const FIRST_APP_UID: u32 = 10_000;

/// A launcher activity and its shortcut.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Launcher {
    /// Fully qualified activity (or alias) name.
    pub activity: String,
    /// Labels by locale tag, if the activity has its own.
    #[serde(default)]
    pub labels: Vec<(String, String)>,
    /// The Start menu shortcut created for it, if any.
    #[serde(default)]
    pub shortcut: Option<PathBuf>,
}

/// One installed package.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageRecord {
    pub package: String,
    /// The package's Android uid, stable across updates.
    pub uid: u32,
    /// Random per-install salt (hex), for identities derived from the
    /// package (the AppContainer profile, security spec).
    pub install_salt: String,
    pub version_code: u64,
    pub version_name: String,
    /// Application labels by locale tag (`""` is the default).
    pub labels: Vec<(String, String)>,
    pub min_sdk: u32,
    pub target_sdk: u32,
    pub signing: SigningDetails,
    /// Installed split names, sorted.
    pub splits: Vec<String>,
    /// The ABI of the installed native libraries.
    pub abi: Option<String>,
    pub has_code: bool,
    pub launchers: Vec<Launcher>,
    pub permissions: Vec<String>,
    /// The permissions the package declares (ADR 0196). `None` in a record
    /// written before they were kept, until [`crate::store::Store::open`]
    /// reads them from the installed APK.
    #[serde(default)]
    pub declared: Option<Vec<DeclaredPermission>>,
    pub installed_ms: u64,
    pub updated_ms: u64,
    /// Bytes of APKs, libraries and compiled code.
    pub size_bytes: u64,
    /// Whether `icon.ico` and `icon.png` exist in the package directory.
    pub has_icon: bool,
    /// How the compile step ended (`compiled`, `no_code`, `unavailable`,
    /// `failed`).
    pub compile: String,
    /// The registry key of the uninstall entry, if one was written.
    #[serde(default)]
    pub uninstall_key: Option<String>,
    /// The shortcut the user asked for on the desktop (ADR 0243).
    #[serde(default)]
    pub desktop_shortcut: Option<PathBuf>,
    /// The user's answers for the runtime permissions (ADR 0134).
    #[serde(default)]
    pub runtime: crate::permissions::RuntimeState,
    /// A system package Andruna ships and installs itself (microG, ADR
    /// 0178): no Start menu shortcut and no uninstall entry, and an update
    /// keeps it a system package.
    #[serde(default)]
    pub system: bool,
    /// The activities a browser may open and their URI schemes (ADR 0199);
    /// `None` for a package installed before they were recorded
    /// ([`crate::store::Store::write_missing_links`]).
    #[serde(default)]
    pub links: Option<Vec<crate::links::LinkActivity>>,
    /// The hosts whose sites decide whether their links open the app (ADR
    /// 0249, [`crate::links::verify_hosts`]); `None` for a package installed
    /// before they were recorded.
    #[serde(default)]
    pub verify_hosts: Option<Vec<String>>,
    /// The app that asked for this version to be installed, its installer
    /// of record (ADR 0211); `None` when the user installed it with the
    /// manager. Each install writes it again.
    #[serde(default)]
    pub installer: Option<String>,
    /// Whether it is an app for alarms or calls
    /// ([`crate::permissions::rings`]); `None` for a package installed
    /// before this was recorded ([`crate::store::Store::write_missing_links`]).
    #[serde(default)]
    pub rings: Option<bool>,
    /// The account authenticators and sync adapters it offers (ADR 0245,
    /// ADR 0246); `None` for a package installed before they were recorded
    /// ([`crate::store::Store::write_missing_links`]).
    #[serde(default)]
    pub accounts: Option<crate::accounts::Offers>,
    /// The version of the permission rules the record follows
    /// ([`crate::permissions::adopt`]).
    #[serde(default)]
    pub rules: u32,
    /// Android adds the local network to what the package requests, which
    /// does not mention it ([`crate::permissions::imply_local_network`]).
    #[serde(default)]
    pub local_network_implied: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Document {
    version: u32,
    next_uid: u32,
    packages: BTreeMap<String, PackageRecord>,
    /// The id of the last install recorded ([`crate::transaction`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    transaction: Option<String>,
}

/// Drops the user's answers for the permissions that `gone` declared and no
/// package declares any more, as Android does: another package that declares
/// the name later has a permission nobody was asked about.
fn forget_undeclared(doc: &mut Document, gone: &PackageRecord) {
    let names = gone.declared.iter().flatten().map(|p| &p.name);
    let lost: Vec<String> = names
        // The platform's own names are not a package's.
        .filter(|n| crate::permissions::runtime(n).is_none())
        .filter(|n| {
            let declares = |r: &PackageRecord| r.declared.iter().flatten().any(|p| p.name == **n);
            !doc.packages.values().any(declares)
        })
        .cloned()
        .collect();
    if lost.is_empty() {
        return;
    }
    for r in doc.packages.values_mut() {
        r.runtime.forget(&lost);
    }
}

/// See [`Database::put`].
fn insert(doc: &mut Document, mut rec: PackageRecord) -> PackageRecord {
    if let Some(now) = doc.packages.get(&rec.package) {
        rec.runtime = crate::permissions::after_update(now, &rec);
        rec.desktop_shortcut = now.desktop_shortcut.clone();
    }
    // Who declared an account type first is in the order of the
    // installs, whatever the PC's clock said.
    let last = doc.packages.values().flat_map(|r| &r.accounts);
    let last = last.map(crate::accounts::Offers::last_since).max();
    if let Some(a) = &mut rec.accounts {
        let old = doc.packages.get(&rec.package);
        a.keep_since(
            old.and_then(|o| o.accounts.as_ref()),
            rec.updated_ms.max(last.unwrap_or(0) + 1),
        );
    }
    doc.next_uid = doc.next_uid.max(rec.uid + 1);
    let old = doc.packages.insert(rec.package.clone(), rec.clone());
    if let Some(old) = old {
        forget_undeclared(doc, &old);
        rec = doc.packages[&rec.package].clone();
    }
    rec
}

/// The installed packages at one moment.
#[derive(Debug)]
pub struct Packages {
    doc: Document,
    /// Who declares which permission, of `doc`.
    registry: Registry,
}

/// None installed.
impl Default for Packages {
    fn default() -> Self {
        Self::new(Document::default())
    }
}

impl Packages {
    fn new(doc: Document) -> Self {
        Self {
            registry: Registry::new(doc.packages.values()),
            doc,
        }
    }

    pub fn get(&self, package: &str) -> Option<&PackageRecord> {
        self.doc.packages.get(package)
    }

    /// The permissions the installed packages declare.
    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    /// All packages, sorted by name.
    pub fn iter(&self) -> impl Iterator<Item = &PackageRecord> {
        self.doc.packages.values()
    }

    /// A new uid, or the existing one of an installed package.
    pub fn uid_for(&self, package: &str) -> u32 {
        self.get(package)
            .map(|r| r.uid)
            .unwrap_or(self.doc.next_uid)
    }

    /// The id of the last install recorded ([`crate::transaction`]).
    pub(crate) fn transaction(&self) -> Option<&str> {
        self.doc.transaction.as_deref()
    }
}

/// The database in memory, tied to its file.
#[derive(Debug)]
pub struct Database {
    path: PathBuf,
    /// Held from reading the packages for a change until the file and
    /// `current` have it: an older state never follows a newer one.
    changing: Mutex<()>,
    /// What the file has. Held only to take or replace the pointer, never
    /// while the disk is asked for anything.
    current: Mutex<Arc<Packages>>,
}

impl Database {
    /// Opens the database; a missing file is an empty database.
    pub fn open(path: &Path) -> Result<Self> {
        let doc = match fs::read(path) {
            Ok(bytes) => {
                #[derive(Deserialize)]
                struct Probe {
                    version: u32,
                }
                let probe: Probe = serde_json::from_slice(&bytes)
                    .map_err(|e| Error::new(Code::Database, format!("{}: {e}", path.display())))?;
                if probe.version != DB_VERSION {
                    return Err(Error::new(
                        Code::Database,
                        format!(
                            "{} has format version {}; this Andruna reads version {DB_VERSION}",
                            path.display(),
                            probe.version
                        ),
                    ));
                }
                serde_json::from_slice(&bytes)
                    .map_err(|e| Error::new(Code::Database, format!("{}: {e}", path.display())))?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Document {
                version: DB_VERSION,
                next_uid: FIRST_APP_UID,
                packages: BTreeMap::new(),
                transaction: None,
            },
            Err(e) => return Err(Error::new(Code::Io, format!("{}: {e}", path.display()))),
        };
        Ok(Self {
            path: path.to_path_buf(),
            changing: Mutex::new(()),
            current: Mutex::new(Arc::new(Packages::new(doc))),
        })
    }

    fn current(&self) -> MutexGuard<'_, Arc<Packages>> {
        self.current.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The packages as the file has them now; never waits for a write.
    pub fn packages(&self) -> Arc<Packages> {
        self.current().clone()
    }

    pub fn get(&self, package: &str) -> Option<PackageRecord> {
        self.packages().get(package).cloned()
    }

    /// Runs `f` on the packages and, when it returns true with its answer,
    /// writes them and waits until they are on the disk.
    fn change<T>(&self, f: impl FnOnce(&mut Document) -> (T, bool)) -> Result<T> {
        let _one = self.changing.lock().unwrap_or_else(|p| p.into_inner());
        let mut doc = self.packages().doc.clone();
        let (out, changed) = f(&mut doc);
        if changed {
            self.write(&doc)?;
            let next = Arc::new(Packages::new(doc));
            *self.current() = next;
        }
        Ok(out)
    }

    /// Inserts the record of an installed or updated package and returns
    /// it: the user's answers given since the install began are kept, and
    /// so is the shortcut on the desktop.
    pub fn put(&self, rec: PackageRecord) -> Result<PackageRecord> {
        self.change(|doc| (insert(doc, rec), true))
    }

    /// [`Database::put`] of the packages of one install in one write, with
    /// the install's id: all of them are recorded or none.
    pub(crate) fn put_all(
        &self,
        recs: Vec<PackageRecord>,
        transaction: &str,
    ) -> Result<Vec<PackageRecord>> {
        self.change(|doc| {
            doc.transaction = Some(transaction.to_string());
            let names: Vec<String> = recs.into_iter().map(|r| insert(doc, r).package).collect();
            // As they are now: one can take an answer from another.
            let put = names.iter().map(|n| doc.packages[n].clone()).collect();
            (put, true)
        })
    }

    /// Changes the record of `package` as it is now; `f` returns whether it
    /// changed anything (nothing is written otherwise). Returns the record,
    /// `None` when the package is not installed.
    pub fn update(
        &self,
        package: &str,
        f: impl FnOnce(&mut PackageRecord) -> bool,
    ) -> Result<Option<PackageRecord>> {
        self.change(|doc| match doc.packages.get_mut(package) {
            None => (None, false),
            Some(r) => {
                let changed = f(r);
                (Some(r.clone()), changed)
            }
        })
    }

    /// [`Database::update`] of every package in one write.
    pub fn update_all(&self, mut f: impl FnMut(&mut PackageRecord) -> bool) -> Result<()> {
        self.change(|doc| {
            let mut changed = false;
            for r in doc.packages.values_mut() {
                changed |= f(r);
            }
            ((), changed)
        })
    }

    /// Removes a record and writes the database.
    pub fn remove(&self, package: &str) -> Result<Option<PackageRecord>> {
        self.change(|doc| {
            let old = doc.packages.remove(package);
            let removed = old.is_some();
            if let Some(old) = &old {
                forget_undeclared(doc, old);
            }
            (old, removed)
        })
    }

    fn write(&self, doc: &Document) -> Result<()> {
        let io =
            |e: std::io::Error| Error::new(Code::Database, format!("{}: {e}", self.path.display()));
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir).map_err(io)?;
        }
        let mut tmp = self.path.clone().into_os_string();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        let bytes = serde_json::to_vec_pretty(doc)
            .map_err(|e| Error::new(Code::Database, e.to_string()))?;
        {
            let mut f = fs::File::create(&tmp).map_err(io)?;
            f.write_all(&bytes).map_err(io)?;
            f.sync_all().map_err(io)?;
        }
        fs::rename(&tmp, &self.path).map_err(io)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::time::{Duration, Instant};

    use super::*;
    use crate::sig::Scheme;
    use crate::testkit::disk::HeldFile;

    pub(crate) fn rec(p: &str, uid: u32) -> PackageRecord {
        PackageRecord {
            package: p.into(),
            uid,
            install_salt: "00".into(),
            version_code: 1,
            version_name: "1".into(),
            labels: vec![("".into(), "L".into()), ("he".into(), "\u{05d0}".into())],
            min_sdk: 21,
            target_sdk: 34,
            signing: SigningDetails {
                scheme: Scheme::V2,
                signers: vec!["ab".into()],
                certificates: vec![],
                lineage: vec![],
            },
            splits: vec![],
            abi: None,
            has_code: true,
            launchers: vec![],
            permissions: vec![],
            declared: None,
            installed_ms: 1,
            updated_ms: 1,
            size_bytes: 1,
            has_icon: false,
            compile: "compiled".into(),
            uninstall_key: None,
            desktop_shortcut: None,
            runtime: Default::default(),
            system: false,
            links: None,
            verify_hosts: None,
            installer: None,
            rings: None,
            accounts: None,
            rules: crate::permissions::RULES,
            local_network_implied: false,
        }
    }

    #[test]
    fn round_trips_and_refuses_newer_versions() {
        let dir = std::env::temp_dir().join(format!("andruna-pkg-db-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("system").join("packages.json");
        let db = Database::open(&path).unwrap();
        let uid_for = |db: &Database, p: &str| db.packages().uid_for(p);
        assert_eq!(uid_for(&db, "a.b"), FIRST_APP_UID);
        db.put(rec("a.b", uid_for(&db, "a.b"))).unwrap();
        let uid = uid_for(&db, "c.d");
        assert_eq!(uid, FIRST_APP_UID + 1);
        db.put(rec("c.d", uid)).unwrap();
        let again = Database::open(&path).unwrap();
        assert_eq!(again.get("a.b"), db.get("a.b"));
        assert_eq!(again.packages().iter().count(), 2);
        assert_eq!(uid_for(&again, "a.b"), FIRST_APP_UID);
        assert!(again.remove("a.b").unwrap().is_some());
        // uids are not reused.
        assert_eq!(uid_for(&again, "e.f"), FIRST_APP_UID + 2);
        assert!(!dir.join("system").join("packages.json.tmp").exists());

        fs::write(&path, br#"{"version": 2, "next_uid": 1, "packages": {}}"#).unwrap();
        assert_eq!(Database::open(&path).unwrap_err().code, Code::Database);
        fs::write(&path, b"{ not json").unwrap();
        assert_eq!(Database::open(&path).unwrap_err().code, Code::Database);
        fs::remove_dir_all(&dir).unwrap();
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("andruna-pkg-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn readers_do_not_wait_for_the_disk_and_changes_keep_their_order() {
        let dir = temp("dbslow");
        let path = dir.join("packages.json");
        let db = Database::open(&path).unwrap();
        db.put(rec("a.b", FIRST_APP_UID)).unwrap();
        let code = |db: &Database| db.get("a.b").unwrap().version_code;
        let set = |v: u64| {
            db.update("a.b", |r| {
                // It starts from the change before it.
                assert_eq!(r.version_code, v - 1);
                r.version_code = v;
                true
            })
            .unwrap()
        };
        let held = HeldFile::hold(&path).unwrap();
        std::thread::scope(|s| {
            let first = s.spawn(|| set(2));
            assert!(held.wait_asked(Duration::from_secs(30)));
            let second = s.spawn(|| set(3));
            std::thread::sleep(Duration::from_millis(100));
            // The disk does not answer; the packages are read all the same.
            let t = Instant::now();
            assert_eq!(code(&db), 1);
            assert!(t.elapsed() < Duration::from_secs(2));
            assert!(!first.is_finished() && !second.is_finished());
            drop(held);
        });
        assert_eq!(code(&db), 3);
        assert_eq!(code(&Database::open(&path).unwrap()), 3);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_change_that_cannot_be_written_changes_nothing() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = temp("dbfail");
        let path = dir.join("packages.json");
        let db = Database::open(&path).unwrap();
        db.put(rec("a.b", FIRST_APP_UID)).unwrap();
        // Shared for reading only: nobody can replace it.
        const FILE_SHARE_READ: u32 = 1;
        let open = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&path)
            .unwrap();
        assert!(db.put(rec("c.d", FIRST_APP_UID + 1)).is_err());
        assert!(db.remove("a.b").is_err());
        assert!(db.get("a.b").is_some() && db.get("c.d").is_none());
        drop(open);
        assert!(db.remove("a.b").unwrap().is_some());
        assert_eq!(Database::open(&path).unwrap().packages().iter().count(), 0);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_update_keeps_the_answers_given_while_it_ran() {
        let dir = temp("dbkeep");
        let db = Database::open(&dir.join("packages.json")).unwrap();
        let camera = "android.permission.CAMERA";
        let mut new = rec("a.b", FIRST_APP_UID);
        new.permissions = vec![camera.into()];
        db.put(new.clone()).unwrap();
        let answered = db.update("a.b", |r| {
            r.runtime.grant(camera, false);
            true
        });
        assert!(answered.unwrap().unwrap().runtime.is_granted(camera));
        new.version_code = 2;
        assert!(!new.runtime.is_granted(camera));
        assert!(db.put(new.clone()).unwrap().runtime.is_granted(camera));
        let now = db.get("a.b").unwrap();
        assert!(now.version_code == 2 && now.runtime.is_granted(camera));
        // The next version does not ask for it any more.
        new.permissions = vec![];
        assert!(!db.put(new).unwrap().runtime.is_granted(camera));
        fs::remove_dir_all(&dir).unwrap();
    }
}
