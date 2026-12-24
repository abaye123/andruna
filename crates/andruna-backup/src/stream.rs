//! The encrypted stream of a backup file.
//!
//! ```text
//! header (100 bytes, all numbers little-endian)
//!   0  magic "ANDRBKUP"
//!   8  u16 format version (1)
//!  10  u8  key derivation (1: Argon2id, version 0x13)
//!  11  u8  0
//!  12  u32 Argon2 memory, KiB
//!  16  u32 Argon2 passes
//!  20  u32 Argon2 lanes
//!  24  [32] salt
//!  56  [7] nonce prefix
//!  63  u8  0
//!  64  u32 bytes of a chunk (65536)
//!  68  [32] password check
//! chunks
//!   ciphertext (65536 bytes; the last chunk 0 to 65536), tag (16 bytes)
//! ```
//!
//! Argon2id of the password and the salt gives 64 bytes: the AES-256 key,
//! and the password check, which tells a wrong password from a damaged
//! file. A new salt gives every file its own key.
//!
//! The chunks are the STREAM construction with AES-256-GCM: the nonce is
//! the prefix, the chunk's number (u32, big-endian) and a byte that is 1
//! for the last chunk, so chunks cannot be reordered, left out, repeated
//! or cut off unnoticed. The whole header is each chunk's associated data.
//! Nothing of a chunk is used before its tag was checked.

use std::io::{Read, Write};

use andruna_keystore::cng;
use argon2::{Algorithm, Argon2, Block, Params, Version};
use zeroize::{Zeroize, Zeroizing};

use crate::{Error, Result, chosen};

const MAGIC: &[u8; 8] = b"ANDRBKUP";
const VERSION: u16 = 1;
const ARGON2ID: u8 = 1;
/// The bytes of the header.
pub const HEADER: usize = 100;
/// The plaintext of a chunk.
pub const CHUNK: usize = 64 * 1024;
const TAG: usize = 16;

/// The cost of making the key from the password.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Kdf {
    pub m_kib: u32,
    pub passes: u32,
    pub lanes: u32,
}

impl Kdf {
    /// What new files use: the second recommended choice of RFC 9106
    /// (64 MiB, 3 passes, 4 lanes).
    pub const DEFAULT: Self = Self {
        m_kib: 64 * 1024,
        passes: 3,
        lanes: 4,
    };

    /// The most a file may ask for: a changed file must not take the PC's
    /// memory or minutes of its time.
    const MAX: Self = Self {
        m_kib: 512 * 1024,
        passes: 10,
        lanes: 16,
    };

    fn within_bounds(&self) -> bool {
        self.m_kib <= Self::MAX.m_kib
            && self.passes <= Self::MAX.passes
            && self.lanes <= Self::MAX.lanes
    }
}

/// The key and the password check.
fn derive(password: &[u8], salt: &[u8], kdf: Kdf) -> Result<Zeroizing<[u8; 64]>> {
    let params = Params::new(kdf.m_kib, kdf.passes, kdf.lanes, Some(64))
        .map_err(|_| Error::Damaged("the key derivation's parameters are invalid".into()))?;
    let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, params.clone());
    let mut memory: Vec<Block> = Vec::new();
    memory
        .try_reserve_exact(params.block_count())
        .map_err(|_| Error::Data("not enough memory to make the key".into()))?;
    memory.resize(params.block_count(), Block::default());
    let mut out = Zeroizing::new([0u8; 64]);
    let made = argon.hash_password_into_with_memory(password, salt, &mut out[..], &mut memory);
    memory.iter_mut().for_each(Zeroize::zeroize);
    made.map_err(|_| Error::Data("the key could not be made".into()))?;
    Ok(out)
}

fn nonce(prefix: &[u8], number: u32, last: bool) -> [u8; 12] {
    let mut n = [0u8; 12];
    n[..7].copy_from_slice(prefix);
    n[7..11].copy_from_slice(&number.to_be_bytes());
    n[11] = u8::from(last);
    n
}

/// Whether two byte strings are equal, in a time that does not tell where
/// they differ.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// Encrypts what is written to it.
pub struct SealWriter<W: Write> {
    out: W,
    header: [u8; HEADER],
    key: Zeroizing<[u8; 32]>,
    number: u32,
    /// Plaintext of the chunk being filled.
    chunk: Zeroizing<Vec<u8>>,
    written: u64,
}

impl<W: Write> SealWriter<W> {
    pub fn new(mut out: W, password: &[u8], kdf: Kdf) -> Result<Self> {
        let mut header = [0u8; HEADER];
        header[..8].copy_from_slice(MAGIC);
        header[8..10].copy_from_slice(&VERSION.to_le_bytes());
        header[10] = ARGON2ID;
        header[12..16].copy_from_slice(&kdf.m_kib.to_le_bytes());
        header[16..20].copy_from_slice(&kdf.passes.to_le_bytes());
        header[20..24].copy_from_slice(&kdf.lanes.to_le_bytes());
        andruna_pkg::sys::random_bytes(&mut header[24..63])
            .map_err(|e| Error::Data(format!("no random numbers: {e}")))?;
        header[64..68].copy_from_slice(&(CHUNK as u32).to_le_bytes());
        let made = derive(password, &header[24..56], kdf)?;
        header[68..].copy_from_slice(&made[32..]);
        let mut key = Zeroizing::new([0u8; 32]);
        key.copy_from_slice(&made[..32]);
        out.write_all(&header).map_err(chosen)?;
        Ok(Self {
            out,
            header,
            key,
            number: 0,
            chunk: Zeroizing::new(Vec::with_capacity(CHUNK)),
            written: HEADER as u64,
        })
    }

