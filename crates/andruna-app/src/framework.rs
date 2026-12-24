//! The framework entry of a host process: an app process that runs
//! `ActivityThread.main`, or the system server
//! ([ADR 0051](../../../docs/decisions/0051-system-server-process.md)).
//!
//! Both run `andruna_app_process --application --runtime-init` from the ART
//! root (aosp/guest/andruna_app_process.cpp, `AndroidRuntime::start`, ADR
//! 0024) with the framework's boot class path
//! ([`crate::framework_boot_classpath`], the jars of the ART root's
//! `framework` directory, mounted as `/system/framework`). `--runtime-init`
//! runs `RuntimeInit.main` first (commonInit: the uncaught exception
//! handlers that end the process, time zone, logging), and
//! `--application` starts the Binder thread pool before `main`, as
//! `app_process` does for a zygote child. libbinder and
//! the libraries it needs come from the **system root** (`lib64`, the
//! directory sysd's servicemanager runs from), searched before the ART
//! root's.
//!
//! - An app: `android.app.ActivityThread.main(.., "seq=<n>")`. The start
//!   sequence number pairs `attachApplication` with the launch sysd
//!   announced to the system server; the package's code is mounted at
//!   `/data/app/<package>` and its data directories exist at
//!   `/data/user/0/<package>` and `/data/user_de/0/<package>`.
//! - The system server: `org.andruna.server.SystemServer.main()` with
//!   `/system/framework/andruna-services.jar` as its class path
//!   (`SYSTEMSERVERCLASSPATH`).

use std::path::{Path, PathBuf};

use crate::{
    ART_APEX, BOOT_IMAGE, FRAMEWORK_BOOT_IMAGE, ICU_DATA, JAVALIB, Layout, Mode, Plan,
    SYSTEM_FRAMEWORK, TZDATA_APEX, framework_boot_classpath,
};

/// The program that starts the framework (`AndroidRuntime::start`).
pub const APP_PROCESS: &str = "andruna_app_process";
/// The system server's code (java/services), next to the framework's jars.
pub const SERVICES_JAR: &str = "andruna-services.jar";
/// The system server's main class.
pub const SYSTEM_SERVER_CLASS: &str = "org.andruna.server.SystemServer";
/// The app process's main class.
pub const ACTIVITY_THREAD: &str = "android.app.ActivityThread";
/// The user of every app (Andruna has one Android user).
pub const USER_ID: u32 = 0;

/// The system root: `lib64` with libbinder and its libraries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemRoot {
    pub dir: PathBuf,
}

impl SystemRoot {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn lib(&self) -> PathBuf {
        self.dir.join("lib64")
    }
}

/// Which framework process this is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Role {
    /// An app process for `package`, paired with the system server's
    /// pending launch by `start_seq`.
    App { package: String, start_seq: u64 },
    /// The system server.
    System,
}

/// A framework start.
#[derive(Clone, Debug)]
pub struct Start {
    pub role: Role,
    pub mode: Mode,
    /// Extra runtime options (`-X...`, `-D...`).
    pub art_options: Vec<String>,
    /// Use the boot image when the ART root has one.
    pub boot_image: bool,
}

/// The guest data directories of `package` (credential and device
/// protected), relative to `/`.
pub fn data_dirs(package: &str) -> [String; 2] {
    [
        format!("data/user/{USER_ID}/{package}"),
        format!("data/user_de/{USER_ID}/{package}"),
    ]
}

/// The primary volume's path in an app process, relative to `/` (the
/// legacy external storage path the system server reports, mounted,
/// ADR 0146). It is in the app's own data; sysd mounts the app's folders in
/// the user's folders over some of its directories (ADR 0236).
pub const SHARED_STORAGE: &str = "sdcard";

/// Android's standard directories of shared storage
/// (`Environment.STANDARD_DIRECTORIES`), which Android makes on every
/// primary volume.
pub const STANDARD_DIRECTORIES: [&str; 12] = [
    "Music",
    "Podcasts",
    "Ringtones",
    "Alarms",
    "Notifications",
    "Pictures",
    "Movies",
    "Download",
    "DCIM",
    "Documents",
    "Audiobooks",
    "Recordings",
];

