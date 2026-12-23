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
use crate::manifest::{ACTION_VIEW, CATEGORY_BROWSABLE, CATEGORY_DEFAULT, Manifest};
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

/// Reads them from a base APK, and whether the app is one for alarms or
/// calls ([`crate::permissions::rings`]).
pub fn of_apk(path: &Path) -> Result<(Vec<LinkActivity>, bool, Vec<String>)> {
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
    Ok((
        link_activities(&m, table.as_ref()),
        crate::permissions::rings(&m),
        crate::permissions::requested(&m),
    ))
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
    use crate::manifest::{Activity, IntentFilter};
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
