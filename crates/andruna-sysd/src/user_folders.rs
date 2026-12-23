//! Shared storage in the user's own Windows folders (D-19, ADR 0236).
//!
//! What an app saves below `/sdcard/Download`, `Pictures`, `Movies`,
//! `Music`, `Documents`, `DCIM` and `Recordings` is in a folder of the app
//! inside the Windows folder of that kind, for example
//! `Downloads\Andruna\<app name>`: the user finds it with Windows' own
//! programs, and it stays when the app goes. The rest of the volume stays in
//! the app's data ([`crate::documents::shared`]).
//!
//! Only the app's own folder is opened to its AppContainer, by an access
//! list on that folder; the user's folders and `Andruna` in them keep theirs.
//! The folders are mounted into the app's process, and sysd resolves the same
//! paths for the media store and the downloads ([`UserFolders::place`]).
//!
//! Which folder an app has is kept in `system\user-folders.json`, with the
//! signers of the app it was made for. A folder that sysd did not make for
//! this app is never given to it: the app gets another name.
//!
//! The folders are made when the app starts, and those still empty go when
//! it ends ([`InUse`]).

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::{Value, json};

use crate::appcontainer::{self, Sid};
use crate::documents::shared::{self, Place};
use crate::documents::win::{self, Folder, known_folder};
use crate::documents::{BACKUP_SEMANTICS, DocError, starts_with_ci};
use crate::{info, state_file, warn};

/// The folder of all apps in each of the user's folders.
const PARENT: &str = "Andruna";
/// The longest name of an app's folder, in characters.
const MAX_NAME: usize = 60;
/// How many entries of the app's folders are looked at before a start, for
/// files the user moved there.
const LOOK_AT: usize = 4000;
/// `FILE_LIST_DIRECTORY`; `FILE_SHARE_READ | FILE_SHARE_WRITE`.
const LIST_DIRECTORY: u32 = 0x1;
const SHARE_READ_WRITE: u32 = 0x1 | 0x2;

/// The directories of shared storage that are in the user's folders: the
/// directory, the Windows folder, and what follows the app's name there.
const MAPPED: [(&str, Folder, &str); 7] = [
    ("Download", Folder::Downloads, ""),
    ("Pictures", Folder::Pictures, ""),
    ("Movies", Folder::Videos, ""),
    ("Music", Folder::Music, ""),
    ("Documents", Folder::Documents, ""),
    ("DCIM", Folder::Pictures, " - Camera"),
    ("Recordings", Folder::Music, " - Recordings"),
];

/// Where the user's folders are.
#[derive(Clone, Debug)]
pub enum Base {
    /// Windows' known folders: the installed product.
    Windows,
    /// Folders below a directory: a development or test root, whose apps
    /// must not write to the user's folders.
    Below(PathBuf),
}

impl Base {
    fn folder(&self, f: Folder) -> Option<PathBuf> {
        match self {
            Base::Windows => known_folder(f),
            Base::Below(dir) => Some(dir.join(match f {
                Folder::Documents => "Documents",
                Folder::Downloads => "Downloads",
                Folder::Music => "Music",
                Folder::Pictures => "Pictures",
                Folder::Videos => "Videos",
            })),
        }
    }
}

/// An app whose storage is asked for.
pub struct App<'a> {
    pub package: &'a str,
    /// Its name, for the folder.
    pub label: &'a str,
    /// Its AppContainer.
    pub sid: &'a Sid,
    /// The SHA-256 digests of its signing certificates.
    pub signers: Vec<String>,
    /// Whether its key was rotated from these signers'.
    pub rotated_from: &'a dyn Fn(&[String]) -> bool,
    /// Its data directory.
    pub data: PathBuf,
}

/// What is kept of an app's folders.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    name: String,
    signers: Vec<String>,
}

type Entries = BTreeMap<String, Entry>;

struct Inner {
    base: Base,
    file: PathBuf,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// `None` until read.
    entries: Option<Entries>,
    /// The folders in use, by package.
    used: HashMap<String, Used>,
}

#[derive(Default)]
struct Used {
    /// How many [`InUse`]s.
    holders: usize,
    folders: Vec<Mapped>,
}

