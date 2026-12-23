//! The uninstaller's and installer's steps that need more than NSIS's own
//! commands (installer/andruna.nsi). They run in this signed executable,
//! not in a PowerShell script, so a policy that blocks scripts on a
//! managed PC does not stop them.
//!
//! - [`stop_processes_in`] (`--stop-folder <dir>`): ends this user's
//!   processes whose executable is in the install folder (the manager,
//!   sysd and the apps it started), so their files can be replaced or
//!   removed. Processes of other users are not touched.
//! - [`remove_registrations`] (`--remove-registrations <dir>`): removes
//!   from the user's profile what points into the install folder and
//!   would be broken without it:
//!   - "Installed apps" entries of Android apps (ADR 0027) whose
//!     uninstall command starts the folder's `andruna-launch.exe`;
//!   - URI schemes of Android apps' links (ADR 0199) that start that
//!     `andruna-launch.exe`: only keys Andruna marked ([`MARK`]) whose
//!     command is still the marked one; a key another program took over
//!     stays;
//!   - shortcuts in the Start menu and on the desktop that target that `andruna-launch.exe` (those of
//!     installed apps and those the manager's "Pin to Start" made);
//!   - the manager's notification registration, which Windows App SDK's
//!     `UnregisterAll` (`Andruna.Manager.exe --unregister`) leaves behind:
//!     the AppUserModelId key named after the manager's path, the
//!     AppUserModelId keys whose icon is in the folder, and the COM
//!     activator class each names.
//!
//!   The apps' files and data are not touched here: the uninstaller
//!   removes them only when the user asks.

use std::path::{Path, PathBuf};

use andruna_pkg::sys as registry;

use crate::links::MARK;

const COMMAND_KEY: &str = r"shell\open\command";
const UNINSTALL_PREFIX: &str = "Andruna.App.";

/// Where the registrations live. The product uses
/// [`Registrations::for_current_user`]; tests use keys and a folder of
/// their own.
#[derive(Clone, Debug)]
pub struct Registrations {
    /// The classes key below `HKEY_CURRENT_USER` (`Software\Classes`).
    pub classes: String,
    /// The uninstall entries' key below `HKEY_CURRENT_USER`.
    pub uninstall_root: String,
    /// The folders of the apps' shortcuts: the Start menu's `Programs` and
    /// the desktop.
    pub shortcut_dirs: Vec<PathBuf>,
}

impl Registrations {
    pub fn for_current_user() -> std::io::Result<Self> {
        Ok(Self {
            classes: r"Software\Classes".into(),
            uninstall_root: andruna_pkg::desktop::UNINSTALL_ROOT.into(),
            shortcut_dirs: std::iter::once(registry::programs_folder()?)
                .chain(registry::desktop_folder().ok())
                .collect(),
        })
    }
}

/// What [`remove_registrations`] removed, and what it could not.
#[derive(Debug, Default)]
pub struct Removed {
    pub uninstall_entries: Vec<String>,
    pub schemes: Vec<String>,
    pub shortcuts: Vec<PathBuf>,
    pub notification_keys: Vec<String>,
    pub failed: Vec<String>,
}

/// `s` starts with `prefix`, without regard to case.
fn starts_with_ci(s: &str, prefix: &str) -> bool {
    s.len() >= prefix.len()
        && s.is_char_boundary(prefix.len())
        && s[..prefix.len()].to_lowercase() == prefix.to_lowercase()
}

/// A COM class id in registry form: `{xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx}`.
fn is_clsid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 38
        && b[0] == b'{'
        && b[37] == b'}'
        && b[1..37].iter().enumerate().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                *c == b'-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}

/// The AppUserModelId Windows App SDK derives from the manager's path:
/// the path in lower case with `.` for `\`.
pub fn manager_path_aumid(install_dir: &Path) -> String {
    install_dir
        .join("Andruna.Manager.exe")
        .to_string_lossy()
        .to_lowercase()
        .replace('\\', ".")
}

