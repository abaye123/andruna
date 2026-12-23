//! Ahead-of-time compilation at install: `andruna-app --compile`.
//!
//! andruna-app runs ART's dex2oat on andruna-linker. Given
//! `<dir>\base.apk`, it writes `<dir>\oat\<isa>\base.odex` (and `.vdex`),
//! where ART looks for the compiled code of an APK outside the dalvik
//! cache. The step needs andruna-app and an ART root with a boot image;
//! when either is missing the step reports [`Outcome::Unavailable`] and the
//! package runs with the JIT. A failing dex2oat does not fail the install
//! either ([`Outcome::Failed`]), as on Android, where an app without
//! compiled code still runs.

use std::os::windows::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// org.apache.http.legacy, the one shared library the platform ships: the
/// package manager puts it on the class path of an app that declares it
/// (`<uses-library>`, required or not) or targets an API level below 28
/// (java/services SharedLibraries.java).
pub const APACHE_HTTP: &str = "org.apache.http.legacy";
pub const APACHE_HTTP_JAR: &str = "/system/framework/org.apache.http.legacy.jar";

/// The shared library jars (guest paths) on the class path of an app with
/// manifest `m`, in the order the package manager adds them.
pub fn shared_library_jars(m: &crate::manifest::Manifest) -> Vec<String> {
    if m.target_sdk < 28 || m.uses_libraries.iter().any(|l| l == APACHE_HTTP) {
        vec![APACHE_HTTP_JAR.to_string()]
    } else {
        Vec::new()
    }
}

/// dex2oat's class loader context for an APK whose class loader has the
/// shared library jars `libs` as parents, as Android's dexopt writes it
/// (`PCL[]` for none). ART uses the odex only when the context it was
/// compiled with matches the app's class loader at run time.
pub fn class_loader_context(libs: &[String]) -> String {
    let mut c = String::from("PCL[]");
    if !libs.is_empty() {
        let parents: Vec<String> = libs.iter().map(|l| format!("PCL[{l}]")).collect();
        c.push('{');
        c.push_str(&parents.join("#"));
        c.push('}');
    }
    c
}

/// How compilation ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Compiled,
    NoCode,
    Unavailable(String),
    Failed(String),
}

impl Outcome {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Compiled => "compiled",
            Self::NoCode => "no_code",
            Self::Unavailable(_) => "unavailable",
            Self::Failed(_) => "failed",
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::Unavailable(m) | Self::Failed(m) => m,
            _ => "",
        }
    }
}

/// Where the compiler is.
#[derive(Clone, Debug, Default)]
pub struct Compiler {
    /// `andruna-app.exe`; `None` when there is none.
    pub app_exe: Option<PathBuf>,
    /// The ART root passed as `--art-root`; `None` lets andruna-app use
    /// its default (`ANDRUNA_ART_ROOT`, else `art\` next to it).
    pub art_root: Option<PathBuf>,
    /// The Windows directory mounted as the guest root while compiling.
    pub scratch: PathBuf,
    /// Upper bound for one compilation.
    pub timeout: Duration,
}

/// The instruction set directory name ART uses.
pub fn isa() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x86_64"
    }
}

/// Whether the ART root holds the framework (apps then run with its jars
/// on the boot class path).
pub fn framework_in(art_root: &Path) -> bool {
    art_root.join("framework").join("framework.jar").is_file()
}

/// A value of the key-value store in an oat file's header (`key\0value\0`
/// pairs near the start of the file), or None.
pub fn oat_value(oat: &Path, key: &str) -> Option<String> {
    use std::io::Read as _;
    let mut head = Vec::new();
    std::fs::File::open(oat)
        .ok()?
        .take(1 << 20)
        .read_to_end(&mut head)
        .ok()?;
    let k = format!("{key}\0");
    let at = head.windows(k.len()).position(|w| w == k.as_bytes())?;
    let rest = &head[at + k.len()..];
    let end = rest.iter().position(|&b| b == 0)?;
    Some(String::from_utf8_lossy(&rest[..end]).into_owned())
}

