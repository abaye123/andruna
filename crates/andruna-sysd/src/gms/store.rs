//! The account store (ADR 0181): the Google account, its master token,
//! its user data and the scoped tokens issued for apps, in one file
//! encrypted with DPAPI for the Windows user (`system\accounts.dat`).
//!
//! The file is read once and kept in memory; every change writes it again
//! (a new file, then a rename) and its caller waits for that. Who only reads
//! does not wait (ADR 0206): the accounts in memory change once the file
//! has. Nothing in it is ever written in plain
//! text, logged or returned by `Debug`. A file that cannot be decrypted
//! (the profile moved to another PC or user, a damaged file) is moved
//! aside as `accounts-unreadable-<ms>.dat` and the store starts empty: the
//! user signs in again, as after a reset.
//!
//! The plain text, inside the DPAPI blob:
//!
//! ```text
//! b"andruna-accounts 1\n"
//! u32 count, then per account:
//!   str name, str type, secret password,
//!   u32 count of (str key, secret value),
//!   u32 count of (str package, str token type, secret token)
//! ```
//!
//! `str` and `secret` are `u32` length and bytes.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use andruna_ipc::account::{Account, MAX_SECRET, Secret};

use crate::warn;

const MAGIC: &[u8] = b"andruna-accounts 1\n";

/// Binds the DPAPI blob to this use: another DPAPI blob of the user's
/// cannot be swapped in.
const ENTROPY: &[u8] = b"org.andruna.sysd.accounts";

/// One account and what is kept for it.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Entry {
    /// The account's password; for a Google account, the master token.
    pub password: Secret,
    pub user_data: BTreeMap<String, Secret>,
    /// Scoped tokens by (package, token type).
    pub tokens: BTreeMap<(String, String), Secret>,
}

/// microG keeps the end of a scoped token's life as user data of the
/// account, under this prefix and the token type: seconds since 1970.
const EXPIRY: &str = "EXP.";

/// An app the user chose the account for (ADR 0238) has a token of this
/// type, which no app reads or writes as one: `1`.
pub const VISIBLE: &str = "org.andruna.visible";

impl Entry {
    /// Whether the user chose the account for `package`.
    pub fn visible_to(&self, package: &str) -> bool {
        self.tokens
            .contains_key(&(package.to_string(), VISIBLE.to_string()))
    }

    pub fn show_to(&mut self, package: &str) {
        self.tokens
            .insert((package.to_string(), VISIBLE.to_string()), "1".into());
    }

    /// Whether the token of `token_type` ended at `now` (seconds since
    /// 1970). One without a kept (or readable) end has none.
    fn expired(&self, token_type: &str, now: u64) -> bool {
        self.user_data
            .get(&format!("{EXPIRY}{token_type}"))
            .and_then(|v| std::str::from_utf8(v.expose()).ok()?.trim().parse().ok())
            .is_some_and(|end: u64| end <= now)
    }

    /// Keeps a new token. The end kept for the one it replaces goes with
    /// it: microG writes the new one's end right after.
    pub fn set_token(&mut self, package: String, token_type: String, token: Secret) {
        self.user_data.remove(&format!("{EXPIRY}{token_type}"));
        self.tokens.insert((package, token_type), token);
    }

    pub fn any_expired(&self, now: u64) -> bool {
        self.tokens.keys().any(|(_, t)| self.expired(t, now))
    }

    /// Forgets the tokens that ended. Returns whether there were any.
    pub fn drop_expired(&mut self, now: u64) -> bool {
        let gone: Vec<(String, String)> = self
            .tokens
            .keys()
            .filter(|(_, t)| self.expired(t, now))
            .cloned()
            .collect();
        for k in &gone {
            self.tokens.remove(k);
        }
        !gone.is_empty()
    }
}

impl std::fmt::Debug for Entry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Entry")
            .field("user_data_keys", &self.user_data.keys().collect::<Vec<_>>())
            .field("tokens", &self.tokens.len())
            .finish_non_exhaustive()
    }
}

