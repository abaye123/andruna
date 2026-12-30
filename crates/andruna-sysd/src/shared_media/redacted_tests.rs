//! Large files, looked at and copied beside the calls.

use std::io::Cursor;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};

use super::*;

const PLACE: &[u8] = b"31.7767N";
const MS: Duration = Duration::from_millis(1);

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "andruna-media-copies-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn limits() -> Limits {
    Limits {
        small: 1000,
        wait: 20 * MS,
        stall: 2000 * MS,
        unasked: 2000 * MS,
        keep: (300 * MS, 600 * MS, 1),
    }
}

fn count(dir: &Path) -> usize {
    fs::read_dir(dir).map_or(0, |d| d.count())
}

/// A video of `media` bytes, with a location or without.
fn video(place: &[u8], media: usize) -> Vec<u8> {
    let b = |kind: &[u8], d: &[u8]| [&(d.len() as u32 + 8).to_be_bytes()[..], kind, d].concat();
    [
        b(b"ftyp", b"isom\0\0\0\0"),
        b(b"moov", &b(b"udta", &b(b"\xA9xyz", place))),
        b(b"mdat", &vec![7; media]),
    ]
    .concat()
}

/// A video on a slow drive: each read of its media takes a while.
struct Slow {
    data: Cursor<Vec<u8>>,
    each: Duration,
    stamp: Arc<AtomicU64>,
    dead: Arc<AtomicBool>,
}

impl Slow {
    fn new(data: Vec<u8>, each: Duration) -> Self {
        Self {
            data: Cursor::new(data),
            each,
            stamp: Arc::default(),
            dead: Arc::default(),
        }
    }
}

impl Read for Slow {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        while self.dead.load(SeqCst) {
            std::thread::sleep(MS);
        }
        std::thread::sleep(self.each);
        let n = b.len().min(10_000);
        self.data.read(&mut b[..n])
    }
}

impl Seek for Slow {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.data.seek(to)
    }
}

impl Source for Slow {
    fn stamp(&self) -> io::Result<Stamp> {
        let n = self.stamp.load(SeqCst);
        Ok((self.data.get_ref().len() as u64, n as i64, 0))
    }
}

const KEY: Key = ((1, 1), true);

/// Asks until there is an answer, as the system server does; how often it
/// was told to wait, and the longest call.
fn wait_for(
    c: &Copies,
    key: Key,
    slow: impl Fn() -> Slow,
) -> (io::Result<Redacted>, u32, Duration) {
    let (mut waits, mut longest) = (0, Duration::ZERO);
    loop {
        let call = Instant::now();
        let r = c.ask(key, slow(), SystemTime::now());
        longest = longest.max(call.elapsed());
        match r {
            Ok(Err(Wait)) => waits += 1,
            Ok(Ok(r)) => return (Ok(r), waits, longest),
            Err(e) => return (Err(e), waits, longest),
        }
        std::thread::sleep(5 * MS);
    }
}

/// No call waits for the drive, and the copy is whole.
#[test]
fn a_large_video_is_copied_beside_the_calls() {
    let dir = Dir::new("large");
    let c = Copies::with_limits(dir.0.clone(), limits());
    let slow = || Slow::new(video(PLACE, 500_000), 10 * MS);
    let (r, waits, longest) = wait_for(&c, KEY, slow);
    let Redacted::Copy(mut f, n) = r.unwrap() else {
        panic!("no copy")
    };
    assert!(waits > 3, "{waits}");
    assert!(longest < 300 * MS, "{longest:?}");
    let mut got = Vec::new();
    f.read_to_end(&mut got).unwrap();
    assert_eq!(n, got.len() as u64);
    let whole = video(PLACE, 500_000);
    let differ = whole.iter().zip(&got).filter(|(a, b)| a != b).count();
    // The type of the box and the place, which starts with a number.
    assert_eq!((got.len(), differ), (whole.len(), 4 + PLACE.len()));
    // Again at once, for as long as it is kept; then it is gone, also when
    // a reader still has it.
    let (r, waits, _) = wait_for(&c, KEY, slow);
    assert!(matches!(r, Ok(Redacted::Copy(..))) && waits == 0);
    drop((r, f));
    assert_eq!(count(&dir.0), 1);
    std::thread::sleep(1500 * MS);
    assert_eq!(count(&dir.0), 0);
    // One without a place is itself.
    let (r, ..) = wait_for(&c, ((2, 2), true), || Slow::new(vec![0; 5000], MS));
    assert!(matches!(r, Ok(Redacted::Itself)), "{r:?}");
    let (r, ..) = wait_for(&c, ((3, 3), false), slow);
    assert!(matches!(r, Ok(Redacted::Located)), "{r:?}");
}

