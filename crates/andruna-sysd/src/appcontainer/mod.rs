//! Per-package AppContainer isolation
//! ([security](../../../docs/spec/04-security.md#isolation-one-appcontainer-per-package),
//! ADR 0007, spike S7).
//!
//! Every package runs in its own AppContainer. This module owns the
//! Windows side of that:
//!
//! - **Profiles.** [`install`] creates the package's AppContainer profile
//!   and prepares its directories; [`uninstall`] deletes the profile. The
//!   profile name is `Andruna.<hash>`, where the hash is SHA-256 of the
//!   package name and a per-install [`Salt`], so a reinstall gets a new
//!   identity and the name fits the 64-character limit.
//! - **Files.** The package's data directory (`data\<package>`) gets a
//!   protected DACL (the user, SYSTEM, the package: full access) and a low
//!   mandatory label, so the low-integrity container can write there and no
//!   other package can read it. Its APK directory (`app\<package>`) is
//!   read-only for the package. The runtime files (install directory: ART
//!   root, boot image, executables) are readable through one capability of
//!   our own, `andrunaRuntime` ([`grant_runtime`]); every Andruna container
//!   holds it, other AppContainers on the machine do not.
//! - **Capabilities** follow granted Android permissions
//!   ([`capabilities_for`]); `INTERNET` gives the internet and the local
//!   network (ADR 0100). Loopback stays within the package (ADR 0101).
//! - **Launch.** [`launch`] starts a process in the container with
//!   `STARTUPINFOEX`: `SECURITY_CAPABILITIES`, an explicit handle list (the
//!   child inherits exactly the handles given), optionally a job it starts
//!   in and suspended (to map the boot image first). Every process sysd
//!   creates goes through [`launch`] or holds [`spawn_lock`], so the
//!   inheritable handle duplicates of one launch never leak into another
//!   child.
//! - **Identity.** [`process_sid`] and [`pid_sid`] read the AppContainer SID
//!   from a process token, for the Binder broker's `getCallingUid`.
//!
//! Hooks for the package manager: call [`Salt::generate`] once per install
//! and store it with the package, then [`install`] after the files are in
//! place; [`uninstall`] before removing the directories; [`sandbox`] to get
//! the identity of an installed package at launch.
//!
//! Every failure is reported as a [`SandboxError`] naming what failed;
//! nothing falls back to running outside the container.

pub mod ledger;
mod win;

