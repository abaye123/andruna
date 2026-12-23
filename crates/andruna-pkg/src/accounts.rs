//! What a package offers to Android's account manager and sync manager
//! (ADR 0245, ADR 0246): its account authenticators and sync adapters, as
//! the XML resources of its services say, and which package owns an account
//! type.
//!
//! A service counts when it is enabled in the manifest, has an intent
//! filter with the action ([`AUTHENTICATOR`], [`SYNC_ADAPTER`]) and names an
//! XML resource in the meta-data of the same name, as Android's
//! `RegisteredServicesCache` reads it. A service whose resource cannot be
//! read offers nothing; the package is installed all the same.
//!
//! An account type has one owner: the package that declared it first
//! ([`Owners`]). A package that declares it later, in a new install or in an
//! update, gets nothing of it, whoever signed it, until the owner is
//! uninstalled. `com.google` is microG's alone, and microG owns no other
//! type.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::arsc::{Preferences, ResTable};
use crate::axml::{self, Element, Value};
use crate::db::PackageRecord;
use crate::error::{Code, Error, Result};
use crate::manifest::Service;
use crate::sys::MappedFile;
use crate::zip::Archive;

/// The action and the meta-data of an authenticator's service.
pub const AUTHENTICATOR: &str = "android.accounts.AccountAuthenticator";
/// The action and the meta-data of a sync adapter's service.
pub const SYNC_ADAPTER: &str = "android.content.SyncAdapter";
/// The type of Google's accounts.
pub const GOOGLE: &str = "com.google";

/// `android.R.attr` IDs of the two resources.
pub mod attr {
    pub const LABEL: u32 = 0x0101_0001;
    pub const ICON: u32 = 0x0101_0002;
    pub const SETTINGS_ACTIVITY: u32 = 0x0101_0225;
    pub const ACCOUNT_TYPE: u32 = 0x0101_028f;
    pub const CONTENT_AUTHORITY: u32 = 0x0101_0290;
    pub const USER_VISIBLE: u32 = 0x0101_0291;
    pub const SUPPORTS_UPLOADING: u32 = 0x0101_029b;
    pub const SMALL_ICON: u32 = 0x0101_029e;
    pub const ACCOUNT_PREFERENCES: u32 = 0x0101_029f;
    pub const ALLOW_PARALLEL_SYNCS: u32 = 0x0101_0332;
    pub const IS_ALWAYS_SYNCABLE: u32 = 0x0101_0333;
    pub const CUSTOM_TOKENS: u32 = 0x0101_033b;
}

/// The longest account type or authority taken (Android's account manager
/// keeps no longer type).
const MAX_NAME: usize = 200;
/// The most services of one kind a package's record keeps.
const MAX_SERVICES: usize = 100;
/// The largest XML resource read.
const MAX_XML: u64 = 1 << 20;

/// An account authenticator (`<account-authenticator>`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Authenticator {
    /// Its service's class.
    pub service: String,
    pub account_type: String,
    /// Resources of the package; 0 for none.
    pub label: u32,
    pub icon: u32,
    pub small_icon: u32,
    pub preferences: u32,
    pub custom_tokens: bool,
    /// When the package declared the type first: milliseconds since 1970,
    /// later than every package's before it. Kept by updates.
    pub since: u64,
}

/// A sync adapter (`<sync-adapter>`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncAdapter {
    /// Its service's class.
    pub service: String,
    pub account_type: String,
    pub authority: String,
    pub user_visible: bool,
    pub supports_uploading: bool,
    pub allow_parallel: bool,
    pub always_syncable: bool,
    pub settings_activity: Option<String>,
}

/// What a package offers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offers {
    pub authenticators: Vec<Authenticator>,
    pub sync_adapters: Vec<SyncAdapter>,
}

impl Offers {
    /// Says since when the package declares its account types: as `old` for
    /// a type the version before had, else `now`.
    pub fn keep_since(&mut self, old: Option<&Offers>, now: u64) {
        for a in &mut self.authenticators {
            a.since = old
                .and_then(|o| {
                    o.authenticators
                        .iter()
                        .find(|b| b.account_type == a.account_type)
                })
                .map_or(now, |b| b.since);
        }
    }

    /// The latest [`Authenticator::since`]; 0 without one.
    pub fn last_since(&self) -> u64 {
        self.authenticators
            .iter()
            .map(|a| a.since)
            .max()
            .unwrap_or(0)
    }
}

/// The owner of an account type.
#[derive(Clone, Copy, Debug)]
pub struct Owner<'a> {
    pub package: &'a PackageRecord,
    pub authenticator: &'a Authenticator,
}

