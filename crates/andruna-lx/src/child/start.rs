//! The start record: what a parent hands the `andruna-app --child`
//! process it created for `execve` (ADR 0225), over an inherited
//! anonymous pipe.
//!
//! Encoding: the magic `ALXC`, a `u32` version, then the fields in the
//! order of [`ChildStart`]: integers little-endian, byte strings as a
//! `u32` length and the bytes, UTF-16 strings as a `u32` count and the
//! units, lists as a `u32` count and the items.

/// `ALXC` (little-endian).
const MAGIC: u32 = 0x4358_4c41;
/// Version of the record; the parent and the child are the same build.
pub const VERSION: u32 = 3;
/// Upper bound of any count or length (a corrupt record is refused, not
/// allocated).
const MAX_ITEMS: u32 = 1 << 24;

/// How the child gets one descriptor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FdHow {
    /// A disk file: a handle duplicated into the child, with the `open`
    /// flags, the Linux path it was opened by and the file position (the
    /// child's description starts where the parent's is; they do not share
    /// it afterwards).
    File {
        handle: u64,
        flags: u32,
        path: Vec<u8>,
        pos: u64,
    },
    /// A pipe or character stream: a handle duplicated into the child.
    Stream { handle: u64, flags: u32 },
    /// Opened again by path in the child (`/dev/null`, a directory).
    Open { path: Vec<u8>, flags: u32 },
}

/// One descriptor of the child.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FdSpec {
    pub fd: i32,
    pub how: FdHow,
}

/// One mount: the Linux directory and its Windows directories (more than
/// one for a search mount), in `\\?\` form.
pub type MountSpec = (Vec<u8>, Vec<Vec<u16>>);

/// Everything the child process needs to run the program as the child of
/// this process.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChildStart {
    /// The program's Windows path.
    pub exe: Vec<u16>,
    /// Its Linux path.
    pub guest_exe: Vec<u8>,
    pub argv: Vec<Vec<u8>>,
    pub envp: Vec<Vec<u8>>,
    /// Working directory (Linux path).
    pub cwd: Vec<u8>,
    pub uid: u32,
    pub gid: u32,
    pub umask: u32,
    pub pgid: i32,
    pub sid: i32,
    /// Blocked signals of the calling thread.
    pub mask: u64,
    /// Signals set to `SIG_IGN` (bit `sig - 1`); caught ones are reset to
    /// the default by `execve`.
    pub ignored: u64,
    /// The app's target SDK (0: not set).
    pub target_sdk: i32,
    /// `/dev/andruna-handle` is enabled (ADR 0089).
    pub handles_enabled: bool,
    /// The app whose processes find each other's sockets by name
    /// ([`crate::socket::join`]); empty for none.
    pub sockets: Vec<u8>,
    /// All connections go through the user's proxy, which a program the app
    /// starts cannot use ([`crate::inet::through`]).
    pub through: bool,
    pub mounts: Vec<MountSpec>,
    pub properties: Vec<(Vec<u8>, Vec<u8>)>,
    /// The loader's library directories (Windows paths).
    pub search: Vec<Vec<u16>>,
    pub fds: Vec<FdSpec>,
}

struct W(Vec<u8>);

impl W {
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn i32(&mut self, v: i32) {
        self.u32(v as u32);
    }
    fn bytes(&mut self, b: &[u8]) {
        self.u32(b.len() as u32);
        self.0.extend_from_slice(b);
    }
    fn wide(&mut self, w: &[u16]) {
        self.u32(w.len() as u32);
        for u in w {
            self.0.extend_from_slice(&u.to_le_bytes());
        }
    }
    fn list<T>(&mut self, v: &[T], mut f: impl FnMut(&mut Self, &T)) {
        self.u32(v.len() as u32);
        for x in v {
            f(self, x);
        }
    }
}

/// A record that cannot be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Malformed;

struct R<'a>(&'a [u8]);