use andruna_pkg::held::HeldDir;
use std::fmt;
use std::io;
use std::os::windows::io::{AsHandle, BorrowedHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub use win::{Ace, EntrySecurity, Sid};

use crate::Layout;

/// The capability that lets a container read Andruna's runtime files.
pub const RUNTIME_CAPABILITY: &str = "andrunaRuntime";

/// The capability of the system server's container (ADR 0051).
pub const SYSTEM_CAPABILITY: &str = "andrunaSystem";

/// `FILE_GENERIC_READ | FILE_GENERIC_EXECUTE`.
const READ_EXECUTE: u32 = 0x0012_00A9;

#[derive(Debug)]
pub enum SandboxError {
    InvalidPackage(String),
    InvalidSalt,
    /// Creating, deriving or deleting the profile failed.
    Profile {
        package: String,
        source: io::Error,
    },
    /// Setting the ACL or label of a path failed.
    Access {
        path: PathBuf,
        source: io::Error,
    },
    /// Creating the process failed.
    Launch {
        exe: PathBuf,
        source: io::Error,
    },
    /// Reading a process token failed.
    Identity(io::Error),
    /// Other system failure (hashing, random numbers, capability SIDs).
    System(io::Error),
}

impl fmt::Display for SandboxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPackage(p) => write!(f, "`{p}` is not a valid package name"),
            Self::InvalidSalt => write!(f, "invalid AppContainer salt"),
            Self::Profile { package, source } => {
                write!(f, "AppContainer profile of {package}: {source}")
            }
            Self::Access { path, source } => {
                write!(f, "cannot set access on {}: {source}", path.display())
            }
            Self::Launch { exe, source } => write!(
                f,
                "cannot start {} in its AppContainer: {source}",
                exe.display()
            ),
            Self::Identity(e) => write!(f, "cannot read the process token: {e}"),
            Self::System(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for SandboxError {}

/// `n` random bytes from the system's preferred generator (also for
/// tokens of other services, such as document grants).
pub(crate) fn random_bytes(n: usize) -> std::io::Result<Vec<u8>> {
    win::random(n)
}

/// The per-install salt of a package's AppContainer identity: 16 random
/// bytes as 32 lowercase hex digits. Stored with the package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Salt(String);

impl Salt {
    pub fn generate() -> Result<Self, SandboxError> {
        let b = win::random(16).map_err(SandboxError::System)?;
        Ok(Self(hex(&b)))
    }

    pub fn parse(s: &str) -> Result<Self, SandboxError> {
        if s.len() == 32 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            Ok(Self(s.to_string()))
        } else {
            Err(SandboxError::InvalidSalt)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The AppContainer profile name of `package` with `salt`:
/// `Andruna.` and the first 128 bits of SHA-256(package, NUL, salt) in hex.
/// `android` (the system server's package, ADR 0051) has no dot and is
/// accepted besides the names an APK can declare.
pub fn profile_name(package: &str, salt: &Salt) -> Result<String, SandboxError> {
    if package != crate::framework::SYSTEM_PACKAGE && !andruna_ipc::is_valid_package_name(package) {
        return Err(SandboxError::InvalidPackage(package.to_string()));
    }
    let mut input = package.as_bytes().to_vec();
    input.push(0);
    input.extend_from_slice(salt.0.as_bytes());
    let h = win::sha256(&input).map_err(SandboxError::System)?;
    Ok(format!("Andruna.{}", hex(&h[..16])))
}

/// A package's AppContainer identity.
#[derive(Clone, Debug)]
pub struct Sandbox {
    pub package: String,
    /// The profile name ([`profile_name`]).
    pub profile: String,
    /// The AppContainer SID (`S-1-15-2-...`).
    pub sid: Sid,
    /// The capability by which an isolated process reads its app's code,
    /// which is open to `sid` in the app's own container.
    code: Option<Sid>,
}

/// The identity of an installed package (derived; the profile is not
/// touched).
pub fn sandbox(package: &str, salt: &Salt) -> Result<Sandbox, SandboxError> {
    let profile = profile_name(package, salt)?;
    let sid = win::derive_profile_sid(&profile).map_err(|e| SandboxError::Profile {
        package: package.to_string(),
        source: e,
    })?;
    Ok(Sandbox {
        package: package.to_string(),
        profile,
        sid,
        code: None,
    })
}

/// A new container for one run of an isolated process of `package` (ADR
/// 0262), which nothing on the PC gives access to; [`delete_isolated`] ends
/// it. Opens the app's code to it, by a capability only such processes have.
pub fn create_isolated(
    layout: &Layout,
    package: &str,
    salt: &Salt,
) -> Result<Sandbox, SandboxError> {
    let code = win::capability_sid(&format!("andrunaCode.{}", profile_name(package, salt)?))
        .map_err(SandboxError::System)?;
    let app = app_dir(layout, package);
    win::add_ace(&app, &code, READ_EXECUTE)
        .map_err(|source| SandboxError::Access { path: app, source })?;
    Ok(Sandbox {
        code: Some(code),
        ..create_container(layout, package, &Salt::generate()?)?
    })
}

/// Deletes the container `profile` that [`create_isolated`] made.
pub fn delete_isolated(layout: &Layout, profile: &str) -> io::Result<()> {
    if !ledger::is_profile_name(profile) {
        return Err(io::Error::other("not a profile of Andruna"));
    }
    delete_container(layout, profile)
}

/// Makes the folder `dir` an isolated process has for its data directory.
pub fn prepare_isolated(dir: &Path, sb: &Sandbox) -> Result<(), SandboxError> {
    let user = win::current_user_sid().map_err(SandboxError::Identity)?;
    ensure_dir(dir, &data_dir_sddl(&user, &sb.sid))?;
    for d in ["tmp", "data/system", "data/misc"] {
        let path = dir.join(d);
        std::fs::create_dir_all(&path).map_err(|source| SandboxError::Access { path, source })?;
    }
    Ok(())
}

/// Install-time hook: creates the package's container
/// ([`create_container`]) and prepares its directories ([`prepare_dirs`]).
pub fn install(layout: &Layout, package: &str, salt: &Salt) -> Result<Sandbox, SandboxError> {
    let sb = create_container(layout, package, salt)?;
    let started = std::time::Instant::now();
    prepare_dirs(layout, &sb)?;
    crate::info!(
        "appcontainer_dirs",
        package = package,
        dirs_ms = format!("{:.1}", started.elapsed().as_secs_f64() * 1000.0)
    );
    Ok(sb)
}

/// Records the profile of `package` with `salt` in the ledgers ([`ledger`])
/// and creates it (an existing one is reused). A profile that cannot be
/// recorded is not created.
fn create_container(layout: &Layout, package: &str, salt: &Salt) -> Result<Sandbox, SandboxError> {
    let profile = profile_name(package, salt)?;
    record_profile(layout, package, &profile).map_err(|e| SandboxError::Profile {
        package: package.to_string(),
        source: io::Error::new(e.kind(), format!("cannot record it in the ledger: {e}")),
    })?;
    let started = std::time::Instant::now();
    let (sid, created) = win::create_profile(
        &profile,
        &format!("Andruna: {package}"),
        &format!("Android package {package} run by Andruna"),
    )
    .map_err(|e| SandboxError::Profile {
        package: package.to_string(),
        source: e,
    })?;
    crate::info!(
        "appcontainer_profile",
        package = package,
        profile = profile,
        sid = sid.to_string_sid(),
        created = created,
        profile_ms = format!("{:.1}", started.elapsed().as_secs_f64() * 1000.0)
    );
    Ok(Sandbox {
        package: package.to_string(),
        profile,
        sid,
        code: None,
    })
}

/// Records `profile` in the data directory's ledger, then in the user's
/// (the data directory's first: it creates the directory, which a
/// reconcile reads as "installed after"). An entry already in both is
/// kept as it is, with its creation time.
fn record_profile(layout: &Layout, package: &str, profile: &str) -> io::Result<()> {
    let local = ledger::Ledger::local(&layout.root);
    let user = ledger::Ledger::user()?;
    if local.contains(profile) && user.contains(profile) {
        return Ok(());
    }
    let entry = ledger::Entry::new(profile, package, &layout.root);
    local.record(&entry)?;
    user.record(&entry)
}

/// Uninstall hook: deletes the profile (a missing one is fine), then its
/// ledger entries. The package's directories are removed by the caller.
pub fn uninstall(layout: &Layout, package: &str, salt: &Salt) -> Result<(), SandboxError> {
    let profile = profile_name(package, salt)?;
    delete_container(layout, &profile).map_err(|e| SandboxError::Profile {
        package: package.to_string(),
        source: e,
    })?;
    crate::info!("appcontainer_deleted", package = package, profile = profile);
    Ok(())
}

/// Deletes the profile (a missing one is fine), then its ledger entries.
fn delete_container(layout: &Layout, profile: &str) -> io::Result<()> {
    win::delete_profile(profile)?;
    let _ = ledger::Ledger::local(&layout.root).remove(profile);
    if let Ok(user) = ledger::Ledger::user() {
        let _ = user.remove(profile);
    }
    Ok(())
}

/// `data\<package>`: the package's private data (writable by it).
pub fn data_dir(layout: &Layout, package: &str) -> PathBuf {
    layout.root.join("data").join(package)
}

/// `app\<package>`: its APKs and compiled code (readable by it).
pub fn app_dir(layout: &Layout, package: &str) -> PathBuf {
    layout.app_dir().join(package)
}

fn ensure_dir(path: &Path, sddl: &str) -> Result<(), SandboxError> {
    let err = |e| SandboxError::Access {
        path: path.to_path_buf(),
        source: e,
    };
    if path.is_dir() {
        win::set_descriptor(path, sddl).map_err(err)
    } else {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(err)?;
        }
        match win::create_dir_with(path, sddl) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                win::set_descriptor(path, sddl).map_err(err)
            }
            r => r.map_err(err),
        }
    }
}

/// Security descriptor of the data directory.
pub fn data_dir_sddl(user: &Sid, package: &Sid) -> String {
    format!(
        "D:P(A;OICI;FA;;;{u})(A;OICI;FA;;;SY)(A;OICI;FA;;;{p})S:(ML;OICI;NW;;;LW)",
        u = user.to_string_sid(),
        p = package.to_string_sid()
    )
}

/// Creates directory `dir` with the descriptor of a package's data
/// directory from its first moment: the restore of an app's data builds the
/// new tree in it (ADR 0263).
pub fn create_data_dir(dir: &Path, package: &str, salt: &Salt) -> Result<(), SandboxError> {
    let sb = sandbox(package, salt)?;
    win::create_dir_with(dir, &data_dir_sddl(&current_user_sid()?, &sb.sid)).map_err(|e| {
        SandboxError::Access {
            path: dir.to_path_buf(),
            source: e,
        }
    })
}

/// Security descriptor of the APK directory.
pub fn app_dir_sddl(user: &Sid, package: &Sid) -> String {
    format!(
        "D:P(A;OICI;FA;;;{u})(A;OICI;FA;;;SY)(A;OICI;{READ_EXECUTE:#x};;;{p})",
        u = user.to_string_sid(),
        p = package.to_string_sid()
    )
}

/// The SID of the user sysd runs as.
pub fn current_user_sid() -> Result<Sid, SandboxError> {
    win::current_user_sid().map_err(SandboxError::Identity)
}

/// Replaces the DACL (and, when `sddl` has one, the label) of directory
/// `path`.
pub fn set_descriptor(path: &Path, sddl: &str) -> Result<(), SandboxError> {
    win::set_descriptor(path, sddl).map_err(|e| SandboxError::Access {
        path: path.to_path_buf(),
        source: e,
    })
}

/// The DACL and mandatory label of `path` (a reparse point is not
/// followed); `None` when it does not exist.
pub fn entry_security(path: &Path) -> Result<Option<EntrySecurity>, SandboxError> {
    win::entry_security(path).map_err(|e| SandboxError::Access {
        path: path.to_path_buf(),
        source: e,
    })
}

/// `FILE_ALL_ACCESS`.
const FULL_ACCESS: u32 = 0x001F_01FF;
/// `OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE`, and `INHERIT_ONLY_ACE`
/// (an entry that does not apply to the directory itself).
const INHERIT_BOTH: u8 = 0x3;
const INHERIT_ONLY: u8 = 0x8;
/// `INHERITED_ACE`: the entry came from the parent.
const INHERITED: u8 = 0x10;
/// `SYSTEM_MANDATORY_LABEL_NO_WRITE_UP`.
const NO_WRITE_UP: u32 = 0x1;
/// LocalSystem and the low mandatory level.
const SYSTEM_SID: &str = "S-1-5-18";
const LOW_LABEL_SID: &str = "S-1-16-4096";
/// The label of the data directory ([`data_dir_sddl`]), for a directory
/// below it that lost its own.
const LOW_LABEL_SDDL: &str = "S:(ML;OICI;NW;;;LW)";

/// The access the package's data directories must have: what
/// [`data_dir_sddl`] grants, explicit on the data directory and
/// inherited below it.
struct Expected {
    user: Sid,
    system: Sid,
    package: Sid,
    low: Sid,
}

impl Expected {
    fn new(package: &Sid) -> Result<Self, SandboxError> {
        let sid = |s| Sid::parse(s).map_err(SandboxError::System);
        Ok(Self {
            user: win::current_user_sid().map_err(SandboxError::Identity)?,
            system: sid(SYSTEM_SID)?,
            package: package.clone(),
            low: sid(LOW_LABEL_SID)?,
        })
    }

    fn grants(e: &win::EntrySecurity, sid: &Sid) -> bool {
        e.allowed.iter().any(|a| {
            a.sid == *sid
                && a.mask & FULL_ACCESS == FULL_ACCESS
                && a.flags & INHERIT_BOTH == INHERIT_BOTH
                && a.flags & INHERIT_ONLY == 0
        })
    }

    /// A directory the package uses: no deny entry, full access for the
    /// package and the user, passed on to its contents, and the low label
    /// (so the low-integrity container may write).
    fn holds(&self, e: &win::EntrySecurity) -> bool {
        !e.denied
            && Self::grants(e, &self.package)
            && Self::grants(e, &self.user)
            && e.labels.iter().any(|l| {
                l.sid == self.low
                    && l.mask & NO_WRITE_UP != 0
                    && l.flags & INHERIT_BOTH == INHERIT_BOTH
                    && l.flags & INHERIT_ONLY == 0
            })
    }

    /// The data directory itself: also protected and granting SYSTEM, as
    /// [`data_dir_sddl`] makes it.
    fn holds_at_root(&self, e: &win::EntrySecurity) -> bool {
        e.protected && Self::grants(e, &self.system) && self.holds(e)
    }
}

/// Security descriptor of an app's folder in the user's folders (ADR
/// 0236): as the data directory's, and open to administrators as the
/// folders around it are.
pub fn user_folder_sddl(user: &Sid, package: &Sid) -> String {
    format!(
        "D:P(A;OICI;FA;;;{u})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{p})S:(ML;OICI;NW;;;LW)",
        u = user.to_string_sid(),
        p = package.to_string_sid()
    )
}

/// Whether Windows calls the directory `path` by the name it has there.
fn is_named(path: &Path) -> io::Result<bool> {
    use std::os::windows::fs::OpenOptionsExt;
    let f = std::fs::File::options()
        .access_mode(0x80) // FILE_READ_ATTRIBUTES
        .custom_flags(0x0200_0000) // FILE_FLAG_BACKUP_SEMANTICS
        .open(path)?;
    let at = crate::documents::win::final_path(&f)?;
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().to_lowercase());
    Ok(name(&at) == name(path))
}