/// Which package owns which account type.
#[derive(Clone, Debug, Default)]
pub struct Owners<'a>(BTreeMap<&'a str, Owner<'a>>);

impl<'a> Owners<'a> {
    /// The owners among `packages`: of a type the package Andruna ships,
    /// then the one that declared it first.
    pub fn new(packages: impl Iterator<Item = &'a PackageRecord>) -> Self {
        let mut all: Vec<Owner<'a>> = packages
            .flat_map(|p| {
                let microg = crate::protection::is_microg(p);
                p.accounts
                    .iter()
                    .flat_map(|o| &o.authenticators)
                    .filter(move |a| (a.account_type == GOOGLE) == microg)
                    .map(move |a| Owner {
                        package: p,
                        authenticator: a,
                    })
            })
            .collect();
        all.sort_by_key(|o| (!o.package.system, o.authenticator.since, &o.package.package));
        let mut owners = BTreeMap::new();
        for o in all {
            owners
                .entry(o.authenticator.account_type.as_str())
                .or_insert(o);
        }
        Self(owners)
    }

    pub fn get(&self, account_type: &str) -> Option<Owner<'a>> {
        self.0.get(account_type).copied()
    }

    /// All, sorted by type.
    pub fn iter(&self) -> impl Iterator<Item = &Owner<'a>> {
        self.0.values()
    }
}

/// The attributes of a resource's root element.
struct Attrs<'a> {
    root: &'a Element,
    table: Option<&'a ResTable>,
}

impl Attrs<'_> {
    fn value(&self, id: u32, name: &str) -> Option<Value> {
        match &self.root.android_attr(id, name)?.value {
            Value::Reference(r) => {
                Some(self.table?.resolve(*r, &Preferences::default())?.value).filter(|v| {
                    // One that leads nowhere is no value.
                    !matches!(v, Value::Reference(_))
                })
            }
            v => Some(v.clone()),
        }
    }

    fn text(&self, id: u32, name: &str) -> Option<String> {
        self.value(id, name)?.as_str().map(str::to_string)
    }

    /// An account type or an authority: neither empty nor too long, and
    /// without control characters.
    fn name(&self, id: u32, name: &str) -> Option<String> {
        self.text(id, name)
            .filter(|s| !s.is_empty() && s.len() <= MAX_NAME && !s.contains(char::is_control))
    }

    fn flag(&self, id: u32, name: &str, default: bool) -> bool {
        self.value(id, name)
            .and_then(|v| v.as_int())
            .map_or(default, |v| v != 0)
    }

    fn resource(&self, id: u32, name: &str) -> u32 {
        match self.root.android_attr(id, name).map(|a| &a.value) {
            Some(Value::Reference(r)) => *r,
            _ => 0,
        }
    }
}

/// The document the service `s` names for `action`, when it offers that.
fn document(
    s: &Service,
    action: &str,
    root: &str,
    apk: &Archive<'_>,
    table: Option<&ResTable>,
) -> Option<Element> {
    if !s.enabled
        || !s
            .filters
            .iter()
            .any(|f| f.actions.iter().any(|a| a == action))
    {
        return None;
    }
    let (_, id) = s.resources.iter().find(|(n, _)| n == action)?;
    let path = table?.resolve(*id, &Preferences::default())?.value;
    let entry = apk.find(path.as_str()?)?;
    let e = axml::parse(&apk.read_limited(entry, MAX_XML).ok()?).ok()?;
    (e.name == root).then_some(e)
}

