//! The access of a package's files after an install and after updates:
//! whatever access the folders above Andruna's data directory pass on, the
//! app's container and the system server read every file of the new
//! version, and nobody else gets more than the package directory grants.
//!
//! Windows keeps a file's access when the file is moved. When the folder it
//! was written in does not have the automatic inheritance flag (the root of
//! a formatted volume, and user profiles made by Windows' setup), setting
//! the access of the folder it was moved to made the file's old access
//! explicit and protected instead of replacing it.

use std::ffi::c_void;
use std::path::{Path, PathBuf};

use andruna_pkg::testkit::apk::ApkSpec;
use andruna_pkg::testkit::sign::{KeyKind, SignConfig, TestKey};
use andruna_sysd::Layout;
use andruna_sysd::appcontainer::{self, Capability, Salt};
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::CreateDirectoryW;
use windows::core::HSTRING;

/// What a volume's root passes on, and a user's profile. `{u}` is the user.
const PARENTS: [(&str, &str); 2] = [
    (
        "volume",
        "D:(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)(A;OICI;0x1301bf;;;AU)(A;OICI;0x1200a9;;;BU)",
    ),
    (
        "profile",
        "D:(A;OICIID;FA;;;SY)(A;OICIID;FA;;;BA)(A;OICIID;FA;;;{u})",
    ),
];

/// FILE_GENERIC_READ | FILE_GENERIC_EXECUTE.
const READ_EXECUTE: u32 = 0x0012_00A9;
/// Authenticated Users and Users.
const EVERY_USER: [&str; 2] = ["S-1-5-11", "S-1-5-32-545"];

fn create_dir(path: &Path, sddl: &str) {
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: NUL-terminated strings and a live descriptor, which is freed
    // once after its use.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            &HSTRING::from(sddl),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
        .unwrap();
        let sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: false.into(),
        };
        let r = CreateDirectoryW(&HSTRING::from(path.as_os_str()), Some(&sa));
        LocalFree(Some(HLOCAL(sd.0.cast::<c_void>())));
        r.unwrap();
    }
}

struct Root(PathBuf);

impl Drop for Root {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// What is wrong with the access of `dir`'s files.
fn wrong(dir: &Path, package: &str) -> Vec<String> {
    let system = Capability::System.sid().unwrap().to_string_sid();
    let mut out = Vec::new();
    let files = andruna_pkg::tree::files(dir).unwrap();
    assert!(!files.is_empty());
    for f in files {
        let e = appcontainer::entry_security(&dir.join(&f))
            .unwrap()
            .unwrap();
        let reads = |sid: &str| {
            e.allowed
                .iter()
                .any(|a| a.sid.to_string_sid() == sid && a.mask & READ_EXECUTE == READ_EXECUTE)
        };
        let f = f.display();
        if !reads(package) {
            out.push(format!("{f}: not for the app"));
        }
        if !reads(&system) {
            out.push(format!("{f}: not for the system server"));
        }
        if EVERY_USER.iter().any(|u| reads(u)) {
            out.push(format!("{f}: for every user"));
        }
    }
    out
}

#[test]
fn an_update_is_readable_by_the_app_and_the_system_server() {
    let user = appcontainer::current_user_sid().unwrap().to_string_sid();
    let key = SignConfig::new(TestKey::generate(KeyKind::P256, "update access"));
    let mut found = Vec::new();
    for (name, sddl) in PARENTS {
        let top = Root(appcontainer::ledger::test_data_dir(&format!(
            "update-access-{name}"
        )));
        let _ = std::fs::remove_dir_all(&top.0);
        create_dir(&top.0, &sddl.replace("{u}", &user));
        let layout = Layout::new(top.0.join("data-root"));
        std::fs::create_dir_all(&layout.root).unwrap();
        let store = andruna_sysd::open_store(&layout, false).unwrap();

        let package = format!("org.andruna.test.update.p{}", std::process::id());
        let base = ApkSpec::new(&package);
        let mut split = ApkSpec::split_of(&base, "config.arm64_v8a");
        split.native_abis = vec!["arm64-v8a".into()];
        let write = |file: &str, spec: &ApkSpec| {
            let p = layout.root.join(file);
            std::fs::write(&p, spec.build(&key)).unwrap();
            p
        };
        let base = write("in-base.apk", &base);
        let split = write("in-split.apk", &split);

        let one = vec![base.clone()];
        let set = vec![base, split];
        for (step, apks) in [
            ("install", &one),
            ("update", &one),
            ("update with a split", &set),
            ("update of the set", &set),
        ] {
            store.install(apks).unwrap();
            let record = store.get(&package).unwrap();
            let salt = Salt::parse(&record.install_salt).unwrap();
            let sb = appcontainer::sandbox(&package, &salt).unwrap();
            let dir = store.app_dir(&package);
            // As sysd after each install, and before each start.
            appcontainer::grant_system(&dir).unwrap();
            for w in wrong(&dir, &sb.sid.to_string_sid()) {
                found.push(format!("{name}, {step}: {w}"));
            }
        }
        store.uninstall(&package, false).unwrap();
    }
    assert!(found.is_empty(), "{found:#?}");
}

/// The state an update by an earlier version left: a start repairs it.
#[test]
fn a_start_repairs_files_that_an_earlier_update_left_unreadable() {
    let user = appcontainer::current_user_sid().unwrap().to_string_sid();
    let top = Root(appcontainer::ledger::test_data_dir("update-access-repair"));
    let _ = std::fs::remove_dir_all(&top.0);
    std::fs::create_dir_all(&top.0).unwrap();
    let layout = Layout::new(top.0.clone());
    let package = format!("org.andruna.test.repair.p{}", std::process::id());
    let salt = Salt::generate().unwrap();
    let sb = appcontainer::install(&layout, &package, &salt).unwrap();

    let app = appcontainer::app_dir(&layout, &package);
    let data = appcontainer::data_dir(&layout, &package);
    let obb = andruna_pkg::store::obb_dir(&data, &package);
    let own = format!("D:P(A;;FA;;;{user})(A;;0x1200a9;;;BU)");
    for (dir, file) in [(app.join("lib"), "libx.so"), (obb.clone(), "main.1.obb")] {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(file), b"x").unwrap();
        appcontainer::set_descriptor(&dir.join(file), &own).unwrap();
    }
    std::fs::write(app.join("base.apk"), b"x").unwrap();
    appcontainer::set_descriptor(&app.join("base.apk"), &own).unwrap();
    assert_eq!(wrong(&app, &sb.sid.to_string_sid()).len(), 6);

