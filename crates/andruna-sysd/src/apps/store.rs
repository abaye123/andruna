//! What the supervisor needs to know about an installed package.
//!
//! The supervisor reads packages through [`PackageStore`]. sysd uses
//! [`DatabaseStore`]: the package manager's database (andruna-pkg, the
//! packages installed from APKs, which start through the framework entry),
//! and for packages not in it the hand-installed main-class programs of
//! [`RecordStore`] (development and tests: a class's `main` runs as
//! `dalvikvm` would run it).
//!
//! [`RecordStore`] reads one record per package,
//! `system\packages\<package>.txt`, UTF-8 `key=value` lines:
//!
//! ```text
//! salt=<32 lowercase hex digits>     the AppContainer salt (required)
//! code=<file>[;<file>...]            dex or jar files in app\<package>\
//! main=<class>                       the class whose main runs
//! exec=<file>                        or: a native guest program in app\<package>\
//! args=<arg>[;<arg>...]              optional arguments of main or exec
//! mode=int|jit|aot                   optional, default jit
//! permissions=<name>[,<name>...]     optional granted permissions
//! label=<text>                       optional window title (default: the package)
//! icon=<file>                        optional .ico in app\<package>\ (default: icon.ico if present)
//! window=yes|no                      optional task window (default: yes for exec, no for main)
//! ```
//!
//! A package without `main` or `exec` is started through the framework
//! entry, which the host refuses until the framework is part of the
//! runtime.
//!
//! What the task window shows ([`Presentation`]) comes from
//! [`PackageStore::presentation`]: the label, icon and `window` keys of a
//! record, the labels and `icon.ico` of a database package (which always
//! gets a window).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use andruna_ipc::is_valid_package_name;
use andruna_pkg::process::Processes;

use crate::Layout;
use crate::appcontainer::Salt;

/// What runs when the package starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Launchable {
    /// A class's `main`; `code` are absolute paths.
    Main {
        code: Vec<PathBuf>,
        class: String,
        args: Vec<String>,
    },
    /// The framework's activity start.
    Framework,
    /// A native guest program (absolute path) and its arguments
    /// (development and tests).
    Exec { program: PathBuf, args: Vec<String> },
    /// The system server (package `android`, ADR 0051).
    System,
}

/// How a package appears on the desktop: its task window.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Presentation {
    /// The window title; the package name when absent.
    pub label: Option<String>,
    /// The `.ico` file: window, taskbar and splash icon.
    pub icon: Option<PathBuf>,
    /// Whether starting the package opens a task window.
    pub window: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledPackage {
    pub name: String,
    pub salt: Salt,
    pub launch: Launchable,
    pub mode: String,
    pub permissions: Vec<String>,
    /// The Android uid (from the package database); `None` for a
    /// hand-installed main-class program, which gets no Binder.
    pub uid: Option<u32>,
}

/// The installed packages, as the supervisor sees them.
pub trait PackageStore: Send + Sync {
    /// The package, `Ok(None)` when it is not installed; an error when its
    /// record cannot be read.
    fn get(&self, package: &str) -> io::Result<Option<InstalledPackage>>;

    /// The package as [`Self::get`] gives it, also while it is hidden from
    /// the supervisor (microG while Google services are off, ADR 0182):
    /// what is installed, for identity checks. The default: [`Self::get`].
    fn get_installed(&self, package: &str) -> io::Result<Option<InstalledPackage>> {
        self.get(package)
    }

    /// The name of the package's main process, as its manifest gives it
    /// (`ApplicationInfo.processName`, ADR 0262). The default: the package's
    /// name, as Android's for a manifest without one.
    fn main_process(&self, package: &str) -> io::Result<String> {
        self.processes(package).map(|p| p.main.clone())
    }

    /// The names of the package's processes.
    fn processes(&self, package: &str) -> io::Result<std::sync::Arc<Processes>>;

