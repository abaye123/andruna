//! The index over the apps' folders (ADR 0256): every file's name, size and
//! date, and what media files say about themselves ([`andruna_media::filemeta`]).
//!
//! A thread, started by the first question, walks the folders, compares
//! them with what it knew, reads the media files that are new or changed,
//! and waits until Windows tells of a change below them. Each difference
//! has a number, so who asks gets what changed since it asked last. The
//! metadata is kept in `system\shared-media.json` for the next start; a
//! damaged file only means that it is read again.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use andruna_ipc::media::{MediaInfo, MediaItem, MediaKind, Response};
use andruna_media::filemeta::{self, Tag};
use serde_json::{Value, json};

use super::Host;
use crate::documents::{DocError, mime, shared};
use crate::user_folders::{Listing, SharedFolder};
use crate::{info, state_file, warn};

/// The most files the index has.
pub const MAX_FILES: usize = 100_000;
/// The most files of one app, so that none takes the place of the others.
const MAX_OF_ONE: usize = 50_000;
/// The deepest directory below an app's folder that is looked at.
const MAX_DEPTH: usize = 12;
/// The most items in one answer.
const PAGE: usize = 1000;
/// How long the first question waits for the names.
const FIRST_WAIT: Duration = Duration::from_secs(10);
/// Changes come in groups.
const SETTLE: Duration = Duration::from_millis(400);
/// How often folders that did not exist are looked for, and how soon what
/// could not be read is read again: then after twice that, and so on.
const LOOK_AGAIN: Duration = Duration::from_secs(30);
const LOOK_AGAIN_MOST: Duration = Duration::from_secs(600);
/// The most directories of one app that are looked into.
const MAX_DIRS: usize = 20_000;
/// How many files are read before what they said is given out.
const BATCH: usize = 64;
/// The largest file of kept metadata that is read.
const MAX_KEPT: u64 = 64 << 20;

const HIDDEN_SYSTEM: u32 = 0x2 | 0x4;
/// The content is not on the disk (cloud files): `OFFLINE`,
/// `RECALL_ON_OPEN`, `RECALL_ON_DATA_ACCESS`. Reading would download it.
const NOT_HERE: u32 = 0x1000 | 0x4_0000 | 0x40_0000;

/// (folder, path in the app's storage).
type Key = (String, String);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    kind: MediaKind,
    size: u64,
    modified_ms: i64,
    /// `None` until the file was read.
    info: Option<MediaInfo>,
    here: bool,
    /// The number of its last change.
    seq: u64,
}

impl Entry {
    fn same_file(&self, o: &Self) -> bool {
        (self.kind, self.size, self.modified_ms) == (o.kind, o.size, o.modified_ms)
    }
}

#[derive(Default)]
struct State {
    /// Whether the thread runs.
    running: bool,
    /// Whether the names are known.
    ready: bool,
    /// Whether the last walk failed, or nobody is to wait for the first.
    late: bool,
    /// Whether something may have changed.
    poked: bool,
    session: u64,
    last: u64,
    entries: BTreeMap<Key, Entry>,
    /// The changes by number; a key without an entry is gone.
    changes: BTreeMap<u64, Key>,
    /// Who asks after an earlier number must begin again.
    forgotten: u64,
    /// The apps' folders as the last walk found them, with those it could not
    /// see: whose they are is asked without the disk.
    folders: Arc<Vec<SharedFolder>>,
    /// The owners as they were last given out.
    owners: HashMap<String, (String, u32)>,
}

impl State {
    fn put(&mut self, key: Key, mut e: Entry) {
        self.last += 1;
        e.seq = self.last;
        self.changes.insert(self.last, key.clone());
        if let Some(old) = self.entries.insert(key, e) {
            self.changes.remove(&old.seq);
        }
    }

    fn remove(&mut self, key: &Key) {
        if let Some(old) = self.entries.remove(key) {
            self.changes.remove(&old.seq);
            self.last += 1;
            self.changes.insert(self.last, key.clone());
        }
    }

    /// Forgets the oldest changes when files that are gone fill the list.
    fn trim(&mut self) {
        while self.changes.len() > self.entries.len() + MAX_FILES {
            let gone = self
                .changes
                .iter()
                .find(|(_, k)| !self.entries.contains_key(*k))
                .map(|(n, _)| *n);
            let Some(n) = gone else { return };
            self.changes.remove(&n);
            self.forgotten = self.forgotten.max(n);
        }
    }
}

