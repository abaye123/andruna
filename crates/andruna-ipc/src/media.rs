//! The shared storage of all apps, as the media store and app processes ask
//! sysd for it (ADR 0255, ADR 0256).
//!
//! Every app's folders in the user's folders (ADR 0236) together are one
//! tree, `Andruna/<folder>/<directory>/...` (`Andruna/Camera app/DCIM/a.jpg`),
//! which an app that the user gave the permission sees below its own shared
//! storage. sysd decides at each request what the asking app may do.
//!
//! Two channels carry it. The system server's media store sends a
//! [`Request`] in [`crate::broker::Call::Media`] and gets a [`Response`] in
//! [`crate::broker::Reply::Media`]. An app's process sends a [`FileRequest`]
//! in [`crate::host::FromHost::Storage`] for a path it opened itself, and
//! gets a [`FileReply`].
//!
//! Both are `u8` op and the op's fields; integers are little-endian, strings
//! a `u32` byte length and UTF-8, lists a `u32` count and the items, booleans
//! a `u8`.

use crate::broker::DecodeError;

/// What [`Response::Access`] says an app may do with other apps' files.
pub mod access {
    pub const IMAGES: u32 = 1;
    pub const VIDEO: u32 = 2;
    pub const AUDIO: u32 = 4;
    /// Files that are no media, too.
    pub const OTHER: u32 = 8;
    /// Change and delete them without a question.
    pub const WRITE: u32 = 16;
}

/// `MediaStore.Files.FileColumns.MEDIA_TYPE_*`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MediaKind {
    #[default]
    None,
    Image,
    Audio,
    Video,
}

impl MediaKind {
    pub fn to_u8(self) -> u8 {
        self as u8
    }

    pub fn from_u8(v: u8) -> Option<Self> {
        Some(match v {
            0 => Self::None,
            1 => Self::Image,
            2 => Self::Audio,
            3 => Self::Video,
            _ => return None,
        })
    }

    pub fn of_mime(mime: &str) -> Self {
        match mime.split('/').next() {
            Some("image") => Self::Image,
            Some("audio") => Self::Audio,
            Some("video") => Self::Video,
            _ => Self::None,
        }
    }

    /// The [`access`] bit that lets an app read such a file.
    pub fn access(self) -> u32 {
        match self {
            Self::None => access::OTHER,
            Self::Image => access::IMAGES,
            Self::Audio => access::AUDIO,
            Self::Video => access::VIDEO,
        }
    }
}

/// What the media store asks the user for the app (`MediaStore.create*Request`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaAction {
    Write,
    Trash,
    Untrash,
    Favorite,
    Unfavorite,
    Delete,
}

impl MediaAction {
    pub fn to_u8(self) -> u8 {
        self as u8
    }

    pub fn from_u8(v: u8) -> Option<Self> {
        Some(match v {
            0 => Self::Write,
            1 => Self::Trash,
            2 => Self::Untrash,
            3 => Self::Favorite,
            4 => Self::Unfavorite,
            5 => Self::Delete,
            _ => return None,
        })
    }
}

/// What is read from a media file itself; zero and empty where it says
/// nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MediaInfo {
    pub width: u32,
    pub height: u32,
    /// Degrees clockwise: 0, 90, 180 or 270.
    pub orientation: u16,
    pub duration_ms: u64,
    /// When it was taken, ms since the Unix epoch.
    pub taken_ms: i64,
    pub title: String,
    pub artist: String,
    pub album: String,
}

/// One file of the tree.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MediaItem {
    /// The app's folder.
    pub folder: String,
    /// The path in that app's shared storage (`DCIM/Camera/a.jpg`).
    pub path: String,
    /// The installed app whose folder it is, or empty.
    pub owner: String,
    /// Its uid, 0 without an owner.
    pub owner_uid: u32,
    pub kind: MediaKind,
    pub mime_type: String,
    pub size: u64,
    pub modified_ms: i64,
    pub info: MediaInfo,
}