    /// Waits until no install, update or uninstall of `package` goes on, so
    /// that its files and its record belong together. The default: there is
    /// none.
    fn wait_settled(&self, package: &str) {
        let _ = package;
    }

    /// Whether [`Self::wait_settled`] would wait. The default: no.
    fn is_changing(&self, package: &str) -> bool {
        let _ = package;
        false
    }

    /// Whether microG's system packages are shown ([`crate::microg`]);
    /// `None` for a store without them. The default: none.
    fn microg(&self) -> Option<std::sync::Arc<crate::microg::Visibility>> {
        None
    }

    /// Shows the app's own shortcuts in its jump list (ADR 0251); false
    /// where there is none. The default: there is none.
    fn set_jump_list(
        &self,
        package: &str,
        items: &[andruna_pkg::desktop::JumpItem],
    ) -> io::Result<bool> {
        let _ = (package, items);
        Ok(false)
    }

    /// The names of every installed package (the system server learns
    /// them all at its start). The default: none.
    fn names(&self) -> Vec<String> {
        Vec::new()
    }

    /// The records of the package database at this moment. The default:
    /// none.
    fn records(&self) -> std::sync::Arc<andruna_pkg::db::Packages> {
        Default::default()
    }

    /// What is installed, in a few lines for a report about a crash of
    /// it: version, ABI, splits. The default: nothing.
    fn install_facts(&self, package: &str) -> String {
        let _ = package;
        String::new()
    }

    /// How `pkg` appears on the desktop. The default: no window.
    fn presentation(&self, pkg: &InstalledPackage) -> Presentation {
        let _ = pkg;
        Presentation::default()
    }

    /// The package's runtime permissions (ADR 0134); `None` for a package
    /// without them (a hand-installed record holds what it lists). The
    /// default: none.
    fn runtime(&self, package: &str) -> Option<RuntimeInfo> {
        let _ = package;
        None
    }

    /// The SHA-256 digests (lowercase hex) of the package's signing
    /// certificates, for the curated installer list (ADR 0174). The
    /// default: none.
    fn signers(&self, package: &str) -> Vec<String> {
        let _ = package;
        Vec::new()
    }
    /// The app that installed the package, its installer of record (ADR
    /// 0211); `None` for an install by the user. The default: none.
    fn installer(&self, package: &str) -> Option<String> {
        let _ = package;
        None
    }

    /// Whether the installed package took over the data of one signed with
    /// `signers`: its signing key was rotated from theirs, which the lineage
    /// in its signature proves. The default: no.
    fn rotated_from(&self, package: &str, signers: &[String]) -> bool {
        let _ = (package, signers);
        false
    }

    /// Whether the package is only part of an app, installed by an
    /// earlier release without the splits it requires. The default: no.
    fn lacks_required_splits(&self, package: &str) -> bool {
        let _ = package;
        false
    }

    /// Changes the package's runtime permission state; `f` returns
    /// whether it changed anything. The default: unsupported.
    fn update_runtime(
        &self,
        package: &str,
        f: &mut dyn FnMut(&mut RuntimeState) -> bool,
    ) -> io::Result<()> {
        let _ = (package, f);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "this package store has no runtime permissions",
        ))
    }
}

pub use andruna_pkg::permissions::RuntimeState;

/// A package's runtime permission facts (ADR 0134).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeInfo {
    /// Every permission its manifest requests.
    pub requested: Vec<String>,
    /// The requested ones its signature does not give it (ADR 0196).
    pub refused: Vec<String>,
    /// The requested ones a package declares as `dangerous`: the user is
    /// asked for each (ADR 0196).
    pub declared: Vec<String>,
    /// Whether it gets runtime permissions only from the user (API 23+).
    pub asks_at_runtime: bool,
    /// The API level it targets.
    pub target_sdk: u32,
    /// Whether it is a package Andruna ships (microG).
    pub own: bool,
    /// Whether it has the local network without naming it (ADR 0247).
    pub local_network_implied: bool,
    pub state: RuntimeState,
}

