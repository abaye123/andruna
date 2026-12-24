//! The names of the processes a package's main process and its activities
//! run in, as Android's package parser resolves `android:process` into
//! `ComponentInfo.processName` (ADR 0262).

use std::collections::HashMap;
use std::path::Path;

use crate::arsc::{Preferences, ResTable};
use crate::axml::{self, Element, Value};
use crate::error::{Code, Error, Result};
use crate::manifest;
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

/// Whether `name` can be the name of the process of an isolated service of
/// `package` (`ActiveServices.getProcessNameForService`): the process the
/// manifest names, the class of the service and, for one bound by
/// `bindIsolatedService`, the instance, with `:` between them. It has no
/// space and no `/`.
pub fn is_valid_isolated_name(package: &str, name: &str) -> bool {
    // A class in a manifest always has a package.
    let is_class = |c: &str| {
        c.contains('.') && !c.contains(|c: char| c.is_whitespace() || c.is_control() || c == '/')
    };
    let is_instance = |i: &str| {
        !i.is_empty()
            && i.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.'))
    };
    let of_service = |name: &str| {
        name.rsplit_once(':')
            .is_some_and(|(p, class)| is_valid_process_name(package, p) && is_class(class))
    };
    name.len() <= 2 * MAX_NAME
        && (of_service(name)
            || name
                .rsplit_once(':')
                .is_some_and(|(s, instance)| of_service(s) && is_instance(instance)))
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

/// Which processes an app's activities run in.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Processes {
    /// The main process: `ApplicationInfo.processName`.
    pub main: String,
    /// The activity a launch by package opens, by its full class name.
    launch: Option<String>,
    /// The activities, by full class name, that name another process.
    activities: HashMap<String, String>,
}

impl Processes {
    /// Only a main process, named `main`.
    pub fn only(main: &str) -> Self {
        Self {
            main: main.to_string(),
            ..Self::default()
        }
    }

    /// The process of `activity`, a class name as in a manifest (`None`: the
    /// activity a launch by package opens). The main one for an activity the
    /// package does not have.
    pub fn of_activity(&self, package: &str, activity: Option<&str>) -> &str {
        let name = match activity {
            Some(a) => Some(manifest::class_name(package, a)),
            None => self.launch.clone(),
        };
        name.and_then(|n| self.activities.get(&n))
            .unwrap_or(&self.main)
    }
}

/// The value of `android:process` of `e`, looked up in `table` when it is a
/// resource.
fn process_attr(e: &Element, table: &mut Table<'_>) -> Result<Option<String>> {
    Ok(match e.android_attr(PROCESS, "process").map(|a| &a.value) {
        Some(Value::Reference(id)) => Some(table.string(*id)?),
        v => v.and_then(|v| v.as_str().map(str::to_string)),
    })
}

/// The resource table, read when a name first needs it.
struct Table<'a> {
    read: Option<Box<dyn FnOnce() -> Result<Option<ResTable>> + 'a>>,
    table: Option<ResTable>,
}

impl Table<'_> {
    fn string(&mut self, id: u32) -> Result<String> {
        if let Some(read) = self.read.take() {
            self.table = read()?;
        }
        self.table
            .as_ref()
            .and_then(|t| {
                let prefs = Preferences::for_locale("en");
                t.resolve(id, &prefs)?.value.as_str().map(str::to_string)
            })
            .ok_or_else(|| {
                Error::new(
                    Code::InvalidManifest,
                    format!("the process name {id:#x} is not a string of the APK"),
                )
            })
    }
}