/// The media store's request, for the caller of the broker call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// [`Response::Access`].
    Access,
    /// What changed in the tree since `after` of `session` (0: everything):
    /// [`Response::Items`].
    Sync { session: u64, after: u64 },
    /// Renames a file of the app's shared storage, or of the tree below it,
    /// within its folder: [`Response::Done`].
    Move { from: String, to: String },
    /// Asks the user whether the app may do `action` with the files `paths`
    /// of the tree: [`Response::Answer`]. After "Allow" the app may change
    /// or delete them.
    Ask {
        action: MediaAction,
        paths: Vec<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Response {
    /// Bits of [`access`].
    Access(u32),
    Items {
        /// Names the run of the index that `upto` belongs to.
        session: u64,
        /// What to ask after the next time.
        upto: u64,
        /// There is more to ask for now.
        more: bool,
        /// What was sent before does not count any more.
        reset: bool,
        items: Vec<MediaItem>,
        /// (folder, path) of files that are gone.
        removed: Vec<(String, String)>,
    },
    Done,
    Answer(bool),
}

/// What an app's process asks for a path below `Andruna` in its shared
/// storage. Paths begin with that name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileRequest {
    /// [`FileReply::Handle`].
    Open {
        path: String,
        read: bool,
        write: bool,
        append: bool,
        create: bool,
        /// With `create`: only when there is no such file.
        new: bool,
        truncate: bool,
    },
    /// [`FileReply::Handle`], which reads only attributes, or
    /// [`FileReply::Directory`].
    Stat { path: String },
    /// The entries from number `from` on: [`FileReply::Entries`].
    List { path: String, from: u32 },
    /// Deletes a file: [`FileReply::Done`].
    Delete { path: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileEntry {
    pub name: String,
    pub directory: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileReply {
    /// The value of a handle in the app's process, which owns it.
    Handle(u64),
    Directory {
        modified_ms: i64,
    },
    Entries {
        entries: Vec<FileEntry>,
        more: bool,
    },
    Done,
    /// A Linux errno; [`AGAIN`] when the file is not ready yet.
    Error(i32),
}

/// `EAGAIN`: making the file ready takes longer than an answer may, so the
/// process asks again. sysd ends it when it gets nowhere.
pub const AGAIN: i32 = 11;
/// How long a process waits before it asks again.
pub const AGAIN_AFTER: std::time::Duration = std::time::Duration::from_millis(100);

#[derive(Default)]
struct W(Vec<u8>);

impl W {
    fn op(op: u8) -> Self {
        Self(vec![op])
    }
    fn u8(&mut self, v: u8) -> &mut Self {
        self.0.push(v);
        self
    }
    fn bool(&mut self, v: bool) -> &mut Self {
        self.u8(u8::from(v))
    }
    fn u32(&mut self, v: u32) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn u64(&mut self, v: u64) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn str(&mut self, s: &str) -> &mut Self {
        self.u32(s.len() as u32);
        self.0.extend_from_slice(s.as_bytes());
        self
    }
}

struct R<'a>(&'a [u8]);

impl<'a> R<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        if n > self.0.len() {
            return Err(DecodeError::Truncated);
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn array<const N: usize>(&mut self) -> Result<[u8; N], DecodeError> {
        self.take(N)?.try_into().map_err(|_| DecodeError::Truncated)
    }
    fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.array::<1>()?[0])
    }
    fn bool(&mut self) -> Result<bool, DecodeError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            v => Err(DecodeError::UnknownKind(v.into())),
        }
    }
    fn u32(&mut self) -> Result<u32, DecodeError> {
        self.array().map(u32::from_le_bytes)
    }
    fn u64(&mut self) -> Result<u64, DecodeError> {
        self.array().map(u64::from_le_bytes)
    }
    fn str(&mut self) -> Result<String, DecodeError> {
        let n = self.u32()? as usize;
        String::from_utf8(self.take(n)?.to_vec()).map_err(|_| DecodeError::InvalidUtf8)
    }
    /// A list whose items have at least `least` bytes each.
    fn list<T>(
        &mut self,
        least: usize,
        mut item: impl FnMut(&mut Self) -> Result<T, DecodeError>,
    ) -> Result<Vec<T>, DecodeError> {
        let n = self.u32()? as usize;
        if n > self.0.len() / least {
            return Err(DecodeError::Truncated);
        }
        (0..n).map(|_| item(self)).collect()
    }
    fn end<T>(self, v: T) -> Result<T, DecodeError> {
        if self.0.is_empty() {
            Ok(v)
        } else {
            Err(DecodeError::TrailingBytes)
        }
    }
}

fn unknown(op: u8) -> DecodeError {
    DecodeError::UnknownKind(op.into())
}

impl Request {
    pub fn encode(&self) -> Vec<u8> {
        let mut w;
        match self {
            Self::Access => w = W::op(1),
            Self::Sync { session, after } => {
                w = W::op(2);
                w.u64(*session).u64(*after);
            }
            Self::Move { from, to } => {
                w = W::op(3);
                w.str(from).str(to);
            }
            Self::Ask { action, paths } => {
                w = W::op(4);
                w.u8(action.to_u8()).u32(paths.len() as u32);
                for p in paths {
                    w.str(p);
                }
            }
        }
        w.0
    }