/// A directory of [`MAPPED`] and the app's folder for it.
struct Mapped {
    index: usize,
    path: PathBuf,
    /// Keeps the folder from being deleted or renamed, by the app or the
    /// user: the app could not make it again.
    keep: Option<File>,
}

impl Mapped {
    fn new(index: usize, path: PathBuf) -> Self {
        let keep = File::options()
            .access_mode(LIST_DIRECTORY)
            .share_mode(SHARE_READ_WRITE)
            .custom_flags(BACKUP_SEMANTICS)
            .open(&path)
            .inspect_err(|e| warn!("user_folder_not_kept", path = path.display(), error = e))
            .ok();
        Self { index, path, keep }
    }
}

/// One app's folder for one directory of its shared storage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SharedFolder {
    /// The app's folder name, the same for all its directories.
    pub name: String,
    /// The directory of shared storage (`DCIM`).
    pub dir: &'static str,
    pub path: PathBuf,
    /// The package it was made for and that app's signers; `None` for one
    /// nobody knows.
    pub made_for: Option<(String, Vec<String>)>,
}

/// What [`UserFolders::all`] finds.
#[derive(Clone, Debug, Default)]
pub struct Listing {
    pub folders: Vec<SharedFolder>,
    /// The directories of shared storage of which `folders` may not be all
    /// there is: their drive is away, or Windows does not list them.
    pub unseen: Vec<&'static str>,
    /// The folders the apps have for those, whether they made them or not.
    pub away: Vec<SharedFolder>,
}

/// The apps' folders in the user's folders.
#[derive(Clone)]
pub struct UserFolders(Arc<Inner>);

/// Keeps an app's folders from being removed while they are empty; the last
/// one that goes removes the empty ones.
pub struct InUse {
    folders: UserFolders,
    package: String,
}

impl Drop for InUse {
    fn drop(&mut self) {
        self.folders.release(&self.package);
    }
}

/// The app's name as a folder's.
fn folder_name(label: &str, package: &str) -> String {
    let clean = |s: &str| {
        let s: String = s
            .chars()
            .map(|c| match c {
                '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => ' ',
                // Windows' short names have it: `WHATSA~1` can be the name
                // of another app's folder.
                '~' => ' ',
                // Marks that change how the name beside them is read.
                '\u{200b}'..='\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{2069}'
                | '\u{feff}' => ' ',
                c if c.is_control() => ' ',
                c => c,
            })
            .collect();
        let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
        let s: String = s.chars().take(MAX_NAME).collect();
        s.trim_matches(['.', ' ']).to_string()
    };
    // A package name may be a device's (`con.example`), a label anything.
    [
        clean(label),
        clean(package),
        clean(&format!("app {package}")),
    ]
    .into_iter()
    .find(|n| kept_name_ok(n))
    .unwrap_or_else(|| "app".to_string())
}

/// Whether a kept name may be a folder's.
fn kept_name_ok(name: &str) -> bool {
    shared::name_ok(name) && !name.contains('~') && name.chars().count() <= MAX_NAME + 8
}

fn parse(data: &[u8]) -> Option<Entries> {
    let v: Value = serde_json::from_slice(data).ok()?;
    let mut out = Entries::new();
    for (package, e) in v.get("apps")?.as_object()? {
        // One bad entry is not the others' loss. Its app gets a new name,
        // never a folder that is there.
        let entry = || {
            let name = e.get("name")?.as_str().filter(|n| kept_name_ok(n))?;
            let signers = e
                .get("signers")?
                .as_array()?
                .iter()
                .map(|s| s.as_str().map(str::to_string))
                .collect::<Option<Vec<_>>>()?;
            Some(Entry {
                name: name.to_string(),
                signers,
            })
        };
        match entry() {
            Some(e) => {
                out.insert(package.clone(), e);
            }
            None => warn!("user_folder_name_refused", package = package),
        }
    }
    Some(out)
}

fn text(entries: &Entries) -> Vec<u8> {
    let apps: serde_json::Map<String, Value> = entries
        .iter()
        .map(|(p, e)| (p.clone(), json!({"name": e.name, "signers": e.signers})))
        .collect();
    json!({ "apps": apps }).to_string().into_bytes()
}

/// Whether something has that name; what cannot be looked at counts too.
fn exists(path: &Path) -> bool {
    !matches!(std::fs::symlink_metadata(path), Err(e) if e.kind() == io::ErrorKind::NotFound)
}