    appcontainer::grant_system(&app).unwrap();
    assert_eq!(wrong(&app, &sb.sid.to_string_sid()), [""; 0]);

    // Code compiled again is moved in with no install around it.
    let made = top.0.join("made");
    create_dir(&made, PARENTS[0].1);
    std::fs::write(made.join("base.odex"), b"x").unwrap();
    std::fs::rename(made.join("base.odex"), app.join("base.odex")).unwrap();
    assert!(!wrong(&app, &sb.sid.to_string_sid()).is_empty());
    appcontainer::grant_system(&app).unwrap();
    assert_eq!(wrong(&app, &sb.sid.to_string_sid()), [""; 0]);

    appcontainer::prepare_for_start(&layout, &sb, &[]).unwrap();
    let e = appcontainer::entry_security(&obb.join("main.1.obb"))
        .unwrap()
        .unwrap();
    assert!(!e.protected, "{e:?}");
    let full = e.allowed.iter().find(|a| a.sid == sb.sid).unwrap();
    assert_eq!(full.mask, 0x001F_01FF);
    assert!(
        e.labels
            .iter()
            .any(|l| l.sid.to_string_sid() == "S-1-16-4096"),
        "{e:?}"
    );

    // A link the app made is not followed: in the directory of the
    // expansion files, in its place, and in that of all the data.
    let other = top.0.join("other");
    std::fs::create_dir_all(other.join("sub")).unwrap();
    for f in ["a.txt", "sub/b.txt"] {
        std::fs::write(other.join(f), b"x").unwrap();
        appcontainer::set_descriptor(&other.join(f), &own).unwrap();
    }
    let state = || {
        ["", "a.txt", "sub", "sub/b.txt"].map(|f| {
            appcontainer::entry_security(&other.join(f))
                .unwrap()
                .unwrap()
                .allowed
        })
    };
    let before = state();
    let junction = |at: &Path| {
        let o = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(at)
            .arg(&other)
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
    };
    junction(&obb.join("link"));
    appcontainer::prepare_for_start(&layout, &sb, &[]).unwrap();
    appcontainer::install(&layout, &package, &salt).unwrap();
    assert_eq!(state(), before);
    std::fs::remove_dir(obb.join("link")).unwrap();
    std::fs::remove_dir_all(&obb).unwrap();
    junction(&obb);
    appcontainer::prepare_for_start(&layout, &sb, &[]).unwrap();
    appcontainer::install(&layout, &package, &salt).unwrap();
    assert_eq!(state(), before);
    std::fs::remove_dir(&obb).unwrap();
    std::fs::remove_dir_all(&data).unwrap();
    junction(&data);
    assert!(appcontainer::prepare_for_start(&layout, &sb, &[]).is_err());
    assert!(appcontainer::install(&layout, &package, &salt).is_err());
    assert_eq!(state(), before);
    std::fs::remove_dir(&data).unwrap();
    appcontainer::uninstall(&layout, &package, &salt).unwrap();
}