/// The minimal record reader (see the module documentation).
#[derive(Clone, Debug)]
pub struct RecordStore {
    layout: Layout,
}

impl RecordStore {
    pub fn new(layout: Layout) -> Self {
        Self { layout }
    }

    pub fn record_path(layout: &Layout, package: &str) -> PathBuf {
        layout
            .root
            .join("system")
            .join("packages")
            .join(format!("{package}.txt"))
    }

    /// Writes a record (for tools and tests that install by hand).
    pub fn write(layout: &Layout, p: &InstalledPackage) -> io::Result<()> {
        let mut s = format!("salt={}\n", p.salt.as_str());
        let app = layout.app_dir().join(&p.name);
        if let Launchable::Exec { program, args } = &p.launch {
            let rel = program.strip_prefix(&app).unwrap_or(program);
            s.push_str(&format!("exec={}\n", rel.to_string_lossy()));
            if !args.is_empty() {
                s.push_str(&format!("args={}\n", args.join(";")));
            }
        }
        if let Launchable::Main { code, class, args } = &p.launch {
            let rel: Vec<String> = code
                .iter()
                .map(|c| {
                    c.strip_prefix(&app)
                        .unwrap_or(c)
                        .to_string_lossy()
                        .into_owned()
                })
                .collect();
            s.push_str(&format!("code={}\nmain={class}\n", rel.join(";")));
            if !args.is_empty() {
                s.push_str(&format!("args={}\n", args.join(";")));
            }
        }
        s.push_str(&format!("mode={}\n", p.mode));
        if !p.permissions.is_empty() {
            s.push_str(&format!("permissions={}\n", p.permissions.join(",")));
        }
        let path = Self::record_path(layout, &p.name);
        if let Some(d) = path.parent() {
            fs::create_dir_all(d)?;
        }
        fs::write(path, s)
    }

    /// Adds presentation keys to the package's record.
    pub fn write_presentation(layout: &Layout, package: &str, p: &Presentation) -> io::Result<()> {
        let path = Self::record_path(layout, package);
        let mut s = fs::read_to_string(&path)?;
        if let Some(l) = &p.label {
            s.push_str(&format!("label={l}\n"));
        }
        if let Some(i) = &p.icon {
            let app = layout.app_dir().join(package);
            s.push_str(&format!(
                "icon={}\n",
                i.strip_prefix(&app).unwrap_or(i).to_string_lossy()
            ));
        }
        s.push_str(if p.window {
            "window=yes\n"
        } else {
            "window=no\n"
        });
        fs::write(path, s)
    }
}

/// A file named by a record, inside the package's directory.
fn package_file(path: &Path, app_dir: &Path, c: &str) -> io::Result<PathBuf> {
    let p = Path::new(c);
    if p.is_absolute()
        || p.components()
            .any(|x| !matches!(x, std::path::Component::Normal(_)))
    {
        return Err(invalid(path, format!("file outside the package: {c}")));
    }
    Ok(app_dir.join(p))
}

/// The presentation keys of a record (see the module documentation).
pub fn parse_presentation(app_dir: &Path, launch: &Launchable, text: &str) -> Presentation {
    let mut p = Presentation {
        window: matches!(launch, Launchable::Exec { .. }),
        ..Presentation::default()
    };
    for line in text.lines() {
        let Some((k, v)) = line.trim().split_once('=') else {
            continue;
        };
        let v = v.trim();
        match k.trim() {
            "label" if !v.is_empty() => p.label = Some(v.to_string()),
            "icon" => p.icon = package_file(Path::new(""), app_dir, v).ok(),
            "window" => p.window = matches!(v, "yes" | "true" | "1"),
            _ => {}
        }
    }
    if p.icon.is_none() && app_dir.join("icon.ico").is_file() {
        p.icon = Some(app_dir.join("icon.ico"));
    }
    p.icon = p.icon.filter(|i| i.is_file());
    p
}

