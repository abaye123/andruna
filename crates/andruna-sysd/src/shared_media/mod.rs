//! The shared storage of all apps, for the apps the user lets have it (ADR
//! 0255), and the media store's index over it ([`index`], ADR 0256).
//!
//! Every app's folders in the user's folders ([`crate::user_folders`]) are
//! one tree, `Andruna/<folder>/<directory>/...`. This is the one place that
//! decides what an app may do in it, at each request and from the user's
//! own answers; neither the system server nor the app's process decides.
//!
//! What holds, whoever asks:
//! - an app without the permission learns nothing: every path of the tree
//!   is "not found";
//! - the permission counts for the file Windows opened, by the name it has,
//!   not for the path that was asked for (short names, links);
//! - only files below an app's folder for a mapped directory are reached:
//!   never an app's data, never the user's other files;
//! - a file of another app is changed only with write access, or by the
//!   user's answer for this very file ([`SharedMedia::ask`]);
//! - where another app's picture or video was taken is only for who may
//!   know it: the others read a copy without it ([`redacted`]);
//! - what an app may do ends with the permission or with its process.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use andruna_ipc::media::{
    FileEntry, FileReply, FileRequest, MediaAction, MediaKind, Request, Response, access,
};

use crate::documents::shared::{self, How, Place};
use crate::documents::{DocError, Mode, mime, win as files};
use crate::info;
use crate::user_folders::{Listing, SharedFolder};
use redacted::Redacted;

pub mod index;
mod redacted;
mod win;

pub use index::Index;

/// The tree's name in shared storage (andruna-lx's `fs::shared::NAME`).
pub const TREE: &str = "Andruna";
/// The most files one question to the user is about
/// (`MediaStore.create*Request` allows 2000).
pub const MAX_ASKED: usize = 2000;
/// The most files an app may have been given by answers.
const MAX_ALLOWED: usize = 20_000;
/// The most entries in one answer to a listing.
const LIST_PAGE: usize = 1000;

/// What this needs of sysd.
pub trait Host: Send + Sync {
    /// The apps' folders that are there now, and what cannot be seen.
    fn folders(&self) -> io::Result<Listing>;
    /// Where they are.
    fn parents(&self) -> Vec<PathBuf>;
    /// The process of the app that runs now.
    fn running(&self, package: &str) -> Option<u32>;
    /// The installed app whose folder it is, and its uid: the package it was
    /// made for, signed as then.
    fn owner(&self, folder: &SharedFolder) -> Option<(String, u32)>;
    /// Bits of [`access`], from the user's answers.
    fn access(&self, package: &str) -> u32;
    /// Whether the app may know where other apps' pictures were taken.
    fn sees_locations(&self, package: &str) -> bool;
    /// The app looks for media: one below API 23, which cannot ask itself,
    /// has the user asked now, without waiting for the answer.
    fn first_use(&self, package: &str);
    /// A file of the app's own shared storage.
    fn own(&self, package: &str, path: &str) -> Result<Place, DocError>;
    /// Asks the user, whether `package` may do `action` with `names`.
    fn ask(&self, package: &str, action: MediaAction, names: &[String]) -> bool;
    /// The index has changes.
    fn changed(&self);
}

/// A file by its volume and id.
type FileId = (u64, u128);

/// A place in the tree.
#[derive(Debug)]
enum At {
    Root,
    /// An app's folder.
    Folder(Vec<SharedFolder>),
    /// Below one of its directories; the path is empty for itself.
    Below(SharedFolder, String),
}

/// Whether `path` is in the tree, not in the app's own storage.
pub fn in_tree(path: &str) -> bool {
    path.split('/')
        .next()
        .is_some_and(|n| n.eq_ignore_ascii_case(TREE))
}