    pub fn decode(b: &[u8]) -> Result<Self, DecodeError> {
        let mut r = R(b);
        let v = match r.u8()? {
            1 => Self::Access,
            2 => Self::Sync {
                session: r.u64()?,
                after: r.u64()?,
            },
            3 => Self::Move {
                from: r.str()?,
                to: r.str()?,
            },
            4 => {
                let a = r.u8()?;
                Self::Ask {
                    action: MediaAction::from_u8(a).ok_or_else(|| unknown(a))?,
                    paths: r.list(4, R::str)?,
                }
            }
            op => return Err(unknown(op)),
        };
        r.end(v)
    }
}

impl Response {
    pub fn encode(&self) -> Vec<u8> {
        let mut w;
        match self {
            Self::Access(bits) => {
                w = W::op(0x81);
                w.u32(*bits);
            }
            Self::Items {
                session,
                upto,
                more,
                reset,
                items,
                removed,
            } => {
                w = W::op(0x82);
                w.u64(*session).u64(*upto).bool(*more).bool(*reset);
                w.u32(items.len() as u32);
                for i in items {
                    w.str(&i.folder)
                        .str(&i.path)
                        .str(&i.owner)
                        .u32(i.owner_uid)
                        .u8(i.kind.to_u8())
                        .str(&i.mime_type)
                        .u64(i.size)
                        .u64(i.modified_ms as u64);
                    let m = &i.info;
                    w.u32(m.width)
                        .u32(m.height)
                        .u32(m.orientation.into())
                        .u64(m.duration_ms)
                        .u64(m.taken_ms as u64)
                        .str(&m.title)
                        .str(&m.artist)
                        .str(&m.album);
                }
                w.u32(removed.len() as u32);
                for (folder, path) in removed {
                    w.str(folder).str(path);
                }
            }
            Self::Done => w = W::op(0x83),
            Self::Answer(yes) => {
                w = W::op(0x84);
                w.bool(*yes);
            }
        }
        w.0
    }

    pub fn decode(b: &[u8]) -> Result<Self, DecodeError> {
        let mut r = R(b);
        let v = match r.u8()? {
            0x81 => Self::Access(r.u32()?),
            0x82 => Self::Items {
                session: r.u64()?,
                upto: r.u64()?,
                more: r.bool()?,
                reset: r.bool()?,
                items: r.list(77, |r| {
                    Ok(MediaItem {
                        folder: r.str()?,
                        path: r.str()?,
                        owner: r.str()?,
                        owner_uid: r.u32()?,
                        kind: {
                            let k = r.u8()?;
                            MediaKind::from_u8(k).ok_or_else(|| unknown(k))?
                        },
                        mime_type: r.str()?,
                        size: r.u64()?,
                        modified_ms: r.u64()? as i64,
                        info: MediaInfo {
                            width: r.u32()?,
                            height: r.u32()?,
                            orientation: r.u32()? as u16,
                            duration_ms: r.u64()?,
                            taken_ms: r.u64()? as i64,
                            title: r.str()?,
                            artist: r.str()?,
                            album: r.str()?,
                        },
                    })
                })?,
                removed: r.list(8, |r| Ok((r.str()?, r.str()?)))?,
            },
            0x83 => Self::Done,
            0x84 => Self::Answer(r.bool()?),
            op => return Err(unknown(op)),
        };
        r.end(v)
    }
}

impl FileRequest {
    pub fn path(&self) -> &str {
        match self {
            Self::Open { path, .. }
            | Self::Stat { path }
            | Self::List { path, .. }
            | Self::Delete { path } => path,
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w;
        match self {
            Self::Open {
                path,
                read,
                write,
                append,
                create,
                new,
                truncate,
            } => {
                w = W::op(1);
                w.str(path)
                    .bool(*read)
                    .bool(*write)
                    .bool(*append)
                    .bool(*create)
                    .bool(*new)
                    .bool(*truncate);
            }
            Self::Stat { path } => {
                w = W::op(2);
                w.str(path);
            }
            Self::List { path, from } => {
                w = W::op(3);
                w.str(path).u32(*from);
            }
            Self::Delete { path } => {
                w = W::op(4);
                w.str(path);
            }
        }
        w.0
    }

    pub fn decode(b: &[u8]) -> Result<Self, DecodeError> {
        let mut r = R(b);
        let v = match r.u8()? {
            1 => Self::Open {
                path: r.str()?,
                read: r.bool()?,
                write: r.bool()?,
                append: r.bool()?,
                create: r.bool()?,
                new: r.bool()?,
                truncate: r.bool()?,
            },
            2 => Self::Stat { path: r.str()? },
            3 => Self::List {
                path: r.str()?,
                from: r.u32()?,
            },
            4 => Self::Delete { path: r.str()? },
            op => return Err(unknown(op)),
        };
        r.end(v)
    }
}

impl FileReply {
    pub fn encode(&self) -> Vec<u8> {
        let mut w;
        match self {
            Self::Handle(h) => {
                w = W::op(0x81);
                w.u64(*h);
            }
            Self::Directory { modified_ms } => {
                w = W::op(0x82);
                w.u64(*modified_ms as u64);
            }
            Self::Entries { entries, more } => {
                w = W::op(0x83);
                w.bool(*more).u32(entries.len() as u32);
                for e in entries {
                    w.bool(e.directory).str(&e.name);
                }
            }
            Self::Done => w = W::op(0x84),
            Self::Error(e) => {
                w = W::op(0x85);
                w.u32(*e as u32);
            }
        }
        w.0
    }

