//! The documents service: Android's Storage Access Framework, brokered by
//! sysd (04-security.md, ADR 0074).
//!
//! An app in its AppContainer cannot open the user's files. When it sends
//! `ACTION_OPEN_DOCUMENT`, `ACTION_CREATE_DOCUMENT` or
//! `ACTION_OPEN_DOCUMENT_TREE`, the system server asks sysd
//! ([`Documents::pick`]); sysd queues a file picker dialog (ADR 0070), the
//! manager shows the Windows file dialog outside the container, and sysd
//! records a **grant** for each chosen path: the package, the path, file
//! or folder (tree), read and write. The app receives a URI that names
//! the grant by a random token and never the Windows path:
//!
//! ```text
//! content://org.andruna.documents/document/<token>
//! content://org.andruna.documents/tree/<token>
//! content://org.andruna.documents/tree/<token>/document/<token>%2F<relative path>
//! ```
//!
//! (the last one as `DocumentsContract.buildDocumentUriUsingTree` builds
//! it: the document id of a file in a tree is the tree's token, `/` and
//! the path below the tree's folder).
//!
//! Opening a URI ([`Documents::open`]) checks the grant for the calling
//! package, opens the file in sysd and returns the open file; the broker
//! duplicates the handle into the system server, which returns it to the
//! app as a `ParcelFileDescriptor`. Nothing changes the ACLs of the
//! user's files. Paths below a tree are checked by name (no `..`, no
//! streams, no device names) and, after opening, by the path Windows
//! resolved, so a junction or link inside the folder cannot reach outside
//! it.
//!
//! Grants last while sysd runs (Android: until the device restarts)
//! unless the app persists them (`takePersistableUriPermission`); those
//! are kept in `documents\grants.tsv` under sysd's data directory, at
//! most [`MAX_PERSISTED`] per package (the oldest is released first, as
//! Android does), and removed when the package is uninstalled. The file
//! follows in the background, as Android's does; a kill of sysd in between
//! loses the change.

pub mod mime;
pub mod shared;
pub(crate) mod win;

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use andruna_ipc::broker::{
    DOCUMENTS_AUTHORITY, DocumentInfo, Grant as UriGrant, MIME_DIR, PickAction, doc_flags,
};
use andruna_ipc::{DialogBody, FilePickerDialog, PickerMode, choice};

use crate::dialogs::{Dialogs, RequestError};
use crate::file_writer::writer;
use crate::{info, warn};

pub use win::{duplicate_into, open_process_for_handles};

/// How long a picker may stay open: the user is choosing.
pub const PICK_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// Persisted grants per package (Android 11 and later).
pub const MAX_PERSISTED: usize = 512;

/// Windows share flags of opened documents: other programs may keep
/// using the file, as on Android.
pub(crate) const SHARE_ALL: u32 = 0x1 | 0x2 | 0x4;
/// `FILE_FLAG_BACKUP_SEMANTICS`: needed to open a folder.
pub(crate) const BACKUP_SEMANTICS: u32 = 0x0200_0000;
/// `FILE_READ_ATTRIBUTES`.
const READ_ATTRIBUTES: u32 = 0x80;
/// `FILE_APPEND_DATA` (with `SYNCHRONIZE` and attribute access).
const APPEND_ACCESS: u32 = 0x4 | 0x0010_0000 | READ_ATTRIBUTES;