    pub fn write(&mut self, mut data: &[u8]) -> Result<()> {
        while !data.is_empty() {
            if self.chunk.len() == CHUNK {
                self.seal(false)?;
            }
            let n = data.len().min(CHUNK - self.chunk.len());
            self.chunk.extend_from_slice(&data[..n]);
            data = &data[n..];
        }
        Ok(())
    }

    fn seal(&mut self, last: bool) -> Result<()> {
        let nonce = nonce(&self.header[56..63], self.number, last);
        let (sealed, tag) =
            cng::aes_gcm_encrypt(&self.key[..], &nonce, &self.header, &self.chunk, TAG)
                .map_err(|e| Error::Data(format!("encryption failed: {e:?}")))?;
        self.out.write_all(&sealed).map_err(chosen)?;
        self.out.write_all(&tag).map_err(chosen)?;
        self.written += (sealed.len() + tag.len()) as u64;
        self.chunk.zeroize();
        self.number = self
            .number
            .checked_add(1)
            .ok_or_else(|| Error::Data("too much for one backup".into()))?;
        Ok(())
    }

    /// Writes the last chunk; the file and its length.
    pub fn finish(mut self) -> Result<(W, u64)> {
        self.seal(true)?;
        Ok((self.out, self.written))
    }
}

/// Decrypts a stream a [`SealWriter`] wrote.
pub struct OpenReader<R: Read> {
    input: R,
    header: [u8; HEADER],
    key: Zeroizing<[u8; 32]>,
    number: u32,
    /// The next chunk as it is in the file; empty after the last.
    ahead: Vec<u8>,
    chunk: Zeroizing<Vec<u8>>,
    at: usize,
    read: u64,
}

/// Reads until `buf` is full or the file ends.
fn fill(input: &mut impl Read, buf: &mut [u8]) -> Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match input.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(r) => n += r,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(chosen(e)),
        }
    }
    Ok(n)
}

impl<R: Read> OpenReader<R> {
    pub fn new(mut input: R, password: &[u8]) -> Result<Self> {
        let mut header = [0u8; HEADER];
        let n = fill(&mut input, &mut header)?;
        if n < MAGIC.len() || header[..8] != *MAGIC {
            return Err(Error::NotABackup);
        }
        if n < HEADER {
            return Err(Error::Damaged("it ends in its header".into()));
        }
        if u16::from_le_bytes([header[8], header[9]]) > VERSION {
            return Err(Error::NewerFormat);
        }
        let kdf = Kdf {
            m_kib: le32(&header, 12),
            passes: le32(&header, 16),
            lanes: le32(&header, 20),
        };
        if header[8..12] != [VERSION as u8, 0, ARGON2ID, 0]
            || header[63] != 0
            || le32(&header, 64) != CHUNK as u32
            || !kdf.within_bounds()
        {
            return Err(Error::Damaged("its header is invalid".into()));
        }
        let made = derive(password, &header[24..56], kdf)?;
        if !same(&made[32..], &header[68..]) {
            return Err(Error::WrongPassword);
        }
        let mut key = Zeroizing::new([0u8; 32]);
        key.copy_from_slice(&made[..32]);
        let mut r = Self {
            input,
            header,
            key,
            number: 0,
            ahead: Vec::new(),
            chunk: Zeroizing::new(Vec::new()),
            at: 0,
            read: HEADER as u64,
        };
        r.look_ahead()?;
        if r.ahead.is_empty() {
            return Err(Error::Damaged("it ends after its header".into()));
        }
        Ok(r)
    }

    fn look_ahead(&mut self) -> Result<()> {
        self.ahead.resize(CHUNK + TAG, 0);
        let n = fill(&mut self.input, &mut self.ahead)?;
        self.ahead.truncate(n);
        self.read += n as u64;
        Ok(())
    }

    /// Decrypts the next chunk; false after the last.
    fn open(&mut self) -> Result<bool> {
        if self.ahead.is_empty() {
            return Ok(false);
        }
        let now = std::mem::take(&mut self.ahead);
        self.look_ahead()?;
        let last = self.ahead.is_empty();
        if now.len() < TAG || (last && now.len() == TAG && self.number > 0) {
            return Err(Error::Damaged("it is cut off".into()));
        }
        let (sealed, tag) = now.split_at(now.len() - TAG);
        let nonce = nonce(&self.header[56..63], self.number, last);
        self.chunk = Zeroizing::new(
            cng::aes_gcm_decrypt(&self.key[..], &nonce, &self.header, sealed, tag)
                .map_err(|_| Error::Damaged("a part of it was changed or is missing".into()))?,
        );
        self.at = 0;
        self.number = self
            .number
            .checked_add(1)
            .ok_or_else(|| Error::Damaged("it is too long".into()))?;
        Ok(true)
    }

    /// Reads up to `out.len()` bytes; 0 at the end of the stream.
    pub fn read(&mut self, out: &mut [u8]) -> Result<usize> {
        while self.at == self.chunk.len() {
            if !self.open()? {
                return Ok(0);
            }
        }
        let n = out.len().min(self.chunk.len() - self.at);
        out[..n].copy_from_slice(&self.chunk[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }

    pub fn read_exact(&mut self, out: &mut [u8]) -> Result<()> {
        let mut n = 0;
        while n < out.len() {
            match self.read(&mut out[n..])? {
                0 => return Err(Error::Damaged("its contents end too soon".into())),
                r => n += r,
            }
        }
        Ok(())
    }

    /// The bytes read of the file so far.
    pub fn position(&self) -> u64 {
        self.read
    }
}
