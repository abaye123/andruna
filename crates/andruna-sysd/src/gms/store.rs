//! The account store (ADR 0181): the Google account, its master token,
//! its user data and the scoped tokens issued for apps, in one file
//! encrypted with DPAPI for the Windows user (`system\accounts.dat`).
//!
//! The file is a [`SecretFile`]. One that cannot be decrypted is moved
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

use andruna_ipc::account::{Account, Secret};

use crate::secret_file::{Form, Reader, SecretFile, Writer};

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
pub struct AccountStore(SecretFile<BTreeMap<Account, Entry>>);

impl AccountStore {
    /// The store in `system_dir` (`system\accounts.dat`).
    pub fn new(system_dir: &Path) -> Self {
        Self::at(system_dir.join("accounts.dat"))
    }

    pub fn at(path: PathBuf) -> Self {
        Self(SecretFile::new(
            path,
            Form {
                entropy: ENTROPY,
                encode,
                decode,
            },
        ))
    }

    pub fn path(&self) -> &Path {
        self.0.path()
    }

    /// [`SecretFile::ready`].
    pub fn ready(&self) -> std::io::Result<()> {
        self.0.ready()
    }

    /// [`SecretFile::read`].
    pub fn read<T>(&self, f: impl FnOnce(&BTreeMap<Account, Entry>) -> T) -> T {
        self.0.read(f)
    }

    /// [`SecretFile::with`].
    pub fn with<T>(
        &self,
        f: impl FnOnce(&mut BTreeMap<Account, Entry>) -> (T, bool),
    ) -> io::Result<T> {
        self.0.with(f)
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
        self.0.clear()
    }
}

fn encode(accounts: &BTreeMap<Account, Entry>) -> Secret {
    let mut w = Writer(MAGIC.to_vec());
    w.list(accounts.iter(), |w, (a, e)| {
        w.bytes(a.name.as_bytes());
        w.bytes(a.account_type.as_bytes());
        w.bytes(e.password.expose());
        w.list(e.user_data.iter(), |w, (k, v)| {
            w.bytes(k.as_bytes());
            w.bytes(v.expose());
        });
        w.list(e.tokens.iter(), |w, ((pkg, ty), v)| {
            w.bytes(pkg.as_bytes());
            w.bytes(ty.as_bytes());
            w.bytes(v.expose());
        });
    });
    w.done()
}

fn decode(b: &[u8]) -> Result<BTreeMap<Account, Entry>, String> {
    let Some(rest) = b.strip_prefix(MAGIC) else {
        return Err("not an account file of this version".into());
    };
    let mut r = Reader(rest);
    let out = r.list(|r| {
        Ok((
            Account::new(r.str()?, r.str()?),
            Entry {
                password: r.secret()?,
                user_data: r.list(|r| Ok((r.str()?, r.secret()?)))?,
                tokens: r.list(|r| Ok(((r.str()?, r.str()?), r.secret()?)))?,
            },
        ))
    })?;
    r.end()?;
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

    /// The plain text of a file the first release with accounts wrote.
    const OLD: &[u8] = b"andruna-accounts 1\n\x01\0\0\0\
        \x10\0\0\0user@example.org\x0a\0\0\0com.google\x07\0\0\0made-up\
        \x01\0\0\0\x02\0\0\0id\x01\0\0\x007\
        \x02\0\0\0\x03\0\0\0a.b\x05\0\0\0email\x04\0\0\0ya29\
        \x03\0\0\0a.c\x13\0\0\0org.andruna.visible\x01\0\0\x001";

    #[test]
    fn a_file_of_an_earlier_release_is_read() {
        let d = dir("old");
        std::fs::create_dir_all(&d).unwrap();
        let s = AccountStore::new(&d);
        let blob = crate::sys::dpapi_protect(OLD, b"org.andruna.sysd.accounts").unwrap();
        std::fs::write(s.path(), blob).unwrap();
        s.read(|a| {
            assert_eq!(a.len(), 1);
            let e = &a[&Account::new("user@example.org", "com.google")];
            assert_eq!(e.password.expose(), b"made-up");
            assert_eq!(e.user_data["id"].expose(), b"7");
            let token = &e.tokens[&("a.b".to_string(), "email".to_string())];
            assert_eq!(token.expose(), b"ya29");
            assert!(e.visible_to("a.c") && !e.visible_to("a.b"));
            // It is written as it was read.
            assert_eq!(encode(a).expose(), OLD);
        });
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_file_that_cannot_be_read_now_is_not_replaced() {
        use std::os::windows::fs::OpenOptionsExt;
        let d = dir("held");
        sample(&AccountStore::new(&d));
        let s = AccountStore::new(&d);
        // Another program has the file and shares nothing.
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(s.path())
            .unwrap();
        assert!(s.accounts().is_empty());
        assert!(s.with(|a| (a.clear(), true)).is_err());
        drop(held);
        assert_eq!(s.accounts().len(), 1);
        let _ = std::fs::remove_dir_all(&d);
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