/// A drive that gives nothing is an error in the end.
#[test]
fn nobody_waits_without_end() {
    let dir = Dir::new("stalled");
    let mut l = limits();
    l.stall = 200 * MS;
    let c = Copies::with_limits(dir.0.clone(), l);
    let dead = Arc::new(AtomicBool::new(true));
    let slow = || Slow {
        dead: dead.clone(),
        ..Slow::new(video(PLACE, 5000), MS)
    };
    let (r, ..) = wait_for(&c, KEY, slow);
    assert_eq!(r.unwrap_err().kind(), io::ErrorKind::TimedOut);
    dead.store(false, SeqCst);
    // A file that is written all the time is ready too.
    let n = Arc::new(AtomicU64::new(0));
    let slow = || {
        n.fetch_add(1, SeqCst);
        Slow {
            stamp: n.clone(),
            ..Slow::new(video(PLACE, 100_000), 5 * MS)
        }
    };
    let (r, ..) = wait_for(&c, ((2, 2), true), slow);
    assert!(matches!(r, Ok(Redacted::Copy(..))), "{r:?}");
    // One that says no place yet may say it when it is read.
    let slow = || {
        n.fetch_add(1, SeqCst);
        Slow {
            stamp: n.clone(),
            ..Slow::new([video(b"", 0), vec![0; 50_000]].concat(), 60 * MS)
        }
    };
    let (r, ..) = wait_for(&c, ((3, 3), true), slow);
    assert!(matches!(r, Ok(Redacted::Copy(..))), "{r:?}");
}

/// A changed file is copied anew.
#[test]
fn a_kept_copy_is_of_the_file_as_it_is() {
    let dir = Dir::new("changed");
    let c = Copies::with_limits(dir.0.clone(), limits());
    let file = |stamp: u64, media: usize| {
        let s = Slow::new(video(PLACE, media), Duration::ZERO);
        s.stamp.store(stamp, SeqCst);
        s
    };
    for (stamp, media) in [(1, 5000), (2, 6000), (3, 6000)] {
        let before = c.0.state().next;
        let (r, ..) = wait_for(&c, KEY, || file(stamp, media));
        let Ok(Redacted::Copy(_, n)) = r else {
            panic!("{r:?}")
        };
        assert_eq!(n, video(PLACE, media).len() as u64);
        assert!(c.0.state().next > before);
    }
}

/// The work stops when nobody asks, and when the service ends.
#[test]
fn work_nobody_wants_stops() {
    let dir = Dir::new("unasked");
    let mut l = limits();
    l.unasked = 100 * MS;
    let c = Copies::with_limits(dir.0.clone(), l);
    let long = || Slow::new(video(PLACE, 5_000_000), 20 * MS);
    // The whole work takes 10 s at least.
    let soon = |what: &str, done: &dyn Fn() -> bool| {
        let t = Instant::now();
        while !done() {
            assert!(t.elapsed() < Duration::from_secs(5), "{what}");
            std::thread::sleep(5 * MS);
        }
    };
    for _ in 0..2 {
        assert_eq!(
            c.ask(KEY, long(), SystemTime::now()).unwrap().err(),
            Some(Wait)
        );
        soon("the work goes on unasked", &|| {
            c.0.state().jobs.is_empty() && count(&dir.0) == 0
        });
    }
    let shared = c.0.clone();
    let _ = c.ask(KEY, long(), SystemTime::now());
    drop(c);
    soon("the work goes on without the service", &|| {
        Arc::strong_count(&shared) == 1 && count(&dir.0) == 0
    });
}