fn same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// A `ParcelFileDescriptor` mode.
fn how_of(mode: &str) -> Result<How, DocError> {
    let m = Mode::parse(mode).ok_or_else(|| DocError::Invalid(format!("bad mode `{mode}`")))?;
    Ok(How {
        read: m.read,
        write: m.write,
        append: m.append,
        truncate: m.truncate,
        create: m.write,
        ..How::default()
    })
}

/// What a file is, by the name it has on the disk.
fn kind_of(p: &Path) -> MediaKind {
    let name = p.file_name().map(|n| n.to_string_lossy());
    MediaKind::of_mime(mime::for_name(&name.unwrap_or_default()))
}

pub struct SharedMedia {
    host: Arc<dyn Host>,
    index: Arc<Index>,
    /// The files of other apps the user let an app change.
    allowed: Mutex<HashMap<String, HashSet<FileId>>>,
    copies: redacted::Copies,
}

impl SharedMedia {
    pub fn new(host: Arc<dyn Host>, system: &Path) -> Self {
        Self {
            copies: redacted::Copies::new(system.join("media-copies")),
            index: Index::new(host.clone(), system),
            host,
            allowed: Mutex::default(),
        }
    }

    pub fn index(&self) -> &Arc<Index> {
        &self.index
    }

    fn allowed(&self) -> MutexGuard<'_, HashMap<String, HashSet<FileId>>> {
        self.allowed.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The app's process ended, or the app is gone: what the user allowed
    /// for single files ends.
    pub fn forget(&self, package: &str) {
        self.allowed().remove(package);
    }

    fn find(&self, path: &str) -> Result<At, DocError> {
        let names = shared::names(path)?;
        let (tree, rest) = names.split_first().ok_or(DocError::NotFound)?;
        if !tree.eq_ignore_ascii_case(TREE) {
            return Err(DocError::NotFound);
        }
        let Some((folder, rest)) = rest.split_first() else {
            return Ok(At::Root);
        };
        let mut all = self.host.folders()?.folders;
        all.retain(|f| same(&f.name, folder));
        let Some((dir, rest)) = rest.split_first() else {
            return if all.is_empty() {
                Err(DocError::NotFound)
            } else {
                Ok(At::Folder(all))
            };
        };
        let f = all.into_iter().find(|f| f.dir.eq_ignore_ascii_case(dir));
        Ok(At::Below(f.ok_or(DocError::NotFound)?, rest.join("/")))
    }

    /// Whether `package` may do this with the open file `f`, which Windows
    /// resolved to `at`. Asked when the file is open and before it is used,
    /// so a permission taken back meanwhile counts.
    fn check(
        &self,
        package: &str,
        folder: &SharedFolder,
        write: bool,
        f: &File,
        at: &Path,
    ) -> Result<(), DocError> {
        let bits = self.host.access(package);
        if bits == 0 {
            return Err(DocError::NotFound);
        }
        if self.owns(package, folder) {
            return Ok(());
        }
        if bits & kind_of(at).access() == 0 {
            return Err(DocError::NotFound);
        }
        if !write || bits & access::WRITE != 0 {
            return Ok(());
        }
        let id = files::file_id(f)?;
        let given = self.allowed().get(package).is_some_and(|a| a.contains(&id));
        if given { Ok(()) } else { Err(DocError::Denied) }
    }

    fn owns(&self, package: &str, folder: &SharedFolder) -> bool {
        self.host.owner(folder).is_some_and(|(p, _)| p == package)
    }

    /// The error `e` of a file that `package` asked for by `path`: one it may
    /// not see is not there, whatever is wrong with it.
    fn hide(&self, package: &str, folder: &SharedFolder, path: &str, e: DocError) -> DocError {
        let kind = kind_of(Path::new(path)).access();
        // A short name (`SECRET~1.JPG`) does not tell the kind.
        let seen = !path.contains('~') && self.host.access(package) & kind != 0;
        if seen || self.owns(package, folder) {
            e
        } else {
            DocError::NotFound
        }
    }

