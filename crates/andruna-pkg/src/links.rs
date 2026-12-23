//! The links a package's activities open (ADR 0199): which URI schemes an
//! activity takes from a browser, as its manifest says.
//!
//! An activity (or alias) counts when it is exported and has an intent
//! filter for `ACTION_VIEW` with the categories `BROWSABLE` and `DEFAULT`
//! (an implicit start matches only activities with `DEFAULT`). Schemes that
//! are string resources are resolved from the base APK. Android compares
//! schemes by case and browsers write them in lower case, so a scheme with
//! capitals is left out: no link of a browser matches it on a phone either.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::arsc::{Preferences, ResTable};
use crate::error::{Code, Error, Result};
use crate::manifest::{ACTION_VIEW, CATEGORY_BROWSABLE, CATEGORY_DEFAULT, IntentFilter, Manifest};
use crate::sys::MappedFile;
use crate::zip::Archive;

/// An activity a browser may open, with the URI schemes of its filters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkActivity {
    /// Its class name (an alias's own name), as the system server's
    /// component states name it.
    pub activity: String,
    /// `android:enabled` of the manifest.
    pub enabled: bool,
    /// Its schemes (`http` and `https` among them), sorted, each once.
    pub schemes: Vec<String>,
}

/// The activities of `m` a browser may open, in manifest order.
pub fn link_activities(m: &Manifest, table: Option<&ResTable>) -> Vec<LinkActivity> {
    let mut out = Vec::new();
    for a in &m.activities {
        // Before API 31 a filter exported an activity that did not say.
        if !a.exported.unwrap_or(!a.filters.is_empty()) {
            continue;
        }
        let mut schemes: Vec<String> = a
            .filters
            .iter()
            .filter(|f| {
                let has = |list: &[String], what: &str| list.iter().any(|x| x == what);
                has(&f.actions, ACTION_VIEW)
                    && has(&f.categories, CATEGORY_BROWSABLE)
                    && has(&f.categories, CATEGORY_DEFAULT)
            })
            .flat_map(|f| {
                let named = f.scheme_refs.iter().filter_map(|id| {
                    table?
                        .resolve(*id, &Preferences::default())?
                        .value
                        .as_str()
                        .map(str::to_string)
                });
                f.schemes.iter().cloned().chain(named)
            })
            .filter(|s| is_link_scheme(s))
            .collect();
        schemes.sort();
        schemes.dedup();
        if !schemes.is_empty() {
            out.push(LinkActivity {
                activity: a.name.clone(),
                enabled: a.enabled,
                schemes,
            });
        }
    }
    out
}

/// The most hosts verified for one package.
pub const MAX_VERIFY_HOSTS: usize = 200;
/// From this target on a filter is verified only when it says so itself.
const API_31: u32 = 31;

/// The hosts whose sites decide whether links to them open the app (ADR
/// 0249), as Android's DomainVerificationCollector finds them: those of the
/// filters with `android:autoVerify` that take only `http` and `https`; for
/// an app targeting less than API 31 with one such filter, of all its web
/// filters. In lower case, each once, `*.` in front of some; at most
/// [`MAX_VERIFY_HOSTS`].
pub fn verify_hosts(m: &Manifest, table: Option<&ResTable>) -> Vec<String> {
    let text = |id: &u32| {
        table?
            .resolve(*id, &Preferences::default())?
            .value
            .as_str()
            .map(str::to_string)
    };
    let has = |list: &[String], what: &str| list.iter().any(|x| x == what);
    // Whether a filter takes web links, and nothing else.
    let web = |f: &IntentFilter| -> (bool, bool) {
        let schemes: Vec<String> = f
            .schemes
            .iter()
            .cloned()
            .chain(f.scheme_refs.iter().filter_map(text))
            .collect();
        let is_web = |s: &String| s == "http" || s == "https";
        let view = has(&f.actions, ACTION_VIEW) && has(&f.categories, CATEGORY_BROWSABLE);
        let any = view && schemes.iter().any(is_web);
        (any, any && schemes.iter().all(is_web))
    };
    let filters = || m.activities.iter().flat_map(|a| &a.filters);
    let legacy = m.target_sdk < API_31 && filters().any(|f| f.auto_verify && web(f).1);
    let mut out: Vec<String> = Vec::new();
    for f in filters() {
        let counts = if legacy {
            web(f).0
        } else {
            f.auto_verify && web(f).1 && has(&f.categories, CATEGORY_DEFAULT)
        };
        if !counts {
            continue;
        }
        let refs = f.host_refs.iter().filter_map(text);
        for h in f.hosts.iter().cloned().chain(refs) {
            let h = h.to_ascii_lowercase();
            if is_domain(h.strip_prefix("*.").unwrap_or(&h))
                && !out.contains(&h)
                && out.len() < MAX_VERIFY_HOSTS
            {
                out.push(h);
            }
        }
    }
    out
}

