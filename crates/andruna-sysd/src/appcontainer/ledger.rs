//! The AppContainer profile ledger (ADR 0162).
//!
//! An AppContainer profile lives in the user's registry and in
//! `%LOCALAPPDATA%\Packages`, outside Andruna's data directory, so deleting
//! a data directory (a test's temporary directory, `out\`, the user's
//! `%LOCALAPPDATA%\Andruna`) or killing the process that made a profile
//! leaves the profile behind. The ledger makes every profile Andruna
//! creates findable again:
//!
//! - **Two ledgers.** Before [`super::install`] creates a profile it records
//!   an [`Entry`] (profile name, package, creation time, data directory) in
//!   the data directory's own ledger (`system\appcontainer-profiles\`) and
//!   in the user's ledger (`%LOCALAPPDATA%\AndrunaProfiles\`), which lives
//!   outside every data directory and so outlives one that is deleted.
//!   Each entry is one small file, `<profile>.entry`, written to a
//!   temporary name and renamed over the final one, so a crash never
//!   leaves a half-written entry and concurrent installs never lose each
//!   other's entries. [`super::uninstall`] removes the entry after the
//!   profile is deleted.
//! - **Reconcile** ([`reconcile`]), at sysd start and on demand: a ledger
//!   entry's profile is deleted when its data directory no longer exists
//!   (on a volume that is present), or when the data directory exists but
//!   no installed package of it (`system\packages.json`, hand-installed
//!   records, the system server's salt) has that profile name any more.
//!   A profile in no ledger is never touched; neither is one whose data
//!   directory cannot be read, nor one recorded less than [`GRACE`] ago (an
//!   install in progress records its entry before its package record).
//! - **Removal** ([`remove_all`]): the uninstaller deletes every profile of
//!   a data directory before it removes the directory.
//! - **Tests** ([`test_data_dir`], [`sweep_test_data_dirs`]): test data
//!   directories live under `%TEMP%\andruna-t\<pid>-<start>\<tag>`; a test
//!   process sweeps, once, the marked directories of test processes that no
//!   longer run (killed, crashed or timed out) with their profiles.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::{Salt, profile_name, win};

/// The data directory's ledger, relative to its root.
pub const LOCAL_LEDGER: &str = r"system\appcontainer-profiles";

/// The user's ledger, relative to `%LOCALAPPDATA%` (beside, not inside,
/// the product's data directory `%LOCALAPPDATA%\Andruna`).
pub const USER_LEDGER: &str = "AndrunaProfiles";

/// Entries younger than this are never deleted by [`reconcile`] when their
/// data directory exists: an install writes its entry before its package
/// record.
pub const GRACE: Duration = Duration::from_secs(10 * 60);

const ENTRY_EXT: &str = "entry";

/// One profile Andruna created.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// `Andruna.<32 hex digits>`.
    pub profile: String,
    pub package: String,
    /// Milliseconds since the Unix epoch.
    pub created_ms: u64,
    /// The data directory (absolute) the package was installed into.
    pub data_dir: PathBuf,
}

impl Entry {
    pub fn new(profile: &str, package: &str, data_dir: &Path) -> Self {
        Self {
            profile: profile.to_string(),
            package: package.to_string(),
            created_ms: now_ms(),
            data_dir: std::path::absolute(data_dir).unwrap_or_else(|_| data_dir.to_path_buf()),
        }
    }

    fn to_text(&self) -> String {
        format!(
            "profile={}\npackage={}\ncreated_ms={}\ndata_dir={}\n",
            self.profile,
            self.package,
            self.created_ms,
            self.data_dir.display()
        )
    }

    /// Parses an entry file; `None` when it is not a complete entry.
    pub fn parse(text: &str) -> Option<Self> {
        let (mut profile, mut package, mut created, mut dir) = (None, None, None, None);
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            match k.trim() {
                "profile" => profile = Some(v.trim().to_string()),
                "package" => package = Some(v.trim().to_string()),
                "created_ms" => created = v.trim().parse().ok(),
                "data_dir" => dir = Some(PathBuf::from(v.trim())),
                _ => {}
            }
        }
        let profile = profile.filter(|p| is_profile_name(p))?;
        let data_dir = dir.filter(|d| d.is_absolute())?;
        Some(Self {
            profile,
            package: package?,
            created_ms: created?,
            data_dir,
        })
    }
}