/// Checks what `start` needs in the ART root.
pub fn validate(start: &Start, layout: &Layout) -> Result<(), String> {
    layout.art.validate_framework()?;
    let services = layout.art.framework().join(SERVICES_JAR);
    if matches!(start.role, Role::System) && !services.is_file() {
        return Err(format!(
            "the system server's code is missing: {} (java/services/build.py)",
            services.display()
        ));
    }
    Ok(())
}

/// The guest program for `start`.
pub fn plan(start: &Start, layout: &Layout, system: Option<&SystemRoot>) -> Result<Plan, String> {
    validate(start, layout)?;
    let art = &layout.art;
    let bcp = framework_boot_classpath();
    let image = start.boot_image && art.boot_image().is_file();
    if start.mode == Mode::Aot && !image {
        return Err(format!(
            "--mode aot needs the boot image ({})",
            art.boot_image().display()
        ));
    }
    let mut argv = vec![
        format!("{ART_APEX}/bin/{APP_PROCESS}"),
        "--application".into(),
        "--runtime-init".into(),
    ];
    argv.push(format!("-Xbootclasspath:{bcp}"));
    argv.push(format!("-Xbootclasspath-locations:{bcp}"));
    // The boot image covers the ART module's jars, its extension (when
    // compiled, `andruna-app --framework --compile-boot`) the framework's;
    // without the extension the framework's jars are opened without one.
    let extension = image && art.framework_boot_image().is_file();
    argv.push(if extension {
        format!("-Ximage:{BOOT_IMAGE}:{FRAMEWORK_BOOT_IMAGE}")
    } else if image {
        format!("-Ximage:{BOOT_IMAGE}")
    } else {
        format!("-Ximage:{JAVALIB}/none.art")
    });
    argv.push("-Xnoimage-dex2oat".into());
    argv.push(
        match start.mode {
            Mode::Int => "-Xint",
            Mode::Jit => "-Xusejit:true",
            Mode::Aot => "-Xusejit:false",
        }
        .into(),
    );
    let mut env = vec![
        "ANDROID_ROOT=/system".into(),
        "ANDROID_DATA=/data".into(),
        format!("ANDROID_ART_ROOT={ART_APEX}"),
        "ANDROID_I18N_ROOT=/apex/com.android.i18n".into(),
        format!("ANDROID_TZDATA_ROOT={TZDATA_APEX}"),
        format!("ANDROID_ICU_DATA={ICU_DATA}"),
        // The rest of what Android's init gives every process
        // (init.environ.rc): native code passes these to string functions
        // without a check (issue 54).
        "ANDROID_ASSETS=/system/app".into(),
        "ANDROID_STORAGE=/storage".into(),
        "EXTERNAL_STORAGE=/sdcard".into(),
        "ASEC_MOUNTPOINT=/mnt/asec".into(),
        "DOWNLOAD_CACHE=/data/cache".into(),
        "ANDROID_BOOTLOGO=1".into(),
        format!("BOOTCLASSPATH={bcp}"),
        "HOME=/data/local/tmp".into(),
        "TMPDIR=/data/local/tmp".into(),
        format!("PATH={ART_APEX}/bin:/system/bin"),
        format!("ANDRUNA_DATA={}", layout.data.display()),
    ];
    match &start.role {
        Role::App { start_seq, .. } => {
            env.push("CLASSPATH=".into());
            argv.extend(start.art_options.iter().cloned());
            argv.push(ACTIVITY_THREAD.into());
            argv.push(format!("seq={start_seq}"));
        }
        Role::System => {
            let cp = format!("{SYSTEM_FRAMEWORK}/{SERVICES_JAR}");
            env.push(format!("SYSTEMSERVERCLASSPATH={cp}"));
            env.push(format!("CLASSPATH={cp}"));
            argv.extend(start.art_options.iter().cloned());
            argv.push(SYSTEM_SERVER_CLASS.into());
        }
    }
    let mut search = vec![];
    if let Some(s) = system {
        search.push(s.lib());
    }
    search.push(art.lib());
    // libhwui.so (in the system root, ADR 0076) links the guest GLES
    // libraries.
    let gles = crate::gles_guest_dir(crate::exe_dir().as_deref());
    search.extend(crate::vulkan_guest_dir(gles.as_deref()));
    search.extend(gles);
    Ok(Plan {
        exe: art.bin().join(APP_PROCESS),
        argv,
        env,
        search,
    })
}