/// What the base APK at `path` offers. [`Authenticator::since`] is 0.
pub fn of_apk(path: &Path) -> Result<Offers> {
    let map = MappedFile::open(path)
        .map_err(|e| Error::new(Code::Io, format!("{}: {e}", path.display())))?;
    let apk = Archive::parse(&map)?;
    let entry = apk
        .find("AndroidManifest.xml")
        .ok_or_else(|| Error::new(Code::InvalidManifest, "the APK has no AndroidManifest.xml"))?;
    let m = crate::manifest::parse(&apk.read(entry)?)?;
    let offers = |s: &Service| {
        s.resources
            .iter()
            .any(|(n, _)| n == AUTHENTICATOR || n == SYNC_ADAPTER)
    };
    if !m.services.iter().any(offers) {
        return Ok(Offers::default());
    }
    let table = apk
        .find("resources.arsc")
        .and_then(|e| ResTable::parse(&apk.read(e).ok()?).ok());
    let table = table.as_ref();
    let mut out = Offers::default();
    for s in &m.services {
        if let Some(root) = document(s, AUTHENTICATOR, "account-authenticator", &apk, table) {
            let a = Attrs { root: &root, table };
            if let Some(account_type) = a.name(attr::ACCOUNT_TYPE, "accountType")
                && out.authenticators.len() < MAX_SERVICES
                && !out
                    .authenticators
                    .iter()
                    .any(|b| b.account_type == account_type)
            {
                out.authenticators.push(Authenticator {
                    service: s.name.clone(),
                    account_type,
                    label: a.resource(attr::LABEL, "label"),
                    icon: a.resource(attr::ICON, "icon"),
                    small_icon: a.resource(attr::SMALL_ICON, "smallIcon"),
                    preferences: a.resource(attr::ACCOUNT_PREFERENCES, "accountPreferences"),
                    custom_tokens: a.flag(attr::CUSTOM_TOKENS, "customTokens", false),
                    since: 0,
                });
            }
        }
        if let Some(root) = document(s, SYNC_ADAPTER, "sync-adapter", &apk, table) {
            let a = Attrs { root: &root, table };
            if let Some(account_type) = a.name(attr::ACCOUNT_TYPE, "accountType")
                && let Some(authority) = a.name(attr::CONTENT_AUTHORITY, "contentAuthority")
                && out.sync_adapters.len() < MAX_SERVICES
                && !out
                    .sync_adapters
                    .iter()
                    .any(|b| b.account_type == account_type && b.authority == authority)
            {
                out.sync_adapters.push(SyncAdapter {
                    service: s.name.clone(),
                    account_type,
                    authority,
                    user_visible: a.flag(attr::USER_VISIBLE, "userVisible", true),
                    supports_uploading: a.flag(attr::SUPPORTS_UPLOADING, "supportsUploading", true),
                    allow_parallel: a.flag(attr::ALLOW_PARALLEL_SYNCS, "allowParallelSyncs", false),
                    always_syncable: a.flag(attr::IS_ALWAYS_SYNCABLE, "isAlwaysSyncable", false),
                    settings_activity: a.text(attr::SETTINGS_ACTIVITY, "settingsActivity"),
                });
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::apk::{ApkSpec, ServiceSpec};
    use crate::testkit::axmlw::{XmlAttr, XmlElement};
    use crate::testkit::sign::{KeyKind, SignConfig, TestKey};

    const TYPE: &str = "org.example.account";

    fn read(spec: &ApkSpec) -> Offers {
        let f = std::env::temp_dir().join(format!(
            "andruna-offers-{}-{:?}.apk",
            std::process::id(),
            std::thread::current().id()
        ));
        let key = SignConfig::new(TestKey::generate(KeyKind::P256, "offers"));
        std::fs::write(&f, spec.build(&key)).unwrap();
        let o = of_apk(&f).unwrap();
        std::fs::remove_file(&f).unwrap();
        o
    }

    #[test]
    fn a_package_offers_what_its_services_say() {
        let mut spec = ApkSpec::new("org.example.a");
        assert_eq!(read(&spec), Offers::default());
        let mut named = ServiceSpec::authenticator(".Named", "x");
        named.xml = XmlElement::new("account-authenticator")
            .attr(XmlAttr::android_int("icon", attr::ICON, 7))
            .attr(XmlAttr::android_ref("label", attr::LABEL, 0x7f01_0000))
            .attr(XmlAttr::android_bool(
                "customTokens",
                attr::CUSTOM_TOKENS,
                true,
            ))
            // The label is the first string: "Test App".
            .attr(XmlAttr::android_ref(
                "accountType",
                attr::ACCOUNT_TYPE,
                0x7f01_0000,
            ));
        let mut wrong = ServiceSpec::authenticator(".Wrong", "org.example.wrong");
        wrong.xml.name = "other".into();
        let mut other = ServiceSpec::authenticator(".Other", "org.example.other");
        other.action = "android.intent.action.MAIN".into();
        let mut nowhere = ServiceSpec::authenticator(".Nowhere", "x");
        nowhere.xml = XmlElement::new("account-authenticator").attr(XmlAttr::android_ref(
            "accountType",
            attr::ACCOUNT_TYPE,
            0x7f44_0000,
        ));
        spec.services = vec![
            ServiceSpec::authenticator(".Auth", TYPE),
            // A second one for the same type is not taken.
            ServiceSpec::authenticator(".Auth2", TYPE),
            named,
            wrong,
            other,
            nowhere,
            ServiceSpec::authenticator(".Empty", ""),
            ServiceSpec::authenticator(".Lines", "a\nb"),
            ServiceSpec::authenticator(".Long", &"x".repeat(201)),
            ServiceSpec::sync_adapter("org.example.a.Sync", TYPE, "org.example.data"),
            ServiceSpec::sync_adapter(".Sync2", TYPE, "org.example.data"),
            ServiceSpec::sync_adapter(".Sync3", TYPE, "org.example.more"),
            ServiceSpec::sync_adapter(".Sync4", TYPE, ""),
        ];
        let o = read(&spec);
        let auth: Vec<_> = o
            .authenticators
            .iter()
            .map(|a| (a.service.as_str(), a.account_type.as_str(), a.custom_tokens))
            .collect();
        assert_eq!(
            auth,
            [
                ("org.example.a.Auth", TYPE, false),
                ("org.example.a.Named", "Test App", true),
            ]
        );
        let named = &o.authenticators[1];
        assert_eq!((named.icon, named.label), (0, 0x7f01_0000));
        let sync: Vec<_> = o
            .sync_adapters
            .iter()
            .map(|a| (a.service.as_str(), a.authority.as_str()))
            .collect();
        assert_eq!(
            sync,
            [
                ("org.example.a.Sync", "org.example.data"),
                ("org.example.a.Sync3", "org.example.more"),
            ]
        );
        let s = &o.sync_adapters[0];
        // Android's defaults.
        assert!(s.user_visible && s.supports_uploading);
        assert!(!s.allow_parallel && !s.always_syncable);
    }

    fn rec(package: &str, signer: &str, types: &[(&str, u64)]) -> PackageRecord {
        let mut r = crate::db::tests::rec(package, 10_000);
        r.signing.signers = vec![signer.into()];
        r.accounts = Some(Offers {
            authenticators: types
                .iter()
                .map(|(t, since)| Authenticator {
                    account_type: t.to_string(),
                    since: *since,
                    ..Default::default()
                })
                .collect(),
            sync_adapters: Vec::new(),
        });
        r
    }

    fn owner(all: &[&PackageRecord], t: &str) -> Option<String> {
        let o = Owners::new(all.iter().copied());
        o.get(t).map(|o| o.package.package.clone())
    }

    #[test]
    fn the_first_that_declares_a_type_owns_it() {
        let first = rec("org.example.z", "aa", &[(TYPE, 5)]);
        let second = rec("org.example.a", "bb", &[(TYPE, 6), ("org.example.b", 6)]);
        assert_eq!(owner(&[], TYPE), None);
        assert_eq!(owner(&[&second, &first], TYPE).unwrap(), "org.example.z");
        assert_eq!(
            owner(&[&second, &first], "org.example.b").unwrap(),
            "org.example.a"
        );
        // Uninstalled: the other one has it.
        assert_eq!(owner(&[&second], TYPE).unwrap(), "org.example.a");
    }

    #[test]
    fn google_accounts_are_microgs_alone() {
        use crate::protection::{MICROG_PACKAGE, MICROG_SIGNER};
        let other = rec("org.example.a", "aa", &[(GOOGLE, 1)]);
        let copy = rec(MICROG_PACKAGE, "aa", &[(GOOGLE, 1)]);
        assert_eq!(owner(&[&other], GOOGLE), None);
        assert_eq!(owner(&[&copy], GOOGLE), None);
        let microg = rec(MICROG_PACKAGE, MICROG_SIGNER, &[(GOOGLE, 9), (TYPE, 1)]);
        assert_eq!(owner(&[&other, &microg], GOOGLE).unwrap(), MICROG_PACKAGE);
        assert_eq!(owner(&[&microg], TYPE), None);
    }

    #[test]
    fn an_update_that_declares_a_type_is_not_first() {
        let dir = std::env::temp_dir().join(format!("andruna-owners-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = crate::db::Database::open(&dir.join("packages.json")).unwrap();
        let put = |package: &str, types: &[&str], at: u64| {
            let types: Vec<_> = types.iter().map(|t| (*t, 0)).collect();
            let mut r = rec(package, "aa", &types);
            r.uid = db.packages().uid_for(package);
            r.updated_ms = at;
            db.put(r).unwrap();
        };
        let now = || owner(&db.packages().iter().collect::<Vec<_>>(), TYPE);
        put("org.example.old", &["org.example.x"], 100);
        // The PC's clock went back; the install is still the later one.
        put("org.example.b", &[TYPE], 50);
        put("org.example.old", &["org.example.x", TYPE], 60);
        assert_eq!(now().unwrap(), "org.example.b");
        // Its own update keeps its place.
        put("org.example.b", &[TYPE], 300);
        assert_eq!(now().unwrap(), "org.example.b");
        // One that gives the type up is not first when it comes back.
        put("org.example.b", &[], 400);
        assert_eq!(now().unwrap(), "org.example.old");
        put("org.example.b", &[TYPE], 500);
        assert_eq!(now().unwrap(), "org.example.old");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