/// The `n`th name for a file called `name` that is taken.
fn numbered(name: &str, n: usize) -> String {
    match name.rfind('.') {
        Some(dot) if dot > 0 => format!("{} ({n}){}", &name[..dot], &name[dot..]),
        _ => format!("{name} ({n})"),
    }
}

/// Moves what is in the directory `from` into `to`, which exists. A file
/// whose name is taken gets another one, a directory's contents go into the
/// one that is there. Returns how many entries moved and how many did not.
fn move_into(from: &Path, to: &Path) -> io::Result<(usize, usize)> {
    let (mut moved, mut left) = (0, 0);
    let entries = match std::fs::read_dir(from) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((0, 0)),
        r => r?,
    };
    let real_dir = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir());
    for e in entries {
        let e = e?;
        let target = to.join(e.file_name());
        if real_dir(&e.path()) && real_dir(&target) {
            let (m, l) = move_into(&e.path(), &target)?;
            moved += m;
            left += l;
            // Only an empty one goes.
            let _ = std::fs::remove_dir(e.path());
            continue;
        }
        let name = e.file_name().to_string_lossy().into_owned();
        let mut r = win::rename_new(&e.path(), &target);
        for n in 1..1000 {
            if !r
                .as_ref()
                .is_err_and(|e| e.kind() == io::ErrorKind::AlreadyExists)
            {
                break;
            }
            r = win::rename_new(&e.path(), &to.join(numbered(&name, n)));
        }
        match r {
            Ok(()) => moved += 1,
            Err(err) => {
                warn!(
                    "user_folder_move_failed",
                    path = e.path().display(),
                    error = err
                );
                left += 1;
            }
        }
    }
    Ok((moved, left))
}

fn is_empty(dir: &Path) -> bool {
    std::fs::read_dir(dir).map_or(true, |mut d| d.next().is_none())
}

/// Adds the folders in `parent` (the `Andruna` of the user's folder `base`)
/// to `out`; whether these are all.
fn list_folders(
    parent: &Path,
    base: Folder,
    entries: &Entries,
    out: &mut Vec<SharedFolder>,
) -> bool {
    let list = match std::fs::read_dir(parent) {
        Ok(l) => l,
        // No app has one, if the user's own folder is there.
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return parent
                .parent()
                .is_some_and(|b| std::fs::read_dir(b).is_ok());
        }
        Err(e) => {
            warn!(
                "user_folders_not_listed",
                path = parent.display(),
                error = e
            );
            return false;
        }
    };
    let mut whole = true;
    for e in list {
        let Ok((e, kind)) = e.and_then(|e| e.file_type().map(|t| (e, t))) else {
            whole = false;
            continue;
        };
        // Not a link: it could lead anywhere.
        if !kind.is_dir() {
            continue;
        }
        let name = e.file_name().to_string_lossy().into_owned();
        let known = entries.iter().find_map(|(package, entry)| {
            MAPPED.iter().find_map(|(d, b, suffix)| {
                let theirs = format!("{}{suffix}", entry.name);
                (*b == base && theirs.to_lowercase() == name.to_lowercase())
                    .then_some((*d, package, entry))
            })
        });
        out.push(match known {
            Some((dir, package, entry)) => SharedFolder {
                name: entry.name.clone(),
                dir,
                path: e.path(),
                made_for: Some((package.clone(), entry.signers.clone())),
            },
            // The user's own, or of an earlier installation.
            None if shared::name_ok(&name) => SharedFolder {
                name,
                dir: MAPPED
                    .iter()
                    .find(|(_, b, _)| *b == base)
                    .map_or("", |(d, _, _)| d),
                path: e.path(),
                made_for: None,
            },
            None => continue,
        });
    }
    whole
}