fn invalid(path: &Path, m: impl std::fmt::Display) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("{}: {m}", path.display()),
    )
}

/// Parses a record of `package` whose code lives in `app_dir`.
pub fn parse_record(
    package: &str,
    app_dir: &Path,
    path: &Path,
    text: &str,
) -> io::Result<InstalledPackage> {
    let (mut salt, mut code, mut main, mut args, mut mode, mut perms) =
        (None, None, None, Vec::new(), "jit".to_string(), Vec::new());
    let mut exec = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            return Err(invalid(path, format!("not key=value: {line}")));
        };
        match k.trim() {
            "salt" => salt = Some(Salt::parse(v.trim()).map_err(|e| invalid(path, e))?),
            "code" => code = Some(v.trim().to_string()),
            "main" => main = Some(v.trim().to_string()),
            "exec" => exec = Some(v.trim().to_string()),
            "args" => args = v.split(';').map(str::to_string).collect(),
            "mode" => mode = v.trim().to_string(),
            "permissions" => {
                perms = v
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            }
            _ => {}
        }
    }
    let salt = salt.ok_or_else(|| invalid(path, "no salt"))?;
    if !matches!(mode.as_str(), "int" | "jit" | "aot") {
        return Err(invalid(path, format!("unknown mode {mode}")));
    }
    let launch = match (main, exec) {
        (Some(_), Some(_)) => return Err(invalid(path, "both main and exec")),
        (None, Some(e)) => Launchable::Exec {
            program: package_file(path, app_dir, &e)?,
            args,
        },
        (None, None) => Launchable::Framework,
        (Some(class), None) => {
            let code = code.ok_or_else(|| invalid(path, "main without code"))?;
            let mut files = Vec::new();
            for c in code.split(';').filter(|c| !c.is_empty()) {
                let p = Path::new(c);
                if p.is_absolute()
                    || p.components()
                        .any(|x| !matches!(x, std::path::Component::Normal(_)))
                {
                    return Err(invalid(path, format!("code outside the package: {c}")));
                }
                files.push(app_dir.join(p));
            }
            if files.is_empty() {
                return Err(invalid(path, "empty code"));
            }
            Launchable::Main {
                code: files,
                class,
                args,
            }
        }
    };
    Ok(InstalledPackage {
        name: package.to_string(),
        salt,
        launch,
        mode,
        permissions: perms,
        uid: None,
    })
}

impl PackageStore for RecordStore {
    /// A record names no processes: only the main one, named as the package.
    fn processes(&self, package: &str) -> io::Result<std::sync::Arc<Processes>> {
        Ok(std::sync::Arc::new(Processes::only(package)))
    }

    fn get(&self, package: &str) -> io::Result<Option<InstalledPackage>> {
        if !is_valid_package_name(package)
            || !crate::packages::is_installed(&self.layout.app_dir(), package)
        {
            return Ok(None);
        }
        let path = Self::record_path(&self.layout, package);
        let text = match fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("{package} has no package record ({})", path.display()),
                ));
            }
            Err(e) => return Err(e),
        };
        parse_record(package, &self.layout.app_dir().join(package), &path, &text).map(Some)
    }

    fn presentation(&self, pkg: &InstalledPackage) -> Presentation {
        let text =
            fs::read_to_string(Self::record_path(&self.layout, &pkg.name)).unwrap_or_default();
        parse_presentation(&self.layout.app_dir().join(&pkg.name), &pkg.launch, &text)
    }
}

