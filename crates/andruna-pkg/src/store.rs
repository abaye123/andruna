//! The per-user package store: install, update, uninstall, inspection.
//!
//! Layout under the data root (`%LOCALAPPDATA%\Andruna`):
//!
//! | Path | Contents |
//! | --- | --- |
//! | `system\packages.json` | The package database ([`crate::db`]) |
//! | `app\<package>\` | `base.apk`, `split_<name>.apk`, `lib\<abi>\*.so`, `oat\<isa>\base.odex`, `icon.ico`, `icon.png`, `starting-window.txt` and `splash-icon.ico` ([`crate::theme`]) |
//! | `data\<package>\` | The app's private data (the guest's `/`); an XAPK's expansion files in `storage\emulated\0\Android\obb\<package>\` |
//! | `cache\inspect\` | Icons of inspected (not installed) APKs |
//!
//! An install builds the complete package directory in
//! `app\.staging-<random>\` from copies of the given files (so the files
//! verified are the files installed), then swaps it in and records it; any
//! failure before the record is written rolls back, and an update restores
//! the previous version, also when the process ends in the middle
//! ([`crate::transaction`]); several packages of one install are recorded
//! together or not at all. Installs and uninstalls are serialized. An
//! install reports its progress and can be cancelled until it registers
//! the package ([`crate::progress`]); a cancel is a failure like any
//! other and rolls back the same way.
//!
//! The swap moves files, never directories: the previous version's files
//! go to `app\.old-<random>\`, the new ones from staging into
//! `app\<package>\`, which keeps its name ([`crate::tree`] says why: the
//! rename of a directory of fresh files can block for a minute).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::apk::{self, ApkSet, ParsedApk};
use crate::arsc::ResTable;
use crate::bundle::{self, DeviceSpec, StagedObb};
use crate::compile::{Compiler, Outcome};
use crate::db::{Database, Launcher, PackageRecord};
use crate::desktop::{Desktop, JumpItem, LauncherShortcut};
use crate::error::{Code, Error, Result};
use crate::hooks::{InstallHooks, InstalledPackage};
use crate::progress::{self, InstallObserver, NoObserver, Progress, Step, Tracker};
use crate::sys::{self, MappedFile};
use crate::transaction::{self, Journal};
use crate::tree::{self, Moves};
use crate::zip::{self, Archive};
use crate::{icon, manifest};

/// How the store is set up.
pub struct StoreConfig {
    /// The data root (`%LOCALAPPDATA%\Andruna`).
    pub root: PathBuf,
    pub compiler: Compiler,
    /// Start menu and "Installed apps" integration; `None` writes none.
    pub desktop: Option<Desktop>,
    pub hooks: Arc<dyn InstallHooks>,
    /// ABIs this PC runs, most preferred first ([`apk::supported_abis`]).
    pub abis: Vec<String>,
    /// The user's UI locale tag (`he-IL`), for shortcut names.
    pub ui_locale: String,
    /// The display density (`densityDpi`) a bundle's variant is chosen
    /// for; `None`: the primary monitor's at each install.
    pub density_dpi: Option<u32>,
    /// The features the PC declares (ADR 0138), for a bundle's modules
    /// that require one.
    pub features: Vec<String>,
    /// The ART root whose `framework/framework-res.apk` resolves the
    /// platform themes apps inherit from (ADR 0165); the compiler's ART
    /// root when `None`.
    pub framework_root: Option<PathBuf>,
    /// How long an update waits for another program (a virus scanner, a
    /// preview in Explorer) to let go of the installed version's files
    /// before it gives up ([`HELD_FILES`]).
    pub held_files_wait: Duration,
}

impl StoreConfig {
    /// A configuration for `root` without desktop integration or compiler.
    pub fn new(root: PathBuf) -> Self {
        Self {
            compiler: Compiler {
                app_exe: None,
                art_root: None,
                scratch: root.join("cache").join("dex2oat"),
                timeout: Duration::from_secs(600),
            },
            root,
            desktop: None,
            hooks: Arc::new(crate::hooks::NoHooks),
            abis: apk::supported_abis(),
            ui_locale: "en".into(),
            density_dpi: None,
            features: Vec::new(),
            framework_root: None,
            held_files_wait: Duration::from_secs(30),
        }
    }

    /// The PC as a device, for choosing what a bundle installs
    /// ([`bundle::select`]). Density: `densityDpi = dpi * 160 / 96`, as
    /// apps see it (ADR 0031).
    pub fn device(&self) -> DeviceSpec {
        let density = self
            .density_dpi
            .unwrap_or_else(|| (sys::primary_monitor_dpi() * 160 + 48) / 96);
        DeviceSpec {
            abis: self.abis.clone(),
            sdk: crate::PLATFORM_SDK,
            density,
            features: self.features.clone(),
        }
    }
}

/// One package of an install by an app ([`Store::install_parts`]): what a
/// `PackageInstaller` session holds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InstallPart {
    /// The files given: APKs or bundles.
    pub paths: Vec<PathBuf>,
    /// The package it is for; files of another one are refused. `None`: the
    /// one the files are of.
    pub package: Option<String>,
    /// Adds to the installed version of the package
    /// (`MODE_INHERIT_EXISTING`): its APKs stay, except those a given one
    /// replaces and those in `remove`. All must have the installed
    /// version code and signers.
    pub inherit: bool,
    /// Names of installed splits the new version does not have.
    pub remove: Vec<String>,
    /// The version code of the kept data ([`Store::newer_data`]) the user
    /// agreed to delete for this install; data of another version is not.
    pub delete_data_of: Option<u64>,
}

impl InstallPart {
    /// A whole app in `paths`.
    pub fn full(paths: &[PathBuf]) -> Self {
        Self {
            paths: paths.to_vec(),
            ..Self::default()
        }
    }
}

/// A package ready to be put in place ([`Store::prepare`]).
struct Prepared<'a> {
    old: Option<PackageRecord>,
    rec: PackageRecord,
    staging: PathBuf,
    obb_staging: PathBuf,
    obbs: Vec<StagedObb>,
    compile: Outcome,
    warnings: Vec<String>,
    timings: Timings,
    /// [`InstallPart::delete_data_of`].
    delete_data_of: Option<u64>,
    _replacing: Replacing<'a>,
}

/// The version whose data the user kept when it was removed.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct KeptData {
    pub version_code: u64,
    pub version_name: String,
}

/// What [`Store::inspect`] reports.
#[derive(Clone, Debug)]
pub struct Inspection {
    pub set: ApkSet,
    pub label: String,
    /// A 256 px PNG of the icon in `cache\inspect\`.
    pub icon_png: Option<PathBuf>,
    pub installed_version_code: Option<u64>,
    /// Data of a newer version the user kept: the install is refused unless
    /// it is deleted ([`InstallPart::delete_data_of`]).
    pub newer_data: Option<KeptData>,
    /// The activities a browser may open with a link (ADR 0199).
    pub links: Vec<crate::links::LinkActivity>,
}

/// What [`Store::install`] reports.
#[derive(Clone, Debug)]
pub struct InstallReport {
    pub record: PackageRecord,
    pub updated: bool,
    pub compile: Outcome,
    pub shortcuts: usize,
    /// Expansion (OBB) files placed in the app's `Android/obb/<package>/`.
    pub obbs: usize,
    /// Non-fatal problems (icon, shortcuts, uninstall entry).
    pub warnings: Vec<String>,
    /// How long each step of the install took, in order.
    pub timings: Timings,
}

/// The duration of each install step, for the log.
#[derive(Clone, Debug, Default)]
pub struct Timings {
    pub steps: Vec<(&'static str, Duration)>,
    last: Option<Instant>,
}

impl Timings {
    fn start() -> Self {
        Self {
            steps: Vec::new(),
            last: Some(Instant::now()),
        }
    }

    /// Records the time since the previous mark as step `name`.
    fn mark(&mut self, name: &'static str) {
        let now = Instant::now();
        let since = self.last.map(|l| now - l).unwrap_or_default();
        self.steps.push((name, since));
        self.last = Some(now);
    }

    /// The whole install.
    pub fn total(&self) -> Duration {
        self.steps.iter().map(|(_, d)| *d).sum()
    }