fn processes_of<'a>(
    root: &Element,
    table: impl FnOnce() -> Result<Option<ResTable>> + 'a,
) -> Result<Processes> {
    let mut table = Table {
        read: Some(Box::new(table)),
        table: None,
    };
    let package = root
        .plain_attr("package")
        .and_then(|a| a.value.as_str())
        .ok_or_else(|| Error::new(Code::InvalidManifest, "<manifest> has no package attribute"))?;
    let Some(app) = root.children_named("application").next() else {
        return Ok(Processes::only(package));
    };
    let mut p = Processes::only(&resolve(
        package,
        process_attr(app, &mut table)?.as_deref(),
    )?);
    for a in app.children_named("activity") {
        let name = a
            .android_attr(manifest::attr::NAME, "name")
            .and_then(|n| n.value.as_str());
        if let (Some(name), Some(own)) = (name, process_attr(a, &mut table)?) {
            let own = match own.as_str() {
                "" => continue,
                own => resolve(package, Some(own))?,
            };
            if own != p.main {
                p.activities
                    .insert(manifest::class_name(package, name), own);
            }
        }
    }
    if p.activities.is_empty() {
        return Ok(p);
    }
    let m = manifest::from_element(root)?;
    p.launch = m.launch_activity().map(|a| a.name.clone());
    // An alias runs where its target does, whatever it says itself.
    for a in &m.activities {
        let target = a.target.as_ref().and_then(|t| p.activities.get(t)).cloned();
        if let Some(process) = target {
            p.activities.insert(a.name.clone(), process);
        }
    }
    Ok(p)
}

/// The processes of the installed base APK at `path`.
pub fn read(path: &Path) -> Result<Processes> {
    let bytes = MappedFile::open(path)
        .map_err(|e| Error::new(Code::Io, format!("{}: {e}", path.display())))?;
    let apk = Archive::parse(&bytes)?;
    let entry = apk
        .find("AndroidManifest.xml")
        .ok_or_else(|| Error::new(Code::InvalidManifest, "the APK has no AndroidManifest.xml"))?;
    let root = axml::parse(&apk.read_limited(entry, MAX_META)?)?;
    processes_of(&root, || {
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
        processes_of(&root, || table.map(|t| ResTable::parse(&t)).transpose()).map(|p| p.main)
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
    fn an_activity_and_its_alias_run_in_the_process_it_names() {
        use crate::manifest::{ACTION_MAIN, CATEGORY_LAUNCHER, attr};
        let name = |n: &str| XmlAttr::android_str("name", attr::NAME, n);
        let in_process = |p: &str| XmlAttr::android_str("process", PROCESS, p);
        let launcher = XmlElement::new("intent-filter")
            .child(XmlElement::new("action").attr(name(ACTION_MAIN)))
            .child(XmlElement::new("category").attr(name(CATEGORY_LAUNCHER)));
        let activity = |n: &str| XmlElement::new("activity").attr(name(n));
        let doc = XmlElement::new("manifest")
            .attr(XmlAttr::plain_str("package", "a.b"))
            .child(
                XmlElement::new("application")
                    .attr(in_process(":main"))
                    .child(activity(".Plain"))
                    .child(activity(".Same").attr(in_process("a.b:main")))
                    .child(activity("Ui").attr(in_process(":ui")))
                    .child(activity("c.d.Global").attr(in_process("c.d.shared")))
                    .child(
                        XmlElement::new("activity-alias")
                            .attr(name(".Start"))
                            .attr(in_process(":ignored"))
                            .attr(XmlAttr::android_str(
                                "targetActivity",
                                attr::TARGET_ACTIVITY,
                                ".Ui",
                            ))
                            .child(launcher),
                    ),
            );
        let root = axml::parse(&write_xml(&doc, true)).unwrap();
        let p = processes_of(&root, || Ok(None)).unwrap();
        for (activity, process) in [
            (Some(".Plain"), "a.b:main"),
            (Some("a.b.Same"), "a.b:main"),
            (Some(".Ui"), "a.b:ui"),
            (Some("a.b.Ui"), "a.b:ui"),
            (Some("c.d.Global"), "c.d.shared"),
            (Some(".Start"), "a.b:ui"),
            (Some(".Missing"), "a.b:main"),
            (None, "a.b:ui"),
        ] {
            assert_eq!(p.of_activity("a.b", activity), process, "{activity:?}");
        }
    }

    #[test]
    fn an_isolated_name_says_the_service() {
        for ok in [
            "a.b:c.D",
            "a.b:x:c.D$E",
            "a.b:x:c.D:one",
            "a.b:c.D:1.0_x",
            "c.d:e.F",
        ] {
            assert!(is_valid_isolated_name("a.b", ok), "{ok}");
        }
        for bad in [
            "a.b",
            "a.b:",
            "a.b:c D",
            "a.b:c/D",
            "b:c.D",
            "a.b:x:c.D:",
            "c.d:push",
            "",
        ] {
            assert!(!is_valid_isolated_name("a.b", bad), "{bad}");
        }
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