/// Removes what points into `install_dir` (see the module documentation).
/// Nothing to remove is success; every removal that failed is listed.
pub fn remove_registrations(install_dir: &Path, r: &Registrations) -> Removed {
    let dir = install_dir
        .to_string_lossy()
        .trim_end_matches('\\')
        .to_string();
    let launch = format!("{dir}\\andruna-launch.exe");
    let quoted = format!("\"{launch}\"");
    let mut out = Removed::default();
    fn delete(key: String, what: &mut Vec<String>, failed: &mut Vec<String>) {
        match registry::delete_user_key(&key) {
            Ok(()) => what.push(key),
            Err(e) => failed.push(format!("{key}: {e}")),
        }
    }

    match registry::user_subkeys(&r.uninstall_root) {
        Ok(names) => {
            for name in names.iter().filter(|n| n.starts_with(UNINSTALL_PREFIX)) {
                let key = format!("{}\\{name}", r.uninstall_root);
                let command =
                    registry::read_user_string(&key, "UninstallString").unwrap_or_default();
                if starts_with_ci(&command, &quoted) {
                    delete(key, &mut out.uninstall_entries, &mut out.failed);
                }
            }
        }
        Err(e) => out.failed.push(format!("{}: {e}", r.uninstall_root)),
    }

    match registry::user_subkeys(&r.classes) {
        Ok(names) => {
            for name in names {
                let key = format!("{}\\{name}", r.classes);
                let Ok(mark) = registry::read_user_string(&key, MARK) else {
                    continue;
                };
                let command = registry::read_user_string(&format!("{key}\\{COMMAND_KEY}"), "")
                    .unwrap_or_default();
                if !mark.is_empty() && mark == command && starts_with_ci(&mark, &quoted) {
                    delete(key, &mut out.schemes, &mut out.failed);
                }
            }
        }
        Err(e) => out.failed.push(format!("{}: {e}", r.classes)),
    }

    for dir in &r.shortcut_dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for e in entries.flatten() {
            let path = e.path();
            let is_lnk = path
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("lnk"));
            if !is_lnk || !e.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            let Ok(link) = registry::read_shortcut(&path) else {
                continue;
            };
            if link.target.to_string_lossy().to_lowercase() == launch.to_lowercase() {
                match std::fs::remove_file(&path) {
                    Ok(()) => out.shortcuts.push(path),
                    Err(err) => out.failed.push(format!("{}: {err}", path.display())),
                }
            }
        }
    }

    let aumids = format!("{}\\AppUserModelId", r.classes);
    let icon_prefix = format!("{dir}\\");
    match registry::user_subkeys(&aumids) {
        Ok(names) => {
            for name in names {
                let key = format!("{aumids}\\{name}");
                let icon = registry::read_user_string(&key, "IconUri").unwrap_or_default();
                if !starts_with_ci(&icon, &icon_prefix) {
                    continue;
                }
                let activator =
                    registry::read_user_string(&key, "CustomActivator").unwrap_or_default();
                if is_clsid(&activator) {
                    delete(
                        format!("{}\\CLSID\\{activator}", r.classes),
                        &mut out.notification_keys,
                        &mut out.failed,
                    );
                }
                delete(key, &mut out.notification_keys, &mut out.failed);
            }
        }
        Err(e) => out.failed.push(format!("{aumids}: {e}")),
    }
    let by_path = format!("{aumids}\\{}", manager_path_aumid(Path::new(&dir)));
    if registry::user_key_exists(&by_path) {
        delete(by_path, &mut out.notification_keys, &mut out.failed);
    }
    out
}

/// What [`stop_processes_in`] did.
#[derive(Debug, Default)]
pub struct Stopped {
    pub stopped: Vec<(u32, PathBuf)>,
    /// Processes that were still there after the wait.
    pub failed: Vec<(u32, PathBuf)>,
}

/// How long to wait for each process to be gone.
const STOP_WAIT_MS: u32 = 5000;

