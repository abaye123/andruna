//! What a package says about backups of its data (ADR 0263):
//! `android:allowBackup`, `android:restoreAnyVersion`, and the rules of
//! `android:dataExtractionRules` or `android:fullBackupContent`, read as
//! Android's `FullBackup.BackupScheme` reads them.
//!
//! The rules are read from the installed APK each time they are used, so
//! the package database keeps nothing of them. Rules that cannot be read
//! are an error: Android saves nothing of such an app, and what an app
//! wanted left out must not be saved because its rules are damaged.

use std::path::Path;

use crate::arsc::{Preferences, ResTable};
use crate::axml::{self, Element, Value};
use crate::error::{Code, Error, Result};
use crate::sys::MappedFile;
use crate::zip::Archive;

/// `android.R.attr` IDs of `<application>`'s backup attributes.
pub mod attr {
    pub const ALLOW_BACKUP: u32 = 0x0101_0280;
    pub const RESTORE_ANY_VERSION: u32 = 0x0101_02ba;
    pub const FULL_BACKUP_CONTENT: u32 = 0x0101_04eb;
    pub const DATA_EXTRACTION_RULES: u32 = 0x0101_063e;
}

/// The largest XML resource, manifest or resource table read.
const MAX_XML: u64 = 1 << 20;
const MAX_META: u64 = 256 << 20;
/// The most rules of one app.
const MAX_RULES: usize = 10_000;

/// The directories of an app's data Android never saves.
const NEVER: [&str; 4] = ["cache", "code_cache", "no_backup", "lib"];
/// The directories of an app's data that have a domain of their own: rules
/// for the data directory itself do not reach them.
const OWN_DOMAIN: [&str; 3] = ["files", "databases", "shared_prefs"];

/// The directories the rules are about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Area {
    /// The app's data directory (`/data/user/0/<package>`).
    Credential,
    /// Its device protected one (`/data/user_de/0/<package>`).
    Device,
    /// Its `getExternalFilesDir`.
    External,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Rule {
    area: Area,
    /// Given for the data directory itself (`domain="root"`).
    of_root: bool,
    /// The path's names, as [`fold`] writes them.
    path: Vec<String>,
}

impl Rule {
    /// Whether the rule's file or directory is `at` or above it.
    fn covers(&self, area: Area, at: &[String]) -> bool {
        self.area == area && at.starts_with(&self.path)
    }

    /// [`Rule::covers`] for an `<include>`.
    fn includes(&self, area: Area, at: &[String]) -> bool {
        let other_domain = self.of_root
            && self.path.len() <= 1
            && at.first().is_some_and(|f| OWN_DOMAIN.contains(&f.as_str()));
        self.covers(area, at) && !other_domain
    }
}

/// The files an app wants saved.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rules {
    /// None: everything that is not excluded.
    includes: Option<Vec<Rule>>,
    excludes: Vec<Rule>,
}

/// A name as the rules compare it: Windows does not tell `A` from `a`, and
/// a character it does not allow in names is on the disk as one of a
/// private range.
fn fold(name: &str) -> String {
    name.chars()
        .map(|c| match u32::from(c) {
            n @ 0xF001..=0xF07F => char::from((n - 0xF000) as u8),
            _ => c,
        })
        .flat_map(char::to_lowercase)
        .collect()
}

impl Rules {
    /// Whether the file `path` (names below the area's directory) is saved.
    pub fn allows_file(&self, area: Area, path: &[&str]) -> bool {
        let at: Vec<String> = path.iter().map(|n| fold(n)).collect();
        self.kept(area, &at)
            && self
                .includes
                .as_ref()
                .is_none_or(|i| i.iter().any(|r| r.includes(area, &at)))
    }

    /// Whether the directory `path` can have saved files in it.
    pub fn allows_dir(&self, area: Area, path: &[&str]) -> bool {
        let at: Vec<String> = path.iter().map(|n| fold(n)).collect();
        self.kept(area, &at)
            && self.includes.as_ref().is_none_or(|i| {
                i.iter().any(|r| {
                    r.includes(area, &at) || (r.area == area && r.path.starts_with(at.as_slice()))
                })
            })
    }

    fn kept(&self, area: Area, at: &[String]) -> bool {
        let never =
            area != Area::External && at.first().is_some_and(|f| NEVER.contains(&f.as_str()));
        !never && !self.excludes.iter().any(|r| r.covers(area, at))
    }