/// Makes the directory `path`, or secures the one that is there, for the
/// container `package` ([`user_folder_sddl`]). Fails for a link, and where
/// the volume does not keep the access.
pub fn secure_user_folder(path: &Path, package: &Sid) -> Result<(), SandboxError> {
    let access = |e| SandboxError::Access {
        path: path.to_path_buf(),
        source: e,
    };
    let want = Expected::new(package)?;
    let sddl = user_folder_sddl(&want.user, package);
    let state = win::entry_security(path).map_err(access)?;
    let made = state.is_none();
    match state {
        Some(e) if e.reparse_point => {
            return Err(access(io::Error::other("a link is in the folder's place")));
        }
        Some(_) if !path.is_dir() => {
            return Err(access(io::Error::other("a file is in the folder's place")));
        }
        // A short name (`WHATSA~1`) or other alias of another app's folder.
        Some(_) if !is_named(path).map_err(access)? => {
            return Err(access(io::Error::other(
                "the folder there has another name",
            )));
        }
        Some(e) if want.holds_at_root(&e) => return Ok(()),
        Some(_) => win::set_descriptor(path, &sddl).map_err(access)?,
        None => {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(access)?;
            }
            win::create_dir_with(path, &sddl).map_err(access)?;
        }
    }
    let kept = win::entry_security(path)
        .map_err(access)?
        .is_some_and(|e| want.holds_at_root(&e));
    if !kept {
        if made {
            let _ = std::fs::remove_dir(path);
        }
        return Err(access(io::Error::other(
            "the volume does not keep the folder's access",
        )));
    }
    Ok(())
}

