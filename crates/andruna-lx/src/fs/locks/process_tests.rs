use super::*;
use crate::fd::FDS;
use crate::fs::tests::test_dir;
use crate::fs::{close, openat};
use crate::linux::fcntl::*;

fn open(p: &str, flags: u32) -> i32 {
    openat(AT_FDCWD, p.as_bytes(), flags | O_CREAT, 0o644).unwrap()
}

/// A `struct flock` as the tests read it.
#[derive(Clone, Copy, Debug)]
struct L {
    l_type: i16,
    l_start: i64,
    l_len: i64,
    l_pid: i32,
}

fn lk(fd: i32, cmd: i32, ty: i16, start: i64, len: i64) -> SysResult<L> {
    let mut b = Flock {
        kind: ty,
        whence: SEEK_SET as i16,
        start,
        len,
        pid: 0,
    }
    .to_bytes();
    FDS.fcntl(fd, cmd, b.as_mut_ptr() as u64)?;
    let f = Flock::from_bytes(&b);
    Ok(L {
        l_type: f.kind,
        l_start: f.start,
        l_len: f.len,
        l_pid: f.pid,
    })
}

/// The Windows path of a test file, for a handle that stands for another
/// process (Windows locks conflict between handles as between processes).
fn windows_path(linux: &str) -> std::path::PathBuf {
    // `test_dir` mounts this directory as `/`.
    std::env::temp_dir()
        .join(format!("andruna-lx-test-{}", std::process::id()))
        .join(linux.trim_start_matches('/'))
}

#[test]
fn posix_locks_belong_to_the_process_and_ofd_locks_to_the_description() {
    let d = test_dir("locks-owners");
    let p = format!("{d}/db");
    let a = open(&p, O_RDWR);
    let b = open(&p, O_RDWR);
    // POSIX locks of one process never conflict.
    lk(a, F_SETLK, F_WRLCK, 0, 100).unwrap();
    lk(b, F_SETLK, F_WRLCK, 50, 100).unwrap();
    assert_eq!(lk(b, F_GETLK, F_WRLCK, 0, 0).unwrap().l_type, F_UNLCK);
    // An OFD lock conflicts with them, also in the same process.
    assert_eq!(
        lk(b, F_OFD_SETLK, F_RDLCK, 10, 1).unwrap_err(),
        Errno::EAGAIN
    );
    let g = lk(b, F_OFD_GETLK, F_RDLCK, 10, 1).unwrap();
    assert_eq!((g.l_type, g.l_start, g.l_len), (F_WRLCK, 0, 150));
    assert_eq!(g.l_pid, crate::process::getpid());
    // Two descriptions' OFD locks conflict; a duplicate shares its own.
    lk(a, F_SETLK, F_UNLCK, 0, 0).unwrap();
    lk(a, F_OFD_SETLK, F_WRLCK, 0, 10).unwrap();
    assert_eq!(
        lk(b, F_OFD_SETLK, F_RDLCK, 5, 1).unwrap_err(),
        Errno::EAGAIN
    );
    let a2 = FDS.dup_min(a, 0, false).unwrap();
    lk(a2, F_OFD_SETLK, F_RDLCK, 5, 1).unwrap();
    // OFD GETLK reports l_pid -1.
    assert_eq!(lk(b, F_OFD_GETLK, F_WRLCK, 0, 1).unwrap().l_pid, -1);
    // The description's lock goes with its last descriptor.
    close(a).unwrap();
    assert_eq!(
        lk(b, F_OFD_SETLK, F_WRLCK, 0, 1).unwrap_err(),
        Errno::EAGAIN
    );
    close(a2).unwrap();
    lk(b, F_OFD_SETLK, F_WRLCK, 0, 10).unwrap();
    close(b).unwrap();
}

#[test]
fn closing_any_descriptor_releases_the_process_locks() {
    let d = test_dir("locks-close");
    let p = format!("{d}/db");
    let a = open(&p, O_RDWR);
    let b = open(&p, O_RDONLY);
    let c = open(&p, O_RDWR);
    lk(a, F_SETLK, F_WRLCK, 0, 0).unwrap();
    assert_eq!(
        lk(c, F_OFD_SETLK, F_RDLCK, 0, 1).unwrap_err(),
        Errno::EAGAIN
    );
    // Closing another descriptor of the file drops the POSIX lock (Linux).
    close(b).unwrap();
    lk(c, F_OFD_SETLK, F_RDLCK, 0, 1).unwrap();
    close(a).unwrap();
    close(c).unwrap();
}

