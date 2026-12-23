//! A value kept in one file encrypted with DPAPI for the Windows user
//! (ADR 0181, ADR 0245).
//!
//! The file is read once and the value kept in memory; every change writes
//! it again (a new file, then a rename) and its caller waits for that. Who
//! only reads does not wait (ADR 0206): the value in memory changes once
//! the file has. Nothing in it is ever written in plain text or logged.
//!
//! A file that cannot be decrypted (the profile moved to another PC or
//! user, a damaged file) is moved aside as `<name>-unreadable-<ms>.dat` and
//! the value starts empty. One that cannot be read now (another program
//! holds it) stays: who reads sees nothing, a change fails, and the next
//! use tries again, so that nothing replaces what was never read.

use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use andruna_ipc::account::{MAX_SECRET, Secret};

use crate::warn;

/// How a value is kept.
pub struct Form<T> {
    /// Binds the DPAPI blob to this use: another DPAPI blob of the user's
    /// cannot be swapped in.
    pub entropy: &'static [u8],
    pub encode: fn(&T) -> Secret,
    pub decode: fn(&[u8]) -> Result<T, String>,
}

/// The encrypted file and its value; no file for the default value.
pub struct SecretFile<T> {
    path: PathBuf,
    form: Form<T>,
    /// Held from reading the value for a change until the file and `loaded`
    /// have it: one change after another.
    changing: Mutex<()>,
    /// What the file has; held only to read or replace it.
    loaded: Mutex<Option<T>>,
}

impl<T: Clone + Default + PartialEq> SecretFile<T> {
    pub fn new(path: PathBuf, form: Form<T>) -> Self {
        Self {
            path,
            form,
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

    fn loaded(&self) -> MutexGuard<'_, Option<T>> {
        self.loaded.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The value in memory, read from the file the first time.
    fn value(&self) -> io::Result<MutexGuard<'_, Option<T>>> {
        let mut loaded = self.loaded();
        if loaded.is_none() {
            *loaded = Some(self.load()?);
        }
        Ok(loaded)
    }

    /// Fails while the file cannot be read; after it answered, [`Self::read`]
    /// has the file's value.
    pub fn ready(&self) -> io::Result<()> {
        self.value().map(drop)
    }

    /// Runs `f` on the value as the file has it; on the default value while
    /// the file cannot be read.
    pub fn read<R>(&self, f: impl FnOnce(&T) -> R) -> R {
        match self.value() {
            Ok(mut v) => f(v.get_or_insert_with(T::default)),
            Err(e) => {
                warn!("secret_file_not_read", file = self.name(), error = e);
                f(&T::default())
            }
        }
    }

    /// Runs `f` on the value to change it; when it returns true with its
    /// answer, the value is written. When that fails, the value stays as it
    /// was, as the file has it.
    pub fn with<R>(&self, f: impl FnOnce(&mut T) -> (R, bool)) -> io::Result<R> {
        let _one = self.changing();
        let mut value = self.value()?.clone().unwrap_or_default();
        let (out, changed) = f(&mut value);
        if changed {
            self.save(&value)?;
            *self.loaded() = Some(value);
        }
        Ok(out)
    }

    /// Forgets the value and deletes the file.
    pub fn clear(&self) -> io::Result<()> {
        let _one = self.changing();
        self.remove()?;
        *self.loaded() = Some(T::default());
        Ok(())
    }

    fn remove(&self) -> io::Result<()> {
        match std::fs::remove_file(&self.path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    fn name(&self) -> String {
        let n = self.path.file_name().unwrap_or_default();
        n.to_string_lossy().into_owned()
    }

    fn load(&self) -> io::Result<T> {
        let blob = match std::fs::read(&self.path) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(T::default()),
            Err(e) => return Err(e),
        };
        let plain = crate::sys::dpapi_unprotect(&blob, self.form.entropy).map(Secret::new);
        match plain
            .map_err(|e| e.to_string())
            .and_then(|p| (self.form.decode)(p.expose()))
        {
            Ok(v) => Ok(v),
            Err(reason) => {
                let ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or(0);
                let stem = self.path.file_stem().unwrap_or_default().to_string_lossy();
                let aside = self
                    .path
                    .with_file_name(format!("{stem}-unreadable-{ms}.dat"));
                warn!("secret_file_reset", file = self.name(), reason = reason);
                // Not moved: the next change would replace it.
                std::fs::rename(&self.path, &aside)?;
                Ok(T::default())
            }
        }
    }

    fn save(&self, value: &T) -> io::Result<()> {
        if *value == T::default() {
            return self.remove();
        }
        let plain = (self.form.encode)(value);
        let blob = crate::sys::dpapi_protect(plain.expose(), self.form.entropy)?;
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = self.path.with_extension("dat.new");
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(&blob)?;
        // On the disk before it takes the file's place: a power cut leaves
        // the old one or the new one.
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, &self.path)
    }
}

/// Writes the plain text: `u32` numbers, and `u32` length and bytes.
#[derive(Default)]
pub struct Writer(pub Vec<u8>);

impl Writer {
    pub fn u32(&mut self, n: u32) {
        self.0.extend_from_slice(&n.to_le_bytes());
    }

    pub fn bytes(&mut self, b: &[u8]) {
        self.u32(b.len() as u32);
        self.0.extend_from_slice(b);
    }

    /// The count of `v`, then `f` of each.
    pub fn list<I: ExactSizeIterator>(&mut self, v: I, mut f: impl FnMut(&mut Self, I::Item)) {
        self.u32(v.len() as u32);
        v.for_each(|i| f(self, i));
    }

    pub fn done(self) -> Secret {
        Secret::new(self.0)
    }
}

/// Reads what [`Writer`] wrote.
pub struct Reader<'a>(pub &'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        if self.0.len() < n {
            return Err("the file is truncated".into());
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }

    pub fn u32(&mut self) -> Result<u32, String> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn bytes(&mut self) -> Result<&'a [u8], String> {
        let n = self.u32()? as usize;
        if n > MAX_SECRET {
            return Err("a value in the file is too long".into());
        }
        self.take(n)
    }

    pub fn str(&mut self) -> Result<String, String> {
        String::from_utf8(self.bytes()?.to_vec()).map_err(|_| "invalid UTF-8".to_string())
    }

    pub fn secret(&mut self) -> Result<Secret, String> {
        Ok(Secret::new(self.bytes()?))
    }

    /// What `f` reads, as often as the count before says.
    pub fn list<T, C: FromIterator<T>>(
        &mut self,
        mut f: impl FnMut(&mut Self) -> Result<T, String>,
    ) -> Result<C, String> {
        let n = self.u32()? as usize;
        if n > self.0.len() / 4 {
            return Err("a count in the file is too large".into());
        }
        (0..n).map(|_| f(self)).collect()
    }

    pub fn end(&self) -> Result<(), String> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err("trailing bytes in the file".into())
        }
    }
}
