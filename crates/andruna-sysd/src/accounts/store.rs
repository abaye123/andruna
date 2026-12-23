//! What is kept for the accounts of apps (ADR 0245): `system\app-accounts.dat`,
//! a [`SecretFile`] apart from the Google account's.
//!
//! The plain text, inside the DPAPI blob ([`crate::secret_file::Writer`]):
//!
//! ```text
//! b"andruna-app-accounts 1\n"
//! list of accounts:
//!   str name, str type, str owner package, u32 owner uid,
//!   secret password, u32 flag and str previous name,
//!   list of (str key, secret value),
//!   list of (str token type, secret token),
//!   list of (str package, u32 uid, u32 visibility),
//!   list of (u32 uid, str token type)
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use andruna_ipc::account::{Account, Secret};

use crate::secret_file::{Form, Reader, SecretFile, Writer};

const MAGIC: &[u8] = b"andruna-app-accounts 1\n";

/// One account of an app and what is kept for it.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Entry {
    /// The package that owned the account's type when it was added, and its
    /// uid, which no other install ever gets.
    pub owner: String,
    pub uid: u32,
    pub password: Secret,
    pub previous_name: Option<String>,
    pub user_data: BTreeMap<String, Secret>,
    /// By token type.
    pub tokens: BTreeMap<String, Secret>,
    /// What was set for a package: its uid (0 for `AccountManager`'s
    /// `PACKAGE_NAME_KEY_LEGACY_*`) and the visibility.
    pub visibility: BTreeMap<String, (u32, u32)>,
    /// The token types the user lets a uid have.
    pub grants: BTreeSet<(u32, String)>,
}

impl std::fmt::Debug for Entry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Entry")
            .field("owner", &self.owner)
            .field("uid", &self.uid)
            .finish_non_exhaustive()
    }
}

impl Entry {
    /// About how many bytes it takes.
    pub fn size(&self) -> usize {
        let data = self.user_data.iter().map(|(k, v)| k.len() + v.len());
        let tokens = self.tokens.iter().map(|(k, v)| k.len() + v.len());
        self.password.len() + data.chain(tokens).sum::<usize>()
    }
}

pub type Entries = BTreeMap<Account, Entry>;

pub fn open(system_dir: &Path) -> SecretFile<Entries> {
    SecretFile::new(
        system_dir.join("app-accounts.dat"),
        Form {
            entropy: b"org.andruna.sysd.app-accounts",
            encode,
            decode,
        },
    )
}

/// The sync manager's state (ADR 0246), which names accounts:
/// `system\sync.dat`.
pub fn open_sync(system_dir: &Path) -> SecretFile<Vec<u8>> {
    SecretFile::new(
        system_dir.join("sync.dat"),
        Form {
            entropy: b"org.andruna.sysd.sync",
            encode: |b| Secret::new(b.clone()),
            decode: |b| Ok(b.to_vec()),
        },
    )
}

fn encode(entries: &Entries) -> Secret {
    let mut w = Writer(MAGIC.to_vec());
    w.list(entries.iter(), |w, (a, e)| {
        w.bytes(a.name.as_bytes());
        w.bytes(a.account_type.as_bytes());
        w.bytes(e.owner.as_bytes());
        w.u32(e.uid);
        w.bytes(e.password.expose());
        w.u32(u32::from(e.previous_name.is_some()));
        w.bytes(e.previous_name.as_deref().unwrap_or_default().as_bytes());
        for values in [&e.user_data, &e.tokens] {
            w.list(values.iter(), |w, (k, v)| {
                w.bytes(k.as_bytes());
                w.bytes(v.expose());
            });
        }
        w.list(e.visibility.iter(), |w, (p, (uid, v))| {
            w.bytes(p.as_bytes());
            w.u32(*uid);
            w.u32(*v);
        });
        w.list(e.grants.iter(), |w, (uid, t)| {
            w.u32(*uid);
            w.bytes(t.as_bytes());
        });
    });
    w.done()
}

fn decode(b: &[u8]) -> Result<Entries, String> {
    let Some(rest) = b.strip_prefix(MAGIC) else {
        return Err("not a file of this version".into());
    };
    let mut r = Reader(rest);
    let out = r.list(|r| {
        Ok((
            Account::new(r.str()?, r.str()?),
            Entry {
                owner: r.str()?,
                uid: r.u32()?,
                password: r.secret()?,
                previous_name: {
                    let some = r.u32()? != 0;
                    Some(r.str()?).filter(|_| some)
                },
                user_data: r.list(|r| Ok((r.str()?, r.secret()?)))?,
                tokens: r.list(|r| Ok((r.str()?, r.secret()?)))?,
                visibility: r.list(|r| Ok((r.str()?, (r.u32()?, r.u32()?))))?,
                grants: r.list(|r| Ok((r.u32()?, r.str()?)))?,
            },
        ))
    })?;
    r.end()?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_keeps_everything_encrypted() {
        let d = std::env::temp_dir().join(format!("andruna-app-accounts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let full = Entry {
            owner: "org.example.auth".into(),
            uid: 10_100,
            password: "made-up-password".into(),
            previous_name: Some("before".into()),
            user_data: [("k".to_string(), Secret::from("made-up-data"))].into(),
            tokens: [("read".to_string(), Secret::from("made-up-token"))].into(),
            visibility: [("org.example.other".to_string(), (10_101, 2))].into(),
            grants: [(10_101, "read".to_string())].into(),
        };
        let mut all = Entries::new();
        for n in 0..3 {
            let f = open(&d);
            assert_eq!(f.read(Entries::clone), all);
            let account = Account::new(format!("dana{n}"), "org.example.account");
            let e = if n == 1 {
                Entry::default()
            } else {
                full.clone()
            };
            all.insert(account.clone(), e.clone());
            f.with(|a| (a.insert(account, e), true)).unwrap();
            let raw = std::fs::read(f.path()).unwrap();
            for plain in ["made-up", "dana", "org.example"] {
                assert!(!raw.windows(plain.len()).any(|w| w == plain.as_bytes()));
            }
        }
        assert_eq!(open(&d).read(Entries::clone), all);
        assert!(!format!("{all:?}").contains("made-up"));
        let good = encode(&all);
        assert!(decode(&good.expose()[..good.len() - 1]).is_err());
        // Another file of ours is not taken for it.
        std::fs::copy(d.join("app-accounts.dat"), d.join("sync.dat")).unwrap();
        assert!(open_sync(&d).read(Vec::is_empty));
        let _ = std::fs::remove_dir_all(&d);
    }
}
