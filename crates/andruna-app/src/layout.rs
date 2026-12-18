//! The guest file tree of an app process and the ART module on disk.
//!
//! | Guest path | Windows directory |
//! | --- | --- |
//! | `/` | the data directory (`--data`) |
//! | `/apex/com.android.art` | the ART root (`lib64`, `bin`, `javalib`) |
//! | `/apex/com.android.i18n/etc/icu` | `<ART root>/icu` (ICU's data file) |
//! | `/apex/com.android.tzdata` | `<ART root>/tzdata` (time zone data) |
//! | `/data/app/cp<N>` | the directory of class path entry N |
//!
//! The ART root is what `python aosp/tools/build_guest.py art` stages in
//! `out/guest/<arch>/art-root`: bionic, libc++ and ART's libraries in
//! `lib64`, `dalvikvm` and `dex2oat` in `bin`, the boot class path jars
//! (and, after `--compile-boot`, the boot image in `javalib/<isa>`) in
//! `javalib`, ICU's data in `icu`, the time zone module's files in `tzdata`.

use std::path::{Path, PathBuf};

use crate::{BOOT_JARS, ICU_DATA, ISA, TZDATA_APEX};

/// The ART module on disk.
#[derive(Clone, Debug)]
pub struct ArtRoot {
    pub dir: PathBuf,
}

impl ArtRoot {
    /// `--art-root`, else `ANDRUNA_ART_ROOT`, else `art` next to the
    /// executable.
    pub fn locate(given: Option<&Path>, exe_dir: Option<&Path>) -> Result<Self, String> {
        let dir = match given {
            Some(d) => d.to_path_buf(),
            None => match std::env::var_os("ANDRUNA_ART_ROOT") {
                Some(d) => PathBuf::from(d),
                None => exe_dir
                    .map(|d| d.join("art"))
                    .ok_or("cannot find the ART root; give --art-root")?,
            },
        };
        let r = ArtRoot {
            dir: absolute(&dir)?,
        };
        r.validate()?;
        Ok(r)
    }

    /// An empty ART directory in the data directory (default as in
    /// [`Layout::new`]), for native programs when no ART root exists.
    pub fn empty_in(data: Option<&Path>) -> Result<Self, String> {
        let data = data
            .map(Path::to_path_buf)
            .unwrap_or_else(|| std::env::temp_dir().join("andruna-app"));
        let dir = absolute(&data.join("apex-none"))?;
        std::fs::create_dir_all(dir.join("icu"))
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        Ok(ArtRoot { dir })
    }

    /// Checks that the pieces every run needs are present.
    pub fn validate(&self) -> Result<(), String> {
        let mut missing = vec![];
        for p in [
            self.lib().join("libart.so"),
            self.lib().join("libc.so"),
            self.bin().join("dalvikvm"),
        ]
        .into_iter()
        .chain(BOOT_JARS.iter().map(|j| self.javalib().join(j)))
        {
            if !p.is_file() {
                missing.push(p.display().to_string());
            }
        }
        if missing.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "the ART root {} is incomplete; missing: {}",
                self.dir.display(),
                missing.join(", ")
            ))
        }
    }

    pub fn lib(&self) -> PathBuf {
        self.dir.join("lib64")
    }

    pub fn bin(&self) -> PathBuf {
        self.dir.join("bin")
    }

    pub fn javalib(&self) -> PathBuf {
        self.dir.join("javalib")
    }

    pub fn icu(&self) -> PathBuf {
        self.dir.join("icu")
    }

    /// The time zone module (`etc/tz/...`).
    pub fn tzdata(&self) -> PathBuf {
        self.dir.join("tzdata")
    }

    /// The framework's jars and framework-res.apk (the guest's
    /// `/system/framework`), staged by `build_guest.py framework`.
    pub fn framework(&self) -> PathBuf {
        self.dir.join("framework")
    }

    /// The system's programs (the guest's `/system/bin`: `getprop`),
    /// staged by `build_guest.py framework` (ADR 0225).
    pub fn system_bin(&self) -> PathBuf {
        self.dir.join("system-bin")
    }

    /// Checks the pieces a run with the framework needs.
    pub fn validate_framework(&self) -> Result<(), String> {
        let mut missing = vec![];
        for p in crate::FRAMEWORK_JARS
            .iter()
            .chain(["framework-res.apk"].iter())
            .map(|j| self.framework().join(j))
            .chain([
                self.bin().join("andruna_app_process"),
                self.lib().join("libandroid_runtime.so"),
            ])
        {
            if !p.is_file() {
                missing.push(p.display().to_string());
            }
        }
        if missing.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "the ART root {} has no framework; missing: {} (aosp/framework/build.py, \
                 build_guest.py framework)",
                self.dir.display(),
                missing.join(", ")
            ))
        }
    }

    /// The primary boot image file for this architecture.
    pub fn boot_image(&self) -> PathBuf {
        self.javalib().join(ISA).join("boot.art")
    }

    /// The first file of the boot image extension with the framework's
    /// jars (`andruna-app --framework --compile-boot`).
    pub fn framework_boot_image(&self) -> PathBuf {
        self.framework().join(ISA).join("boot-framework.art")
    }
}