    /// Whether the app may make new files among another app's.
    fn may_create(&self, package: &str, folder: &SharedFolder) -> bool {
        self.host.access(package) & access::WRITE != 0 || self.owns(package, folder)
    }

    /// Opens a file of the tree as `package` may, for `reader`: itself, or
    /// the app it granted the file to. Its size.
    pub fn open(
        &self,
        package: &str,
        reader: &str,
        path: &str,
        how: How,
    ) -> Result<(File, u64), DocError> {
        if self.host.access(package) == 0 {
            return Err(DocError::NotFound);
        }
        let At::Below(folder, rest) = self.find(path)? else {
            return Err(DocError::NotFound);
        };
        if rest.is_empty() {
            return Err(DocError::NotFound);
        }
        let write = how.write || how.truncate;
        let mut how = How {
            folders: false,
            ..how
        };
        if how.create && !self.may_create(package, &folder) {
            if how.new {
                return Err(DocError::Denied);
            }
            // Only one that is there.
            how.create = false;
        }
        let f = shared::open_checked(&folder.path, &rest, how, &|f, at| {
            self.check(package, &folder, write, f, at)
        })
        .map_err(|e| self.hide(package, &folder, &rest, e))?;
        if self.owns(reader, &folder) {
            return Ok(f);
        }
        self.without_location(reader, how, f)
    }

    /// The file `f` of another app, opened as `how`, as `reader` may read it.
    fn without_location(
        &self,
        reader: &str,
        how: How,
        (mut f, size): (File, u64),
    ) -> Result<(File, u64), DocError> {
        // Without reading, or of a file emptied just now, there is none.
        if !how.read || size == 0 || self.host.sees_locations(reader) {
            return Ok((f, size));
        }
        let kind = kind_of(&files::final_path(&f)?);
        if !matches!(kind, MediaKind::Image | MediaKind::Video) {
            return Ok((f, size));
        }
        let redacted = self.copies.of(&mut f, size, !how.write);
        match redacted.map_err(DocError::Io)? {
            Err(redacted::Wait) => Err(DocError::Again),
            Ok(Redacted::Itself) => Ok((f, size)),
            Ok(Redacted::Copy(copy, size)) => Ok((copy, size)),
            // What it writes must reach the file, which it may not read.
            Ok(Redacted::Located) => Err(DocError::Io(io::Error::other(
                "the file says where it was taken, which the app may not read: \
                 it can be opened to read or to write, not for both",
            ))),
        }
    }

    /// A file of an app's own storage, opened in `mode`, for the app
    /// `reader` that it granted it to.
    pub fn for_reader(
        &self,
        reader: &str,
        mode: &str,
        f: (File, u64),
    ) -> Result<(File, u64), DocError> {
        self.without_location(reader, how_of(mode)?, f)
    }

    /// [`SharedMedia::open`] in a `ParcelFileDescriptor` mode.
    pub fn open_mode(
        &self,
        package: &str,
        reader: &str,
        path: &str,
        mode: &str,
    ) -> Result<(File, u64), DocError> {
        self.open(package, reader, path, how_of(mode)?)
    }

    /// Deletes a file of the tree for `package`.
    pub fn delete(&self, package: &str, path: &str) -> Result<(), DocError> {
        if self.host.access(package) == 0 {
            return Err(DocError::NotFound);
        }
        let At::Below(folder, rest) = self.find(path)? else {
            return Err(DocError::Denied);
        };
        shared::delete_checked(&folder.path, &rest, &|f, at| {
            self.check(package, &folder, true, f, at)
        })
        .map_err(|e| self.hide(package, &folder, &rest, e))?;
        self.index
            .deleted(&folder.name, &format!("{}/{rest}", folder.dir));
        Ok(())
    }