    /// `stage=1.2 parse=30.4 ...` in milliseconds.
    pub fn summary(&self) -> String {
        self.steps
            .iter()
            .map(|(n, d)| format!("{n}={:.1}", d.as_secs_f64() * 1000.0))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

pub struct Store {
    cfg: StoreConfig,
    db: Database,
    /// Held while the files of a package are replaced or removed: one
    /// install, update, uninstall or recompile at a time. Reading the
    /// packages does not need it.
    files: Mutex<()>,
    /// The packages whose files those are; `settled` tells when one ends.
    replacing: Mutex<Vec<String>>,
    settled: Condvar,
    /// Held while a shortcut on the desktop is made or removed.
    on_desktop: Mutex<()>,
    /// The framework's resource table, read at the first install.
    framework: std::sync::OnceLock<Option<ResTable>>,
}

/// The end of [`Store::replace_files`] or [`Store::hold_starts`].
pub struct Replacing<'a>(&'a Store, String);

/// A package nothing changes until this is dropped ([`Store::hold`]).
pub struct Hold<'a> {
    _replacing: Replacing<'a>,
    /// The package's record, which stays as it is as well, except for the
    /// user's answers for permissions.
    pub record: PackageRecord,
}

impl Drop for Replacing<'_> {
    fn drop(&mut self) {
        let mut all = self.0.replacing();
        // One entry: another change of the package may go on.
        if let Some(i) = all.iter().position(|p| *p == self.1) {
            all.swap_remove(i);
        }
        drop(all);
        self.0.settled.notify_all();
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn random_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    if sys::random_bytes(&mut b).is_err() {
        // Not for secrecy here (directory names); the time is unique enough.
        b = now_ms()
            .to_le_bytes()
            .iter()
            .cycle()
            .take(n)
            .copied()
            .collect();
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn io_err(what: &Path) -> impl Fn(std::io::Error) -> Error + '_ {
    move |e| Error::new(Code::Io, format!("{}: {e}", what.display()))
}

fn dir_size(p: &Path) -> u64 {
    let mut total = 0;
    if let Ok(rd) = std::fs::read_dir(p) {
        for e in rd.flatten() {
            match e.file_type() {
                Ok(t) if t.is_dir() => total += dir_size(&e.path()),
                Ok(_) => total += e.metadata().map(|m| m.len()).unwrap_or(0),
                Err(_) => {}
            }
        }
    }
    total
}

/// Removes a directory tree, first moving its files aside so that a
/// partial delete never leaves a half package under its real name. Files
/// are moved one by one, not the directory ([`crate::tree`]). Files that
/// another program holds are waited for until `until`, and stay then.
fn remove_tree(p: &Path, until: Instant) {
    match std::fs::symlink_metadata(p) {
        Err(_) => return,
        // An app can make a link of its data directory: the link goes, not
        // what it leads to.
        Ok(m) if m.is_symlink() => {
            let _ = std::fs::remove_dir(p);
            return;
        }
        Ok(_) => {}
    }
    let trash = p.with_file_name(format!(".trash-{}", random_hex(8)));
    // What cannot be moved is deleted in place.
    let _ = Moves::new().move_tree_around_held(p, &trash, until);
    let _ = std::fs::remove_dir_all(&trash);
    let _ = std::fs::remove_dir_all(p);
    if p.exists() {
        tree::remove_empty_dirs(p);
    }
}

/// Removes the directory of an uninstalled package, whose files are gone.
/// One that another program holds (a terminal in it) stays, empty but for
/// [`REMOVED_MARKER`]: without that it counts as an installed package's. An
/// install moves the marker out with the previous files.
fn remove_app_dir(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
    if dir.exists() {
        let _ = std::fs::write(dir.join(REMOVED_MARKER), b"");
    }
}

/// The OBB directory of `package` in its data directory (the guest's
/// `/storage/emulated/0/Android/obb/<package>`).
pub fn obb_dir(data_dir: &Path, package: &str) -> PathBuf {
    data_dir
        .join("storage")
        .join("emulated")
        .join("0")
        .join("Android")
        .join("obb")
        .join(package)
}

/// The file an installed split is kept in.
fn split_file(split: &str) -> String {
    let safe: String = split
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("split_{safe}.apk")
}

/// The report of an install of one package.
fn only(reports: Vec<InstallReport>) -> Result<InstallReport> {
    let mut r = reports.into_iter();
    r.next()
        .ok_or_else(|| Error::new(Code::InvalidSplits, "no APK was given"))
}

/// Labels, icon and activity labels from the base APK's resources, and
/// the starting window's look (ADR 0165).
struct Presentation {
    labels: Vec<(String, String)>,
    activity_labels: Vec<Vec<(String, String)>>,
    icon: std::result::Result<icon::Icon, String>,
    starting: crate::theme::StartingWindow,
    splash_icon: Option<icon::Icon>,
    links: Vec<crate::links::LinkActivity>,
    verify_hosts: Vec<String>,
}

fn presentation(base: &ParsedApk, framework: Option<&ResTable>) -> Result<Presentation> {
    let map = MappedFile::open(&base.path).map_err(io_err(&base.path))?;
    let a = Archive::parse(&map)?;
    let table = match a.find("resources.arsc") {
        Some(e) => Some(ResTable::parse(&a.read(e)?)?),
        None => None,
    };
    let m = &base.manifest;
    let labels = apk::labels(table.as_ref(), m.label.as_ref());
    let activity_labels = m
        .launcher_activities()
        .map(|act| apk::labels(table.as_ref(), act.label.as_ref()))
        .collect();
    let icon = match m.icon.or(m.round_icon) {
        Some(id) => icon::render(&a, table.as_ref(), id),
        None => Err("the manifest names no icon".into()),
    };
    let theme = crate::theme::launcher_theme(m);
    let (light, night) = crate::theme::resolve(table.as_ref(), framework, theme, m.target_sdk);
    let splash_icon = crate::theme::splash_icon(table.as_ref(), framework, theme)
        .and_then(|id| icon::render(&a, table.as_ref(), id).ok());
    Ok(Presentation {
        starting: crate::theme::StartingWindow {
            light,
            night,
            labels: labels.clone(),
        },
        labels,
        activity_labels,
        icon,
        splash_icon,
        links: crate::links::link_activities(m, table.as_ref()),
        verify_hosts: crate::links::verify_hosts(m, table.as_ref()),
    })
}

/// The file an uninstall leaves in `app\<package>\` when another program
/// holds some of its files open: the package is gone, and the directory
/// waits to be removed ([`Store::finish_removals`]). Until then the
/// package name is reserved: an install of it is refused.
pub const REMOVED_MARKER: &str = ".removed";

/// Before the package's name: the file beside its data directory that says
/// the data is to be deleted. It is there from before the package goes until
/// the data is gone. The app cannot reach it. Of an installed package it
/// says nothing: that uninstall did not happen.
///
/// It lists the files ([`tree::Listing`]). An older Andruna does not know
/// it: when there are others, or one was written since, the package was
/// installed again there, the data is what the user kept of it, and nothing
/// is deleted.
const REMOVED_DATA: &str = ".removed-";

/// The prefix of the file next to an uninstalled package's kept data that
/// says which version it is of ([`KeptData`]). It counts only while the
/// package is not installed and there is data; data without it was kept by
/// an older Andruna, and may be of any version.
const KEPT_DATA: &str = ".kept-";

/// How long the files of a directory that is removed are waited for while
/// another program holds some of them.
const HELD_WAIT: Duration = Duration::from_secs(3);

/// The phrase of the error when another program holds a package's files
/// open (sysd reports it as busy).
pub const HELD_FILES: &str = "held open by another program";

/// Writes `file` next to the data directories, whole or not at all.
fn write_whole(file: &Path, bytes: &[u8]) -> std::io::Result<()> {
    // One that a crash leaves goes with the trash.
    let new = file.with_file_name(format!(".trash-{}", random_hex(8)));
    let done = std::fs::File::create(&new)
        .and_then(|mut f| {
            std::io::Write::write_all(&mut f, bytes)?;
            f.sync_all()
        })
        .and_then(|()| tree::rename_file(&new, file));
    if done.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    done
}

/// The error for `what` whose files below `dir` (`held`, relative to it)
/// another program holds, naming the programs when Windows tells.
fn held_error(what: &str, dir: &Path, held: &[PathBuf]) -> Error {
    let paths: Vec<PathBuf> = held.iter().map(|r| dir.join(r)).collect();
    let refs: Vec<&Path> = paths.iter().map(|p| p.as_path()).collect();
    let holders = sys::file_holders(&refs);
    let by = if holders.is_empty() {
        String::new()
    } else {
        format!(" ({})", holders.join(", "))
    };
    Error::new(
        Code::Io,
        format!(
            "{what}: {} file(s) are {HELD_FILES}{by}, for example {}; try again once it closes them",
            held.len(),
            paths
                .first()
                .map(|p| p.display().to_string())
                .unwrap_or_default()
        ),
    )
}

/// The app's icon as a 256 px PNG, in its directory.
pub const ICON_PNG: &str = "icon.png";

/// The framework's resource table (`framework-res.apk` of the ART root),
/// for themes that inherit from the platform's.
fn framework_table(art_root: Option<PathBuf>) -> Option<ResTable> {
    let apk = art_root?.join("framework").join("framework-res.apk");
    let map = MappedFile::open(&apk).ok()?;
    let a = Archive::parse(&map).ok()?;
    ResTable::parse(&a.read(a.find("resources.arsc")?).ok()?).ok()
}

/// The file name of a native library entry (`lib/<abi>/x.so`, `prefix`
/// being `lib/<abi>/`).
fn library_name<'a>(e: &'a zip::Entry, prefix: &str) -> Option<&'a str> {
    let file = e.name.strip_prefix(prefix)?;
    (!file.contains('/') && file.ends_with(".so") && zip::is_safe_name(file)).then_some(file)
}

/// The uncompressed bytes of `lib/<abi>/*.so` in `apk`.
fn library_bytes(apk: &Path, abi: &str) -> Result<u64> {
    let map = MappedFile::open(apk).map_err(io_err(apk))?;
    let a = Archive::parse(&map)?;
    let prefix = format!("lib/{abi}/");
    Ok(a.entries()
        .iter()
        .filter(|e| library_name(e, &prefix).is_some())
        .map(|e| e.size)
        .sum())
}

/// Whether the install extracts the native libraries of `abi` to
/// `lib/<instruction set>` (ADR 0112): when the app asks for it
/// (`extractNativeLibs`, true by default), and always for an ABI this PC
/// runs translated (any but the first of `machine_abis`, arm64-v8a on x64).
///
/// Loaders that find libraries in the APK themselves (SoLoader's
/// `<apk>!/lib/<abi>` source, ReLinker) look under the device's first ABI,
/// `Build.SUPPORTED_ABIS[0]`, which is x86_64 here: an arm64 app's
/// libraries left in the APK are then found only by the class loader, and
/// React Native's `libreactnative.so` not at all (issue 111). Extracted,
/// they are in `nativeLibraryDir`, where every loader looks, as on a phone
/// whose first ABI is the app's.
fn extracts_libraries(extract_requested: bool, abi: &str, machine_abis: &[String]) -> bool {
    extract_requested || machine_abis.first().is_some_and(|first| first != abi)
}

/// Extracts `lib/<abi>/*.so` of `apk` into `dir`, each library's bytes
/// reported to `t`.
fn extract_libs(apk: &Path, abi: &str, dir: &Path, t: &mut Tracker<'_>) -> Result<u64> {
    let map = MappedFile::open(apk).map_err(io_err(apk))?;
    let a = Archive::parse(&map)?;
    let prefix = format!("lib/{abi}/");
    let mut n = 0;
    for e in a.entries() {
        let Some(file) = library_name(e, &prefix) else {
            continue;
        };
        std::fs::create_dir_all(dir).map_err(io_err(dir))?;
        let dst = dir.join(file);
        std::fs::write(&dst, a.read(e)?).map_err(io_err(&dst))?;
        n += 1;
        t.advance(e.size)?;
    }
    Ok(n)
}

/// Extracts `lib/<abi>/*.so` of the installed APKs in `app` (`base.apk`
/// and the `split_*.apk` files) into `dir` through a temporary directory
/// next to it; returns the bytes written (0, and no `dir`, when the APKs
/// have no library of `abi`).
fn extract_installed_libs(app: &Path, abi: &str, dir: &Path) -> Result<u64> {
    let mut apks: Vec<PathBuf> = std::fs::read_dir(app)
        .map_err(io_err(app))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            name == "base.apk" || (name.starts_with("split_") && name.ends_with(".apk"))
        })
        .collect();
    apks.sort();
    let mut total = 0;
    for a in &apks {
        total += library_bytes(a, abi)?;
    }
    if total == 0 {
        return Ok(0);
    }
    let mut partial = dir.as_os_str().to_owned();
    partial.push(".partial");
    let partial = PathBuf::from(partial);
    let _ = std::fs::remove_dir_all(&partial);
    let mut t = Tracker::start(&NoObserver, Step::ExtractingLibraries, total)?;
    let written = (|| {
        for a in &apks {
            extract_libs(a, abi, &partial, &mut t)?;
        }
        std::fs::rename(&partial, dir).map_err(io_err(dir))
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_dir_all(&partial);
        return Err(e);
    }
    Ok(total)
}

