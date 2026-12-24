//! microG as system packages (ADR 0178).
//!
//! Andruna ships microG's GmsCore (`com.google.android.gms`) and its
//! Companion (`com.android.vending`) unmodified, as microG's release
//! publishes them, signed by microG's key. The build fetches the files
//! pinned in `microg.json` (version, file names, SHA-256) into the install
//! folder's `microg\` (`cargo xtask fetch-microg`); sysd installs them as
//! system packages ([`andruna_pkg::store::Store::install_system`]) at its
//! start, and again when an Andruna update brings a newer version.
//!
//! A file is installed only when its package name is one the pin lists
//! and it is signed by microG's certificate alone (`signer` in the pin);
//! the store's own checks (signature, an update by the same key, no
//! downgrade) apply as to any install.
//!
//! microG is on by default (ADR 0182): the packages are presented to the
//! framework unless the user turned Google services off on the management
//! app's Google page (tier 0, docs/spec/07-google-services.md, kept in
//! `system\google-tier.txt` by [`crate::gms::tier`]). While off they are
//! installed but hidden from the supervisor, so they do not start and an
//! app's `GoogleApiAvailability` finds no Google Play services, as on a
//! device without them; a sign-in shows them while it runs
//! ([`Visibility`]).

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use andruna_pkg::store::Store;
use serde_json::Value;

use crate::{info, warn};

/// The pin: what the build fetches and sysd installs.
pub const PIN_JSON: &str = include_str!("../../../microg.json");

/// The folder of the install that holds the fetched files.
pub const BUNDLED_DIR: &str = "microg";

/// Overrides [`BUNDLED_DIR`] for development and tests.
pub const DIR_ENV: &str = "ANDRUNA_MICROG_DIR";

/// microG's GmsCore.
pub const GMS: &str = "com.google.android.gms";

/// microG's Companion.
pub const VENDING: &str = "com.android.vending";

/// `microg.json`.
#[derive(Clone, Debug)]
pub struct Pin {
    /// microG's release version.
    pub version: String,
    /// The release's download address (ends with `/`).
    pub release: String,
    /// SHA-256 of microG's signing certificate (DER), lowercase hex.
    pub signer: String,
    pub packages: Vec<PinnedPackage>,
}

/// One pinned file.
#[derive(Clone, Debug)]
pub struct PinnedPackage {
    pub name: String,
    pub file: String,
    pub version_code: u64,
    pub sha256: String,
    pub size: u64,
}

fn text(v: &Value, key: &str) -> Option<String> {
    v.get(key)?.as_str().map(str::to_string)
}

/// Reads a pin (`microg.json`'s format); `None` when a field is missing.
pub fn parse(json: &str) -> Option<Pin> {
    let v: Value = serde_json::from_str(json).ok()?;
    let mut packages = Vec::new();
    for p in v.get("packages")?.as_array()? {
        packages.push(PinnedPackage {
            name: text(p, "name")?,
            file: text(p, "file")?,
            version_code: p.get("version_code")?.as_u64()?,
            sha256: text(p, "sha256")?,
            size: p.get("size")?.as_u64()?,
        });
    }
    Some(Pin {
        version: text(&v, "version")?,
        release: text(&v, "release")?,
        signer: text(&v, "signer")?,
        packages,
    })
}

/// The pin built into sysd.
pub fn pin() -> Pin {
    parse(PIN_JSON).expect("microg.json is checked by the tests")
}

/// The folder sysd installs microG from: [`DIR_ENV`], else `microg\`
/// beside sysd.
pub fn bundled_dir(exe_dir: &Path) -> PathBuf {
    std::env::var_os(DIR_ENV)
        .map(PathBuf::from)
        .unwrap_or_else(|| exe_dir.join(BUNDLED_DIR))
}

fn system_dir(root: &Path) -> PathBuf {
    root.join("system")
}

/// Whether Google services (tier 1, microG) are on for the user whose
/// data is under `root`: on unless the user turned them off
/// ([`crate::gms::tier`]).
pub fn enabled(root: &Path) -> bool {
    crate::gms::tier::get(&system_dir(root)) == andruna_ipc::proto::google::tier::MICROG
}