impl R<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8], Malformed> {
        if self.0.len() < n {
            return Err(Malformed);
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u32(&mut self) -> Result<u32, Malformed> {
        Ok(u32::from_le_bytes(
            self.take(4)?.try_into().map_err(|_| Malformed)?,
        ))
    }
    fn u64(&mut self) -> Result<u64, Malformed> {
        Ok(u64::from_le_bytes(
            self.take(8)?.try_into().map_err(|_| Malformed)?,
        ))
    }
    fn i32(&mut self) -> Result<i32, Malformed> {
        Ok(self.u32()? as i32)
    }
    fn count(&mut self) -> Result<usize, Malformed> {
        let n = self.u32()?;
        if n > MAX_ITEMS {
            return Err(Malformed);
        }
        Ok(n as usize)
    }
    fn bytes(&mut self) -> Result<Vec<u8>, Malformed> {
        let n = self.count()?;
        Ok(self.take(n)?.to_vec())
    }
    fn wide(&mut self) -> Result<Vec<u16>, Malformed> {
        let n = self.count()?;
        let b = self.take(n.checked_mul(2).ok_or(Malformed)?)?;
        Ok(b.chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect())
    }
    fn list<T>(
        &mut self,
        mut f: impl FnMut(&mut Self) -> Result<T, Malformed>,
    ) -> Result<Vec<T>, Malformed> {
        let n = self.count()?;
        let mut v = Vec::with_capacity(n.min(4096));
        for _ in 0..n {
            v.push(f(self)?);
        }
        Ok(v)
    }
}

impl ChildStart {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = W(Vec::new());
        w.u32(MAGIC);
        w.u32(VERSION);
        w.wide(&self.exe);
        w.bytes(&self.guest_exe);
        w.list(&self.argv, |w, a| w.bytes(a));
        w.list(&self.envp, |w, e| w.bytes(e));
        w.bytes(&self.cwd);
        w.u32(self.uid);
        w.u32(self.gid);
        w.u32(self.umask);
        w.i32(self.pgid);
        w.i32(self.sid);
        w.u64(self.mask);
        w.u64(self.ignored);
        w.i32(self.target_sdk);
        w.u32(u32::from(self.handles_enabled));
        w.bytes(&self.sockets);
        w.u32(u32::from(self.through));
        w.list(&self.mounts, |w, (l, dirs)| {
            w.bytes(l);
            w.list(dirs, |w, d| w.wide(d));
        });
        w.list(&self.properties, |w, (k, v)| {
            w.bytes(k);
            w.bytes(v);
        });
        w.list(&self.search, |w, d| w.wide(d));
        w.list(&self.fds, |w, f| {
            w.i32(f.fd);
            match &f.how {
                FdHow::File {
                    handle,
                    flags,
                    path,
                    pos,
                } => {
                    w.u32(1);
                    w.u64(*handle);
                    w.u32(*flags);
                    w.bytes(path);
                    w.u64(*pos);
                }
                FdHow::Stream { handle, flags } => {
                    w.u32(2);
                    w.u64(*handle);
                    w.u32(*flags);
                }
                FdHow::Open { path, flags } => {
                    w.u32(3);
                    w.bytes(path);
                    w.u32(*flags);
                }
            }
        });
        w.0
    }