/// Why compiled code no longer fits the runtime in `art_root`, or None
/// when it does (or when `odex` is not there).
///
/// An app's odex must be compiled against the boot class path and boot
/// images its process runs with. ART itself rejects an odex whose boot
/// image checksums differ, but it takes one compiled against a prefix of
/// the runtime's boot class path, and builds before the fix compiled apps
/// against ART's jars alone: in apps that bundle copies of framework
/// classes that code corrupts the heap. Checked here:
///
/// - the framework's jars are on the odex's boot class path exactly when
///   the ART root holds the framework;
/// - the odex covers as many boot images as the runtime maps (ART's, and
///   the framework's extension when it is compiled);
/// - the odex is newer than those boot images (rebuilt by an update).
pub fn stale_reason(odex: &Path, art_root: &Path) -> Option<String> {
    let odex_time = std::fs::metadata(odex).ok()?.modified().ok();
    let bcp = oat_value(odex, "bootclasspath")?;
    let checksums = oat_value(odex, "bootclasspath-checksums").unwrap_or_default();
    let framework = framework_in(art_root);
    let compiled_with_framework = bcp
        .split(':')
        .any(|j| j == "/system/framework/framework.jar");
    if framework != compiled_with_framework {
        return Some(format!(
            "compiled against a boot class path {} the framework ({bcp})",
            if compiled_with_framework {
                "with"
            } else {
                "without"
            }
        ));
    }
    let primary = art_root.join("javalib").join(isa()).join("boot.art");
    let extension = art_root
        .join("framework")
        .join(isa())
        .join("boot-framework.art");
    let images = 1 + usize::from(framework && extension.is_file());
    let compiled_images = checksums.split(':').filter(|c| c.starts_with('i')).count();
    if compiled_images != images {
        return Some(format!(
            "compiled against {compiled_images} boot image(s), the runtime maps {images}"
        ));
    }
    for image in [&primary, &extension] {
        let newer = std::fs::metadata(image)
            .and_then(|m| m.modified())
            .ok()
            .zip(odex_time)
            .is_some_and(|(i, o)| i > o);
        if newer {
            return Some(format!(
                "{} is newer than the compiled code",
                image.display()
            ));
        }
    }
    None
}

impl Compiler {
    /// The ART root andruna-app would use, when andruna-app is there.
    pub fn art_root(&self) -> Option<PathBuf> {
        let exe = self.app_exe.as_ref().filter(|p| p.is_file())?;
        self.effective_art_root(exe).filter(|r| r.is_dir())
    }

    /// The ART root andruna-app would use.
    fn effective_art_root(&self, exe: &Path) -> Option<PathBuf> {
        self.art_root
            .clone()
            .or_else(|| std::env::var_os("ANDRUNA_ART_ROOT").map(PathBuf::from))
            .or_else(|| exe.parent().map(|d| d.join("art")))
    }

    /// Compiles `apk` (a file in the package's directory), whose class
    /// loader has the shared library jars `libs` ([`shared_library_jars`]).
    pub fn compile(&self, apk: &Path, libs: &[String]) -> Outcome {
        let mut stopped = false;
        self.run(apk, libs, &|| false, &mut stopped)
    }

    /// [`Compiler::compile`], stopping dex2oat when `cancelled` says so
    /// (asked every 50 ms while it runs); `None` then. What dex2oat wrote
    /// next to `apk` stays for the caller to remove with its staging
    /// directory.
    pub fn compile_until(
        &self,
        apk: &Path,
        libs: &[String],
        cancelled: &dyn Fn() -> bool,
    ) -> Option<Outcome> {
        let mut stopped = false;
        let out = self.run(apk, libs, cancelled, &mut stopped);
        (!stopped).then_some(out)
    }