#[test]
fn split_merge_and_access() {
    let d = test_dir("locks-split");
    let p = format!("{d}/db");
    let w = open(&p, O_RDWR);
    let r = open(&p, O_RDONLY);
    let other = open(&p, O_RDWR);
    // A write lock on a read-only description: EBADF.
    assert_eq!(lk(r, F_SETLK, F_WRLCK, 0, 1).unwrap_err(), Errno::EBADF);
    lk(w, F_SETLK, F_WRLCK, 0, 100).unwrap();
    // Unlocking the middle splits it.
    lk(w, F_SETLK, F_UNLCK, 40, 20).unwrap();
    lk(other, F_OFD_SETLK, F_WRLCK, 40, 20).unwrap();
    lk(other, F_OFD_SETLK, F_UNLCK, 40, 20).unwrap();
    let g = lk(other, F_OFD_GETLK, F_RDLCK, 60, 1000).unwrap();
    assert_eq!((g.l_type, g.l_start, g.l_len), (F_WRLCK, 60, 40));
    // A read lock over the gap and the parts: one shared range.
    lk(w, F_SETLK, F_RDLCK, 0, 100).unwrap();
    lk(other, F_OFD_SETLK, F_RDLCK, 0, 100).unwrap();
    // A negative length counts back from l_start.
    lk(other, F_OFD_SETLK, F_UNLCK, 0, 0).unwrap();
    lk(w, F_SETLK, F_WRLCK, 200, -50).unwrap();
    let g = lk(other, F_OFD_GETLK, F_RDLCK, 0, 0).unwrap();
    assert_eq!((g.l_type, g.l_start, g.l_len), (F_WRLCK, 150, 50));
    // Invalid ranges and types.
    assert_eq!(lk(w, F_SETLK, F_WRLCK, -1, 1).unwrap_err(), Errno::EINVAL);
    assert_eq!(lk(w, F_SETLK, 7, 0, 1).unwrap_err(), Errno::EINVAL);
    let mut b = Flock {
        kind: F_WRLCK,
        whence: 0,
        start: 0,
        len: 0,
        pid: 5,
    }
    .to_bytes();
    assert_eq!(
        FDS.fcntl(other, F_OFD_SETLK, b.as_mut_ptr() as u64),
        Err(Errno::EINVAL)
    );
    for fd in [w, r, other] {
        close(fd).unwrap();
    }
}

#[test]
fn flock_is_its_own_namespace() {
    let d = test_dir("locks-flock");
    let p = format!("{d}/f");
    let a = open(&p, O_RDONLY);
    let b = open(&p, O_RDONLY);
    flock(a, LOCK_EX).unwrap();
    assert_eq!(flock(b, LOCK_SH | LOCK_NB), Err(Errno::EAGAIN));
    // A record lock is not in its way.
    lk(b, F_OFD_SETLK, F_RDLCK, 0, 0).unwrap();
    flock(a, LOCK_SH).unwrap();
    flock(b, LOCK_SH | LOCK_NB).unwrap();
    assert_eq!(flock(a, 3), Err(Errno::EINVAL));
    close(a).unwrap();
    flock(b, LOCK_EX | LOCK_NB).unwrap();
    flock(b, LOCK_UN).unwrap();
    close(b).unwrap();
}

/// Another process's lock (a second Windows handle stands for it) is in
/// the way of a lock, is reported by F_GETLK and is waited for by
/// F_SETLKW; reading and writing the locked bytes are never blocked (the
/// locks are advisory).
#[test]
fn other_processes_see_the_locks_and_io_is_not_blocked() {
    use std::io::{Read, Seek, SeekFrom, Write};
    use std::os::windows::io::AsRawHandle;
    let d = test_dir("locks-cross");
    let p = format!("{d}/db");
    let fd = open(&p, O_RDWR);
    crate::fs::write(fd, UserBuf::from_ref(b"0123456789")).unwrap();
    let path = windows_path(&p);
    let mut other = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    let oh = windows::Win32::Foundation::HANDLE(other.as_raw_handle());
    // The other process locks bytes 2..4 exclusively.
    assert!(os::try_lock_range(oh, SHADOW + 2, 3, true));
    assert_eq!(lk(fd, F_SETLK, F_RDLCK, 0, 10).unwrap_err(), Errno::EAGAIN);
    let g = lk(fd, F_GETLK, F_RDLCK, 0, 10).unwrap();
    assert_eq!((g.l_type, g.l_pid), (F_WRLCK, 0));
    lk(fd, F_SETLK, F_WRLCK, 5, 5).unwrap();
    // The other side cannot lock what this process holds.
    assert!(!os::try_lock_range(oh, SHADOW + 6, 1, false));
    // Advisory: the other handle still reads and writes the bytes.
    other.seek(SeekFrom::Start(6)).unwrap();
    other.write_all(b"x").unwrap();
    other.seek(SeekFrom::Start(0)).unwrap();
    let mut s = String::new();
    other.read_to_string(&mut s).unwrap();
    assert_eq!(s, "012345x789");
    // F_SETLKW waits until the other process lets go.
    let t = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(200));
        let oh = windows::Win32::Foundation::HANDLE(other.as_raw_handle());
        os::unlock_range(oh, SHADOW + 2, 3);
        other
    });
    let start = std::time::Instant::now();
    lk(fd, F_SETLKW, F_WRLCK, 0, 5).unwrap();
    assert!(start.elapsed() >= std::time::Duration::from_millis(150));
    let other = t.join().unwrap();
    let oh = windows::Win32::Foundation::HANDLE(other.as_raw_handle());
    assert!(!os::try_lock_range(oh, SHADOW, 1, false));
    // Closing releases the Windows locks too.
    close(fd).unwrap();
    assert!(os::try_lock_range(oh, SHADOW, 10, true));
    os::unlock_range(oh, SHADOW, 10);
    // flock's byte.
    let fd = open(&p, O_RDONLY);
    flock(fd, LOCK_EX).unwrap();
    assert!(!os::try_lock_range(oh, FLOCK_BYTE, 1, false));
    close(fd).unwrap();
    assert!(os::try_lock_range(oh, FLOCK_BYTE, 1, false));
    os::unlock_range(oh, FLOCK_BYTE, 1);
}

