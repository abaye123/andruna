//! Packages whose data was cleared, or which were uninstalled, while no
//! system server ran (ADR 0200).
//!
//! The services keep state of packages across runs (notification channels,
//! jobs, shortcuts, per-app locales) in the system server's data and forget
//! a package on sysd's `package-reset` line. Without a system server nobody
//! hears it, so it is written down in `system\pending-resets.txt` and sent
//! to the next one before anything else about the package:
//!
//! ```text
//! <package> cleared|removed
//! ```

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use andruna_ipc::is_valid_package_name;

/// One writer at a time: requests run on threads of their own.
static WRITE: Mutex<()> = Mutex::new(());

pub struct PendingResets {
    path: PathBuf,
}

impl PendingResets {
    pub fn new(system_dir: &Path) -> Self {
        Self {
            path: system_dir.join("pending-resets.txt"),
        }
    }

    /// The packages to reset, with whether they were removed.
    pub fn all(&self) -> BTreeMap<String, bool> {
        std::fs::read_to_string(&self.path)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| {
                let (package, how) = l.split_once(' ')?;
                let removed = match how.trim() {
                    "removed" => true,
                    "cleared" => false,
                    _ => return None,
                };
                is_valid_package_name(package).then(|| (package.to_string(), removed))
            })
            .collect()
    }

    /// Notes that `package` is to be reset. An uninstall stays one when the
    /// package's data is cleared after a new install.
    pub fn add(&self, package: &str, removed: bool) -> io::Result<()> {
        let _one = WRITE.lock().unwrap_or_else(|e| e.into_inner());
        let mut all = self.all();
        *all.entry(package.to_string()).or_default() |= removed;
        self.write(&all)
    }

    /// The system server was told about `sent`; a reset noted since stays.
    pub fn done(&self, sent: &BTreeMap<String, bool>) -> io::Result<()> {
        let _one = WRITE.lock().unwrap_or_else(|e| e.into_inner());
        let mut all = self.all();
        all.retain(|p, removed| sent.get(p) != Some(removed));
        self.write(&all)
    }

    fn write(&self, all: &BTreeMap<String, bool>) -> io::Result<()> {
        if all.is_empty() {
            return match std::fs::remove_file(&self.path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        if let Some(d) = self.path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let text: String = all
            .iter()
            .map(|(p, removed)| format!("{p} {}\n", if *removed { "removed" } else { "cleared" }))
            .collect();
        let tmp = self.path.with_extension("tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, &self.path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resets_wait_until_they_are_sent() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("pending-resets-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let r = PendingResets::new(&dir);
        assert!(r.all().is_empty());
        r.add("com.example.a", true).unwrap();
        r.add("com.example.a", false).unwrap();
        r.add("com.example.b", false).unwrap();
        let sent = r.all();
        assert_eq!(
            sent,
            BTreeMap::from([
                ("com.example.a".into(), true),
                ("com.example.b".into(), false)
            ])
        );
        // Uninstalled between reading and sending: told again.
        r.add("com.example.b", true).unwrap();
        r.done(&sent).unwrap();
        assert_eq!(r.all(), BTreeMap::from([("com.example.b".into(), true)]));
        r.done(&r.all()).unwrap();
        assert!(!dir.join("pending-resets.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