/// The label for the locale `lang`: a language match (`iw` is
/// Hebrew too), else the default (`""`), else the first.
pub fn pick_label(labels: &[(String, String)], lang: &str) -> Option<String> {
    let lang_of = |t: &str| {
        let l = t
            .split(['-', '_'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        if l == "iw" { "he".to_string() } else { l }
    };
    labels
        .iter()
        .find(|(t, _)| !t.is_empty() && lang_of(t) == lang_of(lang))
        .or_else(|| labels.iter().find(|(t, _)| t.is_empty()))
        .or_else(|| labels.first())
        .map(|(_, l)| l.clone())
        .filter(|l| !l.is_empty())
}

/// The package database first, then hand-installed records.
pub struct DatabaseStore {
    db: std::sync::Arc<andruna_pkg::store::Store>,
    records: RecordStore,
    microg: std::sync::Arc<crate::microg::Visibility>,
    /// The names of the processes read from the installed APKs, with the
    /// time of the install they are of.
    processes:
        std::sync::Mutex<std::collections::HashMap<String, (u64, std::sync::Arc<Processes>)>>,
}

impl DatabaseStore {
    pub fn new(db: std::sync::Arc<andruna_pkg::store::Store>, records: RecordStore) -> Self {
        let microg = std::sync::Arc::new(crate::microg::Visibility::new(&records.layout.root));
        Self {
            db,
            records,
            microg,
            processes: Default::default(),
        }
    }

    /// A database record the supervisor sees: none for a system package
    /// while Google services are off (microG at tier 0, ADR 0182) and no
    /// sign-in runs, so it neither starts nor reaches the framework's
    /// package queries.
    fn visible(&self, package: &str) -> Option<andruna_pkg::db::PackageRecord> {
        self.db.get(package).filter(|r| !self.microg.hides(r))
    }
}

/// What the supervisor needs from a database record. An APK's activities
/// start through the framework entry.
/// `permissions` are the ones it holds ([`andruna_pkg::store::Store::granted`]).
pub fn from_database(
    r: &andruna_pkg::db::PackageRecord,
    permissions: Vec<String>,
) -> io::Result<InstalledPackage> {
    let salt = Salt::parse(&r.install_salt)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{}: {e}", r.package)))?;
    Ok(InstalledPackage {
        name: r.package.clone(),
        salt,
        launch: Launchable::Framework,
        mode: "jit".into(),
        permissions,
        uid: Some(r.uid),
    })
}

impl PackageStore for DatabaseStore {
    fn set_jump_list(
        &self,
        package: &str,
        items: &[andruna_pkg::desktop::JumpItem],
    ) -> io::Result<bool> {
        self.db
            .set_jump_list(package, items)
            .map_err(|e| io::Error::other(e.to_string()))
    }

    fn names(&self) -> Vec<String> {
        let shown = self.microg.shown();
        self.db
            .list()
            .into_iter()
            .filter(|r| shown || !r.system)
            .map(|r| r.package)
            .collect()
    }

    fn records(&self) -> std::sync::Arc<andruna_pkg::db::Packages> {
        self.db.packages()
    }

    fn processes(&self, package: &str) -> io::Result<std::sync::Arc<Processes>> {
        let Some(r) = self.db.get(package) else {
            return self.records.processes(package);
        };
        let known = || self.processes.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((of, p)) = known().get(package)
            && *of == r.updated_ms
        {
            return Ok(p.clone());
        }
        let apk = self.db.app_dir(package).join("base.apk");
        let p = andruna_pkg::process::read(&apk).map_err(|e| io::Error::other(e.to_string()))?;
        let p = std::sync::Arc::new(p);
        known().insert(package.to_string(), (r.updated_ms, p.clone()));
        Ok(p)
    }

    fn wait_settled(&self, package: &str) {
        self.db.wait_settled(package);
    }

    fn is_changing(&self, package: &str) -> bool {
        self.db.is_changing(package)
    }

    fn get_installed(&self, package: &str) -> io::Result<Option<InstalledPackage>> {
        match self.db.get(package) {
            Some(r) => from_database(&r, self.db.granted(package)).map(Some),
            None => self.records.get(package),
        }
    }

    fn microg(&self) -> Option<std::sync::Arc<crate::microg::Visibility>> {
        Some(self.microg.clone())
    }

    fn get(&self, package: &str) -> io::Result<Option<InstalledPackage>> {
        if self.db.get(package).is_some() {
            let r = self.visible(package);
            return r
                .map(|r| from_database(&r, self.db.granted(package)))
                .transpose();
        }
        self.records.get(package)
    }

    fn runtime(&self, package: &str) -> Option<RuntimeInfo> {
        let r = self.db.get(package)?;
        Some(RuntimeInfo {
            asks_at_runtime: andruna_pkg::permissions::asks_at_runtime(&r),
            target_sdk: r.target_sdk,
            own: andruna_pkg::permissions::is_own(&r),
            local_network_implied: r.local_network_implied,
            requested: r.permissions,
            refused: self.db.refused(package),
            declared: self.db.declared_dangerous(package),
            state: r.runtime.with_defaults(r.rings == Some(true)),
        })
    }

    fn lacks_required_splits(&self, package: &str) -> bool {
        self.db.lacks_required_splits(package)
    }

    fn install_facts(&self, package: &str) -> String {
        let Some(r) = self.db.get(package) else {
            return String::new();
        };
        let splits = match r.splits.as_slice() {
            [] => "none".to_string(),
            s => s.join(", "),
        };
        let missing = if self.db.lacks_required_splits(package) {
            " (the app asks for splits that are not installed)"
        } else {
            ""
        };
        format!(
            "Version: {} ({})\nABI: {}\nTarget SDK: {}\nSplits: {splits}{missing}",
            r.version_name,
            r.version_code,
            r.abi.as_deref().unwrap_or("none"),
            r.target_sdk,
        )
    }

    fn signers(&self, package: &str) -> Vec<String> {
        self.db
            .get(package)
            .map(|r| r.signing.signers)
            .unwrap_or_default()
    }
    fn installer(&self, package: &str) -> Option<String> {
        self.db.get(package).and_then(|r| r.installer)
    }

    fn rotated_from(&self, package: &str, signers: &[String]) -> bool {
        let [old] = signers else {
            return false;
        };
        self.db.get(package).is_some_and(|r| {
            r.signing.signers.len() == 1
                && r.signing.lineage.iter().any(|e| {
                    e.cert_sha256 == *old && e.flags & andruna_pkg::sig::CAP_INSTALLED_DATA != 0
                })
        })
    }

    fn update_runtime(
        &self,
        package: &str,
        f: &mut dyn FnMut(&mut RuntimeState) -> bool,
    ) -> io::Result<()> {
        self.db
            .update_runtime(package, f)
            .map(|_| ())
            .map_err(|e| io::Error::other(e.to_string()))
    }

    fn presentation(&self, pkg: &InstalledPackage) -> Presentation {
        let Some(r) = self.db.get(&pkg.name) else {
            return self.records.presentation(pkg);
        };
        // The label in the first of the user's languages, as the app shows
        // it.
        let lang = crate::locales::first();
        let icon = self
            .records
            .layout
            .app_dir()
            .join(&pkg.name)
            .join("icon.ico");
        Presentation {
            label: pick_label(&r.labels, &lang),
            icon: (r.has_icon && icon.is_file()).then_some(icon),
            window: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records() {
        let app = Path::new(r"C:\a\app\com.example.x");
        let p = Path::new("r.txt");
        let r = parse_record(
            "com.example.x",
            app,
            p,
            "salt=00112233445566778899aabbccddeeff\ncode=hello.dex;lib/b.jar\nmain=Hello\nargs=a;b\nmode=int\npermissions=android.permission.INTERNET\n",
        )
        .unwrap();
        assert_eq!(
            r.launch,
            Launchable::Main {
                code: vec![app.join("hello.dex"), app.join(r"lib\b.jar")],
                class: "Hello".into(),
                args: vec!["a".into(), "b".into()],
            }
        );
        assert_eq!(r.mode, "int");
        assert_eq!(r.permissions, vec!["android.permission.INTERNET"]);
        let f = parse_record(
            "com.example.x",
            app,
            p,
            "salt=00112233445566778899aabbccddeeff\n",
        )
        .unwrap();
        assert_eq!(f.launch, Launchable::Framework);
        assert_eq!(f.mode, "jit");
        for bad in [
            "code=a.dex\nmain=A\n",
            "salt=xyz\n",
            "salt=00112233445566778899aabbccddeeff\nmain=A\n",
            "salt=00112233445566778899aabbccddeeff\ncode=..\\x.dex\nmain=A\n",
            "salt=00112233445566778899aabbccddeeff\ncode=C:\\x.dex\nmain=A\n",
            "salt=00112233445566778899aabbccddeeff\nmode=fast\n",
            "garbage\n",
        ] {
            assert!(parse_record("com.example.x", app, p, bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn exec_records_and_presentation() {
        let app = Path::new(r"C:\a\app\com.example.x");
        let p = Path::new("r.txt");
        let text = "salt=00112233445566778899aabbccddeeff\nexec=gles_window\nargs=100\nlabel=GL test\nicon=../x.ico\n";
        let r = parse_record("com.example.x", app, p, text).unwrap();
        assert_eq!(
            r.launch,
            Launchable::Exec {
                program: app.join("gles_window"),
                args: vec!["100".into()],
            }
        );
        let pr = parse_presentation(app, &r.launch, text);
        assert_eq!(pr.label.as_deref(), Some("GL test"));
        // Outside the package (and missing): no icon.
        assert_eq!(pr.icon, None);
        assert!(pr.window, "exec programs get a window by default");
        let main = Launchable::Main {
            code: vec![],
            class: "A".into(),
            args: vec![],
        };
        assert!(!parse_presentation(app, &main, "").window);
        assert!(parse_presentation(app, &main, "window=yes\n").window);
        assert!(!parse_presentation(app, &r.launch, "window=no\n").window);
        for bad in [
            "salt=00112233445566778899aabbccddeeff\nexec=..\\x\n",
            "salt=00112233445566778899aabbccddeeff\nexec=x\nmain=A\ncode=a.dex\n",
        ] {
            assert!(parse_record("com.example.x", app, p, bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn labels_follow_the_ui_language() {
        let l = |v: &[(&str, &str)]| -> Vec<(String, String)> {
            v.iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect()
        };
        let he = "\u{5e4}\u{5ea}\u{5e7}\u{5d9}\u{5dd}";
        let labels = l(&[("", "Notes"), ("iw", he), ("fr", "Notes FR")]);
        assert_eq!(pick_label(&labels, "he").as_deref(), Some(he));
        assert_eq!(pick_label(&labels, "en").as_deref(), Some("Notes"));
        assert_eq!(pick_label(&l(&[("de", "X")]), "en").as_deref(), Some("X"));
        assert_eq!(pick_label(&[], "en"), None);
    }

    #[test]
    fn write_then_read() {
        let root = std::env::temp_dir().join(format!("andruna-sysd-store-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let layout = Layout::new(root.clone());
        let store = RecordStore::new(layout.clone());
        assert_eq!(store.get("com.example.y").unwrap(), None);
        fs::create_dir_all(layout.app_dir().join("com.example.y")).unwrap();
        assert!(
            store.get("com.example.y").is_err(),
            "installed without a record"
        );
        let p = InstalledPackage {
            name: "com.example.y".into(),
            salt: Salt::parse("00112233445566778899aabbccddeeff").unwrap(),
            launch: Launchable::Main {
                code: vec![layout.app_dir().join("com.example.y").join("a.dex")],
                class: "A".into(),
                args: vec![],
            },
            mode: "jit".into(),
            permissions: vec![],
            uid: None,
        };
        RecordStore::write(&layout, &p).unwrap();
        assert_eq!(store.get("com.example.y").unwrap(), Some(p));
        let _ = fs::remove_dir_all(&root);
    }
}