/// Ends this user's processes, other than this one, whose executable is in
/// `dir`, and waits for them to be gone.
pub fn stop_processes_in(dir: &Path) -> std::io::Result<Stopped> {
    let mut out = Stopped::default();
    for p in crate::sys::processes_of_user_in(dir)? {
        if p.terminate(STOP_WAIT_MS) {
            out.stopped.push((p.pid, p.image.clone()));
        } else {
            out.failed.push((p.pid, p.image.clone()));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use andruna_pkg::sys::{RegValue, Shortcut};

    #[test]
    fn compares_prefixes_without_case() {
        assert!(starts_with_ci(
            r#""C:\X\andruna-launch.exe" a"#,
            r#""c:\x\Andruna-Launch.exe""#
        ));
        assert!(!starts_with_ci(
            r#""C:\Xy\andruna-launch.exe""#,
            r#""C:\X\andruna-launch.exe""#
        ));
        assert!(!starts_with_ci("", "a"));
        assert!(!starts_with_ci("\u{5d0}\u{5d1}", "a"));
    }

    #[test]
    fn takes_only_class_ids() {
        assert!(is_clsid("{0F6E26C3-73A3-4B0A-9E28-1D2C6D4B6E7A}"));
        for bad in [
            "",
            "{}",
            "..\\x",
            "{0F6E26C3-73A3-4B0A-9E28-1D2C6D4B6E7}",
            "0F6E26C3-73A3-4B0A-9E28-1D2C6D4B6E7A00",
        ] {
            assert!(!is_clsid(bad), "{bad}");
        }
    }

    #[test]
    fn names_the_manager_registration_by_its_path() {
        assert_eq!(
            manager_path_aumid(Path::new(r"C:\Users\A\AppData\Local\Programs\Andruna")),
            "c:.users.a.appdata.local.programs.andruna.andruna.manager.exe"
        );
    }

    /// Keys and a folder of this test only, removed when dropped.
    struct Fixture {
        root: String,
        dir: PathBuf,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = registry::delete_user_key(&self.root);
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn removes_what_points_into_the_folder_and_nothing_else() {
        let id = format!("{}-{}", std::process::id(), line!());
        let dir = std::env::temp_dir().join(format!("andruna-uninstall-unit-{id}"));
        let f = Fixture {
            root: format!(r"Software\Andruna\Tests\uninstall-unit-{id}"),
            dir: dir.clone(),
        };
        let r = Registrations {
            classes: format!(r"{}\Classes", f.root),
            uninstall_root: format!(r"{}\Uninstall", f.root),
            shortcut_dirs: vec![dir.join("Programs"), dir.join("Desktop")],
        };
        for d in &r.shortcut_dirs {
            std::fs::create_dir_all(d).unwrap();
        }
        let mine = r"C:\Andruna test\Programs\Andruna";
        let other = r"C:\Andruna test\Programs\Andruna2";
        let launch = |d: &str| format!("{d}\\andruna-launch.exe");
        let write = |key: &str, values: &[(&str, RegValue<'_>)]| {
            registry::write_user_key(key, values).unwrap();
        };

        // "Installed apps" entries: this folder's, another folder's, and a
        // product's that is not an app's.
        for (name, d) in [
            ("Andruna.App.a.b", mine),
            ("Andruna.App.c.d", other),
            ("Other.App", mine),
        ] {
            let command = format!("\"{}\" --uninstall x", launch(&d.to_uppercase()));
            write(
                &format!(r"{}\{name}", r.uninstall_root),
                &[("UninstallString", RegValue::Str(&command))],
            );
        }
        // Link schemes: ours, another folder's, one another program took
        // over, and one without the mark.
        let view = |d: &str| format!("\"{}\" --view \"%1\"", launch(d));
        for (scheme, mark, command) in [
            ("schemea", Some(view(mine)), view(mine)),
            ("schemeb", Some(view(other)), view(other)),
            (
                "schemec",
                Some(view(mine)),
                "\"C:\\other.exe\" \"%1\"".to_string(),
            ),
            ("schemed", None, view(mine)),
        ] {
            let key = format!(r"{}\{scheme}", r.classes);
            write(
                &format!(r"{key}\{COMMAND_KEY}"),
                &[("", RegValue::Str(&command))],
            );
            if let Some(m) = mark {
                write(&key, &[(MARK, RegValue::Str(&m))]);
            }
        }
        // The manager's notification registration.
        let clsid = "{0F6E26C3-73A3-4B0A-9E28-1D2C6D4B6E7A}";
        let icon = format!("{mine}\\Assets\\icon.png");
        write(
            &format!(r"{}\AppUserModelId\Manager.Toast", r.classes),
            &[
                ("IconUri", RegValue::Str(&icon)),
                ("CustomActivator", RegValue::Str(clsid)),
            ],
        );
        write(
            &format!(r"{}\CLSID\{clsid}\LocalServer32", r.classes),
            &[("", RegValue::Str("x"))],
        );
        let other_icon = format!("{other}\\Assets\\icon.png");
        write(
            &format!(r"{}\AppUserModelId\Other.Toast", r.classes),
            &[("IconUri", RegValue::Str(&other_icon))],
        );
        let by_path = manager_path_aumid(Path::new(mine));
        write(
            &format!(r"{}\AppUserModelId\{by_path}", r.classes),
            &[("x", RegValue::Dword(1))],
        );
        // Shortcuts.
        for (file, target) in [
            (r"Programs\A.lnk", launch(mine)),
            (r"Programs\B.lnk", launch(other)),
            (r"Programs\C.lnk", format!("{mine}\\Andruna.Manager.exe")),
            (r"Desktop\A.lnk", launch(mine)),
            (r"Desktop\B.lnk", launch(other)),
        ] {
            registry::write_shortcut(
                &dir.join(file),
                &Shortcut {
                    target: target.into(),
                    arguments: "a.b".into(),
                    icon: None,
                    description: String::new(),
                    app_user_model_id: "Andruna.App.a.b".into(),
                },
            )
            .unwrap();
        }

        let removed = remove_registrations(Path::new(&format!("{mine}\\")), &r);
        assert!(removed.failed.is_empty(), "{:?}", removed.failed);

        let left = |key: &str| {
            let mut v = registry::user_subkeys(key).unwrap();
            v.sort();
            v
        };
        assert_eq!(left(&r.uninstall_root), ["Andruna.App.c.d", "Other.App"]);
        assert_eq!(
            left(&r.classes),
            ["AppUserModelId", "CLSID", "schemeb", "schemec", "schemed"]
        );
        assert_eq!(
            left(&format!(r"{}\AppUserModelId", r.classes)),
            ["Other.Toast"]
        );
        assert!(left(&format!(r"{}\CLSID", r.classes)).is_empty());
        let files = |d: &Path| {
            let mut v: Vec<String> = std::fs::read_dir(d)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            v.sort();
            v
        };
        assert_eq!(files(&r.shortcut_dirs[0]), ["B.lnk", "C.lnk"]);
        assert_eq!(files(&r.shortcut_dirs[1]), ["B.lnk"]);
        assert_eq!(removed.uninstall_entries.len(), 1);
        assert_eq!(removed.schemes.len(), 1);
        assert_eq!(removed.shortcuts.len(), 2);
        assert_eq!(removed.notification_keys.len(), 3);

        // A second run finds nothing more.
        let again = remove_registrations(Path::new(mine), &r);
        assert!(
            again.failed.is_empty()
                && again.uninstall_entries.is_empty()
                && again.schemes.is_empty()
        );
        assert!(again.shortcuts.is_empty() && again.notification_keys.is_empty());
    }

    #[test]
    fn stops_only_processes_of_the_folder() {
        let id = format!("{}-{}", std::process::id(), line!());
        let base = std::env::temp_dir().join(format!("andruna-stop-unit-{id}"));
        let inside = base.join("Andruna");
        let beside = base.join("Andruna.new");
        std::fs::create_dir_all(&inside).unwrap();
        std::fs::create_dir_all(&beside).unwrap();
        // A copy of a console program that waits: ping of the loopback.
        let ping = std::path::PathBuf::from(std::env::var("SystemRoot").unwrap())
            .join(r"System32\PING.EXE");
        let spawn = |d: &Path| {
            let exe = d.join("waiter.exe");
            std::fs::copy(&ping, &exe).unwrap();
            let mut c = std::process::Command::new(&exe);
            c.args(["-n", "60", "127.0.0.1"])
                .stdout(std::process::Stdio::null());
            crate::sys::no_console_window(&mut c);
            c.spawn().unwrap()
        };
        let mut a = spawn(&inside);
        let mut b = spawn(&beside);
        let r = stop_processes_in(&inside).unwrap();
        let a_done = a.try_wait().unwrap();
        let b_done = b.try_wait().unwrap();
        let _ = b.kill();
        let _ = b.wait();
        let _ = a.kill();
        let _ = a.wait();
        let _ = std::fs::remove_dir_all(&base);
        assert_eq!(r.stopped.iter().map(|s| s.0).collect::<Vec<_>>(), [a.id()]);
        assert!(r.failed.is_empty());
        assert!(a_done.is_some(), "the folder's process ended");
        assert!(b_done.is_none(), "the other folder's process runs on");
    }
}