/// Creates the guest directories a framework process needs in its tree; an
/// `isolated` one has none of the app's.
pub fn prepare(start: &Start, data: &Path, isolated: bool) -> Result<(), String> {
    let mut dirs = vec!["data/system".to_string(), "data/misc".to_string()];
    if let (Role::App { package, .. }, false) = (&start.role, isolated) {
        dirs.extend(data_dirs(package));
        dirs.extend(
            STANDARD_DIRECTORIES
                .iter()
                .map(|d| format!("{SHARED_STORAGE}/{d}")),
        );
    }
    for d in dirs {
        let p = data.join(d);
        std::fs::create_dir_all(&p).map_err(|e| format!("cannot create {}: {e}", p.display()))?;
    }
    // The system fonts (ADR 0046): Typeface loads them in bindApplication.
    if let Some(fonts) = crate::fonts::windows_fonts_dir() {
        crate::fonts::write_config(data, &fonts)?;
    }
    Ok(())
}

/// Where the guest GLES libraries' directory appears in a framework
/// process, for libraries Java code loads by path: the WebView provider's
/// `libandruna_webview.so` (ADR 0116; WebViewFactory's class loader for
/// andruna-webkit.jar searches it).
pub const HOST_LIBS: &str = "/system/lib64/andruna";

/// Where an app finds the system's libraries by path, as on Android.
pub const SYSTEM_LIBS: &str = "/system/lib64";

/// Shows the directories the linker searches (`search`, in its order) at
/// [`SYSTEM_LIBS`] (ADR 0219): an app that looks for `libdl.so` or
/// `libz.so` there by path, as a native library loader resolving
/// dependencies itself does, finds the library the linker loads for that
/// name. [`HOST_LIBS`] below it stays a mount of its own.
pub fn mount_system_libs(search: &[PathBuf]) -> Result<(), String> {
    let dirs: Vec<&Path> = search
        .iter()
        .map(PathBuf::as_path)
        .filter(|d| d.is_dir())
        .collect();
    if dirs.is_empty() {
        return Ok(());
    }
    andruna_lx::fs::mount::mount_search(SYSTEM_LIBS, &dirs)
        .map_err(|e| format!("mount {SYSTEM_LIBS}: errno {}", e.0))
}