    /// The rules in `parent`'s `<include>` and `<exclude>` elements.
    /// `flags`: whether an `<include>` can have `requireFlags`.
    fn parse(parents: &[&Element], flags: bool) -> Result<Self> {
        let mut out = Self::default();
        let mut count = 0;
        for e in parents.iter().flat_map(|p| &p.children) {
            let include = match e.name.as_str() {
                "include" => true,
                "exclude" => false,
                other => return Err(bad(format!("`<{other}>` is not a rule"))),
            };
            count += 1;
            if count > MAX_RULES {
                return Err(bad("too many rules"));
            }
            let text = |name: &str| {
                e.plain_attr(name).and_then(|a| {
                    a.raw
                        .clone()
                        .or_else(|| a.value.as_str().map(str::to_string))
                })
            };
            let domain = text("domain").unwrap_or_default();
            let (area, dir) = match domain.as_str() {
                "root" => (Area::Credential, None),
                "file" => (Area::Credential, Some("files")),
                "database" => (Area::Credential, Some("databases")),
                "sharedpref" => (Area::Credential, Some("shared_prefs")),
                "device_root" => (Area::Device, None),
                "device_file" => (Area::Device, Some("files")),
                "device_database" => (Area::Device, Some("databases")),
                "device_sharedpref" => (Area::Device, Some("shared_prefs")),
                "external" => (Area::External, None),
                // Android passes over a domain it does not know, which
                // leaves a file in the backup only for an `<exclude>` it
                // would not have followed either.
                _ => continue,
            };
            let path = text("path").unwrap_or_default();
            if path.contains("..") || path.contains("//") {
                continue;
            }
            let mut names: Vec<String> = dir.iter().map(|d| d.to_string()).collect();
            names.extend(
                path.split('/')
                    .filter(|n| !n.is_empty() && *n != ".")
                    .map(fold),
            );
            let rule = |names: Vec<String>| Rule {
                area,
                of_root: dir.is_none() && area != Area::External,
                path: names,
            };
            let mut rules = Vec::new();
            // As Android does without knowing whether it is a directory:
            // SQLite's journals go with a database, and a preference file
            // may be named without its extension.
            if let Some(last) = names.last()
                && names.len() > 1
            {
                let with = |suffix: &str| {
                    let mut n = names.clone();
                    n.pop();
                    n.push(format!("{last}{suffix}"));
                    rule(n)
                };
                if domain == "database" {
                    rules.extend(["-journal", "-wal"].map(with));
                } else if domain == "sharedpref" && !last.ends_with(".xml") {
                    rules.push(with(".xml"));
                }
            }
            rules.push(rule(names));
            if include {
                let set = out.includes.get_or_insert_default();
                // The file is encrypted before it leaves the PC's memory;
                // it is not a transfer between devices.
                let met = !flags
                    || text("requireFlags").is_none_or(|f| {
                        !f.split('|').any(|f| {
                            f == "deviceToDeviceTransfer" || f == "fakeClientSideEncryption"
                        })
                    });
                if met {
                    set.append(&mut rules);
                }
            } else {
                out.excludes.append(&mut rules);
            }
        }
        Ok(out)
    }
}

/// What a package says about backups.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackupPolicy {
    /// The app allows a backup of its data (`android:allowBackup`, default
    /// true, and no `android:fullBackupContent="false"`).
    pub allowed: bool,
    /// The app reads the data of its later versions
    /// (`android:restoreAnyVersion`).
    pub restore_any_version: bool,
    pub rules: Rules,
}

fn bad(m: impl Into<String>) -> Error {
    Error::new(
        Code::InvalidResources,
        format!("backup rules: {}", m.into()),
    )
}

/// A value of `<application>`, with a reference followed.
fn value(app: &Element, id: u32, name: &str, table: Option<&ResTable>) -> Result<Option<Value>> {
    let Some(a) = app.android_attr(id, name) else {
        return Ok(None);
    };
    let v = match &a.value {
        // `@null`.
        Value::Reference(0) => return Ok(None),
        Value::Reference(r) => table
            .and_then(|t| t.resolve(*r, &Preferences::default()))
            .map(|r| r.value)
            .ok_or_else(|| bad(format!("`{name}` leads nowhere")))?,
        v => v.clone(),
    };
    Ok(Some(v))
}

fn flag(
    app: &Element,
    id: u32,
    name: &str,
    default: bool,
    table: Option<&ResTable>,
) -> Result<bool> {
    match value(app, id, name, table)? {
        None => Ok(default),
        Some(Value::String(s)) if s == "true" => Ok(true),
        Some(Value::String(s)) if s == "false" => Ok(false),
        Some(v) => v
            .as_int()
            .map(|v| v != 0)
            .ok_or_else(|| bad(format!("`{name}` is neither true nor false"))),
    }
}

