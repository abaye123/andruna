//! Packages whose data was cleared, or which were uninstalled, until the
//! system server has that on disk (ADR 0200, ADR 0201).
//!
//! The services keep state of packages across runs (notification channels,
//! jobs, shortcuts, per-app locales) in the system server's data and forget
//! a package on sysd's `package-reset` line. Their files follow a moment
//! later, and without a system server nobody hears the line. So each reset
//! is written down in `system\pending-resets.txt` until the system server
//! answers `package-kept`, and what is left there is sent to the next one
//! before anything else about the package:
//!
//! ```text
//! <package> cleared|removed
//! ```

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use andruna_ipc::is_valid_package_name;

pub struct PendingResets {
    path: PathBuf,
    /// Resets sent to the running system server and not answered yet, by
    /// package. Held while the file is written: requests run on threads of
    /// their own.
    sent: Mutex<HashMap<String, u32>>,
}

impl PendingResets {
    pub fn new(system_dir: &Path) -> Self {
        Self {
            path: system_dir.join("pending-resets.txt"),
            sent: Mutex::new(HashMap::new()),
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

    /// Notes that `package` is to be reset; `sending` when a running system
    /// server is told next. An uninstall stays one when the package's data
    /// is cleared after a new install.
    pub fn add(&self, package: &str, removed: bool, sending: bool) -> io::Result<()> {
        let mut sent = self.sent.lock().unwrap_or_else(|e| e.into_inner());
        if sending {
            *sent.entry(package.to_string()).or_default() += 1;
        }
        let mut all = self.all();
        let known = all.get(package).copied();
        *all.entry(package.to_string()).or_default() |= removed;
        if all.get(package).copied() == known {
            return Ok(());
        }
        self.write(&all)
    }

    /// The resets a new system server is sent; each is answered once.
    pub fn resend(&self) -> BTreeMap<String, bool> {
        let mut sent = self.sent.lock().unwrap_or_else(|e| e.into_inner());
        let all = self.all();
        *sent = all.keys().map(|p| (p.clone(), 1)).collect();
        all
    }

    /// The system server answered one reset of `package`: its files are
    /// without it. Another one may still be on its way.
    pub fn kept(&self, package: &str) -> io::Result<()> {
        let mut sent = self.sent.lock().unwrap_or_else(|e| e.into_inner());
        let Some(left) = sent.get_mut(package) else {
            return Ok(());
        };
        *left -= 1;
        if *left > 0 {
            return Ok(());
        }
        sent.remove(package);
        let mut all = self.all();
        all.remove(package);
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
    fn resets_stay_until_they_are_answered() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("pending-resets-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("pending-resets.txt");
        let r = PendingResets::new(&dir);
        assert!(r.all().is_empty());
        // Noted while no system server runs.
        r.add("com.example.a", true, false).unwrap();
        r.add("com.example.a", false, false).unwrap();
        r.add("com.example.b", false, false).unwrap();
        let noted = BTreeMap::from([
            ("com.example.a".to_string(), true),
            ("com.example.b".to_string(), false),
        ]);
        assert_eq!(r.all(), noted);
        // Nothing was sent, so an answer is about nothing.
        r.kept("com.example.a").unwrap();
        // The system server ends before it answered: sent again to the
        // next one, by the next sysd as well.
        assert_eq!(r.resend(), noted);
        let r = PendingResets::new(&dir);
        assert_eq!(r.resend(), noted);
        r.kept("com.example.a").unwrap();
        // Uninstalled before the answer to the first reset: the second
        // counts.
        r.add("com.example.b", true, true).unwrap();
        r.kept("com.example.b").unwrap();
        assert_eq!(r.all(), BTreeMap::from([("com.example.b".into(), true)]));
        r.kept("com.example.b").unwrap();
        assert!(!file.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
