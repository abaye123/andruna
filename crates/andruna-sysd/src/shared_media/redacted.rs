//! Copies of pictures and videos without the place they were taken, for
//! apps that may not know it ([`andruna_media::filelocation`]).
//!
//! Android's file system leaves the bytes out while an app reads. Here an
//! app reads with a handle of Windows, so it gets one of a copy: made for
//! this one open, and gone when the last handle to it is closed, also when
//! sysd ends.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, Seek, SeekFrom, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use andruna_media::filelocation::{self, Cut, Fill};

use crate::documents::SHARE_ALL;

/// `FILE_FLAG_DELETE_ON_CLOSE`; `FILE_ATTRIBUTE_TEMPORARY`: kept in memory
/// where there is room.
const DELETE_ON_CLOSE: u32 = 0x0400_0000;
const TEMPORARY: u32 = 0x100;
/// What stays free on the drive.
const KEEP_FREE: u64 = 512 << 20;

/// The bytes of `f` that say where it was made; `f` is at its start again.
pub fn find(f: &mut File) -> io::Result<Vec<Cut>> {
    let cuts = filelocation::find(&mut BufReader::with_capacity(4096, &mut *f))?;
    f.seek(SeekFrom::Start(0))?;
    Ok(cuts)
}

pub struct Copies {
    dir: PathBuf,
    next: AtomicU64,
}

impl Copies {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            next: AtomicU64::new(0),
        }
    }

    /// A copy of `f` to read, without the place; its size.
    pub fn make(&self, mut f: File) -> io::Result<(File, u64)> {
        let md = f.metadata()?;
        fs::create_dir_all(&self.dir)?;
        if crate::sys::disk_free(&self.dir)? < md.len().saturating_add(KEEP_FREE) {
            return Err(io::Error::new(
                io::ErrorKind::StorageFull,
                "no room for a copy without the place it was taken",
            ));
        }
        let n = self.next.fetch_add(1, Ordering::Relaxed);
        let path = self.dir.join(format!("{}-{n}", std::process::id()));
        let mut copy = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .share_mode(SHARE_ALL)
            .attributes(TEMPORARY)
            .custom_flags(DELETE_ON_CLOSE)
            .open(&path)?;
        let size = io::copy(&mut f, &mut copy)?;
        // Of the copy: the file may have changed since it was looked at.
        for c in find(&mut copy)? {
            copy.seek(SeekFrom::Start(c.at))?;
            match c.fill {
                Fill::Free => copy.write_all(b"free")?,
                Fill::Zero => fill(&mut copy, 0, c.len)?,
                Fill::Space => fill(&mut copy, b' ', c.len)?,
            }
        }
        copy.set_modified(md.modified()?)?;
        // The app's own handle, which does not write.
        let read = OpenOptions::new()
            .read(true)
            .share_mode(SHARE_ALL)
            .open(&path)?;
        Ok((read, size))
    }
}

fn fill(f: &mut File, byte: u8, mut n: u64) -> io::Result<()> {
    let block = [byte; 4096];
    while n > 0 {
        let part = n.min(block.len() as u64);
        f.write_all(&block[..part as usize])?;
        n -= part;
    }
    Ok(())
}