/// [`inherit_below`] for a directory the user puts files in: a file moved
/// there keeps the access it had, which `package` is not part of. Looks at
/// `budget` entries at most, those nearest to `dir` first, and takes them
/// off it. Only while no process of the app runs, which could put a link in
/// the way.
pub fn open_some_below(
    dir: &Path,
    package: &Sid,
    budget: &mut usize,
) -> Result<usize, SandboxError> {
    let low = Expected::new(package)?.low;
    let open_to = |e: &EntrySecurity| {
        e.allowed
            .iter()
            .any(|a| a.sid == *package && a.mask & FULL_ACCESS == FULL_ACCESS)
            && e.labels.iter().any(|l| l.sid == low)
    };
    let access = |path: &Path| {
        let path = path.to_path_buf();
        move |e| SandboxError::Access { path, source: e }
    };
    let mut changed = 0;
    let mut dirs = std::collections::VecDeque::from([dir.to_path_buf()]);
    while let Some(d) = dirs.pop_front() {
        for entry in std::fs::read_dir(&d).map_err(access(&d))? {
            if *budget == 0 {
                return Ok(changed);
            }
            *budget -= 1;
            let entry = entry.map_err(access(&d))?;
            let path = entry.path();
            // One that cannot be changed does not keep the others closed.
            let mut one = || -> io::Result<()> {
                let Some(e) = win::entry_security(&path)? else {
                    return Ok(()); // Gone meanwhile.
                };
                if e.reparse_point {
                    return Ok(());
                }
                if !open_to(&e) {
                    win::inherit_from_parent(&path, Some(LOW_LABEL_SDDL))?;
                    changed += 1;
                }
                if entry.file_type()?.is_dir() {
                    dirs.push_back(path.clone());
                }
                Ok(())
            };
            match one() {
                Err(e) if e.kind() != io::ErrorKind::NotFound => {
                    crate::warn!("access_not_inherited", path = path.display(), error = e);
                }
                _ => {}
            }
        }
    }
    Ok(changed)
}

/// What [`prepare_for_start`] changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DirsPrepared {
    /// Directories re-secured, relative to the data directory (`.`: the
    /// data directory itself, also when it was created again).
    pub repaired: Vec<String>,
    /// Directories created (missing guest directories).
    pub created: Vec<String>,
}