    fn run(
        &self,
        apk: &Path,
        libs: &[String],
        cancelled: &dyn Fn() -> bool,
        stopped: &mut bool,
    ) -> Outcome {
        let Some(exe) = self.app_exe.as_ref().filter(|p| p.is_file()) else {
            return Outcome::Unavailable(match &self.app_exe {
                Some(p) => format!("{} not found", p.display()),
                None => "andruna-app is not installed".into(),
            });
        };
        let Some(root) = self.effective_art_root(exe).filter(|r| r.is_dir()) else {
            return Outcome::Unavailable("the ART root is not installed".into());
        };
        let boot = root.join("javalib").join(isa()).join("boot.art");
        if !boot.is_file() {
            return Outcome::Unavailable(format!(
                "the boot image ({}) is not built",
                boot.display()
            ));
        }
        if let Err(e) = std::fs::create_dir_all(&self.scratch) {
            return Outcome::Failed(format!("cannot create {}: {e}", self.scratch.display()));
        }
        let log = self.scratch.join("dex2oat.log");
        let (out, err) = match (
            std::fs::File::create(&log),
            std::fs::File::create(log.with_extension("err.log")),
        ) {
            (Ok(o), Ok(e)) => (Stdio::from(o), Stdio::from(e)),
            _ => (Stdio::null(), Stdio::null()),
        };
        // With the framework in the ART root, apps run with its jars on the
        // boot class path; they are compiled against the same one
        // (`--framework`), or ART would run code compiled against another.
        let framework = framework_in(&root);
        // CREATE_NO_WINDOW: andruna-app is a console program and sysd has no
        // console; without the flag a console window would flash up.
        let mut cmd = Command::new(exe);
        cmd.creation_flags(0x0800_0000)
            .arg("--art-root")
            .arg(&root)
            .arg("--data")
            .arg(&self.scratch);
        if framework {
            cmd.arg("--framework");
        }
        // The shared libraries are the framework's jars (/system/framework
        // is the ART root's framework directory): without the framework
        // the app's class loader has none.
        let libs: Vec<String> = libs
            .iter()
            .filter(|l| {
                framework
                    && l.strip_prefix("/system/framework/")
                        .is_some_and(|f| root.join("framework").join(f).is_file())
            })
            .cloned()
            .collect();
        let mut child = match cmd
            .arg("--class-loader-context")
            .arg(class_loader_context(&libs))
            .arg("--compile")
            .arg(apk)
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err)
            .spawn()
        {
            Ok(c) => c,
            Err(e) => return Outcome::Failed(format!("cannot start {}: {e}", exe.display())),
        };
        let start = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break s,
                Ok(None) if start.elapsed() > self.timeout => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Outcome::Failed(format!(
                        "dex2oat did not finish in {} s",
                        self.timeout.as_secs()
                    ));
                }
                Ok(None) if cancelled() => {
                    let _ = child.kill();
                    let _ = child.wait();
                    *stopped = true;
                    return Outcome::Failed("cancelled".into());
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                Err(e) => return Outcome::Failed(e.to_string()),
            }
        };
        let odex = apk
            .parent()
            .unwrap_or(Path::new("."))
            .join("oat")
            .join(isa())
            .join(apk.file_stem().unwrap_or_default())
            .with_extension("odex");
        if status.success() && odex.is_file() {
            Outcome::Compiled
        } else {
            let tail = std::fs::read_to_string(log.with_extension("err.log")).unwrap_or_default();
            let tail: Vec<&str> = tail.lines().rev().take(5).collect();
            Outcome::Failed(format!(
                "dex2oat exited with {status}{}: {}",
                if odex.is_file() {
                    ""
                } else {
                    " and wrote no odex"
                },
                tail.into_iter().rev().collect::<Vec<_>>().join(" | ")
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CORE: &str =
        "/apex/com.android.art/javalib/core-oj.jar:/apex/com.android.art/javalib/okhttp.jar";
    const FRAMEWORK: &str =
        "/system/framework/framework.jar:/system/framework/framework-telecom.jar";

    /// An odex header's key-value store as dex2oat writes it.
    fn odex(dir: &Path, bcp: &str, checksums: &str) -> PathBuf {
        let p = dir.join("base.odex");
        let mut b = b"oat\n259\0".to_vec();
        for (k, v) in [
            ("bootclasspath", bcp),
            ("bootclasspath-checksums", checksums),
            ("compiler-filter", "speed"),
        ] {
            b.extend_from_slice(k.as_bytes());
            b.push(0);
            b.extend_from_slice(v.as_bytes());
            b.push(0);
        }
        std::fs::write(&p, b).unwrap();
        p
    }

    fn file(p: &Path) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, b"x").unwrap();
    }

    #[test]
    fn shared_libraries_give_the_class_loader_context() {
        let mut m = crate::manifest::Manifest {
            package: "org.example".into(),
            version_code: 1,
            version_name: None,
            split: None,
            split_required: false,
            required_split_types: Vec::new(),
            split_types: Vec::new(),
            min_sdk: 26,
            target_sdk: 34,
            max_sdk: None,
            label: None,
            icon: None,
            round_icon: None,
            theme: None,
            has_code: true,
            extract_native_libs: true,
            activities: Vec::new(),
            services: Vec::new(),
            permissions: Vec::new(),
            declared: Vec::new(),
            uses_libraries: vec!["androidx.window.extensions".into()],
        };
        assert!(shared_library_jars(&m).is_empty());
        assert_eq!(class_loader_context(&shared_library_jars(&m)), "PCL[]");
        m.uses_libraries.push(APACHE_HTTP.into());
        assert_eq!(
            class_loader_context(&shared_library_jars(&m)),
            "PCL[]{PCL[/system/framework/org.apache.http.legacy.jar]}"
        );
        m.uses_libraries.clear();
        m.target_sdk = 27;
        assert_eq!(shared_library_jars(&m), [APACHE_HTTP_JAR]);
    }

    #[test]
    fn stale_code_is_found_from_the_odex_header() {
        let d = std::env::temp_dir().join(format!("andruna-pkg-stale-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let art = d.join("art");
        file(&art.join("javalib").join(isa()).join("boot.art"));
        let code = d.join("app");
        std::fs::create_dir_all(&code).unwrap();
        // Boot images written first, code after.
        std::thread::sleep(Duration::from_millis(20));

        // No framework in the ART root: ART's jars and one image fit.
        let o = odex(&code, CORE, "i;6/13df7ea0");
        assert_eq!(oat_value(&o, "bootclasspath").as_deref(), Some(CORE));
        assert_eq!(stale_reason(&o, &art), None);

        // The framework installed: code compiled without it (the earlier
        // builds) is stale; with it, it fits.
        file(&art.join("framework").join("framework.jar"));
        let why = stale_reason(&o, &art).unwrap();
        assert!(why.contains("without the framework"), "{why}");
        let both = format!("{CORE}:{FRAMEWORK}");
        let o = odex(&code, &both, "i;6/13df7ea0:d/1234abcd");
        assert_eq!(stale_reason(&o, &art), None);

        // The framework's extension compiled since: the runtime maps two
        // images.
        std::thread::sleep(Duration::from_millis(20));
        file(&art.join("framework").join(isa()).join("boot-framework.art"));
        std::thread::sleep(Duration::from_millis(20));
        let o = odex(&code, &both, "i;6/13df7ea0:d/1234abcd");
        let why = stale_reason(&o, &art).unwrap();
        assert!(why.contains("1 boot image(s), the runtime maps 2"), "{why}");
        let o = odex(&code, &both, "i;6/13df7ea0:i;4/b9e8896f");
        assert_eq!(stale_reason(&o, &art), None);

        // A boot image newer than the code (an update rebuilt it).
        std::thread::sleep(Duration::from_millis(20));
        file(&art.join("javalib").join(isa()).join("boot.art"));
        let why = stale_reason(&o, &art).unwrap();
        assert!(why.contains("is newer than the compiled code"), "{why}");

        // No odex: nothing to do.
        assert_eq!(stale_reason(&code.join("none.odex"), &art), None);
        let _ = std::fs::remove_dir_all(&d);
    }
}