impl Store {
    pub fn open(cfg: StoreConfig) -> Result<Self> {
        let db = Database::open(&cfg.root.join("system").join("packages.json"))?;
        let store = Self {
            cfg,
            db,
            files: Mutex::new(()),
            replacing: Mutex::new(Vec::new()),
            settled: Condvar::new(),
            on_desktop: Mutex::new(()),
            framework: std::sync::OnceLock::new(),
        };
        store.recover();
        store.finish_removals();
        store.read_missing_declarations()?;
        store.db.update_all(crate::permissions::adopt)?;
        store.extract_missing_translated_libraries()?;
        Ok(store)
    }

    pub fn config(&self) -> &StoreConfig {
        &self.cfg
    }

    fn framework(&self) -> Option<&ResTable> {
        self.framework
            .get_or_init(|| {
                framework_table(
                    self.cfg
                        .framework_root
                        .clone()
                        .or_else(|| self.cfg.compiler.art_root()),
                )
            })
            .as_ref()
    }

    pub fn app_root(&self) -> PathBuf {
        self.cfg.root.join("app")
    }

    pub fn app_dir(&self, package: &str) -> PathBuf {
        self.app_root().join(package)
    }

    /// What an installed package calls its activity (or alias), read from
    /// its APK; `None` when the activity has no label of its own.
    pub fn activity_label(&self, package: &str, activity: &str, locale: &str) -> Option<String> {
        let map = MappedFile::open(&self.app_dir(package).join("base.apk")).ok()?;
        let a = Archive::parse(&map).ok()?;
        let m = manifest::parse(&a.read(a.find("AndroidManifest.xml")?).ok()?).ok()?;
        let label = m
            .activities
            .iter()
            .find(|x| x.name == activity)?
            .label
            .as_ref()?;
        let table = match a.find("resources.arsc") {
            Some(e) => ResTable::parse(&a.read(e).ok()?).ok(),
            None => None,
        };
        apk::label_for(&apk::labels(table.as_ref(), Some(label)), locale)
    }

    pub fn data_dir(&self, package: &str) -> PathBuf {
        self.cfg.root.join("data").join(package)
    }

