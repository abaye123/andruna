//! What has to be put back, on disk before the PC leaves its network, so
//! that a crash, a kill or a power cut does not leave the PC on an app's
//! network.
//!
//! One file, there only while a network is joined for an app. It holds the
//! adapter, the name of the profile to go back to and the names and SSID of
//! the temporary networks; no password. A lock file beside it says who may
//! act on it: sysd while it runs, else the watcher it started, or the next
//! sysd, whichever takes it first.

use std::fs::{File, OpenOptions};
use std::io::{self, Write as _};
use std::os::windows::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use crate::profile::{hex, is_ours};

const FILE: &str = "wifi-return.txt";
const LOCK: &str = "wifi-return.lock";
const HEAD: &str = "andruna wifi return 1";
/// The most temporary networks one entry names.
const MAX_TEMPORARY: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub adapter: String,
    /// The stored profile the adapter was on; `None` when it was on no
    /// network.
    pub back_to: Option<String>,
    /// The temporary networks since: profile name and SSID.
    pub temporary: Vec<(String, Vec<u8>)>,
}

/// What the file says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Read {
    /// Nothing to put back.
    None,
    Entry(Entry),
    /// It is there but cannot be understood: the way back is not known, only
    /// that there may be a temporary network.
    Damaged,
}

pub struct Journal {
    dir: PathBuf,
}

/// Held by who acts on the journal; ends with its process.
pub struct Lock(#[allow(dead_code)] File);

fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) || !s.is_ascii() {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

fn encode(e: &Entry) -> String {
    let mut t = format!("{HEAD}\nadapter {}\n", hex(e.adapter.as_bytes()));
    if let Some(p) = &e.back_to {
        t.push_str(&format!("back {}\n", hex(p.as_bytes())));
    }
    for (name, ssid) in &e.temporary {
        t.push_str(&format!(
            "temporary {} {}\n",
            hex(name.as_bytes()),
            hex(ssid)
        ));
    }
    t.push_str("end\n");
    t
}

fn decode(t: &str) -> Option<Entry> {
    let text = |h: &str| String::from_utf8(unhex(h)?).ok();
    let mut lines = t.lines();
    if lines.next()? != HEAD {
        return None;
    }
    let mut e = Entry {
        adapter: text(lines.next()?.strip_prefix("adapter ")?)?,
        back_to: None,
        temporary: Vec::new(),
    };
    for l in lines {
        if l == "end" {
            return (!e.temporary.is_empty()).then_some(e);
        }
        if let Some(p) = l.strip_prefix("back ") {
            if e.back_to.is_some() {
                return None;
            }
            e.back_to = Some(text(p)?);
        } else {
            let (name, ssid) = l.strip_prefix("temporary ")?.split_once(' ')?;
            let name = text(name)?;
            // Only Andruna's own profiles are ever deleted by it.
            if !is_ours(&name) || e.temporary.len() == MAX_TEMPORARY {
                return None;
            }
            e.temporary.push((name, unhex(ssid)?));
        }
    }
    // Cut short.
    None
}

impl Journal {
    /// `dir` is Andruna's `system` directory.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path(&self) -> PathBuf {
        self.dir.join(FILE)
    }

    /// Whether something has to be put back.
    pub fn exists(&self) -> bool {
        // One that cannot be looked at counts as there.
        self.path().try_exists().unwrap_or(true)
    }

    /// Takes the right to act on the journal; `None` while another process
    /// has it.
    pub fn lock(&self) -> io::Result<Option<Lock>> {
        std::fs::create_dir_all(&self.dir)?;
        match OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .open(self.dir.join(LOCK))
        {
            Ok(f) => Ok(Some(Lock(f))),
            // ERROR_SHARING_VIOLATION
            Err(e) if e.raw_os_error() == Some(32) => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn read(&self) -> io::Result<Read> {
        match std::fs::read(self.path()) {
            Ok(b) => Ok(std::str::from_utf8(&b)
                .ok()
                .and_then(decode)
                .map_or(Read::Damaged, Read::Entry)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Read::None),
            Err(e) => Err(e),
        }
    }

    /// Writes `e` through to the disk, in one step.
    pub fn write(&self, e: &Entry) -> io::Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        let tmp = self.dir.join(format!("{FILE}.new"));
        {
            let mut f = File::create(&tmp)?;
            f.write_all(encode(e).as_bytes())?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, self.path())
    }

    /// Everything is put back.
    pub fn clear(&self) -> io::Result<()> {
        match std::fs::remove_file(self.path()) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::tests::scratch;

    fn entry() -> Entry {
        Entry {
            adapter: "{A}".into(),
            back_to: Some("Home \u{5d1}\u{5d9}\u{5ea}\nnet".into()),
            temporary: vec![
                (crate::profile::new_name().unwrap(), b"Lamp 1\n".to_vec()),
                (crate::profile::new_name().unwrap(), vec![0xff, 0]),
            ],
        }
    }

    #[test]
    fn it_reads_what_it_wrote() {
        let j = Journal::new(scratch("journal"));
        assert_eq!(j.read().unwrap(), Read::None);
        assert!(!j.exists());
        for e in [
            entry(),
            Entry {
                back_to: None,
                ..entry()
            },
        ] {
            j.write(&e).unwrap();
            assert!(j.exists());
            assert_eq!(j.read().unwrap(), Read::Entry(e));
        }
        j.clear().unwrap();
        j.clear().unwrap();
        assert_eq!(j.read().unwrap(), Read::None);
    }

    #[test]
    fn a_damaged_file_is_never_taken_for_another() {
        let t = encode(&entry());
        for n in 0..t.len() - 1 {
            assert_eq!(decode(&t[..n]), None, "cut at {n}");
        }
        // A profile that is not Andruna's is not one to delete.
        let foreign = Entry {
            temporary: vec![("Home".into(), vec![1])],
            ..entry()
        };
        assert_eq!(decode(&encode(&foreign)), None);
        let j = Journal::new(scratch("journal-damaged"));
        std::fs::create_dir_all(j.dir()).unwrap();
        std::fs::write(j.path(), [0xff, 0xfe]).unwrap();
        assert_eq!(j.read().unwrap(), Read::Damaged);
    }

    #[test]
    fn one_at_a_time() {
        let j = Journal::new(scratch("journal-lock"));
        let l = j.lock().unwrap().unwrap();
        assert!(j.lock().unwrap().is_none());
        drop(l);
        assert!(j.lock().unwrap().is_some());
    }
}