/// An app process's guest file tree.
#[derive(Clone, Debug)]
pub struct Layout {
    pub art: ArtRoot,
    /// The Windows directory mounted as `/`.
    pub data: PathBuf,
}

/// The guest's directory of system programs.
pub const SYSTEM_BIN: &str = "/system/bin";

/// Directories every guest tree has (relative to `/`).
const DIRS: &[&str] = &[
    "dev",
    "tmp",
    "proc",
    "system/bin",
    "system/framework",
    // Android's system_ext partition (empty here). ART requires it when it
    // opens a dex file below /apex by path (the odex it looks for there,
    // file_utils.cc GetSystemExtRoot): without it, it aborts the process.
    "system_ext",
    "data/local/tmp",
    "data/app",
    "apex/com.android.art",
    "apex/com.android.i18n/etc/icu",
    "apex/com.android.tzdata",
];

impl Layout {
    pub fn new(art: ArtRoot, data: Option<&Path>) -> Self {
        let data = data
            .map(Path::to_path_buf)
            .unwrap_or_else(|| std::env::temp_dir().join("andruna-app"));
        Layout { art, data }
    }

    /// The guest path of each class path entry: entry N is
    /// `/data/app/cp<N>/<file name>`.
    pub fn guest_classpath(&self, classpath: &[PathBuf]) -> Result<Vec<String>, String> {
        classpath
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let name = p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .ok_or_else(|| format!("bad class path entry {}", p.display()))?;
                if name.contains(':') {
                    return Err(format!("class path entry names cannot contain ':': {name}"));
                }
                Ok(format!("/data/app/cp{i}/{name}"))
            })
            .collect()
    }

    /// Guest directory -> Windows directory, for `classpath`.
    pub fn mounts(&self, classpath: &[PathBuf]) -> Result<Vec<(String, PathBuf)>, String> {
        let mut m = vec![
            ("/".to_string(), self.data.clone()),
            (crate::ART_APEX.to_string(), self.art.dir.clone()),
            (ICU_DATA.to_string(), self.art.icu()),
            (TZDATA_APEX.to_string(), self.art.tzdata()),
        ];
        if self.art.framework().is_dir() {
            m.push((crate::SYSTEM_FRAMEWORK.to_string(), self.art.framework()));
        }
        // Read-only, from the installation: what an app may execute there
        // does not depend on its target SDK (ADR 0225).
        if self.art.system_bin().is_dir() {
            m.push((SYSTEM_BIN.to_string(), self.art.system_bin()));
        }
        for (i, p) in classpath.iter().enumerate() {
            if !p.is_file() {
                return Err(format!("class path entry {} not found", p.display()));
            }
            let dir = absolute(p)?
                .parent()
                .map(Path::to_path_buf)
                .ok_or_else(|| format!("bad class path entry {}", p.display()))?;
            m.push((format!("/data/app/cp{i}"), dir));
        }
        Ok(m)
    }

    /// Creates the directories and mounts the tree with andruna-lx, and
    /// gives the guest the standard streams.
    pub fn install(&self, classpath: &[PathBuf]) -> Result<(), String> {
        self.install_with(classpath, &[])
    }

    /// [`Layout::install`] with more mounts (guest directory, Windows
    /// directory), mounted after the layout's own: a package's code for a
    /// framework process.
    pub fn install_with(
        &self,
        classpath: &[PathBuf],
        extra: &[(String, PathBuf)],
    ) -> Result<(), String> {
        for d in DIRS {
            std::fs::create_dir_all(self.data.join(d))
                .map_err(|e| format!("cannot create {}: {e}", self.data.join(d).display()))?;
        }
        // Android's hosts file: bionic's resolver answers localhost from
        // it without a name server (ADR 0065).
        let hosts = self.data.join("system/etc/hosts");
        if !hosts.exists() {
            std::fs::create_dir_all(self.data.join("system/etc")).map_err(|e| e.to_string())?;
            std::fs::write(
                &hosts,
                "127.0.0.1       localhost\n::1             ip6-localhost\n",
            )
            .map_err(|e| format!("cannot write {}: {e}", hosts.display()))?;
        }
        // The dalvik-cache of this architecture, as on Android.
        let create = |d: PathBuf| -> Result<(), String> {
            if d.is_dir() {
                return Ok(());
            }
            std::fs::create_dir_all(&d).map_err(|e| format!("cannot create {}: {e}", d.display()))
        };
        create(self.data.join("data/dalvik-cache").join(ISA))?;
        create(self.art.javalib().join(ISA))?;
        if self.art.framework().is_dir() {
            // Where the boot image extension is written. It is optional (ADR
            // 0103): an app process in its AppContainer cannot create it in
            // the read-only ART root, and runs the framework from its jars
            // without it.
            let d = self.art.framework().join(ISA);
            if let Err(e) = create(d) {
                eprintln!("andruna-app: no boot image extension directory ({e})");
            }
        }
        // An ART root staged without time zone data still mounts (every
        // zone is then GMT).
        create(self.art.tzdata())?;
        let mut all = self.mounts(classpath)?;
        all.extend(extra.iter().cloned());
        for (guest, host) in all {
            let host = absolute(&host)?;
            andruna_lx::fs::mount::mount(&guest, &host)
                .map_err(|e| format!("mount {guest}: errno {}", e.0))?;
        }
        // /dev/binder, served by the broker named in ANDRUNA_BINDER_PIPE.
        andruna_binder_device::register();
        // Name resolution for bionic through netd's proxy socket (ADR 0065).
        andruna_lx::inet::dns::register().map_err(|e| format!("dnsproxyd: errno {}", e.0))?;
        andruna_lx::fs::stream::install_std_streams()
            .map_err(|e| format!("standard streams: errno {}", e.0))
    }

    /// Creates `<dir>/oat/<isa>` next to a class path entry (dex2oat's
    /// output directory for it).
    pub fn ensure_oat_dir(&self, entry: &Path) -> Result<(), String> {
        let dir = absolute(entry)?
            .parent()
            .map(|d| d.join("oat").join(ISA))
            .ok_or("bad class path entry")?;
        std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))
    }
}