/// The mounts a framework process gets besides the layout's: the system
/// fonts at `/system/fonts` (ADR 0046) and the guest GLES libraries at
/// [`HOST_LIBS`].
pub fn mounts() -> Vec<(String, PathBuf)> {
    let fonts =
        crate::fonts::windows_fonts_dir().map(|d| (crate::fonts::SYSTEM_FONTS.to_string(), d));
    let libs = crate::gles_guest_dir(crate::exe_dir().as_deref())
        .filter(|d| d.join("libandruna_webview.so").is_file())
        .map(|d| (HOST_LIBS.to_string(), d));
    fonts.into_iter().chain(libs).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ArtRoot, FRAMEWORK_JARS};

    struct Dir(PathBuf);
    impl Dir {
        fn new() -> Self {
            use std::sync::atomic::{AtomicU32, Ordering};
            static N: AtomicU32 = AtomicU32::new(0);
            // Inside the build tree, never outside the repository.
            let p = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/tmp")
                .join(format!(
                    "andruna-app-fw-{}-{}",
                    std::process::id(),
                    N.fetch_add(1, Ordering::Relaxed)
                ));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// An ART root with the framework staged (empty files).
    fn staged() -> (Dir, Layout) {
        let d = Dir::new();
        let art = ArtRoot {
            dir: d.0.join("art"),
        };
        let mut files = vec![
            art.bin().join(APP_PROCESS),
            art.lib().join("libandroid_runtime.so"),
            art.framework().join("framework-res.apk"),
            art.framework().join(SERVICES_JAR),
        ];
        files.extend(FRAMEWORK_JARS.iter().map(|j| art.framework().join(j)));
        for f in files {
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(&f, b"x").unwrap();
        }
        let layout = Layout::new(art, Some(&d.0.join("data")));
        (d, layout)
    }

    #[test]
    fn app_process_runs_activity_thread() {
        let (_d, layout) = staged();
        let sys = SystemRoot::new(r"C:\system");
        let start = Start {
            role: Role::App {
                package: "com.example.app".into(),
                start_seq: 7,
            },
            mode: Mode::Jit,
            art_options: vec!["-Xmx128m".into()],
            boot_image: true,
        };
        let p = plan(&start, &layout, Some(&sys)).unwrap();
        assert_eq!(p.exe, layout.art.bin().join(APP_PROCESS));
        assert_eq!(p.argv[0], "/apex/com.android.art/bin/andruna_app_process");
        assert_eq!(p.argv[1..3], ["--application", "--runtime-init"]);
        let n = p.argv.len();
        assert_eq!(&p.argv[n - 3..], ["-Xmx128m", ACTIVITY_THREAD, "seq=7"]);
        // No boot image in this tree: ART starts without one.
        assert!(p.argv.contains(&format!("-Ximage:{JAVALIB}/none.art")));
        assert!(p.argv.contains(&"-Xusejit:true".to_string()));
        let bcp = p
            .env
            .iter()
            .find(|e| e.starts_with("BOOTCLASSPATH="))
            .unwrap();
        assert!(bcp.contains(":/system/framework/framework.jar"), "{bcp}");
        assert_eq!(p.search[..2], [sys.lib(), layout.art.lib()]);
        prepare(&start, &layout.data, false).unwrap();
        assert!(layout.data.join("data/user/0/com.example.app").is_dir());
        assert!(layout.data.join("data/user_de/0/com.example.app").is_dir());
        for d in STANDARD_DIRECTORIES {
            assert!(layout.data.join(SHARED_STORAGE).join(d).is_dir(), "{d}");
        }
    }

    #[test]
    fn system_server_has_its_class_path() {
        let (_d, layout) = staged();
        let start = Start {
            role: Role::System,
            mode: Mode::Int,
            art_options: vec![],
            boot_image: false,
        };
        let p = plan(&start, &layout, None).unwrap();
        assert_eq!(p.argv.last().unwrap(), SYSTEM_SERVER_CLASS);
        assert!(
            p.env.contains(
                &"SYSTEMSERVERCLASSPATH=/system/framework/andruna-services.jar".to_string()
            )
        );
        assert!(
            p.env
                .contains(&"CLASSPATH=/system/framework/andruna-services.jar".to_string())
        );
        assert_eq!(p.search[0], layout.art.lib());
        assert!(
            plan(
                &Start {
                    mode: Mode::Aot,
                    ..start
                },
                &layout,
                None
            )
            .is_err()
        );
    }

    #[test]
    fn missing_pieces_are_named() {
        let (_d, layout) = staged();
        std::fs::remove_file(layout.art.framework().join(SERVICES_JAR)).unwrap();
        let system = Start {
            role: Role::System,
            mode: Mode::Jit,
            art_options: vec![],
            boot_image: true,
        };
        let e = plan(&system, &layout, None).unwrap_err();
        assert!(e.contains(SERVICES_JAR), "{e}");
        // An app does not need the system server's code.
        let app = Start {
            role: Role::App {
                package: "a.b".into(),
                start_seq: 1,
            },
            ..system
        };
        assert!(plan(&app, &layout, None).is_ok());
        std::fs::remove_file(layout.art.framework().join("framework.jar")).unwrap();
        let e = plan(&app, &layout, None).unwrap_err();
        assert!(e.contains("framework.jar"), "{e}");
    }
}