#[test]
fn segments_of_mixed_locks() {
    let l = |owner, write, start, end| Lock {
        owner,
        write,
        start,
        end,
    };
    let s = segments(&[
        l(Owner::Process, false, 0, 10),
        l(Owner::Ofd(1), false, 5, 15),
        l(Owner::Process, true, 20, 30),
        l(Owner::Process, false, 30, u64::MAX),
    ]);
    assert_eq!(
        s,
        vec![(0, 15, false), (20, 30, true), (30, u64::MAX, false)]
    );
    // The shadow ranges stop at 2^63 (Linux offsets are below it).
    let w = windows_ranges(Space::Record, &[l(Owner::Process, false, 0, u64::MAX)]);
    assert_eq!(w, vec![(SHADOW, SHADOW, false)]);
}

/// Two processes' tables of one file: each has its own shadow handle, as
/// [`sync_windows`] sees it.
fn two_processes(name: &str) -> (Entry, Entry, std::path::PathBuf) {
    use std::os::windows::io::AsRawHandle;
    let path = std::env::temp_dir().join(format!("lx-locks-{name}-{}", std::process::id()));
    let f = std::fs::File::create(&path).unwrap();
    let one = || Entry {
        shadow: Some(open_shadow(HANDLE(f.as_raw_handle())).unwrap()),
        ..Entry::default()
    };
    (one(), one(), path)
}

fn put(e: &mut Entry, locks: &[(u64, u64, bool)]) -> bool {
    let new = locks
        .iter()
        .map(|&(start, end, write)| Lock {
            owner: Owner::Process,
            write,
            start,
            end,
        })
        .collect();
    let before = std::mem::replace(&mut e.record, new);
    let ok = sync_windows(e, Space::Record);
    if !ok {
        e.record = before;
    }
    ok
}

/// SQLite's RESERVED byte stays locked while PENDING, next to it, comes and
/// goes; and a read lock survives a write lock that fails.
#[test]
fn another_process_never_gets_a_lock_that_is_held() {
    use std::sync::atomic::AtomicBool;
    let (mut a, mut b, path) = two_processes("held");
    assert!(put(&mut a, &[(101, 102, true), (200, 300, false)]));
    let done = std::sync::Arc::new(AtomicBool::new(false));
    let stop = done.clone();
    let t = std::thread::spawn(move || {
        let mut taken = 0;
        while !stop.load(Ordering::SeqCst) {
            for l in [(101, 102, true), (200, 300, true)] {
                if put(&mut b, &[l]) {
                    taken += 1;
                }
                put(&mut b, &[]);
            }
        }
        // A reader of its own: the other's write lock fails.
        assert!(put(&mut b, &[(250, 251, false)]));
        (taken, b)
    });
    let mut refused = 0;
    for _ in 0..3000 {
        for start in [100, 101] {
            refused += usize::from(!put(&mut a, &[(start, 102, true), (200, 300, false)]));
        }
    }
    done.store(true, Ordering::SeqCst);
    let (taken, mut b) = t.join().unwrap();
    assert_eq!(taken, 0, "locks taken from under their holder");
    assert_eq!(refused, 0, "free bytes refused");
    assert!(!put(&mut a, &[(200, 300, true)]));
    assert!(!put(&mut b, &[(200, 201, true)]), "the read lock is back");
    drop((a, b));
    std::fs::remove_file(path).unwrap();
}