/// The encrypted file and its contents.
pub struct AccountStore {
    path: PathBuf,
    /// Held from reading the accounts for a change until the file and
    /// `loaded` have it: one change after another.
    changing: Mutex<()>,
    /// What the file has; held only to read or replace it.
    loaded: Mutex<Option<BTreeMap<Account, Entry>>>,
}

impl AccountStore {
    /// The store in `system_dir` (`system\accounts.dat`).
    pub fn new(system_dir: &Path) -> Self {
        Self::at(system_dir.join("accounts.dat"))
    }

    pub fn at(path: PathBuf) -> Self {
        Self {
            path,
            changing: Mutex::new(()),
            loaded: Mutex::new(None),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn changing(&self) -> MutexGuard<'_, ()> {
        self.changing.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn loaded(&self) -> MutexGuard<'_, Option<BTreeMap<Account, Entry>>> {
        self.loaded.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Runs `f` on the accounts as the file has them.
    pub fn read<T>(&self, f: impl FnOnce(&BTreeMap<Account, Entry>) -> T) -> T {
        f(self.loaded().get_or_insert_with(|| self.load()))
    }

    /// Runs `f` on the accounts to change them; when it returns true with
    /// its answer, they are written. When that fails, the accounts stay as
    /// they were, as the file has them.
    pub fn with<T>(
        &self,
        f: impl FnOnce(&mut BTreeMap<Account, Entry>) -> (T, bool),
    ) -> io::Result<T> {
        let _one = self.changing();
        let mut accounts = self.read(BTreeMap::clone);
        let (out, changed) = f(&mut accounts);
        if changed {
            self.save(&accounts)?;
            *self.loaded() = Some(accounts);
        }
        Ok(out)
    }

    /// The accounts kept, sorted.
    pub fn accounts(&self) -> Vec<Account> {
        self.read(|a| a.keys().cloned().collect())
    }

    /// Forgets what is kept for an uninstalled package: its tokens, and
    /// that it sees an account.
    pub fn forget_package(&self, package: &str) -> io::Result<()> {
        self.with(|a| {
            let mut n = 0;
            for e in a.values_mut() {
                let before = e.tokens.len();
                e.tokens.retain(|(p, _), _| p != package);
                n += before - e.tokens.len();
            }
            ((), n > 0)
        })
    }

    /// Forgets every account and deletes the file.
    pub fn clear(&self) -> io::Result<()> {
        let _one = self.changing();
        match std::fs::remove_file(&self.path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        *self.loaded() = Some(BTreeMap::new());
        Ok(())
    }

    fn load(&self) -> BTreeMap<Account, Entry> {
        let blob = match std::fs::read(&self.path) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return BTreeMap::new(),
            Err(e) => {
                warn!("accounts_unreadable", error = e);
                return BTreeMap::new();
            }
        };
        let plain = crate::sys::dpapi_unprotect(&blob, ENTROPY).map(Secret::new);
        match plain
            .map_err(|e| e.to_string())
            .and_then(|p| decode(p.expose()))
        {
            Ok(a) => a,
            Err(reason) => {
                let ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or(0);
                let aside = self
                    .path
                    .with_file_name(format!("accounts-unreadable-{ms}.dat"));
                let moved = std::fs::rename(&self.path, &aside).is_ok();
                warn!("accounts_reset", reason = reason, moved_aside = moved);
                BTreeMap::new()
            }
        }
    }

    fn save(&self, accounts: &BTreeMap<Account, Entry>) -> io::Result<()> {
        if accounts.is_empty() {
            return match std::fs::remove_file(&self.path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        let plain = encode(accounts);
        let blob = crate::sys::dpapi_protect(plain.expose(), ENTROPY)?;
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = self.path.with_extension("dat.new");
        std::fs::write(&tmp, &blob)?;
        std::fs::rename(&tmp, &self.path)
    }
}

fn put(out: &mut Vec<u8>, b: &[u8]) {
    out.extend_from_slice(&(b.len() as u32).to_le_bytes());
    out.extend_from_slice(b);
}

fn encode(accounts: &BTreeMap<Account, Entry>) -> Secret {
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(&(accounts.len() as u32).to_le_bytes());
    for (a, e) in accounts {
        put(&mut out, a.name.as_bytes());
        put(&mut out, a.account_type.as_bytes());
        put(&mut out, e.password.expose());
        out.extend_from_slice(&(e.user_data.len() as u32).to_le_bytes());
        for (k, v) in &e.user_data {
            put(&mut out, k.as_bytes());
            put(&mut out, v.expose());
        }
        out.extend_from_slice(&(e.tokens.len() as u32).to_le_bytes());
        for ((pkg, ty), v) in &e.tokens {
            put(&mut out, pkg.as_bytes());
            put(&mut out, ty.as_bytes());
            put(&mut out, v.expose());
        }
    }
    Secret::new(out)
}

struct R<'a>(&'a [u8]);

impl<'a> R<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        if self.0.len() < n {
            return Err("the account file is truncated".into());
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u32(&mut self) -> Result<usize, String> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
    }
    fn bytes(&mut self) -> Result<&'a [u8], String> {
        let n = self.u32()?;
        if n > MAX_SECRET {
            return Err("a value in the account file is too long".into());
        }
        self.take(n)
    }
    fn str(&mut self) -> Result<String, String> {
        String::from_utf8(self.bytes()?.to_vec()).map_err(|_| "invalid UTF-8".to_string())
    }
    fn secret(&mut self) -> Result<Secret, String> {
        Ok(Secret::new(self.bytes()?))
    }
    fn count(&mut self) -> Result<usize, String> {
        let n = self.u32()?;
        if n > self.0.len() / 4 {
            return Err("a count in the account file is too large".into());
        }
        Ok(n)
    }
}