/// Before every start: makes sure the package's data directory, the guest
/// directories `guest_dirs` in it (`/`-separated, relative to the data
/// directory) and its `tmp` exist and carry the package's access, whatever
/// made or changed them (an older sysd, a restored backup, the user). The
/// app process never has to create or reach a directory it has no access
/// to: a data directory from an earlier version, or one whose access was
/// changed, made the container's own `create_dir_all` fail.
///
/// The check reads each directory's descriptor once; nothing is written
/// when it is intact. A data directory whose descriptor differs gets
/// [`data_dir_sddl`] again (Windows passes the change on to its contents);
/// a directory below it whose access differs gets exactly what it inherits
/// from its parent. Missing directories are created by sysd and inherit.
/// Nothing is deleted, and a reparse point (a junction or link inside the
/// data) is neither followed nor changed.
pub fn prepare_for_start(
    layout: &Layout,
    sb: &Sandbox,
    guest_dirs: &[String],
) -> Result<DirsPrepared, SandboxError> {
    for d in guest_dirs {
        if d.split('/').any(|c| c.is_empty() || c == "." || c == "..") {
            return Err(SandboxError::InvalidPackage(format!(
                "invalid guest directory `{d}`"
            )));
        }
    }
    let started = std::time::Instant::now();
    let want = Expected::new(&sb.sid)?;
    let data = data_dir(layout, &sb.package);
    let access = |path: &Path| {
        let path = path.to_path_buf();
        move |e| SandboxError::Access { path, source: e }
    };
    let mut done = DirsPrepared::default();
    match win::entry_security(&data).map_err(access(&data))? {
        Some(e) if e.reparse_point => {
            return Err(SandboxError::Access {
                path: data,
                source: io::Error::other("the data directory is a reparse point"),
            });
        }
        Some(e) if want.holds_at_root(&e) => {}
        Some(_) => {
            // The data directory only: the APK directory also carries the
            // system server's grant ([`grant_system`]), which re-securing
            // it here would drop.
            set_descriptor(&data, &data_dir_sddl(&want.user, &sb.sid))?;
            done.repaired.push(".".into());
        }
        None => {
            ensure_dir(&data, &data_dir_sddl(&want.user, &sb.sid))?;
            done.repaired.push(".".into());
        }
    }
    let mut checked = std::collections::HashSet::new();
    'dirs: for d in guest_dirs.iter().map(String::as_str).chain(["tmp"]) {
        let mut path = data.clone();
        let mut rel = String::new();
        for c in d.split('/') {
            path.push(c);
            if !rel.is_empty() {
                rel.push('/');
            }
            rel.push_str(c);
            if !checked.insert(rel.clone()) {
                continue;
            }
            match win::entry_security(&path).map_err(access(&path))? {
                None => match std::fs::create_dir(&path) {
                    Err(e) if e.kind() != io::ErrorKind::AlreadyExists => {
                        return Err(SandboxError::Access { path, source: e });
                    }
                    _ => done.created.push(rel.clone()),
                },
                // Not followed: what it points to is not the package's.
                Some(e) if e.reparse_point => continue 'dirs,
                Some(e) if want.holds(&e) => {}
                Some(_) => {
                    let above = path.parent().unwrap_or(&data);
                    let _held = HeldDir::open(&data, above).map_err(access(above))?;
                    win::inherit_from_parent(&path, Some(LOW_LABEL_SDDL)).map_err(access(&path))?;
                    done.repaired.push(rel.clone());
                }
            }
        }
    }
    // Expansion files an update by an earlier version left there.
    let obb = andruna_pkg::store::obb_dir(&data, &sb.package);
    let files = inherit_below(&obb, Some(&data))?;
    if files > 0 {
        crate::info!("obb_access_repaired", package = sb.package, entries = files);
    }
    if !done.repaired.is_empty() {
        crate::info!(
            "appcontainer_dirs_repaired",
            package = sb.package,
            dirs = done.repaired.join(","),
            created = done.created.len(),
            ms = format!("{:.1}", started.elapsed().as_secs_f64() * 1000.0)
        );
    }
    Ok(done)
}

/// Creates (or re-secures) the package's data and APK directories. Applied
/// to existing directories, the new entries propagate to their contents.
pub fn prepare_dirs(layout: &Layout, sb: &Sandbox) -> Result<(), SandboxError> {
    let user = win::current_user_sid().map_err(SandboxError::Identity)?;
    let data = data_dir(layout, &sb.package);
    let is = win::entry_security(&data).map_err(|source| SandboxError::Access {
        path: data.clone(),
        source,
    })?;
    if is.is_some_and(|e| e.reparse_point) {
        // The app would get the access to what the link leads to.
        return Err(SandboxError::Access {
            path: data,
            source: io::Error::other("the data directory is a reparse point"),
        });
    }
    ensure_dir(&data, &data_dir_sddl(&user, &sb.sid))?;
    // An install moves the expansion files there.
    let obb = andruna_pkg::store::obb_dir(&data, &sb.package);
    inherit_below(&obb, Some(&data))?;
    let app = app_dir(layout, &sb.package);
    ensure_dir(&app, &app_dir_sddl(&user, &sb.sid))?;
    inherit_below(&app, None)?;
    Ok(())
}