/// An absolute Windows path without the `\\?\` prefix.
fn absolute(p: &Path) -> Result<PathBuf, String> {
    let a = std::path::absolute(p).map_err(|e| format!("{}: {e}", p.display()))?;
    let s = a.to_string_lossy();
    Ok(PathBuf::from(s.strip_prefix(r"\\?\").unwrap_or(&s)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("andruna-app-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn incomplete_art_root_is_reported() {
        let d = tmp("incomplete");
        let e = ArtRoot::locate(Some(&d), None).unwrap_err();
        assert!(e.contains("libart.so") && e.contains("core-oj.jar"), "{e}");
    }

    #[test]
    fn classpath_entries_map_to_their_directories() {
        let d = tmp("cp");
        std::fs::write(d.join("hello.dex"), b"dex").unwrap();
        let l = Layout::new(ArtRoot { dir: d.join("art") }, Some(&d.join("data")));
        let cp = vec![d.join("hello.dex")];
        assert_eq!(
            l.guest_classpath(&cp).unwrap(),
            vec!["/data/app/cp0/hello.dex".to_string()]
        );
        let m = l.mounts(&cp).unwrap();
        assert_eq!(m[0].0, "/");
        assert_eq!(m[1].0, "/apex/com.android.art");
        assert_eq!(m[2].0, ICU_DATA);
        assert_eq!(m[3].0, TZDATA_APEX);
        assert_eq!(m[4], ("/data/app/cp0".to_string(), absolute(&d).unwrap()));
        assert!(l.mounts(&[d.join("missing.dex")]).is_err());
    }

    #[test]
    fn system_programs_are_mounted_from_the_art_root() {
        let d = tmp("system-bin");
        std::fs::create_dir_all(d.join("art").join("system-bin")).unwrap();
        let l = Layout::new(ArtRoot { dir: d.join("art") }, Some(&d.join("data")));
        let m = l.mounts(&[]).unwrap();
        assert!(
            m.iter()
                .any(|(g, h)| g == SYSTEM_BIN && *h == d.join("art").join("system-bin"))
        );
    }
}