impl UserFolders {
    /// `system` is where the names are kept.
    pub fn new(base: Base, system: &Path) -> Self {
        Self(Arc::new(Inner {
            base,
            file: system.join("user-folders.json"),
            state: Mutex::new(State::default()),
        }))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The folder of [`MAPPED`]'s `i` for an app called `name`.
    fn path(&self, i: usize, name: &str) -> Option<PathBuf> {
        let (_, folder, suffix) = MAPPED[i];
        Some(
            self.0
                .base
                .folder(folder)?
                .join(PARENT)
                .join(format!("{name}{suffix}")),
        )
    }

    /// What is kept of the apps' folders.
    fn load<'a>(&self, state: &'a mut State) -> io::Result<&'a mut Entries> {
        if state.entries.is_none() {
            state.entries = Some(match state_file::read(&self.0.file) {
                Ok((data, _)) => parse(&data).ok_or_else(|| {
                    io::Error::other("the names of the apps' folders are damaged")
                })?,
                Err(e) if e.kind() == io::ErrorKind::NotFound => Entries::new(),
                Err(e) => return Err(e),
            });
        }
        Ok(state.entries.get_or_insert_default())
    }

    /// The name of the app's folder, kept from the first time. An error
    /// when what is kept cannot be read or written: a guess could give the
    /// app another's folder.
    fn name(&self, state: &mut State, app: &App) -> io::Result<String> {
        let entries = self.load(state)?;
        if let Some(e) = entries.get(app.package) {
            if e.signers == app.signers {
                return Ok(e.name.clone());
            }
            if (app.rotated_from)(&e.signers) {
                let mut next = entries.clone();
                let name = e.name.clone();
                next.insert(
                    app.package.to_string(),
                    Entry {
                        name: name.clone(),
                        signers: app.signers.clone(),
                    },
                );
                self.write(&next)?;
                *entries = next;
                return Ok(name);
            }
            // Another developer's app with the same package name: the files
            // of the one before are not its own.
        }
        let wanted = folder_name(app.label, app.package);
        let free = |name: &str| {
            (0..MAPPED.len()).all(|i| {
                self.path(i, name).is_none_or(|p| {
                    // No folder there, and none that another app may get.
                    !exists(&p)
                        && !entries.values().any(|e| {
                            (0..MAPPED.len()).any(|j| {
                                self.path(j, &e.name).is_some_and(|q| {
                                    q.to_string_lossy().to_lowercase()
                                        == p.to_string_lossy().to_lowercase()
                                })
                            })
                        })
                })
            })
        };
        let name = (1..1000)
            .map(|n| match n {
                1 => wanted.clone(),
                n => format!("{wanted} ({n})"),
            })
            .find(|n| free(n))
            .ok_or_else(|| io::Error::other("no free name for the app's folder"))?;
        let mut next = entries.clone();
        next.insert(
            app.package.to_string(),
            Entry {
                name: name.clone(),
                signers: app.signers.clone(),
            },
        );
        self.write(&next)?;
        *entries = next;
        info!("user_folder_named", package = app.package, name = name);
        Ok(name)
    }

    fn write(&self, entries: &Entries) -> io::Result<()> {
        state_file::keep(&self.0.file, &text(entries))?;
        // It is read from beside the file until then. Replacing the file can
        // take long (ADR 0204), and an app's start waits here.
        let file = self.0.file.clone();
        std::thread::spawn(move || {
            static ONE: Mutex<()> = Mutex::new(());
            let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
            if let Err(e) = state_file::settle(&file) {
                warn!("user_folders_not_settled", error = e);
            }
        });
        Ok(())
    }

    /// Makes the app's folders, moves there what earlier versions kept in
    /// its data, and says where they are. A directory that cannot have one
    /// (no access lists on the volume, a link in its place, files that
    /// cannot be moved there) stays in the app's data. While no process of
    /// the app runs.
    fn open(&self, state: &mut State, app: &App) -> Vec<Mapped> {
        let name = match self.name(state, app) {
            Ok(n) => n,
            Err(e) => {
                warn!("user_folders_unavailable", package = app.package, error = e);
                return Vec::new();
            }
        };
        let mut out = Vec::new();
        for (i, (dir, _, _)) in MAPPED.iter().enumerate() {
            let Some(path) = self.path(i, &name) else {
                warn!("user_folder_missing", package = app.package, dir = dir);
                continue;
            };
            if let Err(e) = appcontainer::secure_user_folder(&path, app.sid) {
                warn!(
                    "user_folder_failed",
                    package = app.package,
                    dir = dir,
                    error = e
                );
                continue;
            }
            let mut moved = 0;
            let mut left = 0;
            // Where apps wrote by the fixed path, too.
            for old in [shared::DIR, "storage/emulated/0"] {
                match self.take_old(&app.data, &app.data.join(old).join(dir), &path) {
                    Ok((m, l)) => {
                        moved += m;
                        left += l;
                    }
                    Err(e) => {
                        left += 1;
                        warn!(
                            "user_folder_move_failed",
                            package = app.package,
                            dir = dir,
                            error = e
                        );
                    }
                }
            }
            if moved + left > 0 {
                info!(
                    "user_folder_moved",
                    package = app.package,
                    dir = dir,
                    moved = moved,
                    left = left
                );
            }
            if left > 0 && moved == 0 && is_empty(&path) {
                // Another volume, for example: all of it stays there.
                warn!("user_folder_not_used", package = app.package, dir = dir);
                let _ = std::fs::remove_dir(&path);
                continue;
            }
            if moved > 0 {
                self.give_access(app, &path, &mut LOOK_AT.clone());
            }
            out.push(Mapped::new(i, path));
        }
        out
    }

    /// Moves the contents of `old`, a directory in the app's `data`.
    fn take_old(&self, data: &Path, old: &Path, folder: &Path) -> io::Result<(usize, usize)> {
        if !exists(old) || is_empty(old) {
            return Ok((0, 0));
        }
        // The app may have put a link in the way.
        let at = |p: &Path| shared::root_path(p).map_err(|e| io::Error::other(e.to_string()));
        if !starts_with_ci(&at(old)?, &at(data)?) {
            return Err(io::Error::other("a link leads out of the app's data"));
        }
        move_into(old, folder)
    }

    /// Opens to the app what is in its folder and is not.
    fn give_access(&self, app: &App, folder: &Path, budget: &mut usize) {
        match appcontainer::open_some_below(folder, app.sid, budget) {
            Ok(0) => {}
            Ok(n) => info!("user_folder_access", package = app.package, entries = n),
            Err(e) => warn!(
                "user_folder_access_failed",
                package = app.package,
                path = folder.display(),
                error = e
            ),
        }
    }

    /// Before the app starts, while no process of it runs: makes its
    /// folders and moves there what earlier versions kept in its data.
    /// Returns what to mount, (guest directory, folder), and what keeps the
    /// folders until the app ends.
    pub fn prepare(&self, app: &App) -> (Vec<(String, PathBuf)>, InUse) {
        let started = std::time::Instant::now();
        let mut state = self.state();
        let folders = self.open(&mut state, app);
        // Files the user put there.
        let mut budget = LOOK_AT;
        for f in &folders {
            self.give_access(app, &f.path, &mut budget);
        }
        if budget == 0 {
            info!(
                "user_folder_access_partly",
                package = app.package,
                looked_at = LOOK_AT
            );
        }
        let mounts = folders
            .iter()
            .flat_map(|f| {
                let dir = MAPPED[f.index].0;
                [
                    (format!("/storage/emulated/0/{dir}"), f.path.clone()),
                    (format!("/{}/{dir}", shared::DIR), f.path.clone()),
                ]
            })
            .collect();
        let used = state.used.entry(app.package.to_string()).or_default();
        used.holders += 1;
        used.folders = folders;
        info!(
            "user_folders",
            package = app.package,
            mapped = used.folders.len(),
            ms = format!("{:.1}", started.elapsed().as_secs_f64() * 1000.0)
        );
        drop(state);
        let hold = InUse {
            folders: self.clone(),
            package: app.package.to_string(),
        };
        (mounts, hold)
    }

    /// The place of `path` in the app's `data`, as [`MAPPED`]'s `i` has no
    /// folder in use. When the app's folder or its drive only cannot be
    /// reached now, its files are there still.
    fn instead(&self, app: &App, i: usize, data: PathBuf, path: &str) -> Place {
        let name = {
            let mut state = self.state();
            self.load(&mut state)
                .ok()
                .and_then(|e| Some(e.get(app.package)?.name.clone()))
        };
        let folder = name.and_then(|n| self.path(i, &n));
        let away = folder.is_none_or(|f| {
            let base = f.parent().and_then(Path::parent);
            exists(&f) || !base.is_some_and(Path::is_dir)
        });
        if away {
            Place::instead(data, path)
        } else {
            Place::new(data, path)
        }
    }

    /// Where the file `path` of the app's shared storage is, for sysd's own
    /// work (the media store, downloads).
    pub fn place(&self, app: &App, path: &str) -> Result<Place, DocError> {
        let names = shared::names(path)?;
        let data = app.data.join(shared::DIR);
        let mapped = MAPPED
            .iter()
            .position(|(d, _, _)| names.len() > 1 && d.eq_ignore_ascii_case(names[0]));
        let Some(i) = mapped else {
            return Ok(Place::new(data, path));
        };
        let mut state = self.state();
        // While the app runs its mounts decide; else as its start would.
        if !state.used.contains_key(app.package) {
            let folders = self.open(&mut state, app);
            if !folders.iter().any(|f| f.index == i) {
                drop(state);
                return Ok(self.instead(app, i, data, path));
            }
            state.used.insert(
                app.package.to_string(),
                Used {
                    holders: 0,
                    folders,
                },
            );
        }
        let used = state.used.entry(app.package.to_string()).or_default();
        let Some(f) = used.folders.iter().find(|f| f.index == i) else {
            drop(state);
            return Ok(self.instead(app, i, data, path));
        };
        let folder = f.path.clone();
        used.holders += 1;
        drop(state);
        Ok(Place::mapped(
            folder,
            names[0],
            &names[1..].join("/"),
            InUse {
                folders: self.clone(),
                package: app.package.to_string(),
            },
        ))
    }

    /// The folder that has the app's directory `dir` of shared storage
    /// (`DCIM`); `None` before the app first had one.
    pub fn folder_of(&self, package: &str, dir: &str) -> Option<PathBuf> {
        let i = MAPPED.iter().position(|m| m.0 == dir)?;
        let (data, _) = state_file::read(&self.0.file).ok()?;
        let name = parse(&data)?.remove(package)?.name;
        self.path(i, &name)
    }

    /// The folders of all apps in the user's folders, for the apps the user
    /// lets reach them (ADR 0255). Nothing when the names cannot be read:
    /// whose a folder is would be a guess.
    pub fn all(&self) -> io::Result<Listing> {
        let entries = {
            let mut state = self.state();
            self.load(&mut state)?.clone()
        };
        let mut out = Listing::default();
        let mut seen = Vec::new();
        for (_, base, _) in MAPPED {
            if seen.contains(&base) {
                continue;
            }
            seen.push(base);
            let parent = self.0.base.folder(base).map(|b| b.join(PARENT));
            let whole = parent
                .as_deref()
                .is_some_and(|p| list_folders(p, base, &entries, &mut out.folders));
            if whole {
                continue;
            }
            for (dir, _, suffix) in MAPPED.iter().filter(|(_, b, _)| *b == base) {
                out.unseen.push(dir);
                for (package, e) in &entries {
                    let there = |f: &SharedFolder| f.name == e.name && f.dir == *dir;
                    if !out.folders.iter().any(there) {
                        out.away.push(SharedFolder {
                            name: e.name.clone(),
                            dir,
                            path: parent
                                .as_deref()
                                .map(|p| p.join(format!("{}{suffix}", e.name)))
                                .unwrap_or_default(),
                            made_for: Some((package.clone(), e.signers.clone())),
                        });
                    }
                }
            }
        }
        Ok(out)
    }

    /// The directories whose folders [`UserFolders::all`] lists.
    pub fn parents(&self) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = MAPPED
            .iter()
            .filter_map(|(_, base, _)| self.0.base.folder(*base))
            .map(|b| b.join(PARENT))
            .collect();
        v.sort();
        v.dedup();
        v
    }

    fn release(&self, package: &str) {
        let mut state = self.state();
        let Some(u) = state.used.get_mut(package) else {
            return;
        };
        u.holders -= 1;
        if u.holders > 0 {
            return;
        }
        let Some(u) = state.used.remove(package) else {
            return;
        };
        // With the lock held: nobody makes them meanwhile. Windows removes
        // only an empty directory.
        for f in u.folders {
            drop(f.keep);
            if std::fs::remove_dir(&f.path).is_ok()
                && let Some(parent) = f.path.parent()
            {
                let _ = std::fs::remove_dir(parent);
            }
        }
    }
}

#[cfg(test)]
mod tests;