    /// Renames a file of the app's own storage, or of the tree within its
    /// app's folder.
    fn rename(&self, package: &str, from: &str, to: &str) -> Result<(), DocError> {
        if !in_tree(from) && !in_tree(to) {
            let (from, to) = (self.host.own(package, from)?, self.host.own(package, to)?);
            return shared::rename_checked(&from, &to, &|_, _| Ok(()));
        }
        if self.host.access(package) == 0 {
            return Err(DocError::NotFound);
        }
        let (At::Below(a, x), At::Below(b, y)) = (self.find(from)?, self.find(to)?) else {
            return Err(DocError::Denied);
        };
        if a.name != b.name || a.made_for != b.made_for {
            return Err(DocError::Denied);
        }
        shared::rename_checked(
            &Place::new(a.path.clone(), &x),
            &Place::new(b.path, &y),
            &|f, at| self.check(package, &a, true, f, at),
        )
    }

    /// Asks the user whether `package` may do `action` with the files
    /// `paths` of the tree, which it must be able to read. After a yes to
    /// writing or deleting it may change them; the trash and the favorites
    /// are the media store's own marks.
    fn ask(&self, package: &str, action: MediaAction, paths: &[String]) -> Result<bool, DocError> {
        if paths.is_empty() || paths.len() > MAX_ASKED {
            return Err(DocError::Invalid("too many files, or none".into()));
        }
        let (mut ids, mut names) = (Vec::new(), Vec::new());
        for p in paths {
            let At::Below(folder, rest) = self.find(p)? else {
                return Err(DocError::NotFound);
            };
            let (f, at) = shared::look(&folder.path, &rest)?;
            if f.metadata()?.is_dir() {
                return Err(DocError::NotFound);
            }
            self.check(package, &folder, false, &f, &at)?;
            ids.push(files::file_id(&f)?);
            names.push(
                at.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            );
        }
        // An answer is for the process that asked: another app may hold the
        // request of one that ended.
        let process = self.host.running(package).ok_or(DocError::Denied)?;
        let yes = self.host.ask(package, action, &names);
        // Held until the end: `forget` comes after the process is gone.
        let mut all = self.allowed();
        let yes = yes && self.host.running(package) == Some(process);
        info!(
            "media_request",
            package = package,
            action = format!("{action:?}"),
            files = ids.len(),
            allowed = yes
        );
        if yes && matches!(action, MediaAction::Write | MediaAction::Delete) {
            let mine = all.entry(package.to_string()).or_default();
            if mine.len() + ids.len() > MAX_ALLOWED {
                // The app is asked again for the older ones.
                mine.clear();
            }
            mine.extend(ids);
        }
        Ok(yes)
    }

    /// Answers the media store for `package`.
    pub fn answer(&self, package: &str, request: Request) -> Result<Response, DocError> {
        Ok(match request {
            Request::Access => Response::Access(self.host.access(package)),
            Request::Sync { session, after } => {
                // The app itself looks for media.
                self.host.first_use(package);
                self.index.sync(session, after)?
            }
            Request::Move { from, to } => {
                self.rename(package, &from, &to)?;
                self.index.poke();
                Response::Done
            }
            Request::Ask { action, paths } => Response::Answer(self.ask(package, action, &paths)?),
        })
    }

    /// Answers a process of `package`; `give` puts a file into it.
    pub fn file(
        &self,
        package: &str,
        request: FileRequest,
        give: impl FnOnce(File) -> io::Result<u64>,
    ) -> FileReply {
        self.file_reply(package, request, give)
            .unwrap_or_else(|e| FileReply::Error(errno(&e)))
    }

