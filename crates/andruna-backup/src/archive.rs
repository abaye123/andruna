//! The contents of a backup, inside the encrypted stream.
//!
//! ```text
//! meta     u32 length, JSON ([`Meta`])
//! entries  u8 kind (1 directory, 2 file), u8 root, u16 length and path
//!          (UTF-8, names separated by `/`, empty for the root itself),
//!          u32 mode (0xFFFFFFFF: none), u64 time of the last change
//!          (FILETIME); a file: u64 size, then its bytes
//! end      u8 0, u64 files, u64 directories, u64 bytes
//! ```
//!
//! Nothing is compressed, so what a file unpacks to is never larger than
//! the file. The counts in [`Meta`], what follows it and the counts at the
//! end must all agree.

use std::io::{Read, Write};

use serde::{Deserialize, Serialize};

use crate::names::{MAX_DEPTH, MAX_PATH, is_safe};
use crate::stream::{CHUNK, OpenReader, SealWriter};
use crate::{Error, Result};

const END: u8 = 0;
const DIR: u8 = 1;
const FILE: u8 = 2;
const NO_MODE: u32 = u32::MAX;

/// The most files and directories.
pub const MAX_ENTRIES: u64 = 1_000_000;
/// The largest [`Meta`].
const MAX_META: usize = 4 << 20;
/// The most keystore keys listed in [`Meta`].
pub const MAX_KEYS: usize = 20_000;

/// What was saved.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Meta {
    pub package: String,
    pub version_code: u64,
    pub version_name: String,
    /// SHA-256 of the app's signers' certificates, as the package store has
    /// them.
    pub signers: Vec<String>,
    /// When, in milliseconds since 1970.
    pub created_ms: u64,
    /// A digest of each of the app's Android Keystore keys. The keys
    /// themselves cannot leave the PC. `None`: they could not be listed.
    pub keys: Option<Vec<String>>,
    pub files: u64,
    pub dirs: u64,
    pub bytes: u64,
}

/// A directory of the app's data whose files are saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Root {
    /// `/data/user/0/<package>`.
    Credential = 0,
    /// `/data/user_de/0/<package>`.
    Device = 1,
    /// `/sdcard`, the app's own shared storage.
    Shared = 2,
    /// The same under the fixed path `/storage/emulated/0`.
    Fixed = 3,
    /// The profile of the app's WebViews.
    WebView = 4,
}

impl Root {
    pub const ALL: [Self; 5] = [
        Self::Credential,
        Self::Device,
        Self::Shared,
        Self::Fixed,
        Self::WebView,
    ];

    /// The directory's names below the app's data directory.
    pub fn dir(self, package: &str) -> Vec<&str> {
        match self {
            Self::Credential => vec!["data", "user", "0", package],
            Self::Device => vec!["data", "user_de", "0", package],
            Self::Shared => vec!["sdcard"],
            Self::Fixed => vec!["storage", "emulated", "0"],
            Self::WebView => vec!["webview2"],
        }
    }
}

/// A file or directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub root: Root,
    /// Its names below the root; none for the root itself.
    pub path: Vec<String>,
    /// The Linux permissions, when the file has them.
    pub mode: Option<u32>,
    /// The time of the last change (FILETIME).
    pub modified: u64,
}

impl Entry {
    pub fn names(&self) -> Vec<&str> {
        self.path.iter().map(String::as_str).collect()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    pub files: u64,
    pub dirs: u64,
    pub bytes: u64,
}

impl Totals {
    pub fn of(meta: &Meta) -> Self {
        Self {
            files: meta.files,
            dirs: meta.dirs,
            bytes: meta.bytes,
        }
    }
}

pub struct ArchiveWriter<W: Write> {
    out: SealWriter<W>,
    want: Totals,
    now: Totals,
}

impl<W: Write> ArchiveWriter<W> {
    pub fn new(mut out: SealWriter<W>, meta: &Meta) -> Result<Self> {
        let json =
            serde_json::to_vec(meta).map_err(|e| Error::Data(format!("description: {e}")))?;
        if json.len() > MAX_META || meta.files.saturating_add(meta.dirs) > MAX_ENTRIES {
            return Err(Error::Data("too many files for one backup".into()));
        }
        out.write(&(json.len() as u32).to_le_bytes())?;
        out.write(&json)?;
        Ok(Self {
            out,
            want: Totals::of(meta),
            now: Totals::default(),
        })
    }