/// Makes every file and directory below `dir` that does not inherit its
/// access inherit it, and returns how many did not. A missing `dir` has
/// none; a reparse point is neither followed nor changed.
///
/// `data`: the app's data directory when `dir` is in it. What is there gets
/// the low label too, and each directory is held ([`HeldDir`]) while it is
/// worked in, so that the app cannot put a link in its place.
///
/// A file keeps its access when it is moved, and an install moves the new
/// files into the package's directory. Setting the directory's access then
/// replaces what they brought along only where Windows can tell that it
/// was inherited. Where it cannot (the files were written below a directory
/// without the automatic inheritance flag, as the root of a formatted
/// volume and many user profiles are), it makes that access the file's own
/// and protects it: neither the app nor the system server could read an
/// updated app, and whoever the volume's root names could.
fn inherit_below(dir: &Path, data: Option<&Path>) -> Result<usize, SandboxError> {
    let access = |path: &Path| {
        let path = path.to_path_buf();
        move |e| SandboxError::Access { path, source: e }
    };
    let held = match data.map(|data| HeldDir::open(data, dir)).transpose() {
        Ok(Some(None)) => return Ok(0),
        Ok(held) => held.flatten(),
        Err(e) if andruna_pkg::held::leads_out(&e) => {
            crate::warn!("access_not_inherited", path = dir.display(), error = e);
            return Ok(0);
        }
        Err(e) => return Err(access(dir)(e)),
    };
    let entries = match std::fs::read_dir(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        r => r.map_err(access(dir))?,
    };
    let mut changed = 0;
    for entry in entries {
        let entry = entry.map_err(access(dir))?;
        if held.as_ref().is_some_and(|h| entry.file_name() == h.name()) {
            continue;
        }
        let path = entry.path();
        let Some(e) = win::entry_security(&path).map_err(access(&path))? else {
            continue; // Gone meanwhile.
        };
        if e.reparse_point {
            continue;
        }
        let inherits = e.allowed.iter().any(|a| a.flags & INHERITED != 0);
        if e.protected || !inherits {
            match win::inherit_from_parent(&path, data.map(|_| LOW_LABEL_SDDL)) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                r => r.map_err(access(&path))?,
            }
            changed += 1;
        }
        // After its parent: it inherits what that has now.
        if entry.file_type().map_err(access(&path))?.is_dir() {
            changed += inherit_below(&path, data)?;
        }
    }
    Ok(changed)
}

/// Lets every Andruna container read and execute `dir` and its contents
/// (the install directory with the ART root and the boot image). Called by
/// the installer or at sysd start; granting again is harmless.
pub fn grant_runtime(dir: &Path) -> Result<(), SandboxError> {
    let cap = Capability::Runtime.sid()?;
    win::add_ace(dir, &cap, READ_EXECUTE).map_err(|e| SandboxError::Access {
        path: dir.to_path_buf(),
        source: e,
    })
}

/// Lets the system server read and execute `dir` (a package's APK
/// directory, as `/data/app/<package>` is readable by system_server on a
/// device). Granting again is harmless. Files an update by an earlier
/// version left without the directory's access get it too
/// ([`inherit_below`]): sysd calls this for every package when the system
/// server starts, and before each start of an app.
pub fn grant_system(dir: &Path) -> Result<(), SandboxError> {
    let cap = Capability::System.sid()?;
    win::add_ace(dir, &cap, READ_EXECUTE).map_err(|e| SandboxError::Access {
        path: dir.to_path_buf(),
        source: e,
    })?;
    let repaired = inherit_below(dir, None)?;
    if repaired > 0 {
        crate::info!(
            "app_files_access_repaired",
            dir = dir.display(),
            entries = repaired
        );
    }
    Ok(())
}

/// A capability in the container's token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Capability {
    /// Read Andruna's runtime files; every container has it.
    Runtime,
    /// Outgoing internet connections (`INTERNET`).
    InternetClient,
    /// Local network, both directions (also `INTERNET`, ADR 0100).
    PrivateNetworkClientServer,
    /// The system server's: read the installed packages' code (ADR 0051).
    /// Only the system server's token has it.
    System,
    /// What a less privileged container needs for audio output (ADR
    /// 0114, measured): read the audio endpoints (`lpacMedia` is in the
    /// MMDevices key's DACL), activate in-process COM classes (`lpacCom`)
    /// and read the registry Windows' components read (`registryRead`),
    /// and reach the audio service's session volume and endpoint
    /// notifications (`lpacServicesManagement`). [`launch`] adds them
    /// ([`LPAC_CAPABILITIES`]) to a less privileged container.
    LpacMedia,
    LpacCom,
    RegistryRead,
    LpacServicesManagement,
    /// Another named capability (measurements: `microphone`, other LPAC
    /// capabilities).
    Named(&'static str),
}

/// The capabilities a less privileged container gets in addition to the
/// package's (ADR 0114).
pub const LPAC_CAPABILITIES: [Capability; 4] = [
    Capability::LpacMedia,
    Capability::LpacCom,
    Capability::RegistryRead,
    Capability::LpacServicesManagement,
];

impl Capability {
    pub fn name(self) -> &'static str {
        match self {
            Self::Runtime => RUNTIME_CAPABILITY,
            Self::InternetClient => "internetClient",
            Self::PrivateNetworkClientServer => "privateNetworkClientServer",
            Self::System => SYSTEM_CAPABILITY,
            Self::LpacMedia => "lpacMedia",
            Self::LpacCom => "lpacCom",
            Self::RegistryRead => "registryRead",
            Self::LpacServicesManagement => "lpacServicesManagement",
            Self::Named(n) => n,
        }
    }

    pub fn sid(self) -> Result<Sid, SandboxError> {
        win::capability_sid(self.name()).map_err(SandboxError::System)
    }
}

/// The capabilities for a package's granted Android permissions
/// ([security](../../../docs/spec/04-security.md#network-access), ADR 0100).
/// Camera, microphone, location and storage are brokered by sysd and add
/// no capability.
///
/// `INTERNET` gives the internet, and with `ACCESS_LOCAL_NETWORK` also the
/// local network (ADR 0247); that one alone gives no network access at all.
pub fn capabilities_for<S: AsRef<str>>(granted: &[S]) -> Vec<Capability> {
    let mut caps = vec![Capability::Runtime];
    let has = |name: &str| granted.iter().any(|p| p.as_ref() == name);
    if has(andruna_pkg::permissions::INTERNET) {
        caps.push(Capability::InternetClient);
        if has(andruna_pkg::permissions::LOCAL_NETWORK) {
            caps.push(Capability::PrivateNetworkClientServer);
        }
    }
    caps
}

