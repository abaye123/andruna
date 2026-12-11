//! The password store (ADR 0208): the saved sign-ins, the apps the user
//! never wants to be asked about and the switch of the whole feature, in
//! one file encrypted with DPAPI for the Windows user
//! (`system\passwords.dat`).
//!
//! The file is read once and kept in memory; a change writes it again (a
//! new file, then a rename) and its caller waits for that, not
//! [`crate::file_writer`]: the user is told that a password was saved or
//! deleted, which must be so then. Who only reads does not wait (ADR 0206):
//! what is in memory changes once the file has. Nothing in it is ever
//! written in plain text, logged or returned by `Debug`.
//!
//! A file that cannot be decrypted (the profile moved to another PC, the
//! Windows password was reset, a damaged file) is moved aside as
//! `passwords-unreadable-<ms>.dat`, never deleted, and the store starts
//! empty. A file that cannot be read now, or not moved aside, is left
//! alone: changes fail instead of replacing it.
//!
//! The plain text, inside the DPAPI blob:
//!
//! ```text
//! b"andruna-passwords 1\n"
//! u8 enabled, u64 next id
//! u32 count, then per sign-in:
//!   u64 id, app, secret user, secret password, u64 updated (ms since 1970)
//! u32 count, then per app never to ask about:
//!   u64 id, app
//! app: str package, str label, u32 count of str signer
//! ```
//!
//! `str` and `secret` are `u32` length and bytes.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use andruna_ipc::account::{MAX_SECRET, Secret};

use crate::warn;

const MAGIC: &[u8] = b"andruna-passwords 1\n";

/// Binds the DPAPI blob to this use: another DPAPI blob of the user's
/// cannot be swapped in.
const ENTROPY: &[u8] = b"org.andruna.sysd.passwords";

/// Whose sign-in it is: the package and who signed it, as the installed
/// package's record says.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct App {
    pub package: String,
    /// The app's name when it was kept, for when it is not installed.
    pub label: String,
    /// SHA-256 of the signing certificates (lowercase hex), sorted.
    pub signers: Vec<String>,
}

/// One saved sign-in.
#[derive(Clone, PartialEq, Eq)]
pub struct SignIn {
    pub id: u64,
    pub app: App,
    /// Empty when the form had none.
    pub user: Secret,
    pub password: Secret,
    /// Milliseconds since 1970.
    pub updated_ms: u64,
}

impl std::fmt::Debug for SignIn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SignIn")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// What the file has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Passwords {
    /// The switch of the whole feature.
    pub enabled: bool,
    next_id: u64,
    pub sign_ins: Vec<SignIn>,
    /// Never ask to save for these, with their id.
    pub never: Vec<(u64, App)>,
}

impl Default for Passwords {
    fn default() -> Self {
        Self {
            enabled: true,
            next_id: 1,
            sign_ins: Vec::new(),
            never: Vec::new(),
        }
    }
}

impl Passwords {
    /// An id no sign-in and no "never" entry had.
    pub fn new_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }
}

/// The encrypted file and its contents.
pub struct PasswordStore {
    path: PathBuf,
    /// Held from reading for a change until the file and `loaded` have it:
    /// one change after another.
    changing: Mutex<()>,
    /// What the file has; held only to read or replace it.
    loaded: Mutex<Option<Passwords>>,
}