    fn file_reply(
        &self,
        package: &str,
        request: FileRequest,
        give: impl FnOnce(File) -> io::Result<u64>,
    ) -> Result<FileReply, DocError> {
        Ok(match request {
            FileRequest::Open {
                path,
                read,
                write,
                append,
                create,
                new,
                truncate,
            } => {
                let how = How {
                    read,
                    write,
                    append,
                    // Windows creates only with a handle that writes.
                    create: create && write,
                    new,
                    truncate: truncate && write,
                    folders: false,
                };
                FileReply::Handle(give(self.open(package, package, &path, how)?.0)?)
            }
            FileRequest::Stat { path } => self.stat(package, &path, give)?,
            FileRequest::List { path, from } => {
                let mut entries = self.list(package, &path)?;
                let from = (from as usize).min(entries.len());
                let mut entries = entries.split_off(from);
                let more = entries.len() > LIST_PAGE;
                entries.truncate(LIST_PAGE);
                FileReply::Entries { entries, more }
            }
            FileRequest::Delete { path } => {
                self.delete(package, &path)?;
                FileReply::Done
            }
        })
    }

    fn stat(
        &self,
        package: &str,
        path: &str,
        give: impl FnOnce(File) -> io::Result<u64>,
    ) -> Result<FileReply, DocError> {
        if self.host.access(package) == 0 {
            return Err(DocError::NotFound);
        }
        let (folder, rest) = match self.find(path)? {
            At::Root => return Ok(FileReply::Directory { modified_ms: 0 }),
            At::Folder(all) => {
                let modified = all.iter().filter_map(|f| f.path.metadata().ok());
                return Ok(FileReply::Directory {
                    modified_ms: modified
                        .map(|m| index::unix_ms(m.last_write_time()))
                        .max()
                        .unwrap_or(0),
                });
            }
            At::Below(folder, rest) => (folder, rest),
        };
        let (f, at) =
            shared::look(&folder.path, &rest).map_err(|e| self.hide(package, &folder, &rest, e))?;
        let md = f.metadata()?;
        if md.is_dir() {
            return Ok(FileReply::Directory {
                modified_ms: index::unix_ms(md.last_write_time()),
            });
        }
        self.check(package, &folder, false, &f, &at)?;
        Ok(FileReply::Handle(give(f)?))
    }

    /// The entries of a directory that `package` may see, by name.
    fn list(&self, package: &str, path: &str) -> Result<Vec<FileEntry>, DocError> {
        let bits = self.host.access(package);
        if bits == 0 {
            return Err(DocError::NotFound);
        }
        let directory = |name: String| FileEntry {
            name,
            directory: true,
        };
        let mut out: Vec<FileEntry> = match self.find(path)? {
            At::Root => self
                .host
                .folders()?
                .folders
                .into_iter()
                .map(|f| directory(f.name))
                .collect(),
            At::Folder(all) => all.iter().map(|f| directory(f.dir.into())).collect(),
            At::Below(folder, rest) => {
                let own = self.owns(package, &folder);
                // Also for a file, which cannot be listed: whether it is there
                // is not told here.
                shared::list(&folder.path, &rest)
                    .map_err(|_| DocError::NotFound)?
                    .into_iter()
                    .filter(|e| {
                        let kind = MediaKind::of_mime(mime::for_name(&e.name));
                        shared::name_ok(&e.name)
                            && !e.link
                            && (e.is_dir() || own || bits & kind.access() != 0)
                    })
                    .map(|e| FileEntry {
                        directory: e.is_dir(),
                        name: e.name,
                    })
                    .collect()
            }
        };
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out.dedup();
        Ok(out)
    }
}

/// The Linux errno of an error.
fn errno(e: &DocError) -> i32 {
    match e {
        DocError::NotFound => 2,
        // `EAGAIN`, which no file gives for another reason.
        DocError::Again => andruna_ipc::media::AGAIN,
        DocError::Denied => 13,
        DocError::Io(e) if e.kind() == io::ErrorKind::AlreadyExists => 17,
        DocError::Io(e) if e.kind() == io::ErrorKind::StorageFull => 28,
        // Names Windows cannot have are not there.
        DocError::Invalid(_) => 22,
        _ => 5,
    }
}

#[cfg(test)]
mod tests;