/// The environment of a container process: only what Windows itself
/// needs, with the temporary directory inside the package's data. No
/// secrets and nothing of sysd's own environment.
pub fn container_environment(temp: &Path) -> Vec<String> {
    let mut env = Vec::new();
    for name in [
        "SystemRoot",
        "windir",
        "SystemDrive",
        "NUMBER_OF_PROCESSORS",
        "PROCESSOR_ARCHITECTURE",
        // CreateProcess derives the container's own folders from these
        // and fails with ERROR_ENVVAR_NOT_FOUND without them.
        "USERPROFILE",
        "LOCALAPPDATA",
        "APPDATA",
    ] {
        if let Some(v) = std::env::var_os(name) {
            env.push(format!("{name}={}", v.to_string_lossy()));
        }
    }
    if let Some(root) = std::env::var_os("SystemRoot") {
        env.push(format!("PATH={}\\System32", root.to_string_lossy()));
    }
    env.push(format!("TEMP={}", temp.display()));
    env.push(format!("TMP={}", temp.display()));
    env.sort_by_key(|e| e.to_ascii_uppercase());
    env
}

/// Quotes one argument for the Windows command line (the rules of
/// `CommandLineToArgvW` and the C runtime).
pub fn quote_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return arg.to_string();
    }
    let mut out = String::from('"');
    let mut backslashes = 0;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            _ => {
                out.extend(std::iter::repeat_n('\\', backslashes));
                out.push(c);
                backslashes = 0;
            }
        }
    }
    out.extend(std::iter::repeat_n('\\', backslashes * 2));
    out.push('"');
    out
}

/// What to start in a package's container.
pub struct Launch<'a> {
    pub sandbox: &'a Sandbox,
    pub capabilities: &'a [Capability],
    pub exe: &'a Path,
    /// Arguments after the program name.
    pub args: &'a [String],
    /// stdin, stdout, stderr (`None`: no handle).
    pub stdio: [Option<BorrowedHandle<'a>>; 3],
    /// Further handles the process inherits (for example its sysd pipe);
    /// their values in the child are in [`ContainedProcess::inherited`].
    pub inherit: &'a [BorrowedHandle<'a>],
    /// A job the process is created in, so it never runs outside it.
    pub job: Option<BorrowedHandle<'a>>,
    /// The environment block; `None` inherits sysd's. Use
    /// [`container_environment`].
    pub environment: Option<&'a [String]>,
    /// A variable added to `environment` that tells the process the values
    /// of its [`Launch::inherit`] handles (`;`-separated, in order).
    pub handle_env: Option<&'a str>,
    pub current_dir: Option<&'a Path>,
    /// Created suspended: map the boot image, then [`ContainedProcess::resume`].
    pub suspended: bool,
    /// A less privileged AppContainer (LPAC, ADR 0114); `None`: the
    /// default ([`less_privileged_default`]).
    pub less_privileged: Option<bool>,
}

/// Whether containers are less privileged (LPAC) unless a launch says:
/// `ANDRUNA_LPAC=1` or `0` overrides the default.
pub fn less_privileged_default() -> bool {
    match std::env::var("ANDRUNA_LPAC").as_deref() {
        Ok("1") => true,
        Ok("0") => false,
        _ => DEFAULT_LESS_PRIVILEGED,
    }
}

/// The default of [`less_privileged_default`].
pub const DEFAULT_LESS_PRIVILEGED: bool = false;

/// A process running in a package's AppContainer.
#[derive(Debug)]
pub struct ContainedProcess {
    pub pid: u32,
    process: OwnedHandle,
    thread: OwnedHandle,
    sid: Sid,
    inherited: Vec<usize>,
}

impl ContainedProcess {
    pub fn process(&self) -> BorrowedHandle<'_> {
        self.process.as_handle()
    }

    /// The AppContainer SID it was started with.
    pub fn app_container_sid(&self) -> &Sid {
        &self.sid
    }

    /// The child's handle values of [`Launch::inherit`], in order.
    pub fn inherited(&self) -> &[usize] {
        &self.inherited
    }

    pub fn resume(&self) -> io::Result<()> {
        win::resume(&self.thread)
    }

    /// Waits for the exit code; `None` on timeout.
    pub fn wait(&self, timeout: Duration) -> io::Result<Option<u32>> {
        let ms = timeout.as_millis().min(u32::MAX as u128 - 1) as u32;
        win::wait_process(&self.process, ms)
    }

    pub fn kill(&self) {
        win::terminate(&self.process, 1);
    }
}

/// Held while creating any process from sysd that inherits handles (see
/// the module documentation); [`launch`] takes it itself.
pub fn spawn_lock() -> std::sync::MutexGuard<'static, ()> {
    win::SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Starts `l.exe` in the package's AppContainer with the given
/// capabilities and handles.
pub fn launch(l: &Launch<'_>) -> Result<ContainedProcess, SandboxError> {
    let lpac = l.less_privileged.unwrap_or_else(less_privileged_default);
    let extra: &[Capability] = if lpac { &LPAC_CAPABILITIES } else { &[] };
    let mut caps = l
        .capabilities
        .iter()
        .chain(extra)
        .map(|c| c.sid())
        .collect::<Result<Vec<_>, _>>()?;
    caps.extend(l.sandbox.code.clone());
    let mut cmd = quote_arg(&l.exe.display().to_string());
    for a in l.args {
        cmd.push(' ');
        cmd.push_str(&quote_arg(a));
    }
    let s = win::spawn(&win::Spawn {
        application: l.exe,
        command_line: &cmd,
        app_container: &l.sandbox.sid,
        capabilities: &caps,
        stdio: l.stdio,
        inherit: l.inherit,
        job: l.job,
        environment: l.environment,
        handle_env: l.handle_env,
        current_dir: l.current_dir,
        suspended: l.suspended,
        less_privileged: lpac,
    })
    .map_err(|e| {
        crate::error!(
            "appcontainer_launch_failed",
            package = l.sandbox.package,
            exe = l.exe.display(),
            error = e
        );
        SandboxError::Launch {
            exe: l.exe.to_path_buf(),
            source: e,
        }
    })?;
    crate::info!(
        "appcontainer_launch",
        package = l.sandbox.package,
        pid = s.pid,
        sid = l.sandbox.sid.to_string_sid(),
        capabilities = l
            .capabilities
            .iter()
            .chain(extra)
            .map(|c| c.name())
            .collect::<Vec<_>>()
            .join(","),
        suspended = l.suspended,
        less_privileged = lpac
    );
    Ok(ContainedProcess {
        pid: s.pid,
        process: s.process,
        thread: s.thread,
        sid: l.sandbox.sid.clone(),
        inherited: s.inherited,
    })
}