fn decode(b: &[u8]) -> Result<BTreeMap<Account, Entry>, String> {
    let Some(rest) = b.strip_prefix(MAGIC) else {
        return Err("not an account file of this version".into());
    };
    let mut r = R(rest);
    let mut out = BTreeMap::new();
    for _ in 0..r.count()? {
        let account = Account::new(r.str()?, r.str()?);
        let mut e = Entry {
            password: r.secret()?,
            ..Default::default()
        };
        for _ in 0..r.count()? {
            let k = r.str()?;
            e.user_data.insert(k, r.secret()?);
        }
        for _ in 0..r.count()? {
            let pkg = r.str()?;
            let ty = r.str()?;
            e.tokens.insert((pkg, ty), r.secret()?);
        }
        out.insert(account, e);
    }
    if !r.0.is_empty() {
        return Err("trailing bytes in the account file".into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("andruna-accounts-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    const TOKEN: &str = "aas_et/MADE-UP-MASTER-TOKEN-NOT-REAL-0123456789";

    fn sample(s: &AccountStore) {
        s.with(|a| {
            let mut e = Entry {
                password: Secret::from(TOKEN),
                ..Default::default()
            };
            e.user_data
                .insert("GoogleUserId".into(), Secret::from("made-up-id"));
            e.tokens.insert(
                ("com.example.a".into(), "oauth2:email".into()),
                Secret::from("ya29.MADE-UP-SCOPED"),
            );
            a.insert(Account::new("user@example.org", "com.google"), e);
            ((), true)
        })
        .unwrap();
    }

    #[test]
    fn the_file_is_encrypted_and_reads_back() {
        let d = dir("roundtrip");
        let s = AccountStore::new(&d);
        sample(&s);
        let raw = std::fs::read(s.path()).unwrap();
        let plains: [&[u8]; 3] = [
            TOKEN.as_bytes(),
            b"ya29.MADE-UP-SCOPED",
            b"user@example.org",
        ];
        for plain in plains {
            assert!(
                !raw.windows(plain.len()).any(|w| w == plain),
                "the file shows a value in plain text"
            );
        }
        // A new store (sysd started again) decrypts it.
        let again = AccountStore::new(&d);
        let (pw, tok) = again.read(|a| {
            let e = &a[&Account::new("user@example.org", "com.google")];
            let tok = e.tokens[&("com.example.a".to_string(), "oauth2:email".to_string())].clone();
            (e.password.clone(), tok)
        });
        assert_eq!(pw.expose(), TOKEN.as_bytes());
        assert_eq!(tok.expose(), b"ya29.MADE-UP-SCOPED");
        let shown = format!("{:?}", again.read(BTreeMap::clone));
        assert!(!shown.contains("MADE-UP"), "{shown}");
        again.clear().unwrap();
        assert!(!s.path().exists());
        assert!(AccountStore::new(&d).accounts().is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_file_that_cannot_be_decrypted_is_moved_aside() {
        let d = dir("damaged");
        let s = AccountStore::new(&d);
        sample(&s);
        let mut raw = std::fs::read(s.path()).unwrap();
        let n = raw.len();
        raw[n - 1] ^= 0x5a;
        std::fs::write(s.path(), &raw).unwrap();
        let again = AccountStore::new(&d);
        assert!(again.accounts().is_empty());
        assert!(!again.path().exists());
        let aside = std::fs::read_dir(&d)
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("accounts-unreadable-")
            })
            .count();
        assert_eq!(aside, 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn decoding_refuses_damaged_plain_text() {
        let mut a = BTreeMap::new();
        a.insert(
            Account::new("n@example.org", "com.google"),
            Entry::default(),
        );
        let good = encode(&a);
        assert_eq!(decode(good.expose()).unwrap(), a);
        assert!(decode(&good.expose()[..good.len() - 1]).is_err());
        assert!(decode(b"other").is_err());
        let mut long = good.expose().to_vec();
        long.push(0);
        assert!(decode(&long).is_err());
    }

    #[test]
    fn readers_do_not_wait_for_the_disk_and_a_failed_change_is_undone() {
        use std::os::windows::fs::OpenOptionsExt;
        use std::time::{Duration, Instant};

        use andruna_pkg::testkit::disk::HeldFile;

        let d = dir("slow");
        let s = AccountStore::new(&d);
        sample(&s);
        let one = Account::new("user@example.org", "com.google");
        let set = |k: &str| {
            s.with(|a| {
                let e = a.get_mut(&one).unwrap();
                e.user_data.insert(k.into(), Secret::from("made-up"));
                (e.user_data.len(), true)
            })
        };
        let keys = |s: &AccountStore| s.read(|a| a[&one].user_data.len());
        let held = HeldFile::hold(s.path()).unwrap();
        std::thread::scope(|t| {
            let first = t.spawn(|| set("a").unwrap());
            assert!(held.wait_asked(Duration::from_secs(60)));
            let second = t.spawn(|| set("b").unwrap());
            std::thread::sleep(Duration::from_millis(100));
            let at = Instant::now();
            assert_eq!(s.accounts().len(), 1);
            assert_eq!(keys(&s), 1);
            assert!(at.elapsed() < Duration::from_secs(5));
            // Who changes them waits, one after another.
            assert!(!first.is_finished() && !second.is_finished());
            drop(held);
            let mut n = [first.join().unwrap(), second.join().unwrap()];
            n.sort();
            assert_eq!(n, [2, 3]);
        });
        assert_eq!(keys(&s), 3);
        assert_eq!(keys(&AccountStore::new(&d)), 3);

        // Shared for reading only: nobody can replace or delete it.
        const FILE_SHARE_READ: u32 = 1;
        let open = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(s.path())
            .unwrap();
        assert!(set("c").is_err());
        assert!(s.clear().is_err());
        assert_eq!(keys(&s), 3);
        drop(open);
        assert_eq!(set("c").unwrap(), 4);
        assert_eq!(keys(&AccountStore::new(&d)), 4);
        let _ = std::fs::remove_dir_all(&d);
    }
}