    pub fn decode(b: &[u8]) -> Result<Self, DecodeError> {
        let mut r = R(b);
        let v = match r.u8()? {
            0x81 => Self::Handle(r.u64()?),
            0x82 => Self::Directory {
                modified_ms: r.u64()? as i64,
            },
            0x83 => Self::Entries {
                more: r.bool()?,
                entries: r.list(5, |r| {
                    Ok(FileEntry {
                        directory: r.bool()?,
                        name: r.str()?,
                    })
                })?,
            },
            0x84 => Self::Done,
            0x85 => Self::Error(r.u32()? as i32),
            op => return Err(unknown(op)),
        };
        r.end(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn requests() -> Vec<Request> {
        vec![
            Request::Access,
            Request::Sync {
                session: 7,
                after: 9,
            },
            Request::Move {
                from: "DCIM/a.jpg".into(),
                to: "Pictures/ב.jpg".into(),
            },
            Request::Ask {
                action: MediaAction::Delete,
                paths: vec!["Andruna/A/DCIM/a.jpg".into(), String::new()],
            },
        ]
    }

    fn responses() -> Vec<Response> {
        vec![
            Response::Access(access::IMAGES | access::WRITE),
            Response::Items {
                session: 1,
                upto: 2,
                more: true,
                reset: false,
                items: vec![MediaItem::default(); 2],
                removed: vec![("A".into(), "DCIM/a.jpg".into())],
            },
            Response::Done,
            Response::Answer(true),
        ]
    }

    fn files() -> Vec<FileRequest> {
        vec![
            FileRequest::Open {
                path: "Andruna/A/DCIM/a.jpg".into(),
                read: true,
                write: false,
                append: false,
                create: false,
                new: false,
                truncate: false,
            },
            FileRequest::Stat {
                path: "Andruna".into(),
            },
            FileRequest::List {
                path: "Andruna".into(),
                from: 3,
            },
            FileRequest::Delete {
                path: "Andruna/x".into(),
            },
        ]
    }

    fn replies() -> Vec<FileReply> {
        vec![
            FileReply::Handle(0x1234),
            FileReply::Directory { modified_ms: -5 },
            FileReply::Entries {
                entries: vec![FileEntry {
                    name: "DCIM".into(),
                    directory: true,
                }],
                more: false,
            },
            FileReply::Done,
            FileReply::Error(13),
        ]
    }

    /// Every message comes back the same, and one that is cut, longer or
    /// changed never panics.
    fn check<T: PartialEq + std::fmt::Debug>(
        v: &T,
        bytes: Vec<u8>,
        decode: impl Fn(&[u8]) -> Result<T, DecodeError>,
    ) {
        assert_eq!(decode(&bytes).as_ref(), Ok(v));
        for n in 0..bytes.len() {
            assert!(decode(&bytes[..n]).is_err(), "{v:?} cut at {n}");
            for bit in 0..8 {
                let mut b = bytes.clone();
                b[n] ^= 1 << bit;
                let _ = decode(&b);
            }
        }
        let mut more = bytes;
        more.push(0);
        assert_eq!(decode(&more), Err(DecodeError::TrailingBytes));
    }

    #[test]
    fn messages_round_trip_and_damaged_ones_are_refused() {
        for v in requests() {
            check(&v, v.encode(), Request::decode);
        }
        for v in responses() {
            check(&v, v.encode(), Response::decode);
        }
        for v in files() {
            check(&v, v.encode(), FileRequest::decode);
        }
        for v in replies() {
            check(&v, v.encode(), FileReply::decode);
        }
    }
}
