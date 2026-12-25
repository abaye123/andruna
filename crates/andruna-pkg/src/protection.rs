//! Who declares a permission, and who gets it at install (ADR 0196).
//!
//! As Android's permission manager decides it: a permission has one owner,
//! the package that declares it, and the owner's declaration says how it is
//! protected. A `normal` permission goes to every package that requests it.
//! A `signature` one goes to packages signed by the owner's certificate
//! (key rotation included), or by a certificate the owner lists
//! (`knownSigner`). The other flags name kinds of packages Andruna does not
//! have (`privileged`, `role`, `installer`, `verifier`, ...) or a user's
//! decision made elsewhere (`appop`, `development`), so they grant nothing.
//! The exceptions are `pre23`, which Android grants at install to apps
//! that target an API level below 23, and the few permissions of
//! `GRANTED_WITHOUT_SETTING` and `GRANTED_TO_MICROG`. A permission nobody
//! declares is held by nobody.
//!
//! The owner of a name is the platform, then a system package Andruna
//! ships (as on Android, where the system's packages are there first), then
//! the package installed first. [`Registry::duplicate`] refuses the install
//! of a package that declares another signer's permission.
//!
//! Nothing is stored about grants: they follow from the records, so a
//! declaring package that is installed later, updated or removed changes
//! what the others hold at once.

use std::collections::HashMap;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::db::PackageRecord;
use crate::permissions::RUNTIME_PERMISSIONS_SDK;
use crate::sig::{CAP_PERMISSION, SigningDetails};

/// `PermissionInfo.PROTECTION_MASK_BASE`.
const BASE: u32 = 0xf;
const NORMAL: u32 = 0;
pub(crate) const DANGEROUS: u32 = 1;
const SIGNATURE: u32 = 2;
/// The old name of `signature|privileged`.
const SIGNATURE_OR_SYSTEM: u32 = 3;
const FLAG_PRE23: u32 = 0x80;
const FLAG_KNOWN_SIGNER: u32 = 0x0800_0000;

/// Platform signature permissions an ordinary app holds because it requests
/// them, where Android asks the user on a settings page Andruna does not
/// have. Nothing else belongs here.
///
/// - `SCHEDULE_EXACT_ALARM`: "Alarms and reminders". Without it alarm
///   clocks and calendars that target API 34 or later could not ring on
///   time, and the user could not allow it (ADR 0105).
const GRANTED_WITHOUT_SETTING: &[&str] = &["android.permission.SCHEDULE_EXACT_ALARM"];

/// microG's GmsCore, and the SHA-256 of its signing certificate as
/// `microg.json` pins it (a test of andruna-sysd compares the two).
pub const MICROG_PACKAGE: &str = "com.google.android.gms";
pub const MICROG_SIGNER: &str = "9bd06727e62796c0130eb6dab39b73157451582cbd138e86c468acc395d14165";

/// Platform signature permissions microG holds because it requests them, as
/// a privileged app of a device's system image does. Only the genuine one
/// ([`is_microg`]). Nothing else belongs here without a decision.
///
/// - `UPDATE_APP_OPS_STATS`: noting and starting app ops for the apps it
///   serves, which are the ones that use the location.
/// - `PROVIDE_DEFAULT_ENABLED_CREDENTIAL_SERVICE`: its credential provider
///   service is asked for "Sign in with Google" without the user enabling
///   it, as Google Play services' is on a device (ADR 0282).
const GRANTED_TO_MICROG: &[&str] = &[
    "android.permission.UPDATE_APP_OPS_STATS",
    "android.permission.PROVIDE_DEFAULT_ENABLED_CREDENTIAL_SERVICE",
];

/// Whether `rec` is microG: its name, signed by its certificate alone (the
/// check that Google's certificate is presented by, ADR 0179).
pub(crate) fn is_microg(rec: &PackageRecord) -> bool {
    rec.package == MICROG_PACKAGE && rec.signing.signers == [MICROG_SIGNER]
}

/// The platform's permissions (`name level` lines).
const PLATFORM: &str = include_str!("platform_permissions.txt");

