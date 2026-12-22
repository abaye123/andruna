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
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::{Value, json};

use crate::appcontainer::{self, Sid};
use crate::documents::DocError;
use crate::documents::shared::{self, Place};
use crate::documents::win::{Folder, known_folder};
use crate::{info, state_file, warn};

/// The folder of all apps in each of the user's folders.
const PARENT: &str = "Andruna";
/// The longest name of an app's folder, in characters.
const MAX_NAME: usize = 60;
/// How many entries of the app's folders are looked at before a start, for
/// files the user moved there.
const LOOK_AT: usize = 4000;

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
    /// The folders in use, by package: how many [`InUse`]s, and the
    /// directories mapped (index in [`MAPPED`], folder).
    used: HashMap<String, Used>,
}

#[derive(Clone, Default)]
struct Used {
    holders: usize,
    folders: Vec<(usize, PathBuf)>,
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
    let name = clean(label);
    if shared::name_ok(&name) {
        name
    } else {
        package.to_string()
    }
}

fn parse(data: &[u8]) -> Option<Entries> {
    let v: Value = serde_json::from_slice(data).ok()?;
    v.get("apps")?
        .as_object()?
        .iter()
        .map(|(package, e)| {
            let name = e.get("name")?.as_str()?;
            // The name goes into paths.
            if !shared::name_ok(name) {
                return None;
            }
            let signers = e
                .get("signers")?
                .as_array()?
                .iter()
                .map(|s| s.as_str().map(str::to_string))
                .collect::<Option<Vec<_>>>()?;
            Some((
                package.clone(),
                Entry {
                    name: name.to_string(),
                    signers,
                },
            ))
        })
        .collect()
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

/// Moves what is in the directory `from` into `to`, which exists: a name
/// that both have stays in `from`, except directories, whose contents are
/// moved. Returns how many entries moved and how many did not.
fn move_into(from: &Path, to: &Path) -> io::Result<(usize, usize)> {
    let (mut moved, mut left) = (0, 0);
    let entries = match std::fs::read_dir(from) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((0, 0)),
        r => r?,
    };
    for e in entries {
        let e = e?;
        let target = to.join(e.file_name());
        if !exists(&target) {
            match std::fs::rename(e.path(), &target) {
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
            continue;
        }
        let real_dir = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir());
        if real_dir(&e.path()) && real_dir(&target) {
            let (m, l) = move_into(&e.path(), &target)?;
            moved += m;
            left += l;
            // Only an empty one goes.
            let _ = std::fs::remove_dir(e.path());
        } else {
            left += 1;
        }
    }
    Ok((moved, left))
}

fn is_empty(dir: &Path) -> bool {
    std::fs::read_dir(dir).map_or(true, |mut d| d.next().is_none())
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

    /// The name of the app's folder, kept from the first time. An error
    /// when what is kept cannot be read or written: a guess could give the
    /// app another's folder.
    fn name(&self, state: &mut State, app: &App) -> io::Result<String> {
        if state.entries.is_none() {
            state.entries = Some(match state_file::read(&self.0.file) {
                Ok((data, _)) => parse(&data).ok_or_else(|| {
                    io::Error::other("the names of the apps' folders are damaged")
                })?,
                Err(e) if e.kind() == io::ErrorKind::NotFound => Entries::new(),
                Err(e) => return Err(e),
            });
        }
        let entries = state.entries.get_or_insert_default();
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
        // Else the state kept beside the file is read.
        let _ = state_file::settle(&self.0.file);
        Ok(())
    }

    /// Makes the app's folders and says where they are. A directory that
    /// cannot have one (no access lists on the volume, a link in its place)
    /// stays in the app's data.
    fn open(&self, state: &mut State, app: &App) -> Vec<(usize, PathBuf)> {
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
            out.push((i, path));
        }
        out
    }

    /// Before the app starts, while no process of it runs: makes its
    /// folders and moves there what earlier versions kept in its data.
    /// Returns what to mount, (guest directory, folder), and what keeps the
    /// folders until the app ends.
    pub fn prepare(&self, app: &App) -> (Vec<(String, PathBuf)>, InUse) {
        let started = std::time::Instant::now();
        let mut state = self.state();
        let mut folders = self.open(&mut state, app);
        let mut budget = LOOK_AT;
        folders.retain(|(i, folder)| {
            let dir = MAPPED[*i].0;
            let old = app.data.join(shared::DIR).join(dir);
            // A link the app made in its data is not followed.
            if std::fs::symlink_metadata(&old).is_ok_and(|m| m.is_dir()) && !is_empty(&old) {
                match move_into(&old, folder) {
                    // Another volume, for example: all of it stays there.
                    Ok((0, left)) if left > 0 && is_empty(folder) => {
                        warn!(
                            "user_folder_not_used",
                            package = app.package,
                            dir = dir,
                            left = left
                        );
                        let _ = std::fs::remove_dir(folder);
                        return false;
                    }
                    Ok((moved, left)) => info!(
                        "user_folder_moved",
                        package = app.package,
                        dir = dir,
                        moved = moved,
                        left = left
                    ),
                    Err(e) => {
                        warn!(
                            "user_folder_move_failed",
                            package = app.package,
                            dir = dir,
                            error = e
                        )
                    }
                }
            }
            // The files just moved, and those the user put there.
            if let Err(e) = appcontainer::inherit_some_below(folder, &mut budget) {
                warn!(
                    "user_folder_access_failed",
                    package = app.package,
                    dir = dir,
                    error = e
                );
            }
            true
        });
        if budget == 0 {
            info!(
                "user_folder_access_partly",
                package = app.package,
                looked_at = LOOK_AT
            );
        }
        let mut mounts = Vec::new();
        // The last of two mounts of a folder names its files, and names on
        // shared storage have no case: so the usual name comes last.
        for (i, folder) in &folders {
            let dir = MAPPED[*i].0;
            for name in [dir.to_lowercase(), dir.to_string()] {
                // Where an app wrote by the fixed path before, that stays.
                if is_empty(&app.data.join("storage/emulated/0").join(dir)) {
                    mounts.push((format!("/storage/emulated/0/{name}"), folder.clone()));
                }
                mounts.push((format!("/{}/{name}", shared::DIR), folder.clone()));
            }
        }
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
        let folders = match state.used.get(app.package) {
            Some(u) => u.folders.clone(),
            None => {
                let f = self.open(&mut state, app);
                // What its start has not moved yet is still there.
                f.into_iter()
                    .filter(|(i, _)| is_empty(&data.join(MAPPED[*i].0)))
                    .collect()
            }
        };
        let Some((_, folder)) = folders.iter().find(|(j, _)| *j == i) else {
            return Ok(Place::new(data, path));
        };
        // The user may have deleted it meanwhile.
        if !exists(folder)
            && let Err(e) = appcontainer::secure_user_folder(folder, app.sid)
        {
            return Err(DocError::Io(io::Error::other(e.to_string())));
        }
        let used = state.used.entry(app.package.to_string()).or_insert(Used {
            holders: 0,
            folders: folders.clone(),
        });
        used.holders += 1;
        drop(state);
        Ok(Place::mapped(
            folder.clone(),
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
        for (_, f) in &u.folders {
            if std::fs::remove_dir(f).is_ok()
                && let Some(parent) = f.parent()
            {
                let _ = std::fs::remove_dir(parent);
            }
        }
    }
}

#[cfg(test)]
mod tests;