/// What opening a large video costs: `ANDRUNA_MEASURE_COPY` is its size in
/// MiB.
#[test]
#[ignore = "writes a file of several GB"]
fn measure() {
    let mib: u64 = std::env::var("ANDRUNA_MEASURE_COPY")
        .unwrap()
        .parse()
        .unwrap();
    let dir = Dir::new("measure");
    let path = dir.0.join("video.mp4");
    let mut f = File::create(&path).unwrap();
    let head = video(PLACE, 0);
    f.write_all(&head[..head.len() - 8]).unwrap();
    f.write_all(
        &[
            &1u32.to_be_bytes()[..],
            b"mdat",
            &((mib << 20) + 16).to_be_bytes(),
        ]
        .concat(),
    )
    .unwrap();
    let block: Vec<u8> = (0..1 << 20).map(|i: u32| ((i * 31) >> 3) as u8).collect();
    for _ in 0..mib {
        f.write_all(&block).unwrap();
    }
    f.sync_all().unwrap();
    drop(f);
    let c = Copies::new(dir.0.join("copies"));
    for round in ["first", "again"] {
        let (begin, mut longest) = (Instant::now(), Duration::ZERO);
        loop {
            let call = Instant::now();
            let mut f = File::open(&path).unwrap();
            let size = f.metadata().unwrap().len();
            let r = c.of(&mut f, size, true).unwrap();
            longest = longest.max(call.elapsed());
            match r {
                Ok(Redacted::Copy(..)) => break,
                Err(Wait) => std::thread::sleep(100 * MS),
                Ok(r) => panic!("{r:?}"),
            }
        }
        println!(
            "{mib} MiB, {round}: {:?}, longest call {longest:?}",
            begin.elapsed()
        );
    }
}

/// Through the files as the calls open them: questions while the work reads
/// do not move it.
#[test]
fn questions_do_not_disturb_the_copy() {
    let dir = Dir::new("file");
    let mut whole = video(PLACE, 40 << 20);
    let media = whole.len() - (40 << 20);
    for (i, b) in whole[media..].chunks_exact_mut(4).enumerate() {
        b.copy_from_slice(&(i as u32).to_le_bytes());
    }
    let path = dir.0.join("video.mp4");
    fs::write(&path, &whole).unwrap();
    let c = Copies::with_limits(dir.0.join("copies"), Limits { wait: MS, ..LIMITS });
    let mut waits = 0;
    // One call after another on the same open file, as well as on others.
    let mut f = File::open(&path).unwrap();
    let (mut copy, n) = loop {
        match c.of(&mut f, whole.len() as u64, true).unwrap() {
            Ok(Redacted::Copy(f, n)) => break (f, n),
            Ok(r) => panic!("{r:?}"),
            Err(Wait) => waits += 1,
        }
        if waits % 100 == 0 {
            f = File::open(&path).unwrap();
        }
    };
    assert!(waits > 0);
    let mut got = Vec::new();
    copy.read_to_end(&mut got).unwrap();
    assert_eq!((n, got.len()), (whole.len() as u64, whole.len()));
    assert!(got[media..] == whole[media..], "the media is as it was");
    assert!(!got.windows(PLACE.len()).any(|w| w == PLACE));
}

/// Work that was given up ends in the middle of writing over the place too.
#[test]
fn writing_over_the_place_can_be_stopped() {
    let dir = Dir::new("over");
    let c = Copies::with_limits(dir.0.clone(), limits());
    let place = vec![b'1'; 8 << 20];
    let data = video(&place, 0);
    // The reads of the file and of the copy, and one for each block.
    let (mut steps, mut all) = (0, 0);
    let copy = |most: u32, steps: &mut u32| {
        let size = data.len() as u64;
        let now = SystemTime::now();
        let mut step = || {
            *steps += 1;
            if *steps > most {
                return Err(io::Error::other("given up"));
            }
            Ok(())
        };
        c.0.copy(&mut Cursor::new(&data), size, now, 0, &mut step)
            .map(drop)
    };
    copy(u32::MAX, &mut all).unwrap();
    assert!(all >= 9 + 8, "{all}");
    assert!(copy(all - 1, &mut steps).is_err());
    assert_eq!(count(&dir.0), 0);
}