/// A permission a package declares (`<permission>`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeclaredPermission {
    pub name: String,
    /// `android:protectionLevel`: the base level and its flags.
    pub level: u32,
    /// `android:knownCerts`: SHA-256 digests, lowercase hex.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub known_certs: Vec<String>,
}

impl DeclaredPermission {
    pub(crate) fn is_dangerous(&self) -> bool {
        self.level & BASE == DANGEROUS
    }
}

fn platform() -> &'static HashMap<&'static str, u32> {
    static T: OnceLock<HashMap<&'static str, u32>> = OnceLock::new();
    T.get_or_init(|| parse_platform(PLATFORM))
}

fn parse_platform(text: &str) -> HashMap<&str, u32> {
    text.lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| {
            let (name, level) = l.split_once(' ')?;
            Some((name, u32::from_str_radix(level.trim(), 16).ok()?))
        })
        .collect()
}

/// The platform's `dangerous` permissions, sorted.
#[cfg(test)]
pub(crate) fn dangerous() -> impl Iterator<Item = &'static str> {
    let mut all: Vec<_> = platform()
        .iter()
        .filter(|(_, l)| **l & BASE == DANGEROUS)
        .map(|(n, _)| *n)
        .collect();
    all.sort_unstable();
    all.into_iter()
}

/// The owner of a permission that is not the platform's.
#[derive(Clone, Debug)]
struct Owner {
    package: String,
    signing: SigningDetails,
    permission: DeclaredPermission,
}

/// The permissions the installed packages declare, each with its owner.
#[derive(Clone, Debug, Default)]
pub struct Registry {
    owners: HashMap<String, Owner>,
}

impl Registry {
    pub fn new<'a>(packages: impl Iterator<Item = &'a PackageRecord>) -> Self {
        let mut all: Vec<&PackageRecord> = packages
            .filter(|r| r.declared.as_ref().is_some_and(|d| !d.is_empty()))
            .collect();
        all.sort_by_key(|r| (!r.system, r.installed_ms, &r.package));
        let mut owners = HashMap::new();
        for r in all {
            for p in r.declared.iter().flatten() {
                if platform().contains_key(p.name.as_str()) {
                    // Android ignores a declaration of the platform's.
                    continue;
                }
                owners.entry(p.name.clone()).or_insert_with(|| Owner {
                    package: r.package.clone(),
                    signing: r.signing.clone(),
                    permission: p.clone(),
                });
            }
        }
        Self { owners }
    }

    /// Whether `rec`, which requests `name`, may hold it: what the
    /// permission's protection says, before any question to the user
    /// ([`crate::permissions::holds`] adds the runtime permissions).
    pub fn allows(&self, rec: &PackageRecord, name: &str) -> bool {
        if let Some(&level) = platform().get(name) {
            return match level & BASE {
                NORMAL | DANGEROUS => true,
                // No package is signed by the platform's certificate.
                _ => {
                    level & FLAG_PRE23 != 0 && rec.target_sdk < RUNTIME_PERMISSIONS_SDK
                        || GRANTED_WITHOUT_SETTING.contains(&name)
                        || GRANTED_TO_MICROG.contains(&name) && is_microg(rec)
                }
            };
        }
        let Some(o) = self.owners.get(name) else {
            return false;
        };
        let level = o.permission.level;
        match level & BASE {
            NORMAL | DANGEROUS => true,
            base => {
                matches!(base, SIGNATURE | SIGNATURE_OR_SYSTEM)
                    && o.signing.has_common_signer(&rec.signing, CAP_PERMISSION)
                    || level & FLAG_KNOWN_SIGNER != 0
                        && rec.signing.is_signed_by_known(&o.permission.known_certs)
                    || level & FLAG_PRE23 != 0 && rec.target_sdk < RUNTIME_PERMISSIONS_SDK
            }
        }
    }

    /// Whether `name` is a `dangerous` permission that a package declares:
    /// the user is asked for it, as for the platform's
    /// ([`crate::permissions::RUNTIME`]). The platform's own names are not
    /// answered here.
    pub fn declared_dangerous(&self, name: &str) -> bool {
        self.owners
            .get(name)
            .is_some_and(|o| o.permission.is_dangerous())
    }

    /// The first permission of `declared` that another signer's package
    /// owns, with that package: Android refuses such an install
    /// (`INSTALL_FAILED_DUPLICATE_PERMISSION`), since the package's
    /// components would be guarded by somebody else's permission.
    pub fn duplicate(
        &self,
        package: &str,
        signing: &SigningDetails,
        declared: &[DeclaredPermission],
    ) -> Option<(String, String)> {
        declared.iter().find_map(|p| {
            let o = self.owners.get(&p.name)?;
            let same = o.package == package
                || o.signing.check_capability(signing, CAP_PERMISSION)
                || signing.check_capability(&o.signing, CAP_PERMISSION);
            (!same).then(|| (p.name.clone(), o.package.clone()))
        })
    }
}