impl PasswordStore {
    /// The store in `system_dir` (`system\passwords.dat`).
    pub fn new(system_dir: &Path) -> Self {
        Self {
            path: system_dir.join("passwords.dat"),
            changing: Mutex::new(()),
            loaded: Mutex::new(None),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn loaded(&self) -> MutexGuard<'_, Option<Passwords>> {
        self.loaded.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn try_read<T>(&self, f: impl FnOnce(&Passwords) -> T) -> io::Result<T> {
        let mut l = self.loaded();
        if l.is_none() {
            *l = Some(self.load()?);
        }
        Ok(f(l.get_or_insert_with(Passwords::default)))
    }

    /// Runs `f` on what the file has; on nothing while it cannot be read.
    pub fn read<T>(&self, f: impl Fn(&Passwords) -> T) -> T {
        self.try_read(&f).unwrap_or_else(|e| {
            warn!("passwords_not_read", error = e);
            f(&Passwords::default())
        })
    }

    /// Runs `f` to change it; when it returns true with its answer, the
    /// file is written. When that fails, everything stays as it was, as the
    /// file has it.
    pub fn with<T>(&self, f: impl FnOnce(&mut Passwords) -> (T, bool)) -> io::Result<T> {
        let _one = self.changing.lock().unwrap_or_else(|e| e.into_inner());
        let mut p = self.try_read(Passwords::clone)?;
        let (out, changed) = f(&mut p);
        if changed {
            self.save(&p)?;
            *self.loaded() = Some(p);
        }
        Ok(out)
    }

    fn load(&self) -> io::Result<Passwords> {
        let blob = match std::fs::read(&self.path) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Passwords::default()),
            Err(e) => return Err(e),
        };
        let reason = match crate::sys::dpapi_unprotect(&blob, ENTROPY).map(Secret::new) {
            Ok(plain) => match decode(plain.expose()) {
                Ok(p) => return Ok(p),
                Err(reason) => reason.to_string(),
            },
            Err(e) => e.to_string(),
        };
        let ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let aside = self
            .path
            .with_file_name(format!("passwords-unreadable-{ms}.dat"));
        std::fs::rename(&self.path, &aside)?;
        warn!("passwords_reset", reason = reason);
        Ok(Passwords::default())
    }

    fn save(&self, p: &Passwords) -> io::Result<()> {
        let plain = encode(p);
        // What would not be read back is not written: the next start would
        // move the whole file aside, with every app's sign-ins.
        match decode(plain.expose()) {
            Ok(back) if back == *p => {}
            Ok(_) => return Err(unreadable("it would read back as something else")),
            Err(reason) => return Err(unreadable(reason)),
        }
        let blob = crate::sys::dpapi_protect(plain.expose(), ENTROPY)?;
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = self.path.with_extension("dat.new");
        {
            use std::io::Write;
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(&blob)?;
            // On the disk before it replaces the only copy there is.
            f.sync_all()?;
        }
        std::fs::rename(&tmp, &self.path)
    }
}

fn unreadable(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

fn u32_to(out: &mut Vec<u8>, v: usize) {
    out.extend_from_slice(&(v as u32).to_le_bytes());
}

fn put(out: &mut Vec<u8>, b: &[u8]) {
    u32_to(out, b.len());
    out.extend_from_slice(b);
}

fn put_app(out: &mut Vec<u8>, a: &App) {
    put(out, a.package.as_bytes());
    put(out, a.label.as_bytes());
    u32_to(out, a.signers.len());
    for s in &a.signers {
        put(out, s.as_bytes());
    }
}

fn app_len(a: &App) -> usize {
    12 + a.package.len() + a.label.len() + a.signers.iter().map(|s| 4 + s.len()).sum::<usize>()
}

fn encode(p: &Passwords) -> Secret {
    // Room for all of it, so that no copy stays behind in a buffer the
    // vector outgrew.
    let size = 64
        + p.sign_ins
            .iter()
            .map(|s| 32 + app_len(&s.app) + s.user.len() + s.password.len())
            .sum::<usize>()
        + p.never.iter().map(|(_, a)| 8 + app_len(a)).sum::<usize>();
    let mut out = Vec::with_capacity(size);
    out.extend_from_slice(MAGIC);
    out.push(u8::from(p.enabled));
    out.extend_from_slice(&p.next_id.to_le_bytes());
    u32_to(&mut out, p.sign_ins.len());
    for s in &p.sign_ins {
        out.extend_from_slice(&s.id.to_le_bytes());
        put_app(&mut out, &s.app);
        put(&mut out, s.user.expose());
        put(&mut out, s.password.expose());
        out.extend_from_slice(&s.updated_ms.to_le_bytes());
    }
    u32_to(&mut out, p.never.len());
    for (id, a) in &p.never {
        out.extend_from_slice(&id.to_le_bytes());
        put_app(&mut out, a);
    }
    debug_assert!(out.len() <= size);
    Secret::new(out)
}

struct R<'a>(&'a [u8]);