/// Whether `s` is a profile name [`profile_name`] makes.
pub fn is_profile_name(s: &str) -> bool {
    s.strip_prefix("Andruna.")
        .is_some_and(|h| h.len() == 32 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// A ledger: a directory of entry files.
#[derive(Clone, Debug)]
pub struct Ledger {
    dir: PathBuf,
}

impl Ledger {
    pub fn at(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// The ledger of the data directory `root`.
    pub fn local(root: &Path) -> Self {
        Self::at(root.join(LOCAL_LEDGER))
    }

    /// The user's ledger.
    pub fn user() -> io::Result<Self> {
        Ok(Self::at(crate::sys::local_app_data()?.join(USER_LEDGER)))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path(&self, profile: &str) -> PathBuf {
        self.dir.join(format!("{profile}.{ENTRY_EXT}"))
    }

    pub fn contains(&self, profile: &str) -> bool {
        is_profile_name(profile) && self.path(profile).is_file()
    }

    /// Writes `e` (replacing an entry of the same profile) atomically: a
    /// temporary file of this process, then a rename over the entry.
    pub fn record(&self, e: &Entry) -> io::Result<()> {
        if !is_profile_name(&e.profile) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("`{}` is not an Andruna profile name", e.profile),
            ));
        }
        static SEQ: AtomicU64 = AtomicU64::new(0);
        std::fs::create_dir_all(&self.dir)?;
        let tmp = self.dir.join(format!(
            "{}.{}-{}.tmp",
            e.profile,
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let write = || -> io::Result<()> {
            use std::io::Write;
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(e.to_text().as_bytes())?;
            f.sync_all()?;
            drop(f);
            std::fs::rename(&tmp, self.path(&e.profile))
        };
        let r = write();
        if r.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        r
    }

    /// Removes the entry of `profile`; a missing one is fine.
    pub fn remove(&self, profile: &str) -> io::Result<()> {
        if !is_profile_name(profile) {
            return Ok(());
        }
        match std::fs::remove_file(self.path(profile)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// The entries; a missing ledger is empty, and a file that is not a
    /// complete entry is skipped (a temporary file of a crashed write is
    /// removed when it is older than [`GRACE`]).
    pub fn entries(&self) -> io::Result<Vec<Entry>> {
        let rd = match std::fs::read_dir(&self.dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(e),
        };
        let mut out = Vec::new();
        for f in rd.flatten() {
            let path = f.path();
            match path.extension().and_then(|x| x.to_str()) {
                Some(ENTRY_EXT) => {
                    if let Some(e) = std::fs::read_to_string(&path)
                        .ok()
                        .and_then(|t| Entry::parse(&t))
                        .filter(|e| path.file_stem().is_some_and(|s| *s == *e.profile))
                    {
                        out.push(e);
                    }
                }
                Some("tmp") => {
                    let old = f
                        .metadata()
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|m| m.elapsed().ok())
                        .is_some_and(|age| age > GRACE);
                    if old {
                        let _ = std::fs::remove_file(&path);
                    }
                }
                _ => {}
            }
        }
        out.sort_by(|a, b| a.profile.cmp(&b.profile));
        Ok(out)
    }
}

/// The profile names of the packages installed in a data directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Live {
    Known(HashSet<String>),
    /// The package records could not be read: every profile of the
    /// directory is kept.
    Unknown(String),
}

/// [`Live`] of the data directory `root`: the packages of
/// `system\packages.json`, the hand-installed records
/// (`system\packages\*.txt`), the system server (`system\android.salt`) and
/// the isolated processes that run (`isolated\*`).
pub fn live_profiles(root: &Path) -> Live {
    let sys = root.join("system");
    let mut set = HashSet::new();
    let mut add = |package: &str, salt: &str| {
        if let Ok(n) = Salt::parse(salt.trim()).and_then(|s| profile_name(package, &s)) {
            set.insert(n);
        }
    };
    let db = sys.join("packages.json");
    if db.exists() {
        match andruna_pkg::db::Database::open(&db) {
            Ok(d) => {
                for r in d.packages().iter() {
                    add(&r.package, &r.install_salt);
                }
            }
            Err(e) => return Live::Unknown(e.to_string()),
        }
    }
    match std::fs::read_dir(sys.join("packages")) {
        Ok(rd) => {
            for f in rd.flatten() {
                let path = f.path();
                if path.extension().and_then(|x| x.to_str()) != Some("txt") {
                    continue;
                }
                let Some(package) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                match std::fs::read_to_string(&path) {
                    Ok(t) => {
                        if let Some(salt) = t
                            .lines()
                            .find_map(|l| l.trim().strip_prefix("salt=").map(str::to_string))
                        {
                            add(package, &salt);
                        }
                    }
                    Err(e) => return Live::Unknown(format!("{}: {e}", path.display())),
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Live::Unknown(format!("{}: {e}", sys.join("packages").display())),
    }
    match std::fs::read_to_string(sys.join("android.salt")) {
        Ok(s) => add(crate::framework::SYSTEM_PACKAGE, &s),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Live::Unknown(format!("android.salt: {e}")),
    }
    // The isolated processes that run.
    match std::fs::read_dir(root.join(crate::apps::isolated::FOLDER)) {
        Ok(rd) => set.extend(
            rd.flatten()
                .map(|f| f.file_name().to_string_lossy().into_owned()),
        ),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Live::Unknown(format!("isolated: {e}")),
    }
    Live::Known(set)
}

/// Whether a data directory is there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirState {
    Exists,
    Gone,
    /// Its volume is not there (an unplugged drive): nothing is decided.
    VolumeMissing,
}

pub fn dir_state(p: &Path) -> DirState {
    if p.is_dir() {
        return DirState::Exists;
    }
    let volume: PathBuf = p
        .components()
        .take_while(|c| matches!(c, Component::Prefix(_) | Component::RootDir))
        .collect();
    if volume.as_os_str().is_empty() || volume.is_dir() {
        DirState::Gone
    } else {
        DirState::VolumeMissing
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keep {
    /// Its data directory exists and has the package installed.
    Installed,
    /// Recorded less than [`GRACE`] ago.
    Recent,
    /// The data directory's package records cannot be read.
    Unreadable,
    /// The data directory's volume is not there.
    VolumeMissing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delete {
    /// The data directory no longer exists.
    DataDirGone,
    /// The data directory exists, without a package of this profile.
    NotInstalled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Keep(Keep),
    Delete(Delete),
}

/// What [`reconcile`] does with one entry. `live` is the data directory's
/// [`Live`] when it exists.
pub fn decide(e: &Entry, now_ms: u64, grace: Duration, dir: DirState, live: &Live) -> Decision {
    match dir {
        DirState::VolumeMissing => Decision::Keep(Keep::VolumeMissing),
        // The entry is recorded in the data directory first, which creates
        // it: a directory that is gone was removed after the install.
        DirState::Gone => Decision::Delete(Delete::DataDirGone),
        DirState::Exists => match live {
            Live::Unknown(_) => Decision::Keep(Keep::Unreadable),
            Live::Known(set) if set.contains(&e.profile) => Decision::Keep(Keep::Installed),
            Live::Known(_) if now_ms.saturating_sub(e.created_ms) < grace.as_millis() as u64 => {
                Decision::Keep(Keep::Recent)
            }
            Live::Known(_) => Decision::Delete(Delete::NotInstalled),
        },
    }
}

/// What [`reconcile`], [`remove_all`] or a sweep did.
#[derive(Debug, Default)]
pub struct Report {
    pub deleted: Vec<(Entry, Delete)>,
    pub kept: usize,
    pub failed: Vec<(Entry, String)>,
    /// Test data directories removed ([`sweep_test_data_dirs`]).
    pub dirs_removed: usize,
    pub ms: f64,
}

impl Report {
    fn merge(&mut self, o: Report) {
        self.deleted.extend(o.deleted);
        self.kept += o.kept;
        self.failed.extend(o.failed);
        self.dirs_removed += o.dirs_removed;
    }
}

/// Deletes an AppContainer profile (a missing one is fine).
pub type DeleteProfile<'a> = &'a mut dyn FnMut(&str) -> io::Result<()>;

/// The production [`DeleteProfile`].
pub fn delete_profile(name: &str) -> io::Result<()> {
    win::delete_profile(name)
}

/// A path for comparisons: absolute, `\`-separated, without a trailing
/// separator, lower case.
fn path_key(p: &Path) -> String {
    let p = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    p.to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase()
}

fn forget(user: &Ledger, e: &Entry) {
    let _ = user.remove(&e.profile);
    if e.data_dir.is_dir() {
        let _ = Ledger::local(&e.data_dir).remove(&e.profile);
    }
}

/// Reconciles the ledgers with the installed packages: every entry of the
/// user's ledger and of `local` (the running sysd's data directory) for
/// which `scope` holds is [`decide`]d, and the profile of a `Delete` is
/// deleted with `delete` and its entries removed. An entry of `local` that
/// the user's ledger lacks is mirrored there again.
pub fn reconcile(
    user: &Ledger,
    local: Option<(&Path, &Ledger)>,
    grace: Duration,
    scope: &dyn Fn(&Entry) -> bool,
    delete: DeleteProfile<'_>,
) -> Report {
    let started = Instant::now();
    let mut report = Report::default();
    let mut all: Vec<Entry> = Vec::new();
    let mut seen = HashSet::new();
    let user_entries = user.entries().unwrap_or_default();
    // The data directory's own entries first: they name where the data
    // directory is now (it may have been moved), and that is mirrored
    // to the user's ledger.
    if let Some((root, l)) = local {
        let root = std::path::absolute(root).unwrap_or_else(|_| root.to_path_buf());
        let root_key = path_key(&root);
        for mut e in l.entries().unwrap_or_default() {
            e.data_dir = root.clone();
            let mirrored = user_entries
                .iter()
                .any(|u| u.profile == e.profile && path_key(&u.data_dir) == root_key);
            if !mirrored {
                let _ = user.record(&e);
            }
            if seen.insert(e.profile.clone()) {
                all.push(e);
            }
        }
    }
    for e in user_entries {
        if seen.insert(e.profile.clone()) {
            all.push(e);
        }
    }
    let now = now_ms();
    let mut dirs: HashMap<String, (DirState, Live)> = HashMap::new();
    for e in all.into_iter().filter(|e| scope(e)) {
        let (state, live) = dirs.entry(path_key(&e.data_dir)).or_insert_with(|| {
            let s = dir_state(&e.data_dir);
            let live = if s == DirState::Exists {
                live_profiles(&e.data_dir)
            } else {
                Live::Known(HashSet::new())
            };
            (s, live)
        });
        match decide(&e, now, grace, *state, live) {
            Decision::Keep(_) => report.kept += 1,
            Decision::Delete(why) => match delete(&e.profile) {
                Ok(()) => {
                    forget(user, &e);
                    report.deleted.push((e, why));
                }
                Err(err) => report.failed.push((e, err.to_string())),
            },
        }
    }
    report.ms = started.elapsed().as_secs_f64() * 1000.0;
    report
}

/// Deletes every profile of the data directory `root`: the entries of its
/// ledger and of the user's ledger that name it, and the profiles of its
/// installed packages (also those made before ledgers existed). For the
/// uninstaller, before it removes the directory.
pub fn remove_all(root: &Path, user: &Ledger, delete: DeleteProfile<'_>) -> Report {
    let started = Instant::now();
    let root = std::path::absolute(root).unwrap_or_else(|_| root.to_path_buf());
    let key = path_key(&root);
    let mut all: Vec<Entry> = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |e: Entry| {
        if seen.insert(e.profile.clone()) {
            all.push(e);
        }
    };
    for mut e in Ledger::local(&root).entries().unwrap_or_default() {
        e.data_dir = root.clone();
        push(e);
    }
    for e in user.entries().unwrap_or_default() {
        if path_key(&e.data_dir) == key {
            push(e);
        }
    }
    if let Live::Known(set) = live_profiles(&root) {
        let mut names: Vec<_> = set.into_iter().collect();
        names.sort();
        for n in names {
            push(Entry {
                profile: n,
                package: String::new(),
                created_ms: 0,
                data_dir: root.clone(),
            });
        }
    }
    let mut report = Report::default();
    for e in all {
        match delete(&e.profile) {
            Ok(()) => {
                forget(user, &e);
                report.deleted.push((e, Delete::NotInstalled));
            }
            Err(err) => report.failed.push((e, err.to_string())),
        }
    }
    report.ms = started.elapsed().as_secs_f64() * 1000.0;
    report
}

/// sysd's reconcile at start: the user's ledger and the data directory
/// `root`'s, all entries in scope, deleted with the real profile API.
/// Logged with its counts and duration.
pub fn reconcile_at_start(root: &Path) -> Report {
    let user = match Ledger::user() {
        Ok(u) => u,
        Err(e) => {
            crate::warn!("profile_ledger_unavailable", error = e);
            return Report::default();
        }
    };
    let local = Ledger::local(root);
    let r = reconcile(
        &user,
        Some((root, &local)),
        GRACE,
        &|_| true,
        &mut delete_profile,
    );
    log_report("profile_ledger_reconciled", &r);
    r
}

pub fn log_report(event: &str, r: &Report) {
    let gone = r
        .deleted
        .iter()
        .filter(|(_, d)| *d == Delete::DataDirGone)
        .count();
    crate::info!(
        event,
        deleted = r.deleted.len(),
        data_dir_gone = gone,
        not_installed = r.deleted.len() - gone,
        kept = r.kept,
        failed = r.failed.len(),
        ms = format!("{:.1}", r.ms)
    );
    for (e, err) in &r.failed {
        crate::warn!(
            "profile_ledger_delete_failed",
            profile = e.profile,
            package = e.package,
            error = err
        );
    }
}

// --- Test data directories ----------------------------------------------

/// Where test data directories live: `%TEMP%\andruna-t`.
pub fn test_base() -> PathBuf {
    std::env::temp_dir().join("andruna-t")
}

/// The marker file of a test process's directory: only directories that
/// hold it are ever swept.
pub const TEST_MARKER: &str = "andruna-test-owner";

/// This process's start time in seconds, as it appears in its test
/// directory's name.
fn start_tag(filetime: u64) -> String {
    format!("{:x}", filetime / 10_000_000)
}

/// The owner (`pid`, start tag) of a test directory name `<pid>-<start>`.
fn owner_of(name: &str) -> Option<(u32, &str)> {
    let (pid, start) = name.split_once('-')?;
    if start.is_empty() || !start.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some((pid.parse().ok()?, start))
}

fn owner_alive(pid: u32, start: &str) -> bool {
    if pid == std::process::id() {
        return true;
    }
    match win::process_start_time(pid) {
        Ok(Some(t)) => start_tag(t) == start,
        Ok(None) => false,
        // Unknown: treated as alive, so nothing is removed.
        Err(_) => true,
    }
}

/// This test process's directory, `%TEMP%\andruna-t\<pid>-<start>`, created
/// with its [`TEST_MARKER`].
pub fn test_process_dir() -> PathBuf {
    let me = win::process_start_time(std::process::id())
        .ok()
        .flatten()
        .unwrap_or(0);
    let dir = test_base().join(format!("{}-{}", std::process::id(), start_tag(me)));
    let _ = std::fs::create_dir_all(&dir);
    let marker = dir.join(TEST_MARKER);
    if !marker.exists() {
        let _ = std::fs::write(
            &marker,
            "Andruna test data; removed when this process no longer runs\n",
        );
    }
    dir
}

/// A data directory path for a test (not created):
/// `%TEMP%\andruna-t\<pid>-<start>\<tag>`, in this process's marked
/// directory. The first call in a process sweeps the directories of test
/// processes that no longer run ([`sweep_test_data_dirs`]), so a killed
/// or crashed test run's profiles and data are removed by the next run.
pub fn test_data_dir(tag: &str) -> PathBuf {
    static SWEEP: std::sync::Once = std::sync::Once::new();
    SWEEP.call_once(|| {
        if let Ok(user) = Ledger::user() {
            let r = sweep_test_data_dirs(&test_base(), &user, &mut delete_profile);
            if !r.deleted.is_empty() || r.dirs_removed > 0 || !r.failed.is_empty() {
                eprintln!(
                    "andruna test sweep: {} leaked profiles deleted, {} test directories removed, {} failed ({:.0} ms)",
                    r.deleted.len(),
                    r.dirs_removed,
                    r.failed.len(),
                    r.ms
                );
            }
        }
    });
    test_process_dir().join(tag)
}

/// Sweeps the test directories under `base` (named `<pid>-<start>`, holding
/// [`TEST_MARKER`]) whose owning test process no longer runs: every data
/// directory in one loses its profiles ([`remove_all`]), then the
/// directory is removed. Then the profiles of user ledger entries under
/// `base` whose data directory is gone are deleted.
pub fn sweep_test_data_dirs(base: &Path, user: &Ledger, delete: DeleteProfile<'_>) -> Report {
    let started = Instant::now();
    let mut report = Report::default();
    if let Ok(rd) = std::fs::read_dir(base) {
        for d in rd.flatten() {
            let name = d.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some((pid, start)) = owner_of(name) else {
                continue;
            };
            let dir = d.path();
            if !dir.join(TEST_MARKER).is_file() || owner_alive(pid, start) {
                continue;
            }
            let mut clean = true;
            for sub in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                if sub.path().is_dir() {
                    let r = remove_all(&sub.path(), user, delete);
                    clean &= r.failed.is_empty();
                    report.merge(r);
                }
            }
            if clean && std::fs::remove_dir_all(&dir).is_ok() {
                report.dirs_removed += 1;
            }
        }
    }
    let base_key = format!("{}\\", path_key(base));
    let r = reconcile(
        user,
        None,
        GRACE,
        &|e| {
            path_key(&e.data_dir).starts_with(&base_key) && dir_state(&e.data_dir) == DirState::Gone
        },
        delete,
    );
    report.merge(r);
    report.ms = started.elapsed().as_secs_f64() * 1000.0;
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("andruna-ledger-unit-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn entry(profile_byte: u8, data_dir: &Path) -> Entry {
        Entry {
            profile: format!("Andruna.{}", format!("{profile_byte:02x}").repeat(16)),
            package: "com.example.app".into(),
            created_ms: 1_000,
            data_dir: data_dir.to_path_buf(),
        }
    }

    #[test]
    fn entries_round_trip_and_are_atomic_files() {
        let d = temp("roundtrip");
        let l = Ledger::at(d.join("ledger"));
        assert!(l.entries().unwrap().is_empty());
        let a = entry(0xaa, &d);
        let b = entry(0xbb, &d);
        l.record(&a).unwrap();
        l.record(&b).unwrap();
        assert!(l.contains(&a.profile));
        assert_eq!(l.entries().unwrap(), vec![a.clone(), b.clone()]);
        // Replacing an entry keeps one file.
        let mut a2 = a.clone();
        a2.created_ms = 2_000;
        l.record(&a2).unwrap();
        assert_eq!(l.entries().unwrap(), vec![a2, b.clone()]);
        // No temporary file is left.
        let names: Vec<_> = std::fs::read_dir(l.dir())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert!(names.iter().all(|n| n.ends_with(".entry")), "{names:?}");
        l.remove(&a.profile).unwrap();
        l.remove(&a.profile).unwrap();
        assert_eq!(l.entries().unwrap(), vec![b]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn invalid_entries_are_refused_and_skipped() {
        let d = temp("invalid");
        let l = Ledger::at(&d);
        let mut bad = entry(0x11, &d);
        bad.profile = r"..\evil".into();
        assert!(l.record(&bad).is_err());
        // A partial file, a file whose name differs from its profile, and
        // a relative data directory are not entries.
        std::fs::write(
            d.join("Andruna.00000000000000000000000000000000.entry"),
            "profile=Andruna.00000000000000000000000000000000\n",
        )
        .unwrap();
        let other = entry(0x22, &d);
        std::fs::write(
            d.join(format!("{}.entry", entry(0x33, &d).profile)),
            other.to_text(),
        )
        .unwrap();
        std::fs::write(
            d.join(format!("{}.entry", entry(0x44, &d).profile)),
            entry(0x44, Path::new(r"relative\dir")).to_text(),
        )
        .unwrap();
        assert!(l.entries().unwrap().is_empty());
        assert!(!is_profile_name("Andruna.ABCDEF00000000000000000000000000"));
        assert!(!is_profile_name("Other.00000000000000000000000000000000"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn decisions() {
        let d = Path::new(r"C:\x");
        let e = entry(0x55, d);
        let installed = Live::Known([e.profile.clone()].into_iter().collect());
        let empty = Live::Known(HashSet::new());
        let later = e.created_ms + GRACE.as_millis() as u64 + 1;
        assert_eq!(
            decide(&e, later, GRACE, DirState::Gone, &empty),
            Decision::Delete(Delete::DataDirGone)
        );
        // Gone is gone, however recent.
        assert_eq!(
            decide(&e, e.created_ms, GRACE, DirState::Gone, &empty),
            Decision::Delete(Delete::DataDirGone)
        );
        assert_eq!(
            decide(&e, later, GRACE, DirState::Exists, &installed),
            Decision::Keep(Keep::Installed)
        );
        assert_eq!(
            decide(&e, later, GRACE, DirState::Exists, &empty),
            Decision::Delete(Delete::NotInstalled)
        );
        assert_eq!(
            decide(&e, e.created_ms + 5, GRACE, DirState::Exists, &empty),
            Decision::Keep(Keep::Recent)
        );
        assert_eq!(
            decide(
                &e,
                later,
                GRACE,
                DirState::Exists,
                &Live::Unknown("bad".into())
            ),
            Decision::Keep(Keep::Unreadable)
        );
        assert_eq!(
            decide(&e, later, GRACE, DirState::VolumeMissing, &empty),
            Decision::Keep(Keep::VolumeMissing)
        );
    }

    #[test]
    fn missing_volumes_are_not_gone() {
        let d = temp("volume");
        assert_eq!(dir_state(&d), DirState::Exists);
        assert_eq!(dir_state(&d.join("nope")), DirState::Gone);
        // A drive letter that is not mounted (the first free one from Z
        // down; skipped when every letter is used).
        if let Some(free) = ('D'..='Z')
            .rev()
            .map(|c| format!("{c}:\\"))
            .find(|r| !Path::new(r).exists())
        {
            assert_eq!(
                dir_state(&Path::new(&free).join("Andruna")),
                DirState::VolumeMissing
            );
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A data directory with `package` installed (a hand-installed record).
    fn data_root(d: &Path, package: &str, salt: &Salt) -> PathBuf {
        let root = d.join(format!("root-{package}"));
        std::fs::create_dir_all(root.join(r"system\packages")).unwrap();
        std::fs::write(
            root.join(format!(r"system\packages\{package}.txt")),
            format!("salt={}\n", salt.as_str()),
        )
        .unwrap();
        root
    }

    fn rec(l: &Ledger, package: &str, salt: &Salt, root: &Path, old: bool) -> Entry {
        let mut e = Entry::new(&profile_name(package, salt).unwrap(), package, root);
        if old {
            e.created_ms -= GRACE.as_millis() as u64 + 1;
        }
        l.record(&e).unwrap();
        Ledger::local(root).record(&e).unwrap();
        e
    }

    #[test]
    fn reconcile_deletes_only_ledger_profiles_that_lost_their_package_or_directory() {
        let d = temp("reconcile");
        let user = Ledger::at(d.join("user"));
        let s1 = Salt::parse("00112233445566778899aabbccddeeff").unwrap();
        let s2 = Salt::parse("ffeeddccbbaa99887766554433221100").unwrap();
        // Installed and recorded: kept.
        let live_root = data_root(&d, "com.example.kept", &s1);
        let kept = rec(&user, "com.example.kept", &s1, &live_root, true);
        // Recorded in a directory that then was deleted: deleted.
        let gone_root = data_root(&d, "com.example.gone", &s1);
        let gone = rec(&user, "com.example.gone", &s1, &gone_root, false);
        std::fs::remove_dir_all(&gone_root).unwrap();
        // Recorded, then the package was removed without its profile (an
        // older salt): deleted once old, kept while recent.
        let stale = rec(&user, "com.example.kept", &s2, &live_root, true);
        let fresh = rec(&user, "com.example.fresh", &s2, &live_root, false);
        // A profile of an installed package that no ledger names, in a
        // directory that does not exist either: never seen.
        let unknown = profile_name("com.example.unknown", &s2).unwrap();

        let mut deleted = Vec::new();
        let r = reconcile(&user, None, GRACE, &|_| true, &mut |n: &str| {
            deleted.push(n.to_string());
            Ok(())
        });
        deleted.sort();
        let mut want = vec![gone.profile.clone(), stale.profile.clone()];
        want.sort();
        assert_eq!(deleted, want);
        assert!(!deleted.contains(&unknown));
        assert_eq!(r.kept, 2);
        assert_eq!(r.failed.len(), 0);
        let left: Vec<_> = user
            .entries()
            .unwrap()
            .into_iter()
            .map(|e| e.profile)
            .collect();
        let mut want_left = vec![kept.profile.clone(), fresh.profile.clone()];
        want_left.sort();
        assert_eq!(left, want_left);
        // The data directory's own ledger lost the stale entry too.
        assert!(!Ledger::local(&live_root).contains(&stale.profile));
        assert!(Ledger::local(&live_root).contains(&kept.profile));

        // A failed delete keeps the entry for the next reconcile.
        std::fs::remove_dir_all(&live_root).unwrap();
        let r = reconcile(&user, None, GRACE, &|_| true, &mut |_: &str| {
            Err(io::Error::other("busy"))
        });
        assert_eq!(r.failed.len(), 2);
        assert_eq!(user.entries().unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn an_isolated_process_keeps_its_profile_while_it_runs() {
        let d = temp("isolated");
        let user = Ledger::at(d.join("user"));
        let own = Salt::parse("00112233445566778899aabbccddeeff").unwrap();
        let run = Salt::parse("ffeeddccbbaa99887766554433221100").unwrap();
        let root = data_root(&d, "com.example.a", &own);
        let e = rec(&user, "com.example.a", &run, &root, true);
        let folder = root.join(crate::apps::isolated::FOLDER).join(&e.profile);
        std::fs::create_dir_all(&folder).unwrap();
        let r = reconcile(&user, None, GRACE, &|_| true, &mut |_: &str| {
            panic!("nothing may be deleted")
        });
        assert_eq!(r.kept, 1);
        std::fs::remove_dir(&folder).unwrap();
        let r = reconcile(&user, None, GRACE, &|_| true, &mut |_: &str| Ok(()));
        assert_eq!(r.deleted.len(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn an_unreadable_directory_keeps_its_profiles() {
        let d = temp("unreadable");
        let user = Ledger::at(d.join("user"));
        let s = Salt::parse("00112233445566778899aabbccddeeff").unwrap();
        let root = data_root(&d, "com.example.a", &s);
        let mut e = rec(&user, "com.example.b", &s, &root, true);
        std::fs::write(root.join(r"system\packages.json"), "{ not json").unwrap();
        let r = reconcile(&user, None, GRACE, &|_| true, &mut |_: &str| {
            panic!("nothing may be deleted")
        });
        assert_eq!((r.kept, r.deleted.len()), (1, 0));
        // The local ledger mirrors into the user's ledger again, with
        // where the directory is now.
        user.remove(&e.profile).unwrap();
        let _ = reconcile(
            &user,
            Some((&root, &Ledger::local(&root))),
            GRACE,
            &|_| true,
            &mut |_: &str| panic!("nothing may be deleted"),
        );
        e.data_dir = std::path::absolute(&root).unwrap();
        assert_eq!(user.entries().unwrap(), vec![e]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn remove_all_takes_every_profile_of_one_directory() {
        let d = temp("removeall");
        let user = Ledger::at(d.join("user"));
        let s1 = Salt::parse("00112233445566778899aabbccddeeff").unwrap();
        let s2 = Salt::parse("ffeeddccbbaa99887766554433221100").unwrap();
        let root = data_root(&d, "com.example.a", &s1);
        std::fs::write(root.join(r"system\android.salt"), s2.as_str()).unwrap();
        // Recorded in both ledgers, recorded only in the user's, and the
        // installed packages made before ledgers existed.
        let a = rec(&user, "com.example.old", &s1, &root, false);
        let mut b = Entry::new(
            &profile_name("com.example.b", &s2).unwrap(),
            "com.example.b",
            &root,
        );
        b.data_dir = PathBuf::from(root.to_string_lossy().to_uppercase() + "\\");
        user.record(&b).unwrap();
        // Another directory's entry stays.
        let other_root = data_root(&d, "com.example.other", &s1);
        let other = rec(&user, "com.example.other", &s2, &other_root, false);

        let mut deleted = Vec::new();
        let r = remove_all(&root, &user, &mut |n: &str| {
            deleted.push(n.to_string());
            Ok(())
        });
        deleted.sort();
        let mut want = vec![
            a.profile,
            b.profile,
            profile_name("com.example.a", &s1).unwrap(),
            profile_name("android", &s2).unwrap(),
        ];
        want.sort();
        assert_eq!(deleted, want);
        assert_eq!(r.failed.len(), 0);
        assert_eq!(
            user.entries()
                .unwrap()
                .into_iter()
                .map(|e| e.profile)
                .collect::<Vec<_>>(),
            vec![other.profile]
        );
        assert!(Ledger::local(&root).entries().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn test_dirs_of_dead_processes_are_swept() {
        let d = temp("sweep");
        let base = d.join("base");
        let user = Ledger::at(d.join("user"));
        let s = Salt::parse("00112233445566778899aabbccddeeff").unwrap();
        // pid 4 is System, never a test process of ours: its start time
        // cannot match a made-up tag, so it counts as gone.
        let dead_dir = base.join("4-0");
        std::fs::create_dir_all(&dead_dir).unwrap();
        std::fs::write(dead_dir.join(TEST_MARKER), "").unwrap();
        let dead = data_root(&dead_dir, "com.example.dead", &s);
        // A dead owner's directory without the marker is not ours.
        let unmarked = base.join("8-0");
        let unmarked_root = {
            std::fs::create_dir_all(&unmarked).unwrap();
            data_root(&unmarked, "com.example.unmarked", &s)
        };
        let unmarked_entry = rec(&user, "com.example.unmarked", &s, &unmarked_root, false);
        let dead_entry = rec(&user, "com.example.dead", &s, &dead, false);
        // This process's own directory is alive.
        let me = win::process_start_time(std::process::id())
            .unwrap()
            .unwrap();
        let mine = base.join(format!("{}-{}", std::process::id(), start_tag(me)));
        let mine_root = {
            std::fs::create_dir_all(&mine).unwrap();
            std::fs::write(mine.join(TEST_MARKER), "").unwrap();
            data_root(&mine, "com.example.mine", &s)
        };
        let mine_entry = rec(&user, "com.example.mine", &s, &mine_root, false);
        // Outside the base: not a test directory, never swept.
        let outside = data_root(&d, "com.example.outside", &s);
        let outside_entry = rec(&user, "com.example.outside", &s, &outside, false);
        std::fs::remove_dir_all(&outside).unwrap();

        let mut deleted = Vec::new();
        let r = sweep_test_data_dirs(&base, &user, &mut |n: &str| {
            deleted.push(n.to_string());
            Ok(())
        });
        assert_eq!(deleted, vec![dead_entry.profile.clone()]);
        assert_eq!(r.dirs_removed, 1);
        assert!(!dead_dir.exists());
        assert!(mine.exists() && unmarked.exists());
        assert!(user.contains(&unmarked_entry.profile));
        let left: Vec<_> = user
            .entries()
            .unwrap()
            .into_iter()
            .map(|e| e.profile)
            .collect();
        assert!(left.contains(&mine_entry.profile) && left.contains(&outside_entry.profile));
        assert!(!left.contains(&dead_entry.profile));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn test_dir_names() {
        assert_eq!(owner_of("123-abc"), Some((123, "abc")));
        assert_eq!(owner_of("123-abc-tag"), None);
        assert_eq!(owner_of("x-abc"), None);
        let p = test_data_dir("unit");
        assert!(p.parent().unwrap().join(TEST_MARKER).is_file());
        let name = p
            .parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let (pid, start) = owner_of(&name).unwrap();
        assert_eq!(pid, std::process::id());
        assert!(owner_alive(pid, start));
        assert!(p.starts_with(test_base()));
    }
}