/// Whether `s` is a lowercase domain name with at least two labels: no IP
/// address, port, path or bare host.
pub fn is_domain(s: &str) -> bool {
    if s.is_empty() || s.len() > 253 || !s.contains('.') {
        return false;
    }
    let ok = s.split('.').all(|l| {
        !l.is_empty()
            && l.len() <= 63
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    });
    // An all-digit last label is an IPv4 address, not a domain.
    let last = s.rsplit('.').next().unwrap_or("");
    ok && !last.bytes().all(|b| b.is_ascii_digit())
}

/// What a package installed before some of it was recorded still needs.
pub struct FromApk {
    pub links: Vec<LinkActivity>,
    pub verify_hosts: Vec<String>,
    pub rings: bool,
    pub permissions: Vec<String>,
}

/// Reads them from a base APK, and whether the app is one for alarms or
/// calls ([`crate::permissions::rings`]).
pub fn of_apk(path: &Path) -> Result<FromApk> {
    let map = MappedFile::open(path)
        .map_err(|e| Error::new(Code::Io, format!("{}: {e}", path.display())))?;
    let a = Archive::parse(&map)?;
    let table = match a.find("resources.arsc") {
        Some(e) => Some(ResTable::parse(&a.read(e)?)?),
        None => None,
    };
    let e = a
        .find("AndroidManifest.xml")
        .ok_or_else(|| Error::new(Code::InvalidManifest, "no AndroidManifest.xml"))?;
    let m = crate::manifest::parse(&a.read(e)?)?;
    Ok(FromApk {
        links: link_activities(&m, table.as_ref()),
        verify_hosts: verify_hosts(&m, table.as_ref()),
        rings: crate::permissions::rings(&m),
        permissions: crate::permissions::requested(&m),
    })
}