/// Why a documents call failed (the system server throws the matching
/// exception, see `andruna_ipc::broker::ErrorCode`).
#[derive(Debug)]
pub enum DocError {
    /// The caller has no grant for this URI (or not for writing).
    Denied,
    NotFound,
    /// A malformed URI, mode or name.
    Invalid(String),
    /// No manager took the picker.
    NoDialogHost,
    Io(io::Error),
    Unsupported(&'static str),
    /// It takes longer than a call may: ask again.
    Again,
}

impl From<io::Error> for DocError {
    fn from(e: io::Error) -> Self {
        match e.kind() {
            io::ErrorKind::NotFound => Self::NotFound,
            io::ErrorKind::PermissionDenied => Self::Denied,
            _ => Self::Io(e),
        }
    }
}

impl DocError {
    /// The error for the log: without the path or name it is about, which
    /// can say what the user keeps.
    pub fn for_log(&self) -> String {
        match self {
            Self::Invalid(_) => "not a valid name, path or mode".into(),
            e => e.to_string(),
        }
    }
}

impl std::fmt::Display for DocError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Denied => f.write_str("no permission for this document"),
            Self::NotFound => f.write_str("no such document"),
            Self::Invalid(m) => f.write_str(m),
            Self::NoDialogHost => f.write_str("no manager could show the file picker"),
            Self::Io(e) => write!(f, "{e}"),
            Self::Unsupported(m) => f.write_str(m),
            Self::Again => f.write_str("the file is not ready yet"),
        }
    }
}

/// What a `ParcelFileDescriptor` mode asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mode {
    pub read: bool,
    pub write: bool,
    pub truncate: bool,
    pub append: bool,
}