/// Keeps the user's choice: Google services on (tier 1) or off (tier 0).
/// The supervisor applies it at once when it comes through
/// [`crate::gms::GoogleServices::set_tier`]; written here alone, the
/// framework learns it at the system server's next start.
pub fn set_enabled(root: &Path, on: bool) -> io::Result<()> {
    use andruna_ipc::proto::google::tier;
    crate::gms::tier::set(
        &system_dir(root),
        if on { tier::MICROG } else { tier::NONE },
    )
}

/// Whether the microG packages are shown to the supervisor and the
/// framework: Google services are on, or a sign-in runs
/// ([`crate::gms::GoogleServices::microg_enabled`], which the supervisor
/// passes to [`Visibility::apply`]).
#[derive(Debug)]
pub struct Visibility {
    root: PathBuf,
    /// A sign-in runs (or the last state applied said on).
    forced: AtomicBool,
    /// What the supervisor last applied (announced or hidden).
    applied: AtomicBool,
}

impl Visibility {
    /// The visibility for the user whose data is under `root`, as the
    /// tier keeps it.
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            forced: AtomicBool::new(false),
            applied: AtomicBool::new(enabled(root)),
        }
    }

    /// Whether the packages are shown now.
    pub fn shown(&self) -> bool {
        self.forced.load(Ordering::SeqCst) || enabled(&self.root)
    }

    /// Whether `record` is hidden now: a system package while not
    /// [`Self::shown`].
    pub fn hides(&self, record: &andruna_pkg::db::PackageRecord) -> bool {
        record.system && !self.shown()
    }

    /// Takes the state the Google services report (`on`: tier 1 or a
    /// sign-in runs). Returns whether it differs from the state applied
    /// last, that is whether the framework must learn of it.
    pub fn apply(&self, on: bool) -> bool {
        self.forced.store(on, Ordering::SeqCst);
        self.applied.swap(on, Ordering::SeqCst) != on
    }
}

/// What [`install_bundled`] did with one pinned package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Installed (or updated to) this version code.
    Installed { version_code: u64, updated: bool },
    /// The installed version is the pinned one or newer.
    Current { version_code: u64 },
    /// The file is not in the folder.
    Missing,
    /// Not installed, with the reason.
    Refused(String),
}

/// Checks a file against the pin before it is installed: package name,
/// version code and signer.
pub fn check(
    apk: &andruna_pkg::apk::ParsedApk,
    p: &PinnedPackage,
    signer: &str,
) -> Result<(), String> {
    if apk.manifest.package != p.name {
        return Err(format!(
            "{} is the package {}, not the pinned {}",
            p.file, apk.manifest.package, p.name
        ));
    }
    if apk.manifest.version_code != p.version_code {
        return Err(format!(
            "{} has version code {}, not the pinned {}",
            p.file, apk.manifest.version_code, p.version_code
        ));
    }
    if apk.signing.signers != [signer] {
        return Err(format!(
            "{} is not signed by microG's certificate alone (signers {:?})",
            p.file, apk.signing.signers
        ));
    }
    Ok(())
}

/// Installs or updates the pinned packages from `dir` as system packages.
/// A package already installed at the pinned version or newer is left as
/// it is; `running` refuses to replace one whose app runs.
pub fn install_bundled(
    store: &Store,
    dir: &Path,
    pin: &Pin,
    running: &dyn Fn(&str) -> bool,
) -> Vec<(String, Outcome)> {
    pin.packages
        .iter()
        .map(|p| (p.name.clone(), install_one(store, dir, pin, p, running)))
        .collect()
}

fn install_one(
    store: &Store,
    dir: &Path,
    pin: &Pin,
    p: &PinnedPackage,
    running: &dyn Fn(&str) -> bool,
) -> Outcome {
    if let Some(r) = store.get(&p.name)
        && r.version_code >= p.version_code
        && r.signing.signers == [pin.signer.as_str()]
    {
        return Outcome::Current {
            version_code: r.version_code,
        };
    }
    let file = dir.join(&p.file);
    if !file.is_file() {
        return Outcome::Missing;
    }
    let parsed = match andruna_pkg::apk::parse_file(&file) {
        Ok(a) => a,
        Err(e) => return Outcome::Refused(e.to_string()),
    };
    if let Err(e) = check(&parsed, p, &pin.signer) {
        return Outcome::Refused(e);
    }
    match store.install_system(&[file], running) {
        Ok(r) => Outcome::Installed {
            version_code: r.record.version_code,
            updated: r.updated,
        },
        Err(e) => Outcome::Refused(e.to_string()),
    }
}

