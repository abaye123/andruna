//! The name of a package's main process, as Android's package parser
//! resolves `<application android:process>` into
//! `ApplicationInfo.processName` (ADR 0262).

use std::path::Path;

use crate::arsc::{Preferences, ResTable};
use crate::axml::{self, Element, Value};
use crate::error::{Code, Error, Result};
use crate::sys::MappedFile;
use crate::zip::Archive;

/// `android.R.attr.process`.
const PROCESS: u32 = 0x0101_0011;

/// Largest `AndroidManifest.xml` or `resources.arsc` read (bytes).
const MAX_META: u64 = 64 << 20;

/// Longest process name taken. Android has no limit of its own; a package
/// name has 255.
const MAX_NAME: usize = 511;

/// The parser's rule for a name (`PackageParser.validateName`): segments of
/// letters, digits and `_`, each beginning with a letter.
fn is_name(name: &str) -> bool {
    let mut front = true;
    name.chars().all(|c| match c {
        'a'..='z' | 'A'..='Z' => {
            front = false;
            true
        }
        '0'..='9' | '_' => !front,
        '.' => {
            front = true;
            true
        }
        _ => false,
    })
}

/// Whether `name` can be the resolved name of a process of `package`: a
/// private one (`package:name`), a name with a dot, or `system`. It has no
/// space, so it is one word of a line.
pub fn is_valid_process_name(package: &str, name: &str) -> bool {
    if name.len() > MAX_NAME {
        return false;
    }
    match name.strip_prefix(package).and_then(|r| r.strip_prefix(':')) {
        Some(private) => !private.is_empty() && is_name(private),
        None => name == package || name == "system" || (name.contains('.') && is_name(name)),
    }
}

/// The full name of the process a manifest of `package` calls `name`
/// (`PackageParser.buildProcessName`): `:name` is private to the package.
pub fn resolve(package: &str, name: Option<&str>) -> Result<String> {
    let full = match name {
        None | Some("") => return Ok(package.to_string()),
        Some(n) if n.starts_with(':') => format!("{package}{n}"),
        Some(n) => n.to_string(),
    };
    if is_valid_process_name(package, &full) {
        Ok(full)
    } else {
        Err(Error::new(
            Code::InvalidManifest,
            format!("`{full}` is not a valid process name"),
        ))
    }
}

fn main_of(root: &Element, table: impl FnOnce() -> Result<Option<ResTable>>) -> Result<String> {
    let package = root
        .plain_attr("package")
        .and_then(|a| a.value.as_str())
        .ok_or_else(|| Error::new(Code::InvalidManifest, "<manifest> has no package attribute"))?;
    let attr = root
        .children_named("application")
        .next()
        .and_then(|a| a.android_attr(PROCESS, "process"));
    let name = match attr.map(|a| &a.value) {
        Some(Value::Reference(id)) => {
            let prefs = Preferences::for_locale("en");
            table()?
                .and_then(|t| t.resolve(*id, &prefs)?.value.as_str().map(str::to_string))
                .ok_or_else(|| {
                    Error::new(
                        Code::InvalidManifest,
                        format!("the process name {id:#x} is not a string of the APK"),
                    )
                })
                .map(Some)?
        }
        v => v.and_then(|v| v.as_str().map(str::to_string)),
    };
    resolve(package, name.as_deref())
}

/// The name of the main process of the installed base APK at `path`.
pub fn main_process(path: &Path) -> Result<String> {
    let bytes = MappedFile::open(path)
        .map_err(|e| Error::new(Code::Io, format!("{}: {e}", path.display())))?;
    let apk = Archive::parse(&bytes)?;
    let entry = apk
        .find("AndroidManifest.xml")
        .ok_or_else(|| Error::new(Code::InvalidManifest, "the APK has no AndroidManifest.xml"))?;
    let root = axml::parse(&apk.read_limited(entry, MAX_META)?)?;
    main_of(&root, || {
        apk.find("resources.arsc")
            .map(|e| ResTable::parse(&apk.read_limited(e, MAX_META)?))
            .transpose()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::arscw;
    use crate::testkit::axmlw::{XmlAttr, XmlElement, write_xml};

    fn main(process: Option<XmlAttr>, table: Option<Vec<u8>>) -> Result<String> {
        let mut app = XmlElement::new("application");
        if let Some(a) = process {
            app = app.attr(a);
        }
        let doc = XmlElement::new("manifest")
            .attr(XmlAttr::plain_str("package", "a.b"))
            .child(app);
        let root = axml::parse(&write_xml(&doc, true)).unwrap();
        main_of(&root, || table.map(|t| ResTable::parse(&t)).transpose())
    }

    fn named(n: &str) -> Result<String> {
        main(Some(XmlAttr::android_str("process", PROCESS, n)), None)
    }

    #[test]
    fn the_main_process_has_the_name_the_manifest_gives_it() {
        assert_eq!(main(None, None).unwrap(), "a.b");
        assert_eq!(named("").unwrap(), "a.b");
        assert_eq!(named(":main").unwrap(), "a.b:main");
        assert_eq!(named("c.d.Shared_1").unwrap(), "c.d.Shared_1");
        assert_eq!(named("system").unwrap(), "system");
        for bad in [":", ":1", ": x", "nodots", "a b.c", "1.a", ":a:b", "c.d:e"] {
            assert!(named(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_name_from_the_resources_is_looked_up() {
        let mut t = arscw::TableBuilder::new("a.b");
        let id = t.add("string", "p", &[("", arscw::Val::Str(":res".into()))]);
        let attr = |id| Some(XmlAttr::android_ref("process", PROCESS, id));
        assert_eq!(main(attr(id), Some(t.build())).unwrap(), "a.b:res");
        assert!(main(attr(id + 1), Some(t.build())).is_err());
        assert!(main(attr(id), None).is_err());
    }

    #[test]
    fn a_name_is_one_of_the_package() {
        for ok in ["a.b", "a.b:x", "a.b:x.y_2", "c.d", "system"] {
            assert!(is_valid_process_name("a.b", ok), "{ok}");
        }
        for bad in ["", "a.b:", "c.d:x", "a.b:x y", "a.b\n", "a.b.c:x", "x"] {
            assert!(!is_valid_process_name("a.b", bad), "{bad}");
        }
    }
}