    fn lock_files(&self) -> MutexGuard<'_, ()> {
        self.files.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// [`Store::lock_files`] for an install: while another install or an
    /// uninstall holds it, [`Step::Waiting`] is reported and a cancel
    /// ends the wait.
    fn lock_observed(&self, observer: &dyn InstallObserver) -> Result<MutexGuard<'_, ()>> {
        let mut reported = false;
        loop {
            match self.files.try_lock() {
                Ok(g) => return Ok(g),
                Err(std::sync::TryLockError::Poisoned(p)) => return Ok(p.into_inner()),
                Err(std::sync::TryLockError::WouldBlock) => {
                    if !reported {
                        reported = true;
                        observer.progress(Progress {
                            step: Step::Waiting,
                            done: 0,
                            total: 0,
                        });
                    }
                    if observer.cancelled() {
                        return Err(progress::cancelled_error());
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }
    }

    fn replacing(&self) -> MutexGuard<'_, Vec<String>> {
        self.replacing.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Marks the files of `package` as being replaced until the answer is
    /// dropped. Called with `files` held, once for a package; an error
    /// ([`Code::Busy`]) while something holds the package ([`Store::hold`]).
    fn replace_files(&self, package: &str) -> Result<Replacing<'_>> {
        let mut g = self.replacing();
        if g.iter().any(|p| p == package) {
            return Err(Error::new(
                Code::Busy,
                format!("the data of {package} is being cleared, saved or put back"),
            ));
        }
        g.push(package.to_string());
        Ok(Replacing(self, package.to_string()))
    }

    /// Keeps the installed `package` as it is until the answer is dropped:
    /// an install, update, uninstall or recompile of it fails with
    /// [`Code::Busy`], and a start of it waits ([`Store::wait_settled`]).
    /// Other packages are not held up. While an install or uninstall goes
    /// on, this fails with [`Code::Busy`] too.
    pub fn hold(&self, package: &str) -> Result<Hold<'_>> {
        let _files = match self.files.try_lock() {
            Ok(g) => g,
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                return Err(Error::new(
                    Code::Busy,
                    "an app is being installed or removed",
                ));
            }
        };
        self.settle_transaction()?;
        let replacing = self.replace_files(package)?;
        let record = self
            .get(package)
            .ok_or_else(|| Error::new(Code::NotInstalled, format!("{package} is not installed")))?;
        Ok(Hold {
            _replacing: replacing,
            record,
        })
    }

    /// Until the answer is dropped, no process of `package` starts, as
    /// during an update: its data is being cleared. A change that began
    /// before goes on, one that comes meanwhile fails with [`Code::Busy`].
    #[must_use]
    pub fn hold_starts(&self, package: &str) -> Replacing<'_> {
        self.replacing().push(package.to_string());
        Replacing(self, package.to_string())
    }

    /// Whether an install, update or uninstall of `package` goes on, or its
    /// starts are held.
    pub fn is_changing(&self, package: &str) -> bool {
        self.replacing().iter().any(|p| p == package)
    }

    /// Waits until no install, update or uninstall of `package` goes on: its
    /// files and its record belong together then. A start of the app waits
    /// here; the changes of other packages do not hold it up.
    pub fn wait_settled(&self, package: &str) {
        let mut g = self.replacing();
        while g.iter().any(|p| p == package) {
            g = self.settled.wait(g).unwrap_or_else(|p| p.into_inner());
        }
    }

    /// Settles an install the last run was cut off in, then removes what
    /// it left. What cannot be settled now keeps its files and its journal
    /// for the next start or install.
    fn recover(&self) {
        let app_root = self.app_root();
        match Journal::read(&app_root) {
            Ok(None) => {}
            Ok(Some(_)) => {
                if self.settle_transaction().is_err() {
                    return;
                }
            }
            Err(e) if e.code == Code::Database => {
                // It says nothing any more. The files it was about stay
                // for a look at them; installs go on.
                let _ = tree::rename_file(
                    &app_root.join(transaction::FILE_NAME),
                    &app_root.join(transaction::DAMAGED_NAME),
                );
            }
            Err(_) => return,
        }
        if !app_root.join(transaction::DAMAGED_NAME).exists() {
            self.clean_leftovers();
        }
    }

    /// Removes staging, trash and old directories a crash left behind.
    /// (Package names never start with a dot.)
    fn clean_leftovers(&self) {
        for root in [self.app_root(), self.cfg.root.join("data")] {
            let Ok(rd) = std::fs::read_dir(root) else {
                continue;
            };
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with(".staging-")
                    || name.starts_with(".trash-")
                    || name.starts_with(".old-")
                {
                    let _ = std::fs::remove_dir_all(e.path());
                }
            }
        }
        let _ = std::fs::remove_dir_all(self.cfg.root.join("cache").join("inspect"));
    }

    /// Removes what uninstalls left behind because another program held
    /// the files open ([`REMOVED_MARKER`]), where it lets go of them now.
    /// Returns the packages whose directories still wait. Done at every
    /// start, which waits for no program, and before an install of such a
    /// package.
    pub fn finish_removals(&self) -> Vec<String> {
        let now = Instant::now();
        let mut waiting = Vec::new();
        let Ok(rd) = std::fs::read_dir(self.app_root()) else {
            return waiting;
        };
        for e in rd.flatten() {
            let package = e.file_name().to_string_lossy().into_owned();
            if manifest::is_valid_package_name(&package) && !self.finish_removal(&package, now) {
                waiting.push(package);
            }
        }
        for e in std::fs::read_dir(self.cfg.root.join("data"))
            .into_iter()
            .flatten()
            .flatten()
        {
            let name = e.file_name().to_string_lossy().into_owned();
            if let Some(package) = name.strip_prefix(REMOVED_DATA)
                && manifest::is_valid_package_name(package)
                && !self.finish_data_removal(package, now)
                && !waiting.iter().any(|w| w == package)
            {
                waiting.push(package.to_string());
            }
        }
        waiting
    }

    fn removed_data_marker(&self, package: &str) -> PathBuf {
        self.data_dir(package)
            .with_file_name(format!("{REMOVED_DATA}{package}"))
    }

    /// Deletes the data of an uninstalled `package` that [`REMOVED_DATA`]
    /// marks, but for files another program holds longer than until `until`;
    /// whether no file is left of it (also when there was nothing to
    /// delete).
    fn finish_data_removal(&self, package: &str, until: Instant) -> bool {
        let marker = self.removed_data_marker(package);
        if !marker.is_file() {
            return true;
        }
        let data = self.data_dir(package);
        if self.get(package).is_none() {
            let left = tree::Listing::of(&data);
            let Ok(text) = std::fs::read(&marker) else {
                return left.is_empty();
            };
            // One that says nothing says nothing of these files.
            let marked: tree::Listing = serde_json::from_slice(&text).unwrap_or_default();
            // Data that stays keeps its note of the version it is of.
            if marked.covers(&left) {
                if !self.remove_marked_data(package, until) {
                    return false;
                }
                let _ = std::fs::remove_file(self.kept_data_file(package));
            }
        }
        let _ = std::fs::remove_file(&marker);
        true
    }

    fn kept_data_file(&self, package: &str) -> PathBuf {
        self.data_dir(package)
            .with_file_name(format!("{KEPT_DATA}{package}"))
    }

    /// The version of the data the user kept of `package`, which is not
    /// installed, when it is newer than `version_code`. Android refuses to
    /// install a version over data of a newer one.
    pub fn newer_data(&self, package: &str, version_code: u64) -> Result<Option<KeptData>> {
        if self.get(package).is_some() {
            return Ok(None);
        }
        let file = self.kept_data_file(package);
        let text = match std::fs::read(&file) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            // Not known is not none.
            Err(e) => return Err(io_err(&file)(e)),
        };
        // It is written whole; one that is damaged all the same says
        // nothing, or no version could be installed ever again.
        let kept = serde_json::from_slice::<KeptData>(&text).ok();
        Ok(kept.filter(|k| {
            k.version_code > version_code && !tree::Listing::of(&self.data_dir(package)).is_empty()
        }))
    }

    /// Whether the kept data of `package` has to be deleted for its version
    /// `version_code`, which the user agreed to for data of `agreed`; an
    /// error without that. A system package takes any data: Andruna needs
    /// it, whatever was kept.
    fn goes_with_kept_data(
        &self,
        package: &str,
        version_code: u64,
        system: bool,
        agreed: Option<u64>,
    ) -> Result<bool> {
        if system {
            return Ok(false);
        }
        let Some(kept) = self.newer_data(package, version_code)? else {
            return Ok(false);
        };
        if agreed == Some(kept.version_code) {
            return Ok(true);
        }
        Err(Error::new(
            Code::KeptDataNewer,
            format!(
                "version code {version_code} is older than the kept data of {package}, which is of {}",
                kept.version_code
            ),
        ))
    }

    /// Deletes the data the user kept of `package`, which is not installed.
    /// What another program holds is an error; the rest of the data is gone
    /// then, and that goes with the next install or start.
    fn delete_kept_data(&self, package: &str, observer: &dyn InstallObserver) -> Result<()> {
        self.mark_data(package).map_err(|e| {
            Error::new(
                Code::Io,
                format!("cannot delete the kept data of {package}: {e}"),
            )
        })?;
        // Before the files: when some stay for now, a later install or start
        // deletes them and tells nobody.
        observer.data_deleted(package);
        let dir = self.data_dir(package);
        if self.finish_data_removal(package, Instant::now() + HELD_WAIT)
            && tree::Listing::of(&dir).is_empty()
        {
            return Ok(());
        }
        Err(held_error(
            &format!("cannot install {package}: some of its kept data remains"),
            &dir,
            &tree::files(&dir).unwrap_or_default(),
        ))
    }

    /// Deletes the data of `package`; whether no file is left. A directory
    /// that is held can be: it is empty.
    fn remove_marked_data(&self, package: &str, until: Instant) -> bool {
        let data = self.data_dir(package);
        remove_tree(&data, until);
        tree::Listing::of(&data).is_empty()
    }

    /// Writes [`REMOVED_DATA`] for `package`, whole or not at all.
    fn mark_data(&self, package: &str) -> std::io::Result<()> {
        let listing = serde_json::to_vec(&tree::Listing::of(&self.data_dir(package)))?;
        write_whole(&self.removed_data_marker(package), &listing)
    }

    /// Writes [`KEPT_DATA`] for the removed package `rec`.
    fn note_kept_data(&self, rec: &PackageRecord) -> std::io::Result<()> {
        if !self.data_dir(&rec.package).is_dir() {
            return Ok(());
        }
        let kept = serde_json::to_vec(&KeptData {
            version_code: rec.version_code,
            version_name: rec.version_name.clone(),
        })?;
        write_whole(&self.kept_data_file(&rec.package), &kept)
    }

    /// [`Store::finish_removals`] for one package directory: whether
    /// no file of an uninstalled `package` is left (also when there was
    /// nothing to remove).
    fn finish_removal(&self, package: &str, until: Instant) -> bool {
        let dir = self.app_dir(package);
        if !dir.join(REMOVED_MARKER).is_file() || self.get(package).is_some() {
            return true;
        }
        let trash = self.app_root().join(format!(".trash-{}", random_hex(8)));
        let mut moves = Moves::new();
        let stayed = moves.move_tree_around_held(&dir, &trash, until);
        moves.commit();
        let _ = std::fs::remove_dir_all(&trash);
        match stayed {
            Ok(s) if s.iter().all(|r| r.as_os_str() == REMOVED_MARKER) => {
                // The marker was moved with the rest, or stayed alone.
                remove_app_dir(&dir);
                true
            }
            _ => {
                tree::remove_empty_dirs(&dir);
                // The marker went to the trash with the files that moved.
                let _ = std::fs::write(dir.join(REMOVED_MARKER), b"");
                false
            }
        }
    }

    /// The compiled code of `package`: `oat\<isa>\base.odex`.
    pub fn odex(&self, package: &str) -> PathBuf {
        self.app_dir(package)
            .join("oat")
            .join(crate::compile::isa())
            .join("base.odex")
    }

    /// Installed packages whose compiled code does not fit the runtime
    /// ([`crate::compile::stale_reason`]), with the reason. None without a
    /// compiler (nothing could be compiled again).
    pub fn stale_code(&self) -> Vec<(String, String)> {
        let Some(root) = self.cfg.compiler.art_root() else {
            return Vec::new();
        };
        self.list()
            .into_iter()
            .filter_map(|r| {
                crate::compile::stale_reason(&self.odex(&r.package), &root)
                    .map(|why| (r.package, why))
            })
            .collect()
    }

    /// Removes the compiled code of `package`: it runs with the JIT until
    /// [`Store::recompile`] writes new code.
    pub fn remove_code(&self, package: &str) -> std::io::Result<()> {
        let _files = self.lock_files();
        let _replacing = self
            .replace_files(package)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::ResourceBusy, e.message))?;
        let oat = self.app_dir(package).join("oat");
        for f in tree::files(&oat)? {
            std::fs::remove_file(oat.join(&f))?;
        }
        tree::remove_empty_dirs(&oat);
        let _ = std::fs::remove_dir(&oat);
        Ok(())
    }

    /// Compiles the installed `package`'s code again: dex2oat writes it
    /// next to a copy of `base.apk` in `app\.staging-<random>\` (as an
    /// install does), then the files replace the package's `oat\`.
    pub fn recompile(&self, package: &str) -> Outcome {
        let dir = self.app_dir(package);
        let base = dir.join("base.apk");
        let Some(before) = self.get(package).filter(|_| base.is_file()) else {
            return Outcome::Failed(format!("{package} is not installed"));
        };
        let staging = self.app_root().join(format!(".staging-{}", random_hex(8)));
        let result = (|| {
            std::fs::create_dir_all(&staging).map_err(|e| e.to_string())?;
            std::fs::copy(&base, staging.join("base.apk")).map_err(|e| e.to_string())?;
            let libs = apk::manifest_of(&base)
                .map(|m| crate::compile::shared_library_jars(&m))
                .map_err(|e| e.to_string())?;
            let out = self.cfg.compiler.compile(&staging.join("base.apk"), &libs);
            if out != Outcome::Compiled {
                return Ok(out);
            }
            let new_oat = staging.join("oat");
            let files = tree::files(&new_oat).map_err(|e| e.to_string())?;
            let _files = self.lock_files();
            // Uninstalled or updated meanwhile: the update compiled its own.
            let same = self.get(package).is_some_and(|r| {
                r.version_code == before.version_code && r.updated_ms == before.updated_ms
            });
            if !same {
                return Ok(Outcome::Failed(format!(
                    "{package} changed while compiling"
                )));
            }
            let replacing = self.replace_files(package).map_err(|e| e.to_string())?;
            let oat = dir.join("oat");
            for f in tree::files(&oat).map_err(|e| e.to_string())? {
                std::fs::remove_file(oat.join(&f)).map_err(|e| e.to_string())?;
            }
            for f in &files {
                let to = oat.join(f);
                if let Some(p) = to.parent() {
                    std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
                }
                tree::rename_file(&new_oat.join(f), &to).map_err(|e| e.to_string())?;
            }
            // The app can start while the record is written.
            drop(replacing);
            self.db
                .update(package, |r| {
                    r.compile = out.as_str().to_string();
                    true
                })
                .map_err(|e| e.to_string())?;
            Ok(out)
        })();
        let _ = std::fs::remove_dir_all(&staging);
        result.unwrap_or_else(Outcome::Failed)
    }

    /// Writes the starting window's look (ADR 0165) of every installed
    /// package that has none (installed before it existed); returns how
    /// many were written. A package whose APK cannot be read is skipped:
    /// its starting window shows the defaults.
    pub fn write_missing_starting_windows(&self) -> usize {
        let mut written = 0;
        for r in self.list() {
            let dir = self.app_dir(&r.package);
            let file = dir.join(crate::theme::FILE_NAME);
            if file.exists() {
                continue;
            }
            let Ok(base) = apk::parse_file(&dir.join("base.apk")) else {
                continue;
            };
            let Ok(pres) = presentation(&base, self.framework()) else {
                continue;
            };
            if let Some(i) = &pres.splash_icon {
                let _ = std::fs::write(dir.join(crate::theme::ICON_FILE_NAME), &i.ico);
            }
            if std::fs::write(&file, pres.starting.format()).is_ok() {
                written += 1;
            }
        }
        written
    }

    /// Reads the permissions that packages installed before they were kept
    /// declare (ADR 0196); everything else in the records, the user's
    /// answers included, stays. A package whose APK cannot be read is tried
    /// again at the next start, and declares nothing until then.
    fn read_missing_declarations(&self) -> Result<()> {
        self.db.update_all(|r| {
            if r.declared.is_some() {
                return false;
            }
            let base = self.app_dir(&r.package).join("base.apk");
            r.declared = apk::declared_permissions(&base).ok();
            r.declared.is_some()
        })
    }

    /// Extracts the native libraries of packages installed before every
    /// translated ABI's libraries were extracted (ADR 0112's amendment,
    /// issue 111): an Andruna up to 0.1.0-alpha.4 left an arm64 app's
    /// libraries in the APK when it declared `extractNativeLibs="false"`,
    /// so after an update its `nativeLibraryDir` still did not exist and
    /// SoLoader still failed until the app was installed again. Each such
    /// package gets `lib\<instruction set>` from its installed APKs, as an
    /// install now writes it. The libraries go to a temporary directory
    /// first, so an interruption leaves nothing a later start would take
    /// for a finished extraction. A package whose APKs cannot be read is
    /// tried again at the next start.
    fn extract_missing_translated_libraries(&self) -> Result<()> {
        self.db.update_all(|r| {
            let Some(abi) = r.abi.clone() else {
                return false;
            };
            if !extracts_libraries(false, &abi, &self.cfg.abis) {
                return false;
            }
            let app = self.app_dir(&r.package);
            let isa = apk::instruction_set(&abi);
            let dir = app.join("lib").join(isa);
            if dir.exists() {
                return false;
            }
            match extract_installed_libs(&app, &abi, &dir) {
                Ok(bytes) => {
                    r.size_bytes += bytes;
                    bytes > 0
                }
                Err(_) => false,
            }
        })
    }

    /// The permissions `package` holds ([`crate::permissions::granted`]).
    pub fn granted(&self, package: &str) -> Vec<String> {
        let db = self.db.packages();
        db.get(package)
            .map(|r| crate::permissions::granted(r, db.registry()))
            .unwrap_or_default()
    }

    /// The permissions `package` requests and does not get, whatever the
    /// user says: its signature does not give them
    /// ([`crate::protection::Registry::allows`]), or the user would have to
    /// be asked with a name that misleads.
    pub fn refused(&self, package: &str) -> Vec<String> {
        let db = self.db.packages();
        db.get(package)
            .map(|r| {
                let unasked = |p: &str| {
                    crate::permissions::asks_at_runtime(r)
                        && crate::permissions::runtime(p).is_none()
                        && db.registry().declared_dangerous(p)
                        && !crate::protection::can_be_shown(p)
                };
                let refused = |p: &&String| !db.registry().allows(r, p) || unasked(p);
                r.permissions.iter().filter(refused).cloned().collect()
            })
            .unwrap_or_default()
    }

    /// The permissions `package` requests that other packages (or itself)
    /// declare as `dangerous`: the user is asked for each
    /// ([`crate::protection::Registry::declared_dangerous`]). One whose
    /// name would mislead in that question is not asked for, nor held
    /// ([`Store::refused`]).
    pub fn declared_dangerous(&self, package: &str) -> Vec<String> {
        let db = self.db.packages();
        db.get(package)
            .map(|r| {
                let asked = |p: &&String| {
                    db.registry().declared_dangerous(p) && crate::protection::can_be_shown(p)
                };
                r.permissions.iter().filter(asked).cloned().collect()
            })
            .unwrap_or_default()
    }

    /// Records the link activities (ADR 0199), [`crate::permissions::rings`],
    /// the account services ([`crate::accounts`]) and the permissions ([`crate::permissions::RULES`]) of every package
    /// installed before they were recorded as they are now; returns how many. A package whose APK
    /// cannot be read is tried again at the next start.
    pub fn write_missing_links(&self) -> usize {
        let mut written = 0;
        let missing = |r: &PackageRecord| {
            r.links.is_none()
                || r.verify_hosts.is_none()
                || r.rings.is_none()
                || r.accounts.is_none()
                || r.rules < crate::permissions::RULES
        };
        for r in self.list().into_iter().filter(missing) {
            let Ok(read) = crate::links::of_apk(&self.app_dir(&r.package).join("base.apk")) else {
                continue;
            };
            let base = self.app_dir(&r.package).join("base.apk");
            let Ok(mut accounts) = crate::accounts::of_apk(&base) else {
                continue;
            };
            accounts.keep_since(None, r.installed_ms);
            let mut same = false;
            let put = self.db.update(&r.package, |n| {
                // Installed again meanwhile: its own record counts.
                same = missing(n) && n.updated_ms == r.updated_ms;
                if same {
                    n.links = Some(read.links);
                    n.verify_hosts = Some(read.verify_hosts);
                    n.rings = Some(read.rings);
                    n.accounts = Some(accounts);
                    // Answers for one it no longer has wait for an update.
                    crate::permissions::set_requested(n, read.permissions);
                    n.rules = crate::permissions::RULES;
                }
                same
            });
            if same && put.is_ok() {
                written += 1;
            }
        }
        written
    }

    /// The installed packages at this moment.
    pub fn packages(&self) -> std::sync::Arc<crate::db::Packages> {
        self.db.packages()
    }

    /// The installed packages, sorted by name.
    pub fn list(&self) -> Vec<PackageRecord> {
        self.db.packages().iter().cloned().collect()
    }

    pub fn get(&self, package: &str) -> Option<PackageRecord> {
        self.db.get(package)
    }

    /// Whether `package` is only part of an app: installed without splits
    /// while its base APK requires some. An install refuses that now
    /// ([`Code::MissingSplits`]); releases before 0.1.0-alpha.3 did not,
    /// and what they installed stays.
    pub fn lacks_required_splits(&self, package: &str) -> bool {
        self.get(package).is_some_and(|r| {
            r.splits.is_empty()
                && apk::manifest_of(&self.app_dir(package).join("base.apk"))
                    .is_ok_and(|m| m.split_required || !m.required_split_types.is_empty())
        })
    }

    /// Changes a package's runtime permission state (ADR 0134) and writes
    /// the database; returns the new record. `f` returns whether it
    /// changed anything (nothing is written otherwise).
    pub fn update_runtime(
        &self,
        package: &str,
        f: impl FnOnce(&mut crate::permissions::RuntimeState) -> bool,
    ) -> Result<PackageRecord> {
        self.db
            .update(package, |r| f(&mut r.runtime))?
            .ok_or_else(|| Error::new(Code::NotInstalled, format!("{package} is not installed")))
    }

    /// Records `installer` as the installer of record of the installed
    /// `package` (ADR 0211), when its version is still `version_code`
    /// (another install meanwhile wrote its own).
    pub fn set_installer(
        &self,
        package: &str,
        version_code: u64,
        installer: Option<&str>,
    ) -> Result<()> {
        self.db
            .update(package, |r| {
                let change = r.version_code == version_code && r.installer.as_deref() != installer;
                if change {
                    r.installer = installer.map(str::to_string);
                }
                change
            })?
            .map(|_| ())
            .ok_or_else(|| Error::new(Code::NotInstalled, format!("{package} is not installed")))
    }

    /// Shows the app's own shortcuts in its jump list (ADR 0251); false
    /// when this store has none (tests, another instance than the
    /// product's) or the package is not one the user opens.
    pub fn set_jump_list(&self, package: &str, items: &[JumpItem]) -> Result<bool> {
        let Some(d) = &self.cfg.desktop else {
            return Ok(false);
        };
        let rec = self.get(package).filter(|r| !r.system);
        let items = if rec.is_some() { items } else { &[] };
        let icon = rec
            .filter(|r| r.has_icon)
            .map(|_| self.app_dir(package).join("icon.ico"));
        d.set_jump_list(package, items, icon.as_deref())
    }

    /// Whether the app has its shortcut on the desktop (ADR 0243); `None`
    /// when it can have none: it opens no window, or it is one of Andruna's
    /// own.
    pub fn desktop_shortcut(&self, package: &str) -> Result<Option<bool>> {
        let rec = self
            .get(package)
            .ok_or_else(|| Error::new(Code::NotInstalled, format!("{package} is not installed")))?;
        let Some(d) = &self.cfg.desktop else {
            return Ok(None);
        };
        if rec.system || rec.launchers.is_empty() || d.desktop_dir.is_none() {
            return Ok(None);
        }
        Ok(Some(
            rec.desktop_shortcut
                .as_deref()
                .is_some_and(|p| d.is_on_desktop(package, p)),
        ))
    }

    /// Puts the app's shortcut on the desktop or removes it; the answer is
    /// [`Store::desktop_shortcut`]'s. Does not wait for installs.
    pub fn set_desktop_shortcut(&self, package: &str, on: bool) -> Result<Option<bool>> {
        let _one = self.on_desktop.lock().unwrap_or_else(|p| p.into_inner());
        let state = self.desktop_shortcut(package)?;
        let (Some(d), Some(rec)) = (&self.cfg.desktop, self.get(package)) else {
            return Ok(state);
        };
        if on {
            if state != Some(false) {
                return Ok(state);
            }
            let first = &rec.launchers[0];
            let label = |l: &[(String, String)]| apk::label_for(l, &self.cfg.ui_locale);
            let name = label(&first.labels)
                .or_else(|| label(&rec.labels))
                .unwrap_or_else(|| package.to_string());
            let icon = rec.has_icon.then(|| self.app_dir(package).join("icon.ico"));
            let launcher = LauncherShortcut {
                activity: &first.activity,
                name,
                primary: true,
            };
            let path = d.add_to_desktop(package, &launcher, icon.as_deref())?;
            let kept = self.db.update(package, |r| {
                r.desktop_shortcut = Some(path.clone());
                true
            });
            // Uninstalled meanwhile, or not written: no shortcut that
            // nothing removes later.
            if !matches!(kept, Ok(Some(_))) {
                let _ = d.remove_from_desktop(package, &path);
                kept?;
            }
        } else if let Some(p) = &rec.desktop_shortcut {
            d.remove_from_desktop(package, p)?;
            self.db.update(package, |r| {
                r.desktop_shortcut = None;
                true
            })?;
        }
        self.desktop_shortcut(package)
    }

    /// Parses and verifies an APK set without installing it.
    pub fn inspect(&self, paths: &[PathBuf], locale: &str) -> Result<Inspection> {
        self.inspect_part(&InstallPart::full(paths), locale)
    }

    /// [`Store::inspect`] of what [`Store::install_parts`] would install.
    pub fn inspect_part(&self, part: &InstallPart, locale: &str) -> Result<Inspection> {
        let dir = self
            .cfg
            .root
            .join("cache")
            .join("inspect")
            .join(random_hex(8));
        let result = (|| {
            let (set, _) = self.assemble(part, &dir.join("in"), None, &NoObserver, None)?;
            let pres = presentation(&set.base, None)?;
            let icon_png = match &pres.icon {
                Ok(i) => {
                    let p = dir.join(ICON_PNG);
                    std::fs::write(&p, &i.png256).map_err(io_err(&p))?;
                    Some(p)
                }
                Err(_) => None,
            };
            let label =
                apk::label_for(&pres.labels, locale).unwrap_or_else(|| set.package().to_string());
            let installed_version_code = self.get(set.package()).map(|r| r.version_code);
            let newer_data = self.newer_data(set.package(), set.base.manifest.version_code)?;
            Ok(Inspection {
                set,
                label,
                icon_png,
                installed_version_code,
                newer_data,
                links: pres.links,
            })
        })();
        // The staged copies are not needed once parsed; the icon stays
        // until the next start.
        let _ = std::fs::remove_dir_all(dir.join("in"));
        if result.is_err() {
            let _ = std::fs::remove_dir_all(&dir);
        }
        result
    }

    /// The verified APKs of `part`, copied into `dir`: the files given and,
    /// for a partial install, those of the installed version that are
    /// neither replaced nor removed. These are verified again as the given
    /// ones are, from their copies.
    fn assemble(
        &self,
        part: &InstallPart,
        dir: &Path,
        obb_dir: Option<&Path>,
        observer: &dyn InstallObserver,
        mut timings: Option<&mut Timings>,
    ) -> Result<(ApkSet, Vec<StagedObb>)> {
        let mut staged = if part.paths.is_empty() && !part.remove.is_empty() {
            std::fs::create_dir_all(dir).map_err(io_err(dir))?;
            bundle::Staged::default()
        } else {
            bundle::stage_observed(&part.paths, dir, &self.cfg.device(), obb_dir, observer)?
        };
        // What each given file is says which installed ones stay.
        let mut names = Vec::new();
        let kept = if part.inherit || !part.remove.is_empty() {
            let mut package = part.package.clone();
            for p in &staged.apks {
                let m = apk::manifest_of(p)?;
                package.get_or_insert(m.package);
                names.push(m.split);
            }
            let old = package.as_deref().and_then(|p| self.get(p));
            let old = old.ok_or_else(|| {
                Error::new(
                    Code::MissingBase,
                    format!(
                        "{} is not installed: there is nothing to add to",
                        package.as_deref().unwrap_or("the app")
                    ),
                )
            })?;
            if let Some(s) = part.remove.iter().find(|s| !old.splits.contains(s)) {
                return Err(Error::new(
                    Code::InvalidSplits,
                    format!("{} has no split `{s}` to remove", old.package),
                ));
            }
            part.inherit.then_some(old)
        } else {
            None
        };
        if let Some(t) = timings.as_deref_mut() {
            t.mark("stage");
        }
        let given = staged.apks.len();
        if let Some(old) = &kept {
            let app = self.app_dir(&old.package);
            let base = std::iter::once(None);
            for split in base.chain(old.splits.iter().map(Some)) {
                if names.iter().any(|n| n.as_ref() == split)
                    || split.is_some_and(|s| part.remove.contains(s))
                {
                    continue;
                }
                let file = split.map_or_else(|| "base.apk".to_string(), |s| split_file(s));
                let to = dir.join(format!("installed-{}.apk", staged.apks.len()));
                let from = app.join(file);
                std::fs::copy(&from, &to).map_err(io_err(&from))?;
                staged.apks.push(to);
            }
        }
        // One APK's check reports no fraction; several report their bytes.
        let sizes: Vec<u64> = staged
            .apks
            .iter()
            .map(|p| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0))
            .collect();
        let total = if sizes.len() > 1 {
            sizes.iter().sum()
        } else {
            0
        };
        let mut verify = Tracker::start(observer, Step::Verifying, total)?;
        let mut apks = Vec::with_capacity(staged.apks.len());
        for (p, size) in staged.apks.iter().zip(&sizes) {
            apks.push(apk::parse_file(p)?);
            verify.advance(*size)?;
        }
        if let Some(want) = &part.package
            && let Some(a) = apks[..given].iter().find(|a| a.manifest.package != *want)
        {
            return Err(Error::new(
                Code::MixedPackages,
                format!(
                    "the install is for {want}, and a file given is part of {}",
                    a.manifest.package
                ),
            ));
        }
        if let Some(old) = &kept {
            for a in &apks {
                if a.manifest.version_code != old.version_code {
                    return Err(Error::new(
                        Code::InvalidSplits,
                        format!(
                            "a part of {} has version code {}, the installed app {}",
                            old.package, a.manifest.version_code, old.version_code
                        ),
                    ));
                }
                if a.signing.signers != old.signing.signers {
                    return Err(Error::new(
                        Code::MixedSigners,
                        format!(
                            "a part of {} is signed by another key than the installed app",
                            old.package
                        ),
                    ));
                }
            }
        }
        let set = apk::assemble(apks, &self.cfg.abis)?;
        if let Some(t) = timings {
            t.mark("parse_verify");
        }
        Ok((set, staged.obbs))
    }

    /// Installs or updates a package from an APK set.
    pub fn install(&self, paths: &[PathBuf]) -> Result<InstallReport> {
        self.install_unless_running(paths, &|_| false)
    }

    /// Installs or updates a package, refusing to replace an installed
    /// version while `running(package)` says the app runs (its files may
    /// be open; Android stops an app before it replaces it).
    pub fn install_unless_running(
        &self,
        paths: &[PathBuf],
        running: &dyn Fn(&str) -> bool,
    ) -> Result<InstallReport> {
        self.install_observed(paths, running, &NoObserver)
    }

    /// [`Store::install_unless_running`] reporting its progress to
    /// `observer`, which can cancel it until the package is registered
    /// ([`crate::progress`]). A cancelled install fails with
    /// [`Code::Cancelled`] and leaves nothing behind.
    pub fn install_observed(
        &self,
        paths: &[PathBuf],
        running: &dyn Fn(&str) -> bool,
        observer: &dyn InstallObserver,
    ) -> Result<InstallReport> {
        let parts = [InstallPart::full(paths)];
        only(self.install_with(&parts, running, observer, None, false)?)
    }

    /// Installs or updates a system package Andruna ships (microG, ADR
    /// 0178): as [`Store::install_unless_running`], with no Start menu
    /// shortcut and no uninstall entry (those of an earlier install by the
    /// user are removed), and recorded as a system package.
    pub fn install_system(
        &self,
        paths: &[PathBuf],
        running: &dyn Fn(&str) -> bool,
    ) -> Result<InstallReport> {
        let parts = [InstallPart::full(paths)];
        only(self.install_with(&parts, running, &NoObserver, None, true)?)
    }

    /// Installs or updates the packages of `parts` together for the app
    /// `installer`, their installer of record: all of them, or none, also
    /// when the process ends in the middle ([`crate::transaction`]). The
    /// reports are in the order of `parts`.
    pub fn install_parts(
        &self,
        parts: &[InstallPart],
        running: &dyn Fn(&str) -> bool,
        installer: Option<&str>,
    ) -> Result<Vec<InstallReport>> {
        self.install_parts_observed(parts, running, installer, &NoObserver)
    }

    /// [`Store::install_parts`] that `observer` follows.
    pub fn install_parts_observed(
        &self,
        parts: &[InstallPart],
        running: &dyn Fn(&str) -> bool,
        installer: Option<&str>,
        observer: &dyn InstallObserver,
    ) -> Result<Vec<InstallReport>> {
        self.install_with(parts, running, observer, installer, false)
    }

    fn install_with(
        &self,
        parts: &[InstallPart],
        running: &dyn Fn(&str) -> bool,
        observer: &dyn InstallObserver,
        installer: Option<&str>,
        system: bool,
    ) -> Result<Vec<InstallReport>> {
        let _files = self.lock_observed(observer)?;
        let app_root = self.app_root();
        std::fs::create_dir_all(&app_root).map_err(io_err(&app_root))?;
        // One change at a time has a journal.
        self.settle_transaction()?;
        let mut dirs = Vec::new();
        let result = (|| {
            let mut ready: Vec<Prepared<'_>> = Vec::with_capacity(parts.len());
            for part in parts {
                let hex = random_hex(8);
                let staging = app_root.join(format!(".staging-{hex}"));
                // Expansion files are staged on the data directories' side
                // (they are moved, not copied, into the app's data).
                let obb_staging = self.cfg.root.join("data").join(format!(".staging-{hex}"));
                dirs.push((staging.clone(), obb_staging.clone()));
                let p = self.prepare(
                    part,
                    staging,
                    obb_staging,
                    &ready,
                    running,
                    observer,
                    installer,
                    system,
                )?;
                ready.push(p);
            }
            self.commit_prepared(ready, observer)
        })();
        // A change that could not be undone needs its files: the journal
        // is there, and the next start or install goes on with it.
        if !app_root.join(transaction::FILE_NAME).exists() {
            for (staging, obb_staging) in &dirs {
                // After a successful install only empty directories are left.
                let _ = std::fs::remove_dir_all(staging);
                let _ = std::fs::remove_dir_all(obb_staging);
            }
        }
        result
    }

    /// Everything of an install that changes nothing installed yet: the
    /// new version's directory, complete in `staging`, and its record.
    /// `before`: the packages prepared for the same install.
    #[allow(clippy::too_many_arguments)]
    fn prepare<'a>(
        &'a self,
        part: &InstallPart,
        staging: PathBuf,
        obb_staging: PathBuf,
        before: &[Prepared<'_>],
        running: &dyn Fn(&str) -> bool,
        observer: &dyn InstallObserver,
        installer: Option<&str>,
        system: bool,
    ) -> Result<Prepared<'a>> {
        let mut t = Timings::start();
        let (set, obbs) = self.assemble(
            part,
            &staging.join("in"),
            Some(&obb_staging.join("in")),
            observer,
            Some(&mut t),
        )?;
        let package = set.package().to_string();
        if let Some(o) = obbs.iter().find(|o| o.package != package) {
            return Err(Error::new(
                Code::MixedPackages,
                format!(
                    "the expansion file {} is for {}, not for {package}",
                    o.name, o.package
                ),
            ));
        }
        if before.iter().any(|p| p.rec.package == package) {
            return Err(Error::new(
                Code::InvalidSplits,
                format!("{package} is in the install twice"),
            ));
        }
        // From here to the end a start of this app waits. Only the user's
        // answers for permissions change in `db` meanwhile, and `put` keeps
        // those.
        let replacing = self.replace_files(&package)?;
        if self.get(&package).is_none()
            && !self.finish_removal(&package, Instant::now() + HELD_WAIT)
        {
            let dir = self.app_dir(&package);
            let held: Vec<PathBuf> = tree::files(&dir)
                .unwrap_or_default()
                .into_iter()
                .filter(|r| r.as_os_str() != REMOVED_MARKER)
                .collect();
            return Err(held_error(
                &format!("cannot install {package}: the files of its removed version remain"),
                &dir,
                &held,
            ));
        }
        if !self.finish_data_removal(&package, Instant::now() + HELD_WAIT) {
            let dir = self.data_dir(&package);
            return Err(held_error(
                &format!("cannot install {package}: the data of its removed version remains"),
                &dir,
                &tree::files(&dir).unwrap_or_default(),
            ));
        }
        let db = self.db.packages();
        let old = db.get(&package).cloned();
        if old.is_some() && running(&package) {
            return Err(Error::new(
                Code::Io,
                format!("cannot replace {package} (is the app running?): it runs; close it first"),
            ));
        }
        if let Some(old) = &old {
            if !set.base.signing.can_update(&old.signing) {
                return Err(Error::new(
                    Code::SignerMismatch,
                    format!(
                        "the update of {package} is signed by another key than the installed app"
                    ),
                ));
            }
            if set.base.manifest.version_code < old.version_code {
                return Err(Error::new(
                    Code::Downgrade,
                    format!(
                        "version code {} is older than the installed {}",
                        set.base.manifest.version_code, old.version_code
                    ),
                ));
            }
            use crate::permissions::RUNTIME_PERMISSIONS_SDK;
            let target = set.base.manifest.target_sdk;
            if target < RUNTIME_PERMISSIONS_SDK && old.target_sdk >= RUNTIME_PERMISSIONS_SDK {
                return Err(Error::new(
                    Code::PermissionDowngrade,
                    format!(
                        "{package} targets API {target}, the installed version {}",
                        old.target_sdk
                    ),
                ));
            }
        }
        // Asked again once nothing can change the data any more.
        let agreed = part.delete_data_of;
        self.goes_with_kept_data(&package, set.base.manifest.version_code, system, agreed)?;
        let mut declared = apk::declared_permissions(&set.base.path)?;
        if let Some(known) = old.as_ref().and_then(|o| o.declared.as_ref()) {
            crate::protection::keep_levels(known, &mut declared);
        }
        // A system package is the owner of what it declares, whoever
        // declared it before. The other packages of this install count as
        // installed.
        let together;
        let registry = if before.is_empty() {
            db.registry()
        } else {
            let new = before.iter().map(|p| &p.rec);
            let others = db
                .iter()
                .filter(|r| before.iter().all(|p| p.rec.package != r.package));
            together = crate::protection::Registry::new(others.chain(new));
            &together
        };
        let duplicate = registry
            .duplicate(&package, &set.base.signing, &declared)
            .filter(|_| !system);
        if let Some((name, owner)) = duplicate {
            return Err(Error::new(
                Code::DuplicatePermission,
                format!("{package} declares the permission {name}, which {owner} owns"),
            ));
        }
        let accounts = crate::accounts::of_apk(&set.base.path)?;
        // Final file names.
        let base_path = staging.join("base.apk");
        tree::rename_file(&set.base.path, &base_path).map_err(io_err(&base_path))?;
        let mut set = set;
        set.base.path = base_path.clone();
        for s in &mut set.splits {
            let name = s.manifest.split.clone().unwrap_or_default();
            let dst = staging.join(split_file(&name));
            tree::rename_file(&s.path, &dst).map_err(io_err(&dst))?;
            s.path = dst;
        }
        let _ = std::fs::remove_dir_all(staging.join("in"));
        t.mark("name_files");

        let mut warnings = Vec::new();
        // Icon (still part of reading the package).
        let pres = presentation(&set.base, self.framework())?;
        let has_icon = match &pres.icon {
            Ok(i) => {
                std::fs::write(staging.join("icon.ico"), &i.ico).map_err(io_err(&staging))?;
                std::fs::write(staging.join(ICON_PNG), &i.png256).map_err(io_err(&staging))?;
                true
            }
            Err(e) => {
                warnings.push(format!("no icon: {e}"));
                false
            }
        };
        // The starting window the launcher shows (ADR 0165).
        let sw = staging.join(crate::theme::FILE_NAME);
        std::fs::write(&sw, pres.starting.format()).map_err(io_err(&sw))?;
        if let Some(i) = &pres.splash_icon {
            let p = staging.join(crate::theme::ICON_FILE_NAME);
            std::fs::write(&p, &i.ico).map_err(io_err(&p))?;
        }
        t.mark("icon");
        if observer.cancelled() {
            return Err(progress::cancelled_error());
        }
        // Native libraries.
        if let Some(abi) = &set.abi
            && extracts_libraries(set.base.manifest.extract_native_libs, abi, &self.cfg.abis)
        {
            let mut total = 0;
            for a in set.all() {
                total += library_bytes(&a.path, abi)?;
            }
            let mut libs = Tracker::start(observer, Step::ExtractingLibraries, total)?;
            let dir = staging.join("lib").join(apk::instruction_set(abi));
            for a in set.all() {
                extract_libs(&a.path, abi, &dir, &mut libs)?;
            }
        }
        t.mark("libs");
        // Code. dex2oat reports nothing while it runs: no fraction.
        let compile = if set.base.manifest.has_code {
            Tracker::start(observer, Step::Compiling, 0)?;
            self.cfg
                .compiler
                .compile_until(
                    &base_path,
                    &crate::compile::shared_library_jars(&set.base.manifest),
                    &|| observer.cancelled(),
                )
                .ok_or_else(progress::cancelled_error)?
        } else {
            Outcome::NoCode
        };
        t.mark("compile");
        let new_uids = before.iter().filter(|p| p.old.is_none()).count() as u32;
        let uid = db.uid_for(&package) + if old.is_none() { new_uids } else { 0 };
        let now = now_ms();
        let m = &set.base.manifest;
        let launchers: Vec<Launcher> = m
            .launcher_activities()
            .zip(pres.activity_labels.iter())
            .map(|(a, l)| Launcher {
                activity: a.name.clone(),
                labels: l.clone(),
                shortcut: None,
            })
            .collect();
        let mut rec = PackageRecord {
            package: package.clone(),
            uid,
            install_salt: old
                .as_ref()
                .map(|o| o.install_salt.clone())
                .unwrap_or_else(|| random_hex(16)),
            version_code: m.version_code,
            version_name: m.version_name.clone().unwrap_or_default(),
            labels: pres.labels.clone(),
            min_sdk: m.min_sdk,
            target_sdk: m.target_sdk,
            signing: set.base.signing.clone(),
            splits: set
                .splits
                .iter()
                .filter_map(|s| s.manifest.split.clone())
                .collect(),
            abi: set.abi.clone(),
            has_code: m.has_code,
            launchers,
            permissions: crate::permissions::requested(m),
            declared: Some(declared),
            installed_ms: old.as_ref().map(|o| o.installed_ms).unwrap_or(now),
            updated_ms: now,
            size_bytes: dir_size(&staging),
            has_icon,
            compile: compile.as_str().into(),
            uninstall_key: None,
            desktop_shortcut: None,
            runtime: Default::default(),
            // Once Andruna's, an update by the user keeps it so.
            system: system || old.as_ref().is_some_and(|o| o.system),
            links: Some(pres.links.clone()),
            verify_hosts: Some(pres.verify_hosts.clone()),
            installer: installer.map(str::to_string),
            rings: Some(crate::permissions::rings(m)),
            accounts: Some(accounts),
            rules: crate::permissions::RULES,
            local_network_implied: false,
        };
        crate::permissions::imply(&mut rec);
        if let Some(o) = &old {
            rec.runtime = crate::permissions::after_update(o, &rec);
        }
        t.mark("record");
        Ok(Prepared {
            old,
            rec,
            staging,
            obb_staging,
            obbs,
            compile,
            warnings,
            timings: t,
            delete_data_of: agreed,
            _replacing: replacing,
        })
    }

    /// Puts what was prepared in place and records it, all or nothing.
    fn commit_prepared(
        &self,
        mut ready: Vec<Prepared<'_>>,
        observer: &dyn InstallObserver,
    ) -> Result<Vec<InstallReport>> {
        // The installed version's files must move aside: another program
        // that holds them open (a scan of the files just written, a
        // preview) is waited for, as long as the install can be cancelled.
        for p in &mut ready {
            if p.old.is_some() {
                self.wait_for_held(&p.rec.package, observer)?;
            }
            p.timings.mark("wait_held");
        }
        // The last moment a cancel is honored: from here on the packages
        // are moved into place and recorded. Asked after the report, so an
        // observer that refuses cancels once it has seen it never answers
        // a cancel the install then ignores.
        observer.progress(Progress {
            step: Step::Registering,
            done: 0,
            total: 0,
        });
        if observer.cancelled() {
            return Err(progress::cancelled_error());
        }
        for p in &ready {
            self.before_change(&p.rec.package)?;
        }
        // Everything else was checked and is ready: the user's data goes
        // only for an install that is about to happen.
        let mut delete = Vec::new();
        for p in &ready {
            let (r, agreed) = (&p.rec, p.delete_data_of);
            if self.goes_with_kept_data(&r.package, r.version_code, r.system, agreed)? {
                delete.push(&r.package);
            }
        }
        for package in delete {
            self.delete_kept_data(package, observer)?;
        }
        let app_root = self.app_root();
        let entries = ready
            .iter()
            .map(|p| self.journal_entry(p))
            .collect::<Result<Vec<_>>>()?;
        let journal = Journal::new(random_hex(16), entries);
        journal.write(&app_root)?;
        let done = (|| {
            for (p, e) in ready.iter_mut().zip(&journal.packages) {
                p.timings.mark("journal");
                e.apply()?;
                p.timings.mark("swap");
                self.cfg
                    .hooks
                    .installed(&InstalledPackage {
                        record: &p.rec,
                        app_dir: &e.app_dir,
                        data_dir: &e.data_dir,
                        update: p.old.is_some(),
                    })
                    .map_err(|e| Error::new(Code::Io, format!("install hook failed: {e}")))?;
                p.timings.mark("hook");
            }
            let recs = ready.iter().map(|p| p.rec.clone()).collect();
            self.db.put_all(recs, &journal.id)
        })();
        let recs = match done {
            Ok(recs) => recs,
            Err(e) => {
                return Err(match self.undo(&journal) {
                    Ok(()) => e,
                    Err(u) => Error::new(
                        e.code,
                        format!("{}; the previous files come back later: {u}", e.message),
                    ),
                });
            }
        };
        // Installed. What follows is not fatal, and a start after an
        // interruption does it again.
        let mut settled = true;
        let mut reports = Vec::with_capacity(ready.len());
        for ((mut p, e), rec) in ready.into_iter().zip(&journal.packages).zip(recs) {
            p.timings.mark("database");
            let _ = std::fs::remove_file(self.kept_data_file(&rec.package));
            let mut warnings = std::mem::take(&mut p.warnings);
            let (rec, shortcuts, kept) = self.integrate_desktop(rec, e, &mut warnings);
            settled &= kept;
            p.timings.mark("desktop");
            for o in &e.obbs {
                if let Some(aside) = &o.aside {
                    let _ = std::fs::remove_file(aside);
                }
            }
            // Already under a leftover name: no rename first.
            let _ = std::fs::remove_dir_all(&e.old_dir);
            p.timings.mark("cleanup");
            reports.push(InstallReport {
                record: rec,
                updated: p.old.is_some(),
                compile: p.compile,
                shortcuts,
                obbs: p.obbs.len(),
                warnings,
                timings: p.timings,
            });
        }
        if settled {
            // One that stays is dropped by the next start or install.
            let _ = Journal::remove(&app_root);
        }
        observer.progress(Progress {
            step: Step::Finished,
            done: 0,
            total: 0,
        });
        Ok(reports)
    }

    /// Asks the hooks whether the files and the data of `package` may be
    /// changed. Before anything looks at what is there: a journal written
    /// from a data directory that is aside would undo to none.
    fn before_change(&self, package: &str) -> Result<()> {
        self.cfg
            .hooks
            .before_change(package)
            .map_err(|e| Error::new(Code::DataNotSettled, e))
    }

    fn journal_entry(&self, p: &Prepared<'_>) -> Result<transaction::Entry> {
        let app_dir = self.app_dir(&p.rec.package);
        let data_dir = self.data_dir(&p.rec.package);
        let obb = obb_dir(&data_dir, &p.rec.package);
        let aside = p.obb_staging.join("old");
        let obbs = p.obbs.iter().enumerate().map(|(i, o)| {
            let to = obb.join(&o.name);
            transaction::ObbMove {
                from: o.path.clone(),
                aside: std::fs::symlink_metadata(&to)
                    .is_ok()
                    .then(|| aside.join(format!("{i}.old"))),
                to,
            }
        });
        Ok(transaction::Entry {
            update: p.old.is_some(),
            old_dir: self.app_root().join(format!(".old-{}", random_hex(8))),
            had_dir: app_dir.exists(),
            had_data: data_dir.exists(),
            old_files: tree::files(&app_dir).map_err(io_err(&app_dir))?,
            new_files: tree::files(&p.staging).map_err(io_err(&p.staging))?,
            obbs: obbs.collect(),
            old_shortcuts: p
                .old
                .iter()
                .flat_map(|o| o.launchers.iter().filter_map(|l| l.shortcut.clone()))
                .collect(),
            old_uninstall_key: p.old.as_ref().and_then(|o| o.uninstall_key.clone()),
            record: p.rec.clone(),
            staging: p.staging.clone(),
            app_dir,
            data_dir,
        })
    }

    /// Undoes the change of `journal`, which is not recorded; the journal
    /// goes once every file is back.
    fn undo(&self, journal: &Journal) -> Result<()> {
        let app_root = self.app_root();
        journal
            .undo()
            .map_err(|e| Error::new(Code::Io, e.to_string()))?;
        for e in journal.packages.iter().rev().filter(|e| !e.update) {
            self.cfg.hooks.removed(&e.record, false);
        }
        Journal::remove(&app_root)
    }

    /// Finishes what an install that was cut off left ([`Journal`]): undoes
    /// it, or completes one that is recorded. An error leaves the journal,
    /// and nothing else may change the packages' files until it is settled.
    fn settle_transaction(&self) -> Result<()> {
        let app_root = self.app_root();
        let Some(journal) = Journal::read(&app_root)? else {
            return Ok(());
        };
        if self.db.packages().transaction() != Some(&journal.id) {
            return self.undo(&journal);
        }
        for e in &journal.packages {
            // As it is now: an answer or an uninstall can have come since.
            let now = self.get(&e.record.package);
            if let Some(rec) = now.filter(|r| r.updated_ms == e.record.updated_ms) {
                let (_, _, kept) = self.integrate_desktop(rec, e, &mut Vec::new());
                if !kept {
                    return Err(Error::new(
                        Code::Database,
                        format!("the shortcuts of {} were not recorded", e.record.package),
                    ));
                }
            }
            let _ = std::fs::remove_dir_all(&e.old_dir);
        }
        Journal::remove(&app_root)
    }

    /// The Start menu shortcuts and the uninstall entry of the package just
    /// recorded as `rec`, in place of the previous version's; returns the
    /// record with them, how many shortcuts there are, and whether the
    /// record was written. A problem with them does not fail the install.
    fn integrate_desktop(
        &self,
        mut rec: PackageRecord,
        entry: &transaction::Entry,
        warnings: &mut Vec<String>,
    ) -> (PackageRecord, usize, bool) {
        let package = rec.package.clone();
        let app_dir = self.app_dir(&package);
        let mut links: Vec<Option<PathBuf>> = vec![None; rec.launchers.len()];
        let mut uninstall_key = None;
        let mut old_links = entry.old_shortcuts.clone();
        old_links.extend(rec.launchers.iter().filter_map(|l| l.shortcut.clone()));
        if let Some(d) = &self.cfg.desktop {
            d.remove_shortcuts(&old_links);
            if rec.system {
                // A system package is not on the desktop (ADR 0178): what an
                // earlier install by the user put there goes.
                if let Some(k) = &entry.old_uninstall_key {
                    d.remove_uninstall_entry(k);
                }
            } else {
                let label = apk::label_for(&rec.labels, &self.cfg.ui_locale)
                    .unwrap_or_else(|| package.clone());
                let icon = rec.has_icon.then(|| app_dir.join("icon.ico"));
                let wanted = self.launcher_shortcuts(&rec, &label);
                match d.create_shortcuts(&package, &wanted, icon.as_deref(), &label, &old_links) {
                    Ok(paths) => {
                        for (l, p) in links.iter_mut().zip(paths) {
                            *l = Some(p);
                        }
                    }
                    Err(e) => warnings.push(format!("shortcuts: {e}")),
                }
                match d.write_uninstall_entry(&rec, &label, icon.as_deref(), &app_dir) {
                    Ok(k) => uninstall_key = k,
                    Err(e) => warnings.push(format!("uninstall entry: {e}")),
                }
            }
        }
        let mut kept = true;
        let put = self.db.update(&package, |r| {
            let before = (r.launchers.clone(), r.uninstall_key.clone());
            for (l, p) in r.launchers.iter_mut().zip(&links) {
                l.shortcut.clone_from(p);
            }
            r.uninstall_key.clone_from(&uninstall_key);
            before != (r.launchers.clone(), r.uninstall_key.clone())
        });
        match put {
            Ok(Some(r)) => rec = r,
            Ok(None) => {}
            Err(e) => {
                kept = false;
                warnings.push(format!("shortcuts are not recorded: {e}"));
            }
        }
        // Nothing left to open from the desktop.
        if rec.desktop_shortcut.is_some() && (rec.system || rec.launchers.is_empty()) {
            match self.set_desktop_shortcut(&package, false) {
                Ok(_) => rec.desktop_shortcut = None,
                Err(e) => warnings.push(format!("desktop shortcut: {e}")),
            }
        }
        (rec, links.iter().flatten().count(), kept)
    }

    /// The Start menu entries of a package called `label`: one for each
    /// activity a launcher shows.
    fn launcher_shortcuts<'r>(
        &self,
        rec: &'r PackageRecord,
        label: &str,
    ) -> Vec<LauncherShortcut<'r>> {
        let multi = rec.launchers.len() > 1;
        rec.launchers
            .iter()
            .enumerate()
            .map(|(i, l)| {
                let own = apk::label_for(&l.labels, &self.cfg.ui_locale);
                let name = match own {
                    Some(n) if n != label => n,
                    _ if multi && i > 0 => {
                        format!(
                            "{label} ({})",
                            l.activity.rsplit('.').next().unwrap_or(&l.activity)
                        )
                    }
                    _ => label.to_string(),
                };
                LauncherShortcut {
                    activity: &l.activity,
                    name,
                    primary: i == 0,
                }
            })
            .collect()
    }

    /// Waits until no other program holds the files of the installed
    /// `package` open, at most `held_files_wait`, reporting
    /// [`Step::Waiting`] meanwhile; a cancel ends the wait.
    fn wait_for_held(&self, package: &str, observer: &dyn InstallObserver) -> Result<()> {
        let dir = self.app_dir(package);
        let end = Instant::now() + self.cfg.held_files_wait;
        let mut reported = false;
        loop {
            let held = tree::held(&dir);
            if held.is_empty() {
                return Ok(());
            }
            if Instant::now() >= end {
                return Err(held_error(
                    &format!("cannot replace {package}"),
                    &dir,
                    &held,
                ));
            }
            if !reported {
                reported = true;
                observer.progress(Progress {
                    step: Step::Waiting,
                    done: 0,
                    total: 0,
                });
            }
            if observer.cancelled() {
                return Err(progress::cancelled_error());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Removes a package; its data too unless `keep_data`.
    ///
    /// A file another program holds open (a virus scanner, a preview in
    /// Explorer) does not stop it: the package, its data and its desktop
    /// entries go at once, and its code directory is marked
    /// ([`REMOVED_MARKER`]) and removed once the program lets go
    /// ([`Store::finish_removals`]).
    pub fn uninstall(&self, package: &str, keep_data: bool) -> Result<PackageRecord> {
        self.uninstall_after(package, keep_data, |_| Ok(()))
    }

    /// [`Store::uninstall`] that calls `end` first, to end what still runs
    /// of the package: starts of it wait from before that until it is gone.
    /// An error of `end` leaves the package as it is.
    pub fn uninstall_after(
        &self,
        package: &str,
        keep_data: bool,
        end: impl FnOnce(&PackageRecord) -> Result<()>,
    ) -> Result<PackageRecord> {
        if !manifest::is_valid_package_name(package) {
            return Err(Error::new(
                Code::NotInstalled,
                format!("`{package}` is not a package name"),
            ));
        }
        let _files = self.lock_files();
        self.settle_transaction()?;
        let _replacing = self.replace_files(package)?;
        let rec = self
            .get(package)
            .ok_or_else(|| Error::new(Code::NotInstalled, format!("{package} is not installed")))?;
        self.before_change(package)?;
        end(&rec)?;
        // Move the files aside first. A file another program holds stays
        // and is removed later; any other failure changes nothing.
        let app_dir = self.app_dir(package);
        let trash = self.app_root().join(format!(".trash-{}", random_hex(8)));
        let mut moves = Moves::new();
        let mut stayed = Vec::new();
        if app_dir.exists() {
            let until = Instant::now() + HELD_WAIT;
            let moved = moves.move_tree_around_held(&app_dir, &trash, until);
            let moved = moved.and_then(|s| {
                if !s.is_empty() {
                    std::fs::write(app_dir.join(REMOVED_MARKER), b"")?;
                }
                Ok(s)
            });
            match moved {
                Ok(s) => stayed = s,
                Err(e) => {
                    moves.undo();
                    let _ = std::fs::remove_file(app_dir.join(REMOVED_MARKER));
                    let _ = std::fs::remove_dir_all(&trash);
                    return Err(Error::new(
                        Code::Io,
                        format!("cannot remove {}: {e}", app_dir.display()),
                    ));
                }
            }
        }
        let marker = self.removed_data_marker(package);
        let marked = if keep_data {
            // One of an uninstall that was cut off would delete the data.
            match std::fs::remove_file(&marker) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(("keep", e)),
                _ => self.note_kept_data(&rec).map_err(|e| ("keep", e)),
            }
        } else {
            // Without it the next app of that name would get what is held.
            self.mark_data(package).map_err(|e| ("remove", e))
        };
        if let Err((what, e)) = marked {
            moves.undo();
            let _ = std::fs::remove_file(app_dir.join(REMOVED_MARKER));
            let _ = std::fs::remove_dir_all(&trash);
            return Err(Error::new(
                Code::Io,
                format!("cannot {what} the data of {package}: {e}"),
            ));
        }
        let on_desktop = match self.db.remove(package) {
            // As it is now: the user can have changed it since `rec`.
            Ok(last) => last.and_then(|r| r.desktop_shortcut),
            Err(e) => {
                moves.undo();
                let _ = std::fs::remove_file(&marker);
                let _ = std::fs::remove_file(app_dir.join(REMOVED_MARKER));
                let _ = std::fs::remove_dir_all(&trash);
                return Err(e);
            }
        };
        moves.commit();
        if stayed.is_empty() {
            remove_app_dir(&app_dir);
        } else {
            tree::remove_empty_dirs(&app_dir);
        }
        if let Some(d) = &self.cfg.desktop {
            d.remove_shortcuts(
                &rec.launchers
                    .iter()
                    .filter_map(|l| l.shortcut.clone())
                    .collect::<Vec<_>>(),
            );
            if let Some(k) = &rec.uninstall_key {
                d.remove_uninstall_entry(k);
            }
            if let Some(p) = on_desktop {
                let _ = d.remove_from_desktop(package, &p);
            }
            let _ = d.set_jump_list(package, &[], None);
        }
        self.cfg.hooks.removed(&rec, keep_data);
        let _ = std::fs::remove_dir_all(&trash);
        if !keep_data && self.remove_marked_data(package, Instant::now() + HELD_WAIT) {
            let _ = std::fs::remove_file(self.kept_data_file(package));
            let _ = std::fs::remove_file(&marker);
        }
        Ok(rec)
    }
}