pub struct Index {
    host: Arc<dyn Host>,
    file: PathBuf,
    look_again: Duration,
    state: Mutex<State>,
    changed: Condvar,
}

/// What a walk found out.
#[derive(Debug, PartialEq, Eq)]
struct Scan {
    /// Whether anything is different.
    changed: bool,
    /// Whether everything could be read.
    whole: bool,
}

impl Index {
    pub fn new(host: Arc<dyn Host>, system: &Path) -> Arc<Self> {
        Self::with(host, system, LOOK_AGAIN)
    }

    fn with(host: Arc<dyn Host>, system: &Path, look_again: Duration) -> Arc<Self> {
        Arc::new(Self {
            host,
            look_again,
            file: system.join("shared-media.json"),
            state: Mutex::default(),
            changed: Condvar::new(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Something may have changed: a new folder, an app installed or gone.
    pub fn poke(&self) {
        self.lock().poked = true;
        self.changed.notify_all();
    }

    /// sysd deleted a file: the next answer tells it, as on Android, also
    /// before the next walk.
    pub fn deleted(&self, folder: &str, path: &str) {
        self.lock().remove(&(folder.to_string(), path.to_string()));
    }

    /// What changed since `after` of `session`.
    pub fn sync(self: &Arc<Self>, session: u64, after: u64) -> io::Result<Response> {
        self.start()?;
        // Nothing here looks at the disk: a drive that does not answer would
        // stop the questions of all apps.
        let (mut s, _) = self
            .changed
            .wait_timeout_while(self.lock(), FIRST_WAIT, |s| {
                s.running && !s.ready && !s.late
            })
            .unwrap_or_else(|e| e.into_inner());
        let owners = loop {
            if !s.ready {
                // The next ones do not wait again, each behind the other.
                s.late = true;
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the media files are not known yet",
                ));
            }
            let folders = s.folders.clone();
            drop(s);
            let owners = self.owners(&folders);
            s = self.lock();
            // Not those of folders from before another walk.
            if Arc::ptr_eq(&folders, &s.folders) {
                break owners;
            }
        };
        // An app that was installed or is gone: its files have another owner.
        if s.owners != owners {
            let moved: Vec<Key> = s
                .entries
                .keys()
                .filter(|(f, _)| s.owners.get(f) != owners.get(f))
                .cloned()
                .collect();
            for key in moved {
                if let Some(e) = s.entries.get(&key).cloned() {
                    s.put(key, e);
                }
            }
            s.owners = owners;
        }
        let known = session == s.session && after <= s.last && (after == 0 || after >= s.forgotten);
        let after = if known { after } else { 0 };
        let (mut items, mut removed, mut upto) = (Vec::new(), Vec::new(), after);
        let mut more = false;
        for (n, key) in s.changes.range(after + 1..) {
            if items.len() + removed.len() == PAGE {
                more = true;
                break;
            }
            upto = *n;
            match s.entries.get(key) {
                Some(e) => items.push(item(key, e, s.owners.get(&key.0))),
                // Who has nothing needs no word of what is gone.
                None if after == 0 => {}
                None => removed.push(key.clone()),
            }
        }
        if !more {
            upto = s.last;
        }
        Ok(Response::Items {
            session: s.session,
            upto,
            more,
            reset: after == 0,
            items,
            removed,
        })
    }

    fn owners(&self, folders: &[SharedFolder]) -> HashMap<String, (String, u32)> {
        folders
            .iter()
            .filter_map(|f| Some((f.name.clone(), self.host.owner(f)?)))
            .collect()
    }

    fn start(self: &Arc<Self>) -> io::Result<()> {
        let mut s = self.lock();
        if s.running {
            return Ok(());
        }
        let r = crate::appcontainer::random_bytes(8)?;
        // Not 0, which nobody has.
        s.session = r.iter().fold(0, |n, b| n << 8 | u64::from(*b)) | 1;
        let me = Arc::downgrade(self);
        std::thread::Builder::new()
            .name("shared-media".into())
            .spawn(move || run(me))?;
        s.running = true;
        Ok(())
    }

    /// Walks the folders and takes over what is different.
    fn scan(&self, kept: &HashMap<Key, Entry>) -> io::Result<Scan> {
        let mut found = BTreeMap::new();
        // Of what is here or below nothing is known now: it is not gone.
        let mut unknown = HashSet::new();
        let mut counts = BTreeMap::new();
        let Listing {
            mut folders,
            unseen,
            away,
        } = self.host.folders()?;
        for f in &folders {
            let count = counts.entry(f.name.clone()).or_default();
            if !walk(f, count, &mut found, &mut unknown) {
                warn!("shared_media_too_many_files", most = MAX_OF_ONE);
            }
        }
        folders.extend(away);
        // The disk was asked for all of it before the lock: who asks for
        // changes does not wait for a drive.
        let mut s = self.lock();
        let mut missing: Vec<(Key, Entry)> = Vec::new();
        // At the first walk, what an earlier run knew.
        let earlier = if s.ready { None } else { Some(kept.iter()) };
        for (k, e) in s.entries.iter().chain(earlier.into_iter().flatten()) {
            if found.contains_key(k) {
                continue;
            }
            let dir = k.1.split('/').next().unwrap_or_default();
            if unseen.contains(&dir) || below(&unknown, k) {
                let mut e = e.clone();
                e.here = false;
                missing.push((k.clone(), e));
            }
        }
        for (k, e) in missing {
            counts.entry(k.0.clone()).or_default().files += 1;
            found.insert(k, e);
        }
        let most = share(counts.into_values().map(|c| c.files).collect(), MAX_FILES);
        let (mut of, mut n) = (String::new(), 0);
        found.retain(|(f, _), _| {
            if *f != of {
                (of, n) = (f.clone(), 0);
            }
            n += 1;
            n <= most
        });
        let before = s.last;
        let gone: Vec<Key> = s
            .entries
            .keys()
            .filter(|k| !found.contains_key(*k))
            .cloned()
            .collect();
        for k in &gone {
            s.remove(k);
        }
        for (k, mut e) in found {
            match s.entries.get_mut(&k) {
                Some(old) if old.same_file(&e) => {
                    // What could not be read is read now if it is back.
                    old.here = e.here;
                    continue;
                }
                Some(_) => {}
                None => {
                    if let Some(old) = kept.get(&k).filter(|o| o.same_file(&e)) {
                        e.info = old.info.clone();
                    }
                }
            }
            s.put(k, e);
        }
        s.trim();
        s.folders = Arc::new(folders);
        s.ready = true;
        s.late = false;
        let changed = s.last != before;
        drop(s);
        self.changed.notify_all();
        Ok(Scan {
            changed,
            whole: unseen.is_empty() && unknown.is_empty(),
        })
    }

    /// Reads a few media files that were not read; whether there were any.
    fn read_some(&self, places: &HashMap<(String, String), PathBuf>) -> bool {
        let todo: Vec<(Key, Entry)> = self
            .lock()
            .entries
            .iter()
            .filter(|(_, e)| e.info.is_none() && e.here && e.kind != MediaKind::None)
            .take(BATCH)
            .map(|(k, e)| (k.clone(), e.clone()))
            .collect();
        if todo.is_empty() {
            return false;
        }
        let read: Vec<(Key, Entry, Option<MediaInfo>)> = todo
            .into_iter()
            .map(|(k, e)| {
                let info = file_info(&k, places);
                (k, e, info)
            })
            .collect();
        let mut s = self.lock();
        for (k, was, info) in read {
            // Not when the file changed meanwhile.
            let Some(e) = s.entries.get_mut(&k).filter(|e| e.same_file(&was)) else {
                continue;
            };
            if info.is_some() {
                let e = Entry { info, ..e.clone() };
                s.put(k, e);
            } else {
                // In use, or gone with its drive: at the next walk.
                e.here = false;
            }
        }
        true
    }

    fn keep(&self) -> io::Result<()> {
        let files: Vec<Value> = self
            .lock()
            .entries
            .iter()
            .map(|((folder, path), e)| {
                let i = e.info.clone().unwrap_or_default();
                json!([
                    folder,
                    path,
                    e.size,
                    e.modified_ms,
                    [i.width, i.height, i.orientation],
                    i.duration_ms,
                    i.taken_ms,
                    [i.title, i.artist, i.album],
                    e.kind.to_u8(),
                    e.info.is_some(),
                ])
            })
            .collect();
        let data = serde_json::to_vec(&json!({ "version": 3, "files": files }))?;
        state_file::keep(&self.file, &data)?;
        state_file::settle(&self.file)
    }

    fn kept(&self) -> HashMap<Key, Entry> {
        let large = self.file.metadata().is_ok_and(|m| m.len() > MAX_KEPT);
        if large {
            return HashMap::new();
        }
        match state_file::read(&self.file) {
            Ok((data, _)) => parse_kept(&data).unwrap_or_else(|| {
                warn!("shared_media_index_damaged", path = self.file.display());
                HashMap::new()
            }),
            Err(_) => HashMap::new(),
        }
    }
}

fn parse_kept(data: &[u8]) -> Option<HashMap<Key, Entry>> {
    let v: Value = serde_json::from_slice(data).ok()?;
    if v["version"] != 3 {
        return None;
    }
    let one = |f: &Value| {
        let path = f[1].as_str()?;
        let side = |i: usize| u32::try_from(f[4][i].as_u64()?).ok();
        let text = |i: usize| f[7][i].as_str().map(String::from);
        let info = MediaInfo {
            width: side(0)?,
            height: side(1)?,
            orientation: u16::try_from(side(2)?).ok()?,
            duration_ms: f[5].as_u64()?,
            taken_ms: f[6].as_i64()?,
            title: text(0)?,
            artist: text(1)?,
            album: text(2)?,
        };
        Some((
            (f[0].as_str()?.to_string(), path.to_string()),
            Entry {
                kind: MediaKind::from_u8(u8::try_from(f[8].as_u64()?).ok()?)?,
                size: f[2].as_u64()?,
                modified_ms: f[3].as_i64()?,
                info: f[9].as_bool()?.then_some(info),
                here: true,
                seq: 0,
            },
        ))
    };
    Some(v["files"].as_array()?.iter().filter_map(one).collect())
}

fn item((folder, path): &Key, e: &Entry, owner: Option<&(String, u32)>) -> MediaItem {
    let (owner, owner_uid) = owner.cloned().unwrap_or_default();
    MediaItem {
        folder: folder.clone(),
        path: path.clone(),
        owner,
        owner_uid,
        kind: e.kind,
        mime_type: mime::for_name(path).into(),
        size: e.size,
        modified_ms: e.modified_ms,
        info: e.info.clone().unwrap_or_default(),
    }
}

/// The time of a Windows file time, ms since the Unix epoch.
pub(super) fn unix_ms(filetime: u64) -> i64 {
    (filetime / 10_000) as i64 - 11_644_473_600_000
}

/// The most each may have, so that all have at most `all` together and only
/// the largest have less than they need.
fn share(mut counts: Vec<usize>, mut all: usize) -> usize {
    counts.sort_unstable();
    let mut left = counts.len();
    for n in counts {
        if n > all / left {
            return all / left;
        }
        all -= n;
        left -= 1;
    }
    usize::MAX
}

/// How much of an app was looked at.
#[derive(Default)]
struct Count {
    files: usize,
    dirs: usize,
}

/// Whether `key` or a directory it is in is one of `dirs`.
fn below(dirs: &HashSet<Key>, (folder, path): &Key) -> bool {
    !dirs.is_empty()
        && path
            .match_indices('/')
            .any(|(at, _)| dirs.contains(&(folder.clone(), path[..at].to_string())))
}

/// The files of one app's folder, `count` with those of its others; `false`
/// when there are too many. `unknown` gets the directories that could not be
/// listed (folder, path).
fn walk(
    f: &SharedFolder,
    count: &mut Count,
    out: &mut BTreeMap<Key, Entry>,
    unknown: &mut HashSet<Key>,
) -> bool {
    // (the directory below the folder, whether media in it is to be seen,
    // how deep)
    let mut dirs = vec![(String::new(), true, 0)];
    while let Some((dir, shown, depth)) = dirs.pop() {
        if count.dirs >= MAX_DIRS {
            return false;
        }
        count.dirs += 1;
        // Whether it can be said that something is not there.
        let there = || {
            f.path
                .parent()
                .is_some_and(|p| std::fs::read_dir(p).is_ok())
        };
        let list = match shared::list(&f.path, &dir) {
            Ok(l) => l,
            // It is a link by now.
            Err(DocError::Denied) => continue,
            // It went meanwhile, and not the whole drive.
            Err(DocError::NotFound) if there() => continue,
            Err(e) => {
                let at = if dir.is_empty() {
                    f.dir.to_string()
                } else {
                    format!("{}/{dir}", f.dir)
                };
                warn!(
                    "shared_media_not_listed",
                    folder = f.name,
                    depth = dir.split('/').filter(|d| !d.is_empty()).count(),
                    error = e.for_log()
                );
                unknown.insert((f.name.clone(), at));
                continue;
            }
        };
        let shown = shown && !list.iter().any(|e| e.name.eq_ignore_ascii_case(".nomedia"));
        for e in list {
            // A link could lead anywhere.
            if !shared::name_ok(&e.name) || e.link || e.attributes & HIDDEN_SYSTEM == HIDDEN_SYSTEM
            {
                continue;
            }
            let shown = shown && !e.name.starts_with('.');
            let path = if dir.is_empty() {
                e.name.clone()
            } else {
                format!("{dir}/{}", e.name)
            };
            if e.is_dir() {
                if depth < MAX_DEPTH {
                    dirs.push((path, shown, depth + 1));
                }
                continue;
            }
            if count.files >= MAX_OF_ONE {
                return false;
            }
            count.files += 1;
            let kind = if shown {
                MediaKind::of_mime(mime::for_name(&e.name))
            } else {
                MediaKind::None
            };
            out.insert(
                (f.name.clone(), format!("{}/{path}", f.dir)),
                Entry {
                    kind,
                    size: e.size,
                    modified_ms: unix_ms(e.modified),
                    info: None,
                    here: e.attributes & NOT_HERE == 0,
                    seq: 0,
                },
            );
        }
    }
    true
}

fn file_info(key: &Key, places: &HashMap<(String, String), PathBuf>) -> Option<MediaInfo> {
    let (dir, rest) = key.1.split_once('/')?;
    let root = places.get(&(key.0.clone(), dir.to_string()))?;
    let how = shared::How {
        read: true,
        ..Default::default()
    };
    // As for an app: the app whose folder it is may have made links.
    let (f, _) = shared::open_checked(root, rest, how, &|_, _| Ok(())).ok()?;
    let found = filemeta::read(&mut io::BufReader::with_capacity(4096, f));
    let mut info = MediaInfo {
        width: found.width,
        height: found.height,
        orientation: found.orientation,
        duration_ms: found.duration_ms,
        taken_ms: 0,
        title: found.tags.get(Tag::Title).into(),
        artist: found.tags.get(Tag::Artist).into(),
        album: found.tags.get(Tag::Album).into(),
    };
    if let Some(t) = found.taken {
        info.taken_ms = match t.offset {
            Some(m) => t.written_ms - i64::from(m) * 60_000,
            // The PC's zone, as Android takes the phone's.
            None => super::win::local_to_utc(t.written_ms).unwrap_or(t.written_ms),
        };
    }
    Some(info)
}

fn run(me: Weak<Index>) {
    let kept = me.upgrade().map(|i| i.kept()).unwrap_or_default();
    let mut unsaved = false;
    let mut again = Duration::ZERO;
    loop {
        let Some(i) = me.upgrade() else { return };
        i.lock().poked = false;
        // Before the walk, so a change during it is not missed.
        let parents: BTreeSet<PathBuf> = i.host.parents().into_iter().collect();
        let watch = super::win::Watch::new(&parents);
        let start = Instant::now();
        let scan = i.scan(&kept).unwrap_or_else(|e| {
            warn!("shared_media_scan_failed", error = e);
            // Nobody waits ten seconds for it; what is not known is no
            // empty folder.
            i.lock().late = true;
            i.changed.notify_all();
            Scan {
                changed: false,
                whole: false,
            }
        });
        let mut changed = scan.changed;
        // Windows tells of changes, not that a folder can be read again.
        again = if scan.whole {
            Duration::ZERO
        } else {
            (again * 2).clamp(i.look_again, LOOK_AGAIN_MOST)
        };
        let places = i
            .lock()
            .folders
            .iter()
            .map(|f| ((f.name.clone(), f.dir.to_string()), f.path.clone()))
            .collect();
        if changed {
            i.host.changed();
        }
        while i.read_some(&places) {
            changed = true;
            i.host.changed();
        }
        unsaved |= changed;
        let took = start.elapsed();
        if unsaved {
            info!(
                "shared_media_indexed",
                files = i.lock().entries.len(),
                ms = took.as_millis()
            );
            match i.keep() {
                Ok(()) => unsaved = false,
                Err(e) => warn!("shared_media_index_not_kept", error = e),
            }
        }
        // While files are written all the time, most of the time is theirs.
        let pause = SETTLE.max(took * 4).min(LOOK_AGAIN);
        let since = Instant::now();
        let until = since + i.look_again;
        drop(i);
        loop {
            // A slice, to end with the index.
            let hit = watch.wait(Duration::from_millis(500));
            let Some(i) = me.upgrade() else { return };
            if hit || i.lock().poked {
                break;
            }
            if !again.is_zero() && since.elapsed() >= again {
                break;
            }
            let missing = Instant::now() >= until && watch.missing(&i.host.parents());
            if missing {
                break;
            }
        }
        std::thread::sleep(pause);
    }
}

#[cfg(test)]
#[path = "index_tests.rs"]
mod tests;