    pub fn decode(b: &[u8]) -> Result<Self, Malformed> {
        let mut r = R(b);
        if r.u32()? != MAGIC || r.u32()? != VERSION {
            return Err(Malformed);
        }
        let s = ChildStart {
            exe: r.wide()?,
            guest_exe: r.bytes()?,
            argv: r.list(|r| r.bytes())?,
            envp: r.list(|r| r.bytes())?,
            cwd: r.bytes()?,
            uid: r.u32()?,
            gid: r.u32()?,
            umask: r.u32()?,
            pgid: r.i32()?,
            sid: r.i32()?,
            mask: r.u64()?,
            ignored: r.u64()?,
            target_sdk: r.i32()?,
            handles_enabled: r.u32()? != 0,
            sockets: r.bytes()?,
            through: r.u32()? != 0,
            mounts: r.list(|r| Ok((r.bytes()?, r.list(|r| r.wide())?)))?,
            properties: r.list(|r| Ok((r.bytes()?, r.bytes()?)))?,
            search: r.list(|r| r.wide())?,
            fds: r.list(|r| {
                let fd = r.i32()?;
                let how = match r.u32()? {
                    1 => FdHow::File {
                        handle: r.u64()?,
                        flags: r.u32()?,
                        path: r.bytes()?,
                        pos: r.u64()?,
                    },
                    2 => FdHow::Stream {
                        handle: r.u64()?,
                        flags: r.u32()?,
                    },
                    3 => FdHow::Open {
                        path: r.bytes()?,
                        flags: r.u32()?,
                    },
                    _ => return Err(Malformed),
                };
                Ok(FdSpec { fd, how })
            })?,
        };
        if !r.0.is_empty() {
            return Err(Malformed);
        }
        Ok(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> ChildStart {
        ChildStart {
            exe: "C:\\art\\system-bin\\getprop".encode_utf16().collect(),
            guest_exe: b"/system/bin/getprop".to_vec(),
            argv: vec![b"getprop".to_vec(), b"ro.build.version.sdk".to_vec()],
            envp: vec![b"PATH=/system/bin".to_vec()],
            cwd: b"/".to_vec(),
            uid: 10_057,
            gid: 10_057,
            umask: 0o077,
            pgid: 4242,
            sid: 4242,
            mask: 1 << 16,
            ignored: 1 << 12,
            target_sdk: 34,
            handles_enabled: false,
            sockets: b"org.example".to_vec(),
            through: true,
            mounts: vec![
                (b"/".to_vec(), vec!["\\\\?\\C:\\d".encode_utf16().collect()]),
                (
                    b"/system/lib64".to_vec(),
                    vec![
                        "\\\\?\\C:\\a".encode_utf16().collect(),
                        "\\\\?\\C:\\b".encode_utf16().collect(),
                    ],
                ),
            ],
            properties: vec![(b"servicemanager.ready".to_vec(), b"true".to_vec())],
            search: vec!["C:\\art\\lib64".encode_utf16().collect()],
            fds: vec![
                FdSpec {
                    fd: 0,
                    how: FdHow::Open {
                        path: b"/dev/null".to_vec(),
                        flags: 2,
                    },
                },
                FdSpec {
                    fd: 1,
                    how: FdHow::Stream {
                        handle: 0x1a4,
                        flags: 1,
                    },
                },
                FdSpec {
                    fd: 7,
                    how: FdHow::File {
                        handle: 0x2b0,
                        flags: 0o2,
                        path: b"/data/user/0/p/f".to_vec(),
                        pos: 4096,
                    },
                },
            ],
        }
    }

    #[test]
    fn round_trip() {
        let s = sample();
        assert_eq!(ChildStart::decode(&s.encode()), Ok(s));
        let d = ChildStart::default();
        assert_eq!(ChildStart::decode(&d.encode()), Ok(d));
    }

    #[test]
    fn damaged_records_are_refused() {
        let b = sample().encode();
        for n in [0, 4, 8, b.len() / 2, b.len() - 1] {
            assert_eq!(ChildStart::decode(&b[..n]), Err(Malformed), "{n}");
        }
        let mut extra = b.clone();
        extra.push(0);
        assert_eq!(ChildStart::decode(&extra), Err(Malformed));
        let mut version = b.clone();
        version[4] = 99;
        assert_eq!(ChildStart::decode(&version), Err(Malformed));
        // A huge count is refused before anything is allocated.
        let mut huge = b;
        huge[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(ChildStart::decode(&huge), Err(Malformed));
    }
}