impl Mode {
    /// `ParcelFileDescriptor.parseMode`: `r`, `w`, `wt`, `wa`, `rw`, `rwt`.
    pub fn parse(s: &str) -> Option<Self> {
        let (read, write, truncate, append) = match s {
            "r" => (true, false, false, false),
            "w" | "wt" => (false, true, true, false),
            "wa" => (false, true, false, true),
            "rw" => (true, true, false, false),
            "rwt" => (true, true, true, false),
            _ => return None,
        };
        Some(Self {
            read,
            write,
            truncate,
            append,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Record {
    token: String,
    package: String,
    path: PathBuf,
    tree: bool,
    write: bool,
    /// When the app persisted it, ms since the Unix epoch.
    persisted_ms: Option<i64>,
}

#[derive(Default)]
struct State {
    grants: HashMap<String, Record>,
}

/// What a URI names.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Target {
    /// A single document grant.
    Document { token: String },
    /// A folder or file in a tree grant (`rel` empty: the tree's folder).
    Tree { token: String, rel: Vec<String> },
}

/// The documents service of one sysd.
pub struct Documents {
    file: PathBuf,
    dialogs: Arc<Dialogs>,
    state: Mutex<State>,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn modified_ms(m: &fs::Metadata) -> i64 {
    m.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as i64)
}

fn new_token() -> io::Result<String> {
    let b = crate::appcontainer::random_bytes(16)?;
    Ok(b.iter().map(|b| format!("{b:02x}")).collect())
}

/// `Uri.encode`: everything but letters, digits and `_-!.~'()*` as
/// `%XX` of the UTF-8 bytes.
pub fn uri_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"_-!.~'()*".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The inverse of [`uri_encode`]; `None` for a malformed escape or
/// invalid UTF-8.
pub fn uri_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let h = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(h, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn is_token(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Whether `name` is one path segment that names an ordinary file on
/// Windows: no separators, streams, wildcards, control characters,
/// trailing dots or spaces, `.`/`..` or device names.
pub fn valid_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 255 || name == "." || name == ".." {
        return false;
    }
    if name
        .chars()
        .any(|c| c < ' ' || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'))
    {
        return false;
    }
    if name.ends_with('.') || name.ends_with(' ') {
        return false;
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    let device = matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ((stem.starts_with("COM") || stem.starts_with("LPT"))
        && stem.len() == 4
        && stem.as_bytes()[3].is_ascii_digit());
    !device
}

fn parse_uri(uri: &str) -> Result<Target, DocError> {
    let invalid = || DocError::Invalid(format!("not an Andruna document URI: {uri}"));
    let rest = uri
        .strip_prefix("content://")
        .and_then(|r| r.strip_prefix(DOCUMENTS_AUTHORITY))
        .and_then(|r| r.strip_prefix('/'))
        .ok_or_else(invalid)?;
    let rest = rest.split(['?', '#']).next().unwrap_or("");
    let rest = rest.strip_suffix("/children").unwrap_or(rest);
    let seg: Vec<&str> = rest.split('/').collect();
    match seg.as_slice() {
        ["document", t] if is_token(t) => Ok(Target::Document {
            token: t.to_string(),
        }),
        ["tree", t] if is_token(t) => Ok(Target::Tree {
            token: t.to_string(),
            rel: Vec::new(),
        }),
        ["tree", t, "document", id] if is_token(t) => {
            let id = uri_decode(id).ok_or_else(invalid)?;
            let mut parts = id.split('/');
            if parts.next() != Some(t) {
                return Err(invalid());
            }
            let rel: Vec<String> = parts.map(str::to_string).collect();
            if rel.iter().any(|p| !valid_name(p)) {
                return Err(DocError::Invalid(format!("not a valid document id: {id}")));
            }
            Ok(Target::Tree {
                token: t.to_string(),
                rel,
            })
        }
        _ => Err(invalid()),
    }
}

fn document_uri(token: &str) -> String {
    format!("content://{DOCUMENTS_AUTHORITY}/document/{token}")
}

fn tree_uri(token: &str) -> String {
    format!("content://{DOCUMENTS_AUTHORITY}/tree/{token}")
}

fn tree_document_id(token: &str, rel: &[String]) -> String {
    let mut id = token.to_string();
    for r in rel {
        id.push('/');
        id.push_str(r);
    }
    id
}

fn tree_document_uri(token: &str, rel: &[String]) -> String {
    format!(
        "content://{DOCUMENTS_AUTHORITY}/tree/{token}/document/{}",
        uri_encode(&tree_document_id(token, rel))
    )
}

/// Compares Windows paths as the file system does for the user's
/// folders (case-insensitive).
pub(crate) fn starts_with_ci(path: &Path, base: &Path) -> bool {
    let p: Vec<String> = path
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
        .collect();
    let b: Vec<String> = base
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
        .collect();
    p.len() >= b.len() && p[..b.len()] == b[..]
}

/// What the picker should start in, by the types the app asks for.
fn default_folder(action: PickAction, mime_types: &[String]) -> Option<PathBuf> {
    use win::Folder;
    let top = |t: &str| {
        !mime_types.is_empty()
            && mime_types
                .iter()
                .all(|m| mime::matches(&format!("{t}/*"), m))
    };
    let f = match action {
        PickAction::OpenTree => Folder::Documents,
        _ if top("image") => Folder::Pictures,
        PickAction::Media if !top("video") => Folder::Pictures,
        _ if top("video") => Folder::Videos,
        _ if top("audio") => Folder::Music,
        PickAction::Create => Folder::Documents,
        PickAction::Open | PickAction::Media => Folder::Downloads,
    };
    win::known_folder(f)
}

impl Documents {
    /// The service with persisted grants in `dir` (`<root>\documents`).
    pub fn new(dir: PathBuf, dialogs: Arc<Dialogs>) -> Self {
        let file = dir.join("grants.tsv");
        let mut state = State::default();
        if let Ok(text) = writer().load(&file) {
            for line in text.lines() {
                let f: Vec<&str> = line.split('\t').collect();
                if let [token, package, tree, write, ms, path] = f.as_slice()
                    && is_token(token)
                {
                    state.grants.insert(
                        token.to_string(),
                        Record {
                            token: token.to_string(),
                            package: package.to_string(),
                            path: PathBuf::from(path),
                            tree: *tree == "1",
                            write: *write == "1",
                            persisted_ms: ms.parse().ok(),
                        },
                    );
                }
            }
        }
        Self {
            file,
            dialogs,
            state: Mutex::new(state),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Writes the persisted grants of `s` with sysd's file writer (ADR 0206):
    /// an app's call, or an uninstall, does not wait for the disk.
    fn save(&self, s: &State) {
        let mut v: Vec<&Record> = s
            .grants
            .values()
            .filter(|r| r.persisted_ms.is_some())
            .collect();
        v.sort_by(|a, b| (a.persisted_ms, &a.token).cmp(&(b.persisted_ms, &b.token)));
        let mut text = String::new();
        for r in v {
            text.push_str(&format!(
                "{}\t{}\t{}\t{}\t{}\t{}\n",
                r.token,
                r.package,
                u8::from(r.tree),
                u8::from(r.write),
                r.persisted_ms.unwrap_or(0),
                r.path.display()
            ));
        }
        writer().keep(&self.file, text);
    }

    /// The file picker body for an app's intent: filter patterns from the
    /// MIME types, and the folder to start in (the folder of
    /// `initial_uri` when it names one of the caller's documents, else the
    /// user's folder for the types).
    pub fn picker_for(
        &self,
        package: &str,
        action: PickAction,
        mime_types: &[String],
        multiple: bool,
        suggested_name: &str,
        initial_uri: &str,
    ) -> FilePickerDialog {
        let initial = (!initial_uri.is_empty())
            .then(|| self.resolve(package, initial_uri).ok())
            .flatten()
            .map(|(p, is_dir)| {
                if is_dir {
                    p
                } else {
                    p.parent().map(Path::to_path_buf).unwrap_or(p)
                }
            })
            .or_else(|| default_folder(action, mime_types));
        let mut name = suggested_name.to_string();
        if action == PickAction::Create
            && !name.contains('.')
            && let Some(ext) = mime_types.first().and_then(|m| mime::extension_for(m))
            && !name.is_empty()
        {
            name = format!("{name}.{ext}");
        }
        FilePickerDialog {
            mode: match action {
                PickAction::Open | PickAction::Media => PickerMode::Open,
                PickAction::Create => PickerMode::Create,
                PickAction::OpenTree => PickerMode::OpenTree,
            },
            mime_types: mime_types.to_vec(),
            patterns: if action == PickAction::OpenTree {
                Vec::new()
            } else {
                mime::patterns(mime_types)
            },
            multiple: multiple && matches!(action, PickAction::Open | PickAction::Media),
            suggested_name: name,
            initial_dir: initial.map(|p| p.display().to_string()).unwrap_or_default(),
        }
    }

    /// Shows a file picker for `package` (through the manager) and grants
    /// what the user chose, to read and with `write` to change it (empty:
    /// the picker was closed without a choice), with the time from the request until the picker was on
    /// screen in microseconds.
    pub fn pick(
        &self,
        package: &str,
        picker: FilePickerDialog,
        write: bool,
    ) -> Result<(Vec<DocumentInfo>, u64), DocError> {
        let mode = picker.mode;
        let filters = picker.mime_types.clone();
        let outcome = self
            .dialogs
            .request(package, DialogBody::FilePicker(picker), PICK_TIMEOUT)
            .map_err(|e| match e {
                RequestError::NoHost => DocError::NoDialogHost,
                RequestError::TimedOut => DocError::Io(io::Error::from(io::ErrorKind::TimedOut)),
                RequestError::Stopped => DocError::Io(io::Error::other("sysd is stopping")),
                RequestError::Withdrawn => DocError::Io(io::Error::other("the app process ended")),
            })?;
        if outcome.choice != choice::PICKED {
            info!("picker_dismissed", package = package);
            return Ok((Vec::new(), outcome.shown_us));
        }
        let paths: Vec<PathBuf> = outcome.paths.iter().map(PathBuf::from).collect();
        let docs = self.grant_paths(package, mode, &filters, &paths, write)?;
        info!(
            "picker_granted",
            package = package,
            mode = format!("{mode:?}"),
            documents = docs.len()
        );
        Ok((docs, outcome.shown_us))
    }

    /// Grants `package` the paths the user chose in a picker of `mode`.
    /// Opened files must exist and match the app's filters (others are
    /// left out); a created file is created (replaced when the user
    /// agreed to replace it in the dialog); a tree must be a folder.
    pub fn grant_paths(
        &self,
        package: &str,
        mode: PickerMode,
        filters: &[String],
        paths: &[PathBuf],
        write: bool,
    ) -> Result<Vec<DocumentInfo>, DocError> {
        let mut out = Vec::new();
        for p in paths {
            if !p.is_absolute() || p.components().any(|c| matches!(c, Component::ParentDir)) {
                return Err(DocError::Invalid(
                    "the picker returned a relative path".into(),
                ));
            }
            let tree = mode == PickerMode::OpenTree;
            match mode {
                PickerMode::Open => {
                    let m = fs::metadata(p)?;
                    if m.is_dir() {
                        return Err(DocError::Invalid("a folder is not a document".into()));
                    }
                    let name = p
                        .file_name()
                        .map(|n| n.to_string_lossy())
                        .unwrap_or_default();
                    if !mime::accepted(filters, &name) {
                        warn!(
                            "picker_type_refused",
                            package = package,
                            mime = mime::for_name(&name)
                        );
                        continue;
                    }
                }
                PickerMode::Create => {
                    OpenOptions::new()
                        .write(true)
                        .create(true)
                        .truncate(true)
                        .share_mode(SHARE_ALL)
                        .open(p)?;
                }
                PickerMode::OpenTree => {
                    if !fs::metadata(p)?.is_dir() {
                        return Err(DocError::Invalid("a tree must be a folder".into()));
                    }
                }
                PickerMode::Unknown(_) => return Err(DocError::Unsupported("unknown picker mode")),
            }
            let token = new_token()?;
            let rec = Record {
                token: token.clone(),
                package: package.to_string(),
                path: p.clone(),
                tree,
                write,
                persisted_ms: None,
            };
            let mut info = self.info_at(&rec, &[], p)?;
            if tree {
                // ACTION_OPEN_DOCUMENT_TREE returns the tree URI.
                info.uri = tree_uri(&token);
            }
            self.lock().grants.insert(token, rec);
            out.push(info);
        }
        Ok(out)
    }

    fn info_at(&self, rec: &Record, rel: &[String], path: &Path) -> Result<DocumentInfo, DocError> {
        let m = fs::metadata(path)?;
        let is_dir = m.is_dir();
        let readonly = m.file_attributes() & 0x1 != 0;
        let (uri, document_id) = if rec.tree {
            (
                tree_document_uri(&rec.token, rel),
                tree_document_id(&rec.token, rel),
            )
        } else {
            (document_uri(&rec.token), rec.token.clone())
        };
        let display_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        let mut flags = 0;
        if rec.write {
            if is_dir {
                flags |= doc_flags::DIR_SUPPORTS_CREATE;
            } else if !readonly {
                flags |= doc_flags::SUPPORTS_WRITE;
            }
            if rec.tree && !rel.is_empty() {
                flags |= doc_flags::SUPPORTS_DELETE;
            }
        }
        Ok(DocumentInfo {
            uri,
            document_id,
            mime_type: if is_dir {
                MIME_DIR.to_string()
            } else {
                mime::for_name(&display_name).to_string()
            },
            display_name,
            size: if is_dir { 0 } else { m.len() },
            last_modified_ms: modified_ms(&m),
            flags,
        })
    }

    /// The caller's grant for `uri` and the path the URI names.
    fn lookup(&self, package: &str, uri: &str) -> Result<(Record, Vec<String>, PathBuf), DocError> {
        let t = parse_uri(uri)?;
        let (token, rel, want_tree) = match t {
            Target::Document { token } => (token, Vec::new(), false),
            Target::Tree { token, rel } => (token, rel, true),
        };
        let rec = self
            .lock()
            .grants
            .get(&token)
            .filter(|r| r.package == package && r.tree == want_tree)
            .cloned()
            .ok_or(DocError::Denied)?;
        let mut path = rec.path.clone();
        for r in &rel {
            path.push(r);
        }
        Ok((rec, rel, path))
    }

    /// Opens `path` (below the grant's folder) and checks that Windows
    /// resolved it inside that folder.
    fn open_checked(
        &self,
        rec: &Record,
        rel: &[String],
        path: &Path,
        o: &OpenOptions,
    ) -> Result<File, DocError> {
        let f = o.open(path)?;
        if rec.tree && !rel.is_empty() {
            let root = File::options()
                .access_mode(READ_ATTRIBUTES)
                .share_mode(SHARE_ALL)
                .custom_flags(BACKUP_SEMANTICS)
                .open(&rec.path)?;
            let root = win::final_path(&root)?;
            let at = win::final_path(&f)?;
            if !starts_with_ci(&at, &root) || at.components().count() <= root.components().count() {
                warn!("document_escape_refused", package = rec.package);
                return Err(DocError::Denied);
            }
        }
        Ok(f)
    }

    /// The path of a URI the caller holds, and whether it is a folder.
    fn resolve(&self, package: &str, uri: &str) -> Result<(PathBuf, bool), DocError> {
        let (rec, rel, path) = self.lookup(package, uri)?;
        let f = self.open_checked(
            &rec,
            &rel,
            &path,
            File::options()
                .access_mode(READ_ATTRIBUTES)
                .share_mode(SHARE_ALL)
                .custom_flags(BACKUP_SEMANTICS),
        )?;
        Ok((path, f.metadata()?.is_dir()))
    }

    /// Opens a document the caller holds, in a `ParcelFileDescriptor`
    /// mode. Returns the open file and its size.
    pub fn open(&self, package: &str, uri: &str, mode: &str) -> Result<(File, u64), DocError> {
        let m = Mode::parse(mode).ok_or_else(|| DocError::Invalid(format!("bad mode `{mode}`")))?;
        let (rec, rel, path) = self.lookup(package, uri)?;
        if m.write && !rec.write {
            return Err(DocError::Denied);
        }
        let mut o = OpenOptions::new();
        o.share_mode(SHARE_ALL);
        if m.append {
            o.access_mode(APPEND_ACCESS);
        } else {
            o.read(m.read).write(m.write);
        }
        let f = self.open_checked(&rec, &rel, &path, &o)?;
        let md = f.metadata()?;
        if md.is_dir() {
            return Err(DocError::Invalid(
                "a folder cannot be opened as a file".into(),
            ));
        }
        if m.truncate {
            f.set_len(0)?;
        }
        Ok((f, if m.truncate { 0 } else { md.len() }))
    }

    /// `queryDocument`.
    pub fn query(&self, package: &str, uri: &str) -> Result<DocumentInfo, DocError> {
        let (rec, rel, path) = self.lookup(package, uri)?;
        self.resolve(package, uri)?;
        self.info_at(&rec, &rel, &path)
    }

    /// `queryChildDocuments` of a folder in a tree the caller holds.
    pub fn children(&self, package: &str, uri: &str) -> Result<Vec<DocumentInfo>, DocError> {
        let (rec, rel, path) = self.lookup(package, uri)?;
        if !rec.tree {
            return Err(DocError::Unsupported("only folders have children"));
        }
        let (_, is_dir) = self.resolve(package, uri)?;
        if !is_dir {
            return Err(DocError::Invalid("not a folder".into()));
        }
        let mut out = Vec::new();
        for e in fs::read_dir(&path)? {
            let e = e?;
            let name = e.file_name().to_string_lossy().into_owned();
            if !valid_name(&name) {
                continue;
            }
            // Hidden and system entries are not shown, as in the picker.
            if let Ok(m) = e.metadata()
                && m.file_attributes() & (0x2 | 0x4) != 0
            {
                continue;
            }
            let mut r = rel.clone();
            r.push(name);
            if let Ok(i) = self.info_at(&rec, &r, &e.path()) {
                out.push(i);
            }
        }
        out.sort_by(|a, b| {
            a.display_name
                .to_lowercase()
                .cmp(&b.display_name.to_lowercase())
        });
        Ok(out)
    }

    /// `createDocument` in a folder of a tree the caller holds. A name
    /// that exists gets ` (1)`, ` (2)`... before its extension, as
    /// Android's providers do.
    pub fn create(
        &self,
        package: &str,
        parent_uri: &str,
        mime_type: &str,
        display_name: &str,
    ) -> Result<DocumentInfo, DocError> {
        let (rec, rel, path) = self.lookup(package, parent_uri)?;
        if !rec.tree {
            return Err(DocError::Unsupported("documents are created in folders"));
        }
        if !rec.write {
            return Err(DocError::Denied);
        }
        let (_, is_dir) = self.resolve(package, parent_uri)?;
        if !is_dir {
            return Err(DocError::Invalid("the parent is not a folder".into()));
        }
        let mut name = display_name.trim().to_string();
        let dir = mime_type == MIME_DIR;
        if !dir
            && !name.contains('.')
            && let Some(ext) = mime::extension_for(mime_type)
        {
            name = format!("{name}.{ext}");
        }
        if !valid_name(&name) {
            return Err(DocError::Invalid(format!("not a valid file name: {name}")));
        }
        let (stem, ext) = match name.rsplit_once('.') {
            Some((s, e)) if !dir && !s.is_empty() => (s.to_string(), format!(".{e}")),
            _ => (name.clone(), String::new()),
        };
        for n in 0..1000 {
            let candidate = if n == 0 {
                name.clone()
            } else {
                format!("{stem} ({n}){ext}")
            };
            let p = path.join(&candidate);
            let made = if dir {
                fs::create_dir(&p)
            } else {
                OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .share_mode(SHARE_ALL)
                    .open(&p)
                    .map(|_| ())
            };
            match made {
                Ok(()) => {
                    let mut r = rel.clone();
                    r.push(candidate);
                    return self.info_at(&rec, &r, &p);
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
        Err(DocError::Io(io::Error::from(io::ErrorKind::AlreadyExists)))
    }

    /// `deleteDocument` below a tree the caller holds (not the tree's own
    /// folder).
    pub fn delete(&self, package: &str, uri: &str) -> Result<(), DocError> {
        let (rec, rel, path) = self.lookup(package, uri)?;
        if !rec.tree || rel.is_empty() {
            return Err(DocError::Unsupported(
                "only documents inside a folder can be deleted",
            ));
        }
        if !rec.write {
            return Err(DocError::Denied);
        }
        let (_, is_dir) = self.resolve(package, uri)?;
        if is_dir {
            fs::remove_dir_all(&path)?;
        } else {
            fs::remove_file(&path)?;
        }
        Ok(())
    }

    /// `takePersistableUriPermission` (`take`) and its release. Only the
    /// grant's own URI (a document, or a tree) can be persisted.
    pub fn persist(&self, package: &str, uri: &str, take: bool) -> Result<(), DocError> {
        let token = match parse_uri(uri)? {
            Target::Document { token } => token,
            Target::Tree { token, rel } if rel.is_empty() => token,
            Target::Tree { .. } => {
                return Err(DocError::Denied);
            }
        };
        let mut s = self.lock();
        let rec = s
            .grants
            .get_mut(&token)
            .filter(|r| r.package == package)
            .ok_or(DocError::Denied)?;
        if take {
            rec.persisted_ms.get_or_insert_with(now_ms);
            // The oldest of this package's grants beyond the limit go.
            let mut mine: Vec<(i64, String)> = s
                .grants
                .values()
                .filter(|r| r.package == package)
                .filter_map(|r| r.persisted_ms.map(|m| (m, r.token.clone())))
                .collect();
            if mine.len() > MAX_PERSISTED {
                mine.sort();
                for (_, t) in &mine[..mine.len() - MAX_PERSISTED] {
                    if let Some(r) = s.grants.get_mut(t) {
                        r.persisted_ms = None;
                    }
                }
            }
        } else {
            rec.persisted_ms = None;
        }
        self.save(&s);
        Ok(())
    }

    /// `getPersistedUriPermissions`.
    pub fn persisted(&self, package: &str) -> Vec<UriGrant> {
        let s = self.lock();
        let mut v: Vec<UriGrant> = s
            .grants
            .values()
            .filter(|r| r.package == package)
            .filter_map(|r| {
                r.persisted_ms.map(|ms| UriGrant {
                    uri: if r.tree {
                        tree_uri(&r.token)
                    } else {
                        document_uri(&r.token)
                    },
                    read: true,
                    write: r.write,
                    persisted_ms: ms,
                })
            })
            .collect();
        v.sort_by(|a, b| (a.persisted_ms, &a.uri).cmp(&(b.persisted_ms, &b.uri)));
        v
    }

    /// Removes every grant of an uninstalled package.
    pub fn forget_package(&self, package: &str) {
        let mut s = self.lock();
        let before = s.grants.len();
        s.grants.retain(|_, r| r.package != package);
        if s.grants.len() != before {
            self.save(&s);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uris_parse() {
        let t = "0123456789abcdef0123456789abcdef";
        assert_eq!(
            parse_uri(&document_uri(t)).unwrap(),
            Target::Document { token: t.into() }
        );
        assert_eq!(
            parse_uri(&tree_uri(t)).unwrap(),
            Target::Tree {
                token: t.into(),
                rel: vec![]
            }
        );
        let rel = vec![
            "\u{5ea}\u{5d9}\u{5e7}\u{5d9}\u{5d4}".to_string(),
            "a b.txt".to_string(),
        ];
        let u = tree_document_uri(t, &rel);
        assert!(u.contains("%2F"), "{u}");
        assert_eq!(
            parse_uri(&u).unwrap(),
            Target::Tree {
                token: t.into(),
                rel: rel.clone()
            }
        );
        assert_eq!(
            parse_uri(&format!("{u}/children")).unwrap(),
            Target::Tree {
                token: t.into(),
                rel
            }
        );
        // Another tree's documents, escapes and other authorities.
        let other = "f".repeat(32);
        for bad in [
            format!("content://{DOCUMENTS_AUTHORITY}/tree/{t}/document/{other}"),
            format!("content://{DOCUMENTS_AUTHORITY}/tree/{t}/document/{t}%2F..%2Fx"),
            format!("content://{DOCUMENTS_AUTHORITY}/tree/{t}/document/{t}%2Fa%5Cb"),
            format!("content://{DOCUMENTS_AUTHORITY}/tree/{t}/document/{t}%2Fx%3A%24DATA"),
            format!("content://{DOCUMENTS_AUTHORITY}/tree/{t}/document/{t}%2FCON.txt"),
            format!("content://{DOCUMENTS_AUTHORITY}/tree/{t}/document/{t}%2F%2Fx"),
            format!("content://{DOCUMENTS_AUTHORITY}/document/XYZ"),
            format!("content://com.android.externalstorage.documents/document/{t}"),
            format!("content://{DOCUMENTS_AUTHORITY}/document/{t}/x"),
            format!("content://{DOCUMENTS_AUTHORITY}/tree/{t}/document/%zz"),
        ] {
            assert!(parse_uri(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn names_and_modes() {
        assert!(valid_name("report 2026.pdf"));
        assert!(valid_name("\u{5d3}\u{5d5}\u{5d7}.txt"));
        for bad in [
            "", ".", "..", "a/b", "a\\b", "x:y", "a.", "a ", "NUL", "com1.txt", "LPT9", "a\u{1}",
        ] {
            assert!(!valid_name(bad), "{bad:?}");
        }
        assert!(valid_name("COM10"));
        assert!(Mode::parse("rwt").unwrap().truncate);
        assert!(Mode::parse("wa").unwrap().append);
        assert!(Mode::parse("x").is_none());
        assert_eq!(
            uri_decode(&uri_encode("a/\u{5d0} b%")).unwrap(),
            "a/\u{5d0} b%"
        );
    }
}