impl<'a> R<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], &'static str> {
        if self.0.len() < n {
            return Err("the password file is truncated");
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u32(&mut self) -> Result<usize, &'static str> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
    }
    fn u64(&mut self) -> Result<u64, &'static str> {
        let mut a = [0u8; 8];
        a.copy_from_slice(self.take(8)?);
        Ok(u64::from_le_bytes(a))
    }
    fn bytes(&mut self) -> Result<&'a [u8], &'static str> {
        let n = self.u32()?;
        if n > MAX_SECRET {
            return Err("a value in the password file is too long");
        }
        self.take(n)
    }
    fn str(&mut self) -> Result<String, &'static str> {
        String::from_utf8(self.bytes()?.to_vec()).map_err(|_| "invalid UTF-8")
    }
    fn app(&mut self) -> Result<App, &'static str> {
        let package = self.str()?;
        let label = self.str()?;
        let mut signers = Vec::new();
        for _ in 0..self.u32()? {
            signers.push(self.str()?);
        }
        Ok(App {
            package,
            label,
            signers,
        })
    }
}

fn decode(b: &[u8]) -> Result<Passwords, &'static str> {
    let Some(rest) = b.strip_prefix(MAGIC) else {
        return Err("not a password file of this version");
    };
    let mut r = R(rest);
    let mut p = Passwords {
        enabled: r.take(1)?[0] != 0,
        next_id: r.u64()?,
        sign_ins: Vec::new(),
        never: Vec::new(),
    };
    for _ in 0..r.u32()? {
        p.sign_ins.push(SignIn {
            id: r.u64()?,
            app: r.app()?,
            user: Secret::new(r.bytes()?),
            password: Secret::new(r.bytes()?),
            updated_ms: r.u64()?,
        });
    }
    for _ in 0..r.u32()? {
        p.never.push((r.u64()?, r.app()?));
    }
    if !r.0.is_empty() {
        return Err("trailing bytes in the password file");
    }
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    const USER: &str = "made-up-user@example.org";
    const PASSWORD: &str = "MADE-UP-PASSWORD-0123456789";

    fn dir(name: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("andruna-passwords-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn app(package: &str) -> App {
        App {
            package: package.into(),
            label: "Example".into(),
            signers: vec!["aa".repeat(32)],
        }
    }

    fn add(s: &PasswordStore, user: &str) -> io::Result<u64> {
        s.with(|p| {
            let id = p.new_id();
            p.sign_ins.push(SignIn {
                id,
                app: app("com.example.a"),
                user: Secret::from(user),
                password: Secret::from(PASSWORD),
                updated_ms: 5,
            });
            (id, true)
        })
    }

    fn aside(d: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(d)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                let n = p.file_name().unwrap().to_string_lossy();
                n.starts_with("passwords-unreadable-") && n.ends_with(".dat")
            })
            .collect()
    }

    #[test]
    fn the_file_is_encrypted_and_reads_back() {
        let d = dir("roundtrip");
        let s = PasswordStore::new(&d);
        add(&s, USER).unwrap();
        s.with(|p| {
            let id = p.new_id();
            p.never.push((id, app("com.example.b")));
            p.enabled = false;
            ((), true)
        })
        .unwrap();
        let raw = std::fs::read(s.path()).unwrap();
        for plain in [USER, PASSWORD, "com.example"] {
            let utf16: Vec<u8> = plain.encode_utf16().flat_map(u16::to_le_bytes).collect();
            for p in [plain.as_bytes(), &utf16] {
                assert!(
                    !raw.windows(p.len()).any(|w| w == p),
                    "the file shows a value in plain text"
                );
            }
        }
        // A new store (sysd started again) decrypts it.
        let again = PasswordStore::new(&d);
        let p = again.read(Clone::clone);
        assert_eq!(p, s.read(Clone::clone));
        assert!(!p.enabled);
        assert_eq!(p.sign_ins[0].password.expose(), PASSWORD.as_bytes());
        assert_eq!(p.never[0].1, app("com.example.b"));
        let shown = format!("{p:?}");
        assert!(
            !shown.contains("MADE-UP") && !shown.contains("made-up"),
            "{shown}"
        );
        assert!(!d.join("passwords.dat.new").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_file_that_cannot_be_decrypted_is_moved_aside() {
        let d = dir("damaged");
        let s = PasswordStore::new(&d);
        add(&s, USER).unwrap();
        let mut raw = std::fs::read(s.path()).unwrap();
        let n = raw.len();
        raw[n - 1] ^= 0x5a;
        std::fs::write(s.path(), &raw).unwrap();
        let again = PasswordStore::new(&d);
        assert_eq!(again.read(Clone::clone), Passwords::default());
        assert!(!again.path().exists());
        let kept = aside(&d);
        assert_eq!(kept.len(), 1);
        assert_eq!(std::fs::read(&kept[0]).unwrap(), raw);
        // The user saves again.
        add(&again, USER).unwrap();
        assert_eq!(PasswordStore::new(&d).read(|p| p.sign_ins.len()), 1);
        assert_eq!(aside(&d).len(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A file another program holds is neither replaced nor forgotten.
    #[test]
    fn a_file_that_cannot_be_read_now_is_left_alone() {
        use std::os::windows::fs::OpenOptionsExt;
        let d = dir("held");
        add(&PasswordStore::new(&d), USER).unwrap();
        let path = d.join("passwords.dat");
        let before = std::fs::read(&path).unwrap();
        let s = PasswordStore::new(&d);
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        assert!(s.read(|p| p.sign_ins.is_empty()));
        assert!(add(&s, "other").is_err());
        drop(held);
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(aside(&d).is_empty());
        // Read once it can be.
        assert_eq!(s.read(|p| p.sign_ins.len()), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_change_that_cannot_be_written_is_undone() {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        let d = dir("failed");
        let s = PasswordStore::new(&d);
        add(&s, USER).unwrap();
        let open = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(s.path())
            .unwrap();
        assert!(add(&s, "second").is_err());
        assert_eq!(s.read(|p| p.sign_ins.len()), 1);
        drop(open);
        add(&s, "second").unwrap();
        assert_eq!(PasswordStore::new(&d).read(|p| p.sign_ins.len()), 2);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Nothing is written that the next start could not read: it would
    /// take every app's sign-ins with it.
    #[test]
    fn what_would_not_be_read_back_is_not_written() {
        let d = dir("too-long");
        let s = PasswordStore::new(&d);
        add(&s, USER).unwrap();
        let before = std::fs::read(s.path()).unwrap();
        let long = "x".repeat(MAX_SECRET + 1);
        let label = App {
            label: long.clone(),
            ..app("com.example.b")
        };
        let signer = App {
            signers: vec![long.clone()],
            ..app("com.example.b")
        };
        for a in [label, signer, app(&long)] {
            let e = s
                .with(|p| {
                    let id = p.new_id();
                    p.never.push((id, a.clone()));
                    ((), true)
                })
                .unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        }
        assert!(add(&s, &long).is_err());
        assert_eq!(std::fs::read(s.path()).unwrap(), before);
        assert_eq!(s.read(|p| (p.sign_ins.len(), p.never.len())), (1, 0));
        assert_eq!(PasswordStore::new(&d).read(|p| p.sign_ins.len()), 1);
        assert!(aside(&d).is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn readers_do_not_wait_for_the_disk() {
        use andruna_pkg::testkit::disk::HeldFile;
        use std::time::{Duration, Instant};

        let d = dir("slow");
        let s = PasswordStore::new(&d);
        add(&s, USER).unwrap();
        let held = HeldFile::hold(s.path()).unwrap();
        std::thread::scope(|t| {
            let change = t.spawn(|| add(&s, "second").unwrap());
            assert!(held.wait_asked(Duration::from_secs(60)));
            let at = Instant::now();
            assert_eq!(s.read(|p| p.sign_ins.len()), 1);
            assert!(at.elapsed() < Duration::from_secs(5));
            assert!(!change.is_finished());
            drop(held);
            assert_eq!(change.join().unwrap(), 2);
        });
        assert_eq!(s.read(|p| p.sign_ins.len()), 2);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn decoding_refuses_damaged_plain_text() {
        let mut p = Passwords::default();
        p.never.push((3, app("com.example.a")));
        let good = encode(&p);
        assert_eq!(decode(good.expose()).unwrap(), p);
        for n in 0..good.len() {
            assert!(decode(&good.expose()[..n]).is_err(), "{n}");
        }
        let mut long = good.expose().to_vec();
        long.push(0);
        assert!(decode(&long).is_err());
    }
}