/// Whether the user can be asked about a declared permission by its name: a
/// qualified name of plain characters (no line breaks or direction marks
/// that change the question's text), and none that looks like one of the
/// platform's groups.
pub fn can_be_shown(name: &str) -> bool {
    name.len() <= 255
        && name.contains('.')
        && !name.starts_with("android.permission-group.")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Keeps the level of a permission an update turns from another level into
/// a `dangerous` one, as Android does: what was protected by a signature
/// does not open by an update.
pub fn keep_levels(old: &[DeclaredPermission], new: &mut [DeclaredPermission]) {
    for p in new.iter_mut().filter(|p| p.is_dangerous()) {
        if let Some(o) = old.iter().find(|o| o.name == p.name && !o.is_dangerous()) {
            p.level = o.level;
            p.known_certs = o.known_certs.clone();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::permissions::{granted, holds};
    use crate::sig::LineageEntry;

    const PERM: &str = "org.example.permission.PRIVATE";

    fn rec(package: &str, signer: &str, requests: &[&str]) -> PackageRecord {
        let mut r = crate::db::tests::rec(package, 10_000);
        r.signing.signers = vec![signer.into()];
        r.permissions = requests.iter().map(|s| s.to_string()).collect();
        r.declared = Some(Vec::new());
        r
    }

    fn declares(mut r: PackageRecord, name: &str, level: u32) -> PackageRecord {
        r.declared.get_or_insert_default().push(DeclaredPermission {
            name: name.into(),
            level,
            known_certs: Vec::new(),
        });
        r
    }

    fn rotated(mut r: PackageRecord, past: &str, flags: u32) -> PackageRecord {
        let now = r.signing.signers[0].clone();
        r.signing.lineage = vec![
            LineageEntry {
                cert_sha256: past.into(),
                flags,
            },
            LineageEntry {
                cert_sha256: now,
                flags: 0x17,
            },
        ];
        r
    }

    #[test]
    fn accounts_are_shared_along_a_rotated_certificate() {
        let shares =
            |a: &PackageRecord, b: &PackageRecord| a.signing.shares_accounts_with(&b.signing);
        let old = rec("org.example.a", "aa", &[]);
        let new = |flags| rotated(rec("org.example.b", "bb", &[]), "aa", flags);
        let stranger = rec("org.example.c", "cc", &[]);
        assert!(shares(&old, &old) && !shares(&old, &stranger));
        // The authenticator rotated: with the older key only while it
        // still trusts that one with its accounts.
        assert!(shares(&new(crate::sig::CAP_AUTH), &old));
        assert!(!shares(&new(crate::sig::CAP_PERMISSION), &old));
        // The other app rotated from the authenticator's key.
        assert!(shares(&old, &new(0)));
        assert!(!shares(&new(0x17), &stranger) && !shares(&stranger, &new(0x17)));
        let mut none = stranger.clone();
        none.signing.signers.clear();
        assert!(!shares(&none, &none));
    }

    fn held(all: &[&PackageRecord], who: &PackageRecord) -> bool {
        holds(who, &Registry::new(all.iter().copied()), PERM)
    }

    #[test]
    fn a_signature_permission_is_the_declarers_certificate_only() {
        let owner = declares(rec("org.example.owner", "aa", &[PERM]), PERM, SIGNATURE);
        let friend = rec("org.example.friend", "aa", &[PERM]);
        let stranger = rec("org.example.stranger", "bb", &[PERM]);
        let all = [&owner, &friend, &stranger];
        assert!(held(&all, &owner));
        assert!(held(&all, &friend));
        assert!(!held(&all, &stranger));
        // Not requested: not held, whatever the certificate.
        assert!(!held(&all, &rec("org.example.other", "aa", &[])));
        // The declarer is not installed (yet, or any more): nobody holds it.
        assert!(!held(&[&friend, &stranger], &friend));
    }

    #[test]
    fn flags_for_packages_andruna_does_not_have_grant_nothing() {
        let stranger = rec("org.example.stranger", "bb", &[PERM]);
        for level in [
            0x12,       // signature|privileged
            0x3,        // signatureOrSystem
            0x400_0002, // signature|role
            0x42,       // signature|appop
            0x22,       // signature|development
            0x4,        // internal
            0x400_0004, // internal|role
            0x800_0002, // signature|knownSigner, no certificate listed
            0xf,        // unknown
        ] {
            let owner = declares(rec("org.example.owner", "aa", &[]), PERM, level);
            assert!(!held(&[&owner, &stranger], &stranger), "{level:#x}");
        }
        // internal is not the declarer's certificate either.
        let owner = declares(rec("org.example.owner", "aa", &[PERM]), PERM, 4);
        assert!(!held(&[&owner], &owner));
        // normal, and normal with flags (instant, appop).
        for level in [0, 0x1000, 0x40] {
            let owner = declares(rec("org.example.owner", "aa", &[]), PERM, level);
            assert!(held(&[&owner, &stranger], &stranger), "{level:#x}");
        }
    }

    #[test]
    fn a_declared_dangerous_permission_waits_for_the_user() {
        // dangerous, and dangerous|instant.
        for level in [DANGEROUS, 0x1001] {
            let owner = declares(rec("org.example.owner", "aa", &[PERM]), PERM, level);
            let mut app = rec("org.example.app", "bb", &[PERM]);
            app.target_sdk = 34;
            assert!(!held(&[&owner, &app], &app), "{level:#x}");
            // Neither the declarer nor its certificate gets it unasked.
            let mut own = owner.clone();
            own.target_sdk = 34;
            assert!(!held(&[&own], &own), "{level:#x}");
            app.runtime.grant(PERM, false);
            assert!(held(&[&owner, &app], &app), "{level:#x}");
            // The declarer is gone: nobody holds it.
            assert!(!held(&[&app], &app), "{level:#x}");
            // Below API 23 it is held from install.
            let mut old = rec("org.example.old", "bb", &[PERM]);
            old.target_sdk = 22;
            assert!(held(&[&owner, &old], &old), "{level:#x}");
        }
        // A platform name that a package declares is not the package's.
        let taker = declares(
            rec("org.example.taker", "aa", &[]),
            "android.permission.INTERNET",
            DANGEROUS,
        );
        let r = Registry::new([&taker].into_iter());
        assert!(!r.declared_dangerous("android.permission.INTERNET"));
    }

    #[test]
    fn misleading_names_are_not_asked_for() {
        for ok in [
            "org.example.owner.READ",
            "android.vendor.SECRET",
            "a.b-c_D9",
        ] {
            assert!(can_be_shown(ok), "{ok}");
        }
        for bad in [
            "CAMERA",
            "",
            "android.permission-group.CAMERA",
            "a.b\nall your files",
            "a.b\u{2069} c",
        ] {
            assert!(!can_be_shown(bad), "{bad:?}");
        }
        assert!(!can_be_shown(&"a.".repeat(200)));
    }

    #[test]
    fn a_known_signer_holds_it() {
        let mut owner = declares(rec("org.example.owner", "aa", &[]), PERM, 0x800_0002);
        owner.declared.as_mut().unwrap()[0].known_certs = vec!["bb".into(), "cc".into()];
        let known = rec("org.example.known", "bb", &[PERM]);
        let stranger = rec("org.example.stranger", "dd", &[PERM]);
        let before = rotated(rec("org.example.rotated", "ee", &[PERM]), "cc", 0x17);
        let mut two = rec("org.example.two", "bb", &[PERM]);
        two.signing.signers = vec!["bb".into(), "dd".into()];
        let all = [&owner, &known, &stranger, &before, &two];
        assert!(held(&all, &known));
        assert!(held(&all, &before));
        assert!(!held(&all, &stranger));
        // Every signer of a package with several must be known.
        assert!(!held(&all, &two));
    }

    #[test]
    fn rotated_keys_share_a_permission_as_the_lineage_says() {
        let owner = || declares(rec("org.example.owner", "new", &[]), PERM, SIGNATURE);
        let old = rec("org.example.old", "old", &[PERM]);
        // The declarer rotated, and still shares permissions with the old key.
        let shares = rotated(owner(), "old", 0x17);
        assert!(held(&[&shares, &old], &old));
        // It rotated and took that capability from the old key.
        let cut = rotated(owner(), "old", 0x17 & !CAP_PERMISSION);
        assert!(!held(&[&cut, &old], &old));
        // The requester rotated from the declarer's key.
        let first = declares(rec("org.example.owner", "old", &[]), PERM, SIGNATURE);
        let newer = rotated(rec("org.example.newer", "new", &[PERM]), "old", 0);
        assert!(held(&[&first, &newer], &newer));
    }

    #[test]
    fn the_system_then_the_first_installed_owns_a_name() {
        let mut first = declares(rec("org.example.z", "aa", &[PERM]), PERM, SIGNATURE);
        let mut second = declares(rec("org.example.a", "bb", &[PERM]), PERM, NORMAL);
        first.installed_ms = 1;
        second.installed_ms = 2;
        let r = Registry::new([&first, &second].into_iter());
        assert!(r.allows(&first, PERM) && !r.allows(&second, PERM));
        // A squatter that was there before the system package owns nothing.
        second.system = true;
        second.declared.as_mut().unwrap()[0].level = SIGNATURE;
        let r = Registry::new([&first, &second].into_iter());
        assert!(!r.allows(&first, PERM) && r.allows(&second, PERM));
    }

    #[test]
    fn a_duplicate_declaration_of_another_signer_is_found() {
        let owner = declares(rec("org.example.owner", "aa", &[]), PERM, SIGNATURE);
        let r = Registry::new([&owner].into_iter());
        let d = owner.declared.clone().unwrap();
        let other = rec("org.example.other", "bb", &[]).signing;
        assert_eq!(
            r.duplicate("org.example.other", &other, &d),
            Some((PERM.into(), "org.example.owner".into()))
        );
        assert_eq!(r.duplicate("org.example.friend", &owner.signing, &d), None);
        assert_eq!(r.duplicate("org.example.owner", &other, &d), None);
        // A platform name is ignored, not refused.
        let net = DeclaredPermission {
            name: "android.permission.INTERNET".into(),
            level: SIGNATURE,
            known_certs: Vec::new(),
        };
        assert_eq!(r.duplicate("org.example.other", &other, &[net]), None);
    }

    #[test]
    fn platform_permissions_follow_the_platforms_levels() {
        let names = [
            "android.permission.INTERNET",
            "android.permission.READ_SYNC_SETTINGS",
            "android.permission.SCHEDULE_EXACT_ALARM",
            "android.permission.SYSTEM_ALERT_WINDOW",
            "android.permission.WRITE_SETTINGS",
            "android.permission.INSTALL_PACKAGES",
            "android.permission.DUMP",
            "android.permission.NOT_A_PERMISSION",
        ];
        let mut r = rec("org.example.app", "aa", &names);
        let none = Registry::default();
        assert_eq!(granted(&r, &none), names[..3]);
        // pre23, for an app below API 23 only.
        r.target_sdk = 22;
        assert_eq!(granted(&r, &none), names[..5]);
        // A declaration of a platform name changes nothing.
        let taker = declares(r.clone(), "android.permission.DUMP", NORMAL);
        assert!(!holds(
            &taker,
            &Registry::new([&taker].into_iter()),
            "android.permission.DUMP"
        ));
        // Nor does being one of Andruna's system packages.
        r.system = true;
        assert!(!holds(&r, &none, "android.permission.DUMP"));
    }

    #[test]
    fn only_the_genuine_microg_holds_its_permissions() {
        for name in [
            "android.permission.UPDATE_APP_OPS_STATS",
            "android.permission.PROVIDE_DEFAULT_ENABLED_CREDENTIAL_SERVICE",
        ] {
            only_microg_holds(name);
        }
    }

    fn only_microg_holds(name: &str) {
        let none = Registry::default();
        let gms = rec(
            MICROG_PACKAGE,
            MICROG_SIGNER,
            &[name, "android.permission.DUMP"],
        );
        assert_eq!(granted(&gms, &none), [name]);
        // Not requested: not held.
        assert!(!holds(
            &rec(MICROG_PACKAGE, MICROG_SIGNER, &[]),
            &none,
            name
        ));
        // Its name with another signature, or with a second signer.
        assert!(!holds(&rec(MICROG_PACKAGE, "aa", &[name]), &none, name));
        let mut two = gms.clone();
        two.signing.signers.push("aa".into());
        assert!(!holds(&two, &none, name));
        // Its certificate under another name, and any other app, also as a
        // system package.
        assert!(!holds(
            &rec("org.example.app", MICROG_SIGNER, &[name]),
            &none,
            name
        ));
        let mut app = rec("org.example.app", "aa", &[name]);
        assert!(!holds(&app, &none, name));
        app.system = true;
        assert!(!holds(&app, &none, name));
        // A key that rotated from microG's is not microG's.
        let after = rotated(rec(MICROG_PACKAGE, "aa", &[name]), MICROG_SIGNER, 0x17);
        assert!(!holds(&after, &none, name));
    }

    #[test]
    fn an_update_does_not_turn_a_signature_permission_dangerous() {
        let p = |level| DeclaredPermission {
            name: PERM.into(),
            level,
            known_certs: Vec::new(),
        };
        let mut new = [p(DANGEROUS)];
        keep_levels(&[p(SIGNATURE)], &mut new);
        assert_eq!(new, [p(SIGNATURE)]);
        let mut new = [p(NORMAL)];
        keep_levels(&[p(SIGNATURE)], &mut new);
        assert_eq!(new, [p(NORMAL)]);
    }

    /// The table is what the pinned platform declares. Runs where the guest
    /// is staged (`cargo xtask fetch-guest`).
    #[test]
    fn the_platform_table_is_the_frameworks() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let apk = root.join("out/framework/framework-res.apk");
        if !apk.is_file() {
            eprintln!("skipped: {} is not staged", apk.display());
            return;
        }
        let mut want = std::collections::BTreeMap::<String, u32>::new();
        // `android` is no name an app can have, so the manifest model gets
        // another one.
        let bytes = std::fs::read(&apk).unwrap();
        let zip = crate::zip::Archive::parse(&bytes).unwrap();
        let entry = zip.find("AndroidManifest.xml").unwrap();
        let mut root_element = crate::axml::parse(&zip.read(entry).unwrap()).unwrap();
        for a in root_element
            .attrs
            .iter_mut()
            .filter(|a| a.name == "package")
        {
            a.value = crate::axml::Value::String("android.platform".into());
        }
        let manifest = crate::manifest::from_element(&root_element).unwrap();
        for p in manifest.declared {
            // Declared once per state of a build flag: the stricter one.
            let l = want.entry(p.name).or_insert(p.level);
            if p.level & BASE > *l & BASE {
                *l = p.level;
            }
        }
        if std::env::var_os("ANDRUNA_UPDATE_PLATFORM_PERMISSIONS").is_some() {
            let mut text: String = PLATFORM
                .lines()
                .filter(|l| l.starts_with('#'))
                .map(|l| format!("{l}\n"))
                .collect();
            for (n, l) in &want {
                text.push_str(&format!("{n} {l:x}\n"));
            }
            let file = root.join("crates/andruna-pkg/src/platform_permissions.txt");
            std::fs::write(file, text).unwrap();
            return;
        }
        let have: std::collections::BTreeMap<String, u32> = platform()
            .iter()
            .map(|(n, l)| (n.to_string(), *l))
            .collect();
        assert_eq!(have, want);
    }
}
