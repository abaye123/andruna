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
//! Google services are off until the user turns them on by signing in
//! (tier 0, docs/spec/07-google-services.md): while off, the packages are
//! installed but not presented to the framework, so an app's
//! `GoogleApiAvailability` finds no Google Play services, as on a device
//! without them. The state is `system\google-tier.txt`
//! (`andruna-google-tier 1`, then `0` or `1`), written by the account
//! sign-in; a missing or unreadable file is tier 0.

use std::io;
use std::path::{Path, PathBuf};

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

/// The tier file, shared with the account sign-in (issue 21's
/// `gms::tier`, which writes it): `system\google-tier.txt`.
const STATE_FILE: &str = "google-tier.txt";

/// The tier file's first line, its format version.
const TIER_HEADER: &str = "andruna-google-tier 1";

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

fn state_path(root: &Path) -> PathBuf {
    root.join("system").join(STATE_FILE)
}

/// Whether Google services (tier 1, microG) are on for the user whose
/// data is under `root`. Off unless the tier file says 1.
pub fn enabled(root: &Path) -> bool {
    std::fs::read_to_string(state_path(root)).is_ok_and(|s| parse_tier(&s) == Some(1))
}

/// The tier file: the header line [`TIER_HEADER`], then `0` or `1`.
/// Anything else is unreadable (tier 0).
fn parse_tier(text: &str) -> Option<u32> {
    let mut lines = text.lines().map(str::trim);
    if lines.next()? != TIER_HEADER {
        return None;
    }
    match lines.next()? {
        "0" => Some(0),
        "1" => Some(1),
        _ => None,
    }
}

/// Turns Google services on or off (tier 1 or tier 0). The framework
/// learns the packages at the system server's next start, which announces
/// every package [`crate::apps::store::DatabaseStore`] lists.
pub fn set_enabled(root: &Path, on: bool) -> io::Result<()> {
    let p = state_path(root);
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = p.with_extension("tmp");
    let tier = if on { 1 } else { 0 };
    std::fs::write(&tmp, format!("{TIER_HEADER}\n{tier}\n"))?;
    std::fs::rename(&tmp, &p)
}

/// Whether `package` is one of the system packages that stay hidden from
/// the framework while Google services are off.
pub fn hidden(root: &Path, record: &andruna_pkg::db::PackageRecord) -> bool {
    record.system && !enabled(root)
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
/// log. Nothing happens without the folder (a development build).
pub fn install_at_start(store: &Store, exe_dir: &Path, running: &dyn Fn(&str) -> bool) {
    let dir = bundled_dir(exe_dir);
    if !dir.is_dir() {
        info!("microg_not_bundled", dir = dir.display());
        return;
    }
    let pin = pin();
    for (package, outcome) in install_bundled(store, &dir, &pin, running) {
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
    fn google_services_are_off_until_turned_on() {
        let root = std::env::temp_dir().join(format!("andruna-microg-tier-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        assert!(!enabled(&root), "no state: tier 0");
        set_enabled(&root, true).unwrap();
        assert!(enabled(&root));
        set_enabled(&root, false).unwrap();
        assert!(!enabled(&root));
        std::fs::write(state_path(&root), "garbage\n").unwrap();
        assert!(!enabled(&root));
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(parse_tier("andruna-google-tier 1\n1\n"), Some(1));
        assert_eq!(parse_tier("andruna-google-tier 1\r\n0\r\n"), Some(0));
        assert_eq!(parse_tier("1\n"), None);
        assert_eq!(parse_tier("andruna-google-tier 2\n1\n"), None);
        assert_eq!(parse_tier("andruna-google-tier 1\n2\n"), None);
    }
}