/// [`install_bundled`] from the install folder, with its outcome in the
/// log. Nothing happens without the folder (a development build). Returns
/// whether a package was installed or updated.
pub fn install_at_start(store: &Store, exe_dir: &Path, running: &dyn Fn(&str) -> bool) -> bool {
    let dir = bundled_dir(exe_dir);
    if !dir.is_dir() {
        info!("microg_not_bundled", dir = dir.display());
        return false;
    }
    let pin = pin();
    let mut changed = false;
    for (package, outcome) in install_bundled(store, &dir, &pin, running) {
        changed |= matches!(outcome, Outcome::Installed { .. });
        match outcome {
            Outcome::Installed {
                version_code,
                updated,
            } => info!(
                "microg_installed",
                package = package,
                version_code = version_code,
                updated = updated,
                release = pin.version
            ),
            Outcome::Current { version_code } => {
                info!(
                    "microg_current",
                    package = package,
                    version_code = version_code
                )
            }
            Outcome::Missing => warn!("microg_missing", package = package, dir = dir.display()),
            Outcome::Refused(why) => warn!("microg_refused", package = package, reason = why),
        }
    }
    changed
}

/// After the user removed `package`: another build of one of microG's
/// packages (such as Google's own services) kept microG out while it was
/// there, so microG is installed now and not only at sysd's next start.
/// Off the caller's path; `None` when `package` is no package of microG's.
pub fn install_after_removal(
    store: &std::sync::Arc<Store>,
    supervisor: &std::sync::Arc<crate::supervisor::Supervisor>,
    package: &str,
) -> Option<std::thread::JoinHandle<()>> {
    if ![GMS, VENDING].contains(&package) {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    let exe_dir = exe.parent()?.to_path_buf();
    let store = store.clone();
    let sup = supervisor.clone();
    std::thread::Builder::new()
        .name("microg-install".into())
        .spawn(move || {
            let running = |p: &str| sup.is_running(p);
            if install_at_start(&store, &exe_dir, &running) {
                sup.announce_microg();
            }
        })
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_hex(s: &str, len: usize) -> bool {
        s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    }

    #[test]
    fn the_pin_is_complete() {
        let p = pin();
        assert!(is_hex(&p.signer, 64), "{}", p.signer);
        // The permissions microG alone holds go by the same identity.
        assert_eq!(p.signer, andruna_pkg::protection::MICROG_SIGNER);
        assert_eq!(GMS, andruna_pkg::protection::MICROG_PACKAGE);
        assert!(
            p.release
                .starts_with("https://github.com/microg/GmsCore/releases/download/")
        );
        assert!(p.release.ends_with(&format!("v{}/", p.version)));
        let names: Vec<&str> = p.packages.iter().map(|x| x.name.as_str()).collect();
        assert_eq!(names, [GMS, VENDING]);
        for x in &p.packages {
            assert!(is_hex(&x.sha256, 64), "{}", x.sha256);
            assert!(x.size > 0);
            assert_eq!(x.file, format!("{}-{}.apk", x.name, x.version_code));
        }
    }

    #[test]
    fn google_services_are_on_unless_turned_off() {
        let root = std::env::temp_dir().join(format!("andruna-microg-tier-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        assert!(enabled(&root), "no choice kept: microG");
        set_enabled(&root, false).unwrap();
        assert!(!enabled(&root));
        set_enabled(&root, true).unwrap();
        assert!(enabled(&root));
        std::fs::write(root.join("system").join("google-tier.txt"), "garbage\n").unwrap();
        assert!(enabled(&root), "not a choice: the default");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_sign_in_shows_microg_while_it_is_off() {
        let root = std::env::temp_dir().join(format!("andruna-microg-vis-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        set_enabled(&root, false).unwrap();
        let v = Visibility::new(&root);
        assert!(!v.shown());
        // A sign-in starts: shown, and the change is to be applied once.
        assert!(v.apply(true));
        assert!(v.shown());
        assert!(!v.apply(true));
        // It ends without an account: hidden again.
        assert!(v.apply(false));
        assert!(!v.shown());
        // The user turns microG on: the tier shows it, whatever the
        // sign-in state says.
        set_enabled(&root, true).unwrap();
        assert!(v.apply(true));
        assert!(v.shown());
        let _ = std::fs::remove_dir_all(&root);
    }
}