/// The AppContainer SID of a process, read from its token (`None`: not in
/// an AppContainer). For identifying Binder peers.
pub fn process_sid(process: BorrowedHandle<'_>) -> Result<Option<Sid>, SandboxError> {
    win::process_app_container_sid(process).map_err(SandboxError::Identity)
}

/// The creation time (FILETIME) of process `pid`, `None` when it does not
/// run (test data directories are named after their process with it).
pub fn process_start_time(pid: u32) -> io::Result<Option<u64>> {
    win::process_start_time(pid)
}

/// The ids of the processes in the container `sid`: its app's, the programs
/// that one started and WebView2's.
pub fn container_pids(sid: &Sid) -> io::Result<Vec<u32>> {
    let all = crate::sys::processes_in_container(sid)?;
    Ok(all.iter().map(|p| p.pid).collect())
}

/// [`process_sid`] of process `pid`.
pub fn pid_sid(pid: u32) -> Result<Option<Sid>, SandboxError> {
    let h = win::open_process_for_query(pid).map_err(SandboxError::Identity)?;
    process_sid(h.as_handle())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn salts_and_profile_names() {
        let s = Salt::generate().unwrap();
        assert_eq!(Salt::parse(s.as_str()).unwrap(), s);
        assert!(Salt::parse("xyz").is_err());
        assert!(Salt::parse(&"A".repeat(32)).is_err());
        let a = profile_name("com.example.app", &s).unwrap();
        assert!(a.starts_with("Andruna.") && a.len() == 40, "{a}");
        assert_eq!(a, profile_name("com.example.app", &s).unwrap());
        assert_ne!(a, profile_name("com.example.other", &s).unwrap());
        let t = Salt::generate().unwrap();
        assert_ne!(a, profile_name("com.example.app", &t).unwrap());
        assert!(matches!(
            profile_name("not valid", &s),
            Err(SandboxError::InvalidPackage(_))
        ));
        // The system server's package has no dot; other one-word names
        // stay invalid.
        assert!(profile_name("android", &s).is_ok());
        assert!(matches!(
            profile_name("example", &s),
            Err(SandboxError::InvalidPackage(_))
        ));
    }

    #[test]
    fn profile_name_is_stable() {
        // The name is persistent state: it must not change between
        // versions for the same package and salt.
        let s = Salt::parse("00112233445566778899aabbccddeeff").unwrap();
        let n = profile_name("com.example.app", &s).unwrap();
        let again = profile_name("com.example.app", &s).unwrap();
        assert_eq!(n, again);
        let mut input = b"com.example.app\0".to_vec();
        input.extend_from_slice(s.as_str().as_bytes());
        assert_eq!(
            n,
            format!("Andruna.{}", hex(&win::sha256(&input).unwrap()[..16]))
        );
    }

    #[test]
    fn sha256_known_answer() {
        assert_eq!(
            hex(&win::sha256(b"abc").unwrap()),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn capabilities_follow_permissions() {
        assert_eq!(capabilities_for::<&str>(&[]), vec![Capability::Runtime]);
        let net = vec![
            Capability::Runtime,
            Capability::InternetClient,
            Capability::PrivateNetworkClientServer,
        ];
        assert_eq!(
            capabilities_for(&[
                "android.permission.INTERNET",
                "android.permission.CAMERA",
                "android.permission.INTERNET",
                "android.permission.ACCESS_LOCAL_NETWORK",
            ]),
            net
        );
        // INTERNET alone does not reach the local network (ADR 0247).
        assert_eq!(capabilities_for(&["android.permission.INTERNET"]), net[..2]);
        // The local network permission without INTERNET gives no network.
        assert_eq!(
            capabilities_for(&[
                "android.permission.ACCESS_LOCAL_NETWORK",
                "android.permission.ACCESS_NETWORK_STATE",
            ]),
            vec![Capability::Runtime]
        );
        assert_eq!(
            Capability::InternetClient.sid().unwrap().to_string_sid(),
            "S-1-15-3-1"
        );
        assert!(
            Capability::Runtime
                .sid()
                .unwrap()
                .to_string_sid()
                .starts_with("S-1-15-3-1024-")
        );
    }

    #[test]
    fn quoting() {
        assert_eq!(quote_arg("abc"), "abc");
        assert_eq!(quote_arg(""), "\"\"");
        assert_eq!(quote_arg(r"C:\a b\c"), r#""C:\a b\c""#);
        assert_eq!(quote_arg(r"C:\a b\"), r#""C:\a b\\""#);
        assert_eq!(quote_arg(r#"say "hi""#), r#""say \"hi\"""#);
    }

    #[test]
    fn this_process_is_not_in_a_container() {
        let me = win::open_process_for_query(std::process::id()).unwrap();
        assert!(process_sid(me.as_handle()).unwrap().is_none());
    }
}