/// Whether `s` is a URI scheme (RFC 3986) in lower case.
fn is_link_scheme(s: &str) -> bool {
    s.len() <= 255
        && s.starts_with(|c: char| c.is_ascii_lowercase())
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '+' | '-' | '.'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::Activity;
    use crate::testkit::arscw::{TableBuilder, Val};
    use crate::testkit::axmlw::{XmlAttr, XmlElement, write_xml};

    const BOTH: &[&str] = &[CATEGORY_BROWSABLE, CATEGORY_DEFAULT];

    fn filter(categories: &[&str], schemes: &[&str]) -> IntentFilter {
        IntentFilter {
            actions: vec![ACTION_VIEW.into()],
            categories: categories.iter().map(|c| c.to_string()).collect(),
            schemes: schemes.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    fn activity(name: &str, exported: Option<bool>, filter: IntentFilter) -> Activity {
        Activity {
            name: name.into(),
            target: None,
            enabled: true,
            exported,
            label: None,
            icon: None,
            theme: None,
            filters: vec![filter],
        }
    }

    #[test]
    fn the_hosts_to_verify_are_androids() {
        let mut t = TableBuilder::new("a.b");
        let id = t.add("string", "host", &[("", Val::Str("res.example".into()))]);
        let table = ResTable::parse(&t.build()).unwrap();
        let xml = write_xml(
            &XmlElement::new("manifest").attr(XmlAttr::plain_str("package", "a.b")),
            false,
        );
        let mut m = crate::manifest::parse(&xml).unwrap();
        let web = |verify: bool, schemes: &[&str], hosts: &[&str]| IntentFilter {
            auto_verify: verify,
            hosts: hosts.iter().map(|h| h.to_string()).collect(),
            ..filter(BOTH, schemes)
        };
        let mut named = web(true, &["https", "http"], &["One.example", "*.wild.example"]);
        named.host_refs = vec![id, 0x7f09_0000];
        let not_default = IntentFilter {
            categories: vec![CATEGORY_BROWSABLE.into()],
            ..web(true, &["https"], &["nodefault.example"])
        };
        let set = |filters: Vec<IntentFilter>, m: &mut Manifest| {
            m.activities = filters
                .into_iter()
                .map(|f| activity("a.b.Main", Some(true), f))
                .collect();
        };
        m.target_sdk = 35;
        assert_eq!(verify_hosts(&m, None), [""; 0]);
        let rest = vec![
            web(false, &["https"], &["plain.example"]),
            web(true, &["https", "myapp"], &["mixed.example"]),
            web(true, &["myapp"], &["own.example"]),
            web(
                true,
                &["https"],
                &[
                    "",
                    "*",
                    "localhost",
                    "192.168.1.1",
                    "a b.example",
                    "x.example:80",
                    "one.example",
                ],
            ),
            not_default,
        ];
        let mut all = vec![named];
        all.extend(rest.clone());
        set(all.clone(), &mut m);
        let hosts = ["one.example", "*.wild.example", "res.example"];
        assert_eq!(verify_hosts(&m, Some(&table)), hosts);
        // Before API 31 one such filter makes all web filters count.
        m.target_sdk = 30;
        assert_eq!(
            verify_hosts(&m, Some(&table)),
            [
                "one.example",
                "*.wild.example",
                "res.example",
                "plain.example",
                "mixed.example",
                "nodefault.example"
            ]
        );
        // And none without one.
        set(vec![web(false, &["https"], &["plain.example"])], &mut m);
        assert_eq!(verify_hosts(&m, None), [""; 0]);
        let many: Vec<String> = (0..500).map(|i| format!("h{i}.example")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        set(vec![web(true, &["https"], &many)], &mut m);
        assert_eq!(verify_hosts(&m, None).len(), MAX_VERIFY_HOSTS);
    }

    #[test]
    fn only_what_a_browser_may_open_counts() {
        let mut t = TableBuilder::new("a.b");
        let id = t.add("string", "scheme", &[("", Val::Str("fb123".into()))]);
        let table = ResTable::parse(&t.build()).unwrap();
        let mut named = filter(BOTH, &["https", "com.example.app"]);
        // The second reference names nothing.
        named.scheme_refs = vec![id, 0x7f09_0000];
        let xml = write_xml(
            &XmlElement::new("manifest").attr(XmlAttr::plain_str("package", "a.b")),
            false,
        );
        let mut m = crate::manifest::parse(&xml).unwrap();
        m.activities = vec![
            activity("a.b.Links", Some(true), named),
            activity("a.b.Old", None, filter(BOTH, &["old"])),
            activity("a.b.Private", Some(false), filter(BOTH, &["private"])),
            activity(
                "a.b.NotBrowsable",
                Some(true),
                filter(&[CATEGORY_DEFAULT], &["inner"]),
            ),
            activity(
                "a.b.NotDefault",
                Some(true),
                filter(&[CATEGORY_BROWSABLE], &["never"]),
            ),
            activity(
                "a.b.Odd",
                Some(true),
                filter(BOTH, &["MyApp", "a b", "", "1x", "x\"y", "\u{e9}t"]),
            ),
        ];
        let got: Vec<_> = link_activities(&m, Some(&table))
            .into_iter()
            .map(|l| (l.activity, l.schemes.join(" ")))
            .collect();
        assert_eq!(
            got,
            [
                (
                    "a.b.Links".to_string(),
                    "com.example.app fb123 https".to_string()
                ),
                ("a.b.Old".to_string(), "old".to_string()),
            ]
        );
    }
}