/// What the base APK at `path` says about backups.
pub fn of_apk(path: &Path) -> Result<BackupPolicy> {
    let map = MappedFile::open(path)
        .map_err(|e| Error::new(Code::Io, format!("{}: {e}", path.display())))?;
    let apk = Archive::parse(&map)?;
    let entry = apk
        .find("AndroidManifest.xml")
        .ok_or_else(|| Error::new(Code::InvalidManifest, "the APK has no AndroidManifest.xml"))?;
    let manifest = axml::parse(&apk.read_limited(entry, MAX_META)?)?;
    let Some(app) = manifest.children_named("application").next() else {
        return Err(bad("the manifest has no application"));
    };
    let table = match apk.find("resources.arsc") {
        Some(e) => Some(ResTable::parse(&apk.read_limited(e, MAX_META)?)?),
        None => None,
    };
    let table = table.as_ref();
    let document = |file: &str, root: &str| -> Result<Element> {
        let entry = apk
            .find(file)
            .ok_or_else(|| bad(format!("`{file}` is missing")))?;
        let e = axml::parse(&apk.read_limited(entry, MAX_XML)?)?;
        if e.name != root {
            return Err(bad(format!("`{file}` is not a `<{root}>`")));
        }
        Ok(e)
    };
    let mut out = BackupPolicy {
        allowed: flag(app, attr::ALLOW_BACKUP, "allowBackup", true, table)?,
        restore_any_version: flag(
            app,
            attr::RESTORE_ANY_VERSION,
            "restoreAnyVersion",
            false,
            table,
        )?,
        rules: Rules::default(),
    };
    if !out.allowed {
        return Ok(out);
    }
    // The newer rules count when they have a section for this kind of
    // backup, whatever the app targets.
    if let Some(v) = value(
        app,
        attr::DATA_EXTRACTION_RULES,
        "dataExtractionRules",
        table,
    )? {
        let file = v
            .as_str()
            .ok_or_else(|| bad("`dataExtractionRules` is not a file"))?;
        let e = document(file, "data-extraction-rules")?;
        let sections: Vec<&Element> = e.children_named("cloud-backup").collect();
        if !sections.is_empty() {
            out.rules = Rules::parse(&sections, false)?;
            return Ok(out);
        }
    }
    match value(app, attr::FULL_BACKUP_CONTENT, "fullBackupContent", table)? {
        None => {}
        Some(Value::String(s)) if s == "true" => {}
        Some(Value::String(s)) if s == "false" => out.allowed = false,
        Some(Value::String(file)) => {
            out.rules = Rules::parse(&[&document(&file, "full-backup-content")?], true)?;
        }
        Some(v) => match v.as_int() {
            Some(0) => out.allowed = false,
            Some(_) => {}
            None => return Err(bad("`fullBackupContent` is not a file")),
        },
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::apk::{ApkSpec, BackupSpec};
    use crate::testkit::axmlw::{XmlAttr, XmlElement};
    use crate::testkit::sign::{KeyKind, SignConfig, TestKey};

    fn policy(backup: BackupSpec) -> Result<BackupPolicy> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp");
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join(format!(
            "backup-rules-{}-{:?}.apk",
            std::process::id(),
            std::thread::current().id()
        ));
        let key = SignConfig::new(TestKey::generate(KeyKind::P256, "rules"));
        let mut spec = ApkSpec::new("com.example.rules");
        spec.backup = backup;
        std::fs::write(&f, spec.build(&key)).unwrap();
        let p = of_apk(&f);
        std::fs::remove_file(&f).unwrap();
        p
    }

    fn rule(tag: &str, domain: &str, path: &str) -> XmlElement {
        XmlElement::new(tag)
            .attr(XmlAttr::plain_str("domain", domain))
            .attr(XmlAttr::plain_str("path", path))
    }

    fn file(p: &BackupPolicy, area: Area, path: &str) -> bool {
        p.rules
            .allows_file(area, &path.split('/').collect::<Vec<_>>())
    }

    #[test]
    fn an_app_without_rules_has_all_but_its_caches_saved() {
        let p = policy(BackupSpec::default()).unwrap();
        assert!(p.allowed && !p.restore_any_version);
        for ok in ["files/a", "databases/x.db", "app_x/y", "z", "files/cache/a"] {
            assert!(file(&p, Area::Credential, ok), "{ok}");
            assert!(file(&p, Area::Device, ok), "{ok}");
        }
        for no in ["cache/a", "code_cache/a", "no_backup/a", "lib/a", "Cache/a"] {
            assert!(!file(&p, Area::Credential, no), "{no}");
            assert!(!file(&p, Area::Device, no), "{no}");
        }
        assert!(file(&p, Area::External, "cache/a"));
    }

    #[test]
    fn the_attributes_are_read() {
        let p = |allow, content| {
            policy(BackupSpec {
                allow,
                full_backup: content,
                restore_any_version: true,
                ..Default::default()
            })
            .unwrap()
        };
        assert!(p(None, None).restore_any_version);
        assert!(p(Some(true), Some(true)).allowed);
        assert!(!p(Some(false), None).allowed);
        assert!(!p(None, Some(false)).allowed);
    }

    #[test]
    fn excludes_win_and_reach_every_domain() {
        let p = policy(BackupSpec {
            full_backup_rules: Some(
                XmlElement::new("full-backup-content")
                    .child(rule("include", "file", "."))
                    .child(rule("include", "database", "main.db"))
                    .child(rule("include", "sharedpref", "prefs"))
                    .child(rule("include", "root", "app_x"))
                    .child(rule("include", "file", "../databases"))
                    .child(rule("exclude", "root", "files/token"))
                    .child(rule("exclude", "file", "a:b"))
                    .child(
                        rule("include", "external", "d2d")
                            .attr(XmlAttr::plain_str("requireFlags", "deviceToDeviceTransfer")),
                    )
                    .child(
                        rule("include", "external", "safe")
                            .attr(XmlAttr::plain_str("requireFlags", "clientSideEncryption")),
                    ),
            ),
            ..Default::default()
        })
        .unwrap();
        for ok in [
            "files/x",
            "files/d/x",
            "databases/main.db",
            "databases/main.db-wal",
            "databases/main.db-journal",
            "shared_prefs/prefs.xml",
            "app_x/y",
        ] {
            assert!(file(&p, Area::Credential, ok), "{ok}");
        }
        for no in [
            "files/token",
            "files/token/x",
            "files/TOKEN",
            "files/a\u{f03a}b",
            "databases/other.db",
            "shared_prefs/prefs2.xml",
            "app_y/z",
            "cache/x",
        ] {
            assert!(!file(&p, Area::Credential, no), "{no}");
        }
        assert!(!file(&p, Area::Device, "files/x"));
        assert!(file(&p, Area::External, "safe/x"));
        assert!(!file(&p, Area::External, "d2d/x"));
        // The way to an included file is there, not its neighbours.
        assert!(p.rules.allows_dir(Area::Credential, &["databases"]));
        assert!(!p.rules.allows_dir(Area::Credential, &["app_y"]));
        assert!(!p.rules.allows_dir(Area::Credential, &["cache"]));
    }

    #[test]
    fn an_include_of_the_data_directory_leaves_the_other_domains() {
        let p = policy(BackupSpec {
            full_backup_rules: Some(
                XmlElement::new("full-backup-content").child(rule("include", "root", ".")),
            ),
            ..Default::default()
        })
        .unwrap();
        assert!(file(&p, Area::Credential, "app_x/y"));
        assert!(!file(&p, Area::Credential, "files/y"));
    }

    #[test]
    fn the_newer_rules_count_when_they_have_the_section() {
        let old =
            || Some(XmlElement::new("full-backup-content").child(rule("exclude", "file", "old")));
        let with = |section: XmlElement| {
            policy(BackupSpec {
                full_backup_rules: old(),
                extraction_rules: Some(XmlElement::new("data-extraction-rules").child(section)),
                ..Default::default()
            })
            .unwrap()
        };
        let p = with(XmlElement::new("cloud-backup").child(rule("exclude", "file", "new")));
        assert!(file(&p, Area::Credential, "files/old"));
        assert!(!file(&p, Area::Credential, "files/new"));
        let p = with(XmlElement::new("device-transfer").child(rule("exclude", "file", "new")));
        assert!(!file(&p, Area::Credential, "files/old"));
        assert!(file(&p, Area::Credential, "files/new"));
        // An empty section: everything.
        let p = with(XmlElement::new("cloud-backup"));
        assert!(file(&p, Area::Credential, "files/old"));
    }

    #[test]
    fn rules_that_cannot_be_read_are_an_error() {
        for rules in [
            XmlElement::new("something-else"),
            XmlElement::new("full-backup-content").child(XmlElement::new("exclud")),
        ] {
            let e = policy(BackupSpec {
                full_backup_rules: Some(rules),
                ..Default::default()
            })
            .unwrap_err();
            assert_eq!(e.code, Code::InvalidResources, "{e}");
        }
    }
}