    fn entry(&mut self, kind: u8, e: &Entry) -> Result<()> {
        let path = e.path.join("/");
        if e.path.len() > MAX_DEPTH || path.len() > MAX_PATH || !e.path.iter().all(|n| is_safe(n)) {
            return Err(Error::Data(format!("the name `{path}` cannot be saved")));
        }
        self.out.write(&[kind, e.root as u8])?;
        self.out.write(&(path.len() as u16).to_le_bytes())?;
        self.out.write(path.as_bytes())?;
        self.out.write(&e.mode.unwrap_or(NO_MODE).to_le_bytes())?;
        self.out.write(&e.modified.to_le_bytes())
    }

    pub fn dir(&mut self, e: &Entry) -> Result<()> {
        self.now.dirs += 1;
        self.entry(DIR, e)
    }

    /// Writes a file with the `size` bytes of `content`, telling `written`
    /// about each part.
    pub fn file(
        &mut self,
        e: &Entry,
        size: u64,
        content: &mut impl Read,
        written: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<()> {
        self.now.files += 1;
        self.now.bytes += size;
        self.entry(FILE, e)?;
        self.out.write(&size.to_le_bytes())?;
        let changed = || Error::InUse(format!("`{}` changed while it was saved", e.path.join("/")));
        let mut buf = zeroize::Zeroizing::new(vec![0u8; CHUNK]);
        let mut left = size;
        while left > 0 {
            let want = left.min(CHUNK as u64) as usize;
            match content.read(&mut buf[..want]) {
                Ok(0) => return Err(changed()),
                Ok(n) => {
                    self.out.write(&buf[..n])?;
                    left -= n as u64;
                    written(n as u64)?;
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(err) => return Err(crate::data_error(e.path.join("/"))(err)),
            }
        }
        match content.read(&mut buf[..1]) {
            Ok(0) => Ok(()),
            _ => Err(changed()),
        }
    }

    /// Ends the backup; the output and its length.
    pub fn finish(mut self) -> Result<(W, u64)> {
        if self.now != self.want {
            return Err(Error::InUse("files changed while they were saved".into()));
        }
        self.out.write(&[END])?;
        for n in [self.now.files, self.now.dirs, self.now.bytes] {
            self.out.write(&n.to_le_bytes())?;
        }
        self.out.finish()
    }
}

/// The next thing in a backup.
#[derive(Debug, PartialEq, Eq)]
pub enum Record {
    Dir(Entry),
    /// Its bytes follow ([`ArchiveReader::content`]).
    File(Entry, u64),
    /// The backup is complete, and nothing follows.
    End(Totals),
}

pub struct ArchiveReader<R: Read> {
    input: OpenReader<R>,
    meta: Meta,
    now: Totals,
    /// Bytes of the present file that were not read yet.
    left: u64,
}

fn damaged<T>(m: &str) -> Result<T> {
    Err(Error::Damaged(m.into()))
}

impl<R: Read> ArchiveReader<R> {
    /// Reads what was saved. `length`: the file's.
    pub fn new(mut input: OpenReader<R>, length: u64) -> Result<Self> {
        let mut n = [0u8; 4];
        input.read_exact(&mut n)?;
        let n = u32::from_le_bytes(n) as usize;
        if n > MAX_META {
            return damaged("its description is too long");
        }
        let mut json = vec![0u8; n];
        input.read_exact(&mut json)?;
        let meta: Meta = serde_json::from_slice(&json)
            .map_err(|_| Error::Damaged("its description is invalid".into()))?;
        if meta.files.saturating_add(meta.dirs) > MAX_ENTRIES
            || meta.bytes > length
            || meta.keys.as_ref().is_some_and(|k| k.len() > MAX_KEYS)
        {
            return damaged("it says it holds more than it can");
        }
        Ok(Self {
            input,
            meta,
            now: Totals::default(),
            left: 0,
        })
    }

    pub fn meta(&self) -> &Meta {
        &self.meta
    }

    fn u64(&mut self) -> Result<u64> {
        let mut b = [0u8; 8];
        self.input.read_exact(&mut b)?;
        Ok(u64::from_le_bytes(b))
    }

    fn entry(&mut self) -> Result<Entry> {
        let mut head = [0u8; 3];
        self.input.read_exact(&mut head)?;
        let Some(root) = Root::ALL.into_iter().find(|r| *r as u8 == head[0]) else {
            return damaged("it has a file in an unknown place");
        };
        let n = usize::from(u16::from_le_bytes([head[1], head[2]]));
        if n > MAX_PATH {
            return damaged("a name in it is too long");
        }
        let mut path = vec![0u8; n];
        self.input.read_exact(&mut path)?;
        let Ok(path) = String::from_utf8(path) else {
            return damaged("a name in it is invalid");
        };
        let path: Vec<String> = if path.is_empty() {
            Vec::new()
        } else {
            path.split('/').map(str::to_string).collect()
        };
        if path.len() > MAX_DEPTH || !path.iter().all(|n| is_safe(n)) {
            return damaged("a name in it is not allowed");
        }
        let mut mode = [0u8; 4];
        self.input.read_exact(&mut mode)?;
        let mode = match u32::from_le_bytes(mode) {
            NO_MODE => None,
            m if m <= 0o777 => Some(m),
            _ => return damaged("a file in it has invalid permissions"),
        };
        let modified = self.u64()?;
        Ok(Entry {
            root,
            path,
            mode,
            modified,
        })
    }

    /// The next entry, after the present file's bytes were read.
    pub fn record(&mut self) -> Result<Record> {
        if self.left > 0 {
            return Err(Error::Data("a file was not read to its end".into()));
        }
        let mut kind = [0u8; 1];
        self.input.read_exact(&mut kind)?;
        let want = Totals::of(&self.meta);
        let record = match kind[0] {
            DIR => {
                self.now.dirs += 1;
                Record::Dir(self.entry()?)
            }
            FILE => {
                let e = self.entry()?;
                if e.path.is_empty() {
                    return damaged("a file in it has no name");
                }
                let size = self.u64()?;
                self.now.files += 1;
                self.now.bytes = self.now.bytes.saturating_add(size);
                self.left = size;
                Record::File(e, size)
            }
            END => {
                let end = Totals {
                    files: self.u64()?,
                    dirs: self.u64()?,
                    bytes: self.u64()?,
                };
                if end != self.now || end != want {
                    return damaged("files are missing in it");
                }
                if self.input.read(&mut [0u8; 1])? != 0 {
                    return damaged("something follows its end");
                }
                return Ok(Record::End(end));
            }
            _ => return damaged("its contents are invalid"),
        };
        if self.now.files > want.files || self.now.dirs > want.dirs || self.now.bytes > want.bytes {
            return damaged("it holds more than it says");
        }
        Ok(record)
    }

    /// Reads more of the present file; 0 at its end.
    pub fn content(&mut self, buf: &mut [u8]) -> Result<usize> {
        let n = (buf.len() as u64).min(self.left) as usize;
        if n == 0 {
            return Ok(0);
        }
        match self.input.read(&mut buf[..n])? {
            0 => damaged("a file in it is cut off"),
            r => {
                self.left -= r as u64;
                Ok(r)
            }
        }
    }

    /// The bytes read of the backup file so far.
    pub fn position(&self) -> u64 {
        self.input.position()
    }
}
