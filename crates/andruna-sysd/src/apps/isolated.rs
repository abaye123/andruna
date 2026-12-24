//! The processes of isolated services (`android:isolatedProcess`, ADR 0262).
//! Each run is a stranger to its app: a user id of its own, a new container
//! that nothing on the PC is open to, with no capability but to read the runtime and
//! the app's code, and a folder of its own that goes with it.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::Layout;
use crate::appcontainer::{self, Salt, Sandbox, SandboxError};

/// `Process.FIRST_ISOLATED_UID` and `LAST_ISOLATED_UID`.
pub const FIRST_UID: u32 = 99_000;
pub const LAST_UID: u32 = 99_999;

/// The user ids of the isolated processes that run.
#[derive(Debug, Default)]
pub struct Uids(Mutex<Taken>);

#[derive(Debug, Default)]
struct Taken {
    /// How far the last one given is from [`FIRST_UID`], plus one: an id is
    /// given again as late as possible.
    next: u32,
    used: BTreeSet<u32>,
}

impl Uids {
    fn take(&self) -> Option<u32> {
        let mut t = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let count = LAST_UID - FIRST_UID + 1;
        let uid = (0..count)
            .map(|i| FIRST_UID + (t.next + i) % count)
            .find(|u| !t.used.contains(u))?;
        t.used.insert(uid);
        t.next = uid - FIRST_UID + 1;
        Some(uid)
    }

    fn free(&self, uid: u32) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .used
            .remove(&uid);
    }
}

/// The folders of the isolated processes that run, each with the name of its
/// container's profile, relative to the data directory.
pub const FOLDER: &str = "isolated";

fn root(layout: &Layout) -> PathBuf {
    layout.root.join(FOLDER)
}

/// What one run of an isolated process has. Dropped when the process ended,
/// which takes all of it away.
#[derive(Debug)]
pub struct IsolatedRun {
    pub uid: u32,
    pub sandbox: Sandbox,
    /// What the process has for a data directory.
    pub dir: PathBuf,
    layout: Layout,
    uids: Arc<Uids>,
}

impl IsolatedRun {
    /// For a new process of `package`.
    pub fn new(
        uids: &Arc<Uids>,
        layout: &Layout,
        package: &str,
        salt: &Salt,
    ) -> Result<Self, SandboxError> {
        let sandbox = appcontainer::create_isolated(layout, package, salt)?;
        let dir = root(layout).join(&sandbox.profile);
        let Some(uid) = uids.take() else {
            end(layout, &dir);
            let e = std::io::Error::other("every isolated uid is in use");
            return Err(SandboxError::System(e));
        };
        let run = Self {
            uid,
            sandbox,
            dir,
            layout: layout.clone(),
            uids: uids.clone(),
        };
        appcontainer::prepare_isolated(&run.dir, &run.sandbox)?;
        Ok(run)
    }
}

impl Drop for IsolatedRun {
    fn drop(&mut self) {
        self.uids.free(self.uid);
        end(&self.layout, &self.dir);
    }
}

/// Deletes the container whose folder is `dir`, then the folder: while that
/// is there, the ledger's reconcile keeps the profile.
fn end(layout: &Layout, dir: &Path) {
    let profile = dir.file_name().map(|n| n.to_string_lossy());
    if let Some(p) = profile
        && let Err(e) = appcontainer::delete_isolated(layout, &p)
    {
        crate::warn!("isolated_profile_stays", profile = p, error = e);
    }
    remove(dir);
}

/// Removes the tree `dir`; links in it are removed, not followed. Windows can
/// hold a file for a moment after its process ended.
fn remove(dir: &Path) {
    for wait in [0, 50, 200, 1000] {
        std::thread::sleep(Duration::from_millis(wait));
        match std::fs::remove_dir_all(dir) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                if wait == 1000 {
                    // The next start of sysd removes it.
                    crate::warn!("isolated_dir_stays", dir = dir.display(), error = e);
                }
            }
            _ => return,
        }
    }
}

/// Removes what a sysd that was ended left. Before any app runs.
pub fn clean(layout: &Layout) {
    for run in std::fs::read_dir(root(layout))
        .into_iter()
        .flatten()
        .flatten()
    {
        end(layout, &run.path());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_id_is_one_process_s() {
        let u = Uids::default();
        assert_eq!(u.take(), Some(FIRST_UID));
        assert_eq!(u.take(), Some(FIRST_UID + 1));
        u.free(FIRST_UID);
        // Not at once again.
        assert_eq!(u.take(), Some(FIRST_UID + 2));
        for uid in FIRST_UID + 3..=LAST_UID {
            assert_eq!(u.take(), Some(uid));
        }
        assert_eq!(u.take(), Some(FIRST_UID));
        assert_eq!(u.take(), None);
        u.free(FIRST_UID + 7);
        assert_eq!(u.take(), Some(FIRST_UID + 7));
    }
}
