//! The broker channel: the system server and sysd (ADR 0073, ADR 0074).
//!
//! The framework's `clipboard` service and Andruna's documents provider
//! run in the system server (Java, `java/services`), but the Windows
//! clipboard and the user's files are reached only by sysd: app processes
//! and the system server run in AppContainers. sysd gives the system
//! server one end of a sequenced-packet pipe (`andruna-seqpacket`, as for
//! andruna_inputd, ADR 0054); the system server sends a [`Call`] for each
//! Binder call it brokers, with the identity of the app that made it
//! (`Binder.getCallingUid` and its package), and sysd answers with a
//! [`Reply`] carrying the same sequence number. sysd also sends
//! [`Notice`]s (sequence 0) on its own.
//!
//! A part (one pipe message) is
//!
//! ```text
//! u16 version (BROKER_VERSION)
//! u16 kind
//! u32 seq
//! u8  more   (1: the message continues in the next part)
//! ... body bytes
//! ```
//!
//! A message longer than [`PART_BODY`] is split into parts that follow
//! each other (one writer per direction, so parts are never interleaved).
//! Integers are little-endian; strings are `u32` byte length and UTF-8
//! (clipboard text may be longer than 64 KiB); byte strings the same;
//! lists are `u32` count and items; options are a `u8` flag and the
//! value.
//!
//! File handles: a [`Reply::Handle`] carries a Windows handle value that
//! sysd duplicated into the system server's process. The system server
//! turns it into a descriptor and returns it to the app as the
//! `ParcelFileDescriptor` of the call, as Android's providers do.

use std::fmt;

pub use crate::account::Secret;

/// Version of the broker channel.
pub const BROKER_VERSION: u16 = 3;

/// Header bytes of each part.
pub const PART_HEADER: usize = 9;

/// The most body bytes in one part (the seqpacket's message limit is 64
/// KiB).
pub const PART_BODY: usize = 60 * 1024;

/// The largest message a receiver assembles.
pub const MAX_MESSAGE: usize = 64 * 1024 * 1024;

/// The authority of documents sysd grants (ADR 0074).
pub const DOCUMENTS_AUTHORITY: &str = "org.andruna.documents";

/// The authority of clipboard content that came from Windows (images).
pub const CLIPBOARD_AUTHORITY: &str = "org.andruna.clipboard";

/// The MIME type of a folder (`DocumentsContract.Document.MIME_TYPE_DIR`).
pub const MIME_DIR: &str = "vnd.android.document/directory";

/// `DocumentsContract.Document` flags.
pub mod doc_flags {
    pub const SUPPORTS_WRITE: u32 = 0x2;
    pub const SUPPORTS_DELETE: u32 = 0x4;
    pub const DIR_SUPPORTS_CREATE: u32 = 0x8;
}

mod kind {
    pub const CLIP_SET: u16 = 0x0301;
    pub const CLIP_GET: u16 = 0x0302;
    pub const CLIP_DESCRIPTION: u16 = 0x0303;
    pub const CLIP_HAS: u16 = 0x0304;
    pub const CLIP_CLEAR: u16 = 0x0305;
    pub const CLIP_WATCH: u16 = 0x0306;
    pub const CLIP_OPEN: u16 = 0x0307;
    pub const DOC_PICK: u16 = 0x0310;
    pub const DOC_OPEN: u16 = 0x0311;
    pub const DOC_QUERY: u16 = 0x0312;
    pub const DOC_CHILDREN: u16 = 0x0313;
    pub const DOC_CREATE: u16 = 0x0314;
    pub const DOC_DELETE: u16 = 0x0315;
    pub const DOC_PERSIST: u16 = 0x0316;
    pub const DOC_PERSISTED: u16 = 0x0317;
    pub const MEDIA_OPEN: u16 = 0x0318;
    pub const MEDIA_DELETE: u16 = 0x0319;
    pub const STORAGE_MKDIRS: u16 = 0x031A;
    pub const MEDIA: u16 = 0x031B;
    pub const KEYSTORE: u16 = 0x0320;
    pub const PERM_REQUEST: u16 = 0x0330;
    pub const CHOOSE: u16 = 0x0331;
    pub const INSTALL_WRITE: u16 = 0x0332;
    pub const INSTALL_COMMIT: u16 = 0x0333;
    pub const INSTALL_ABANDON: u16 = 0x0334;
    pub const UNINSTALL: u16 = 0x0335;
    pub const INSTALL_FAILED: u16 = 0x0336;
    pub const DOWNLOAD_START: u16 = 0x0337;
    pub const DOWNLOAD_CANCEL: u16 = 0x0338;
    pub const DOWNLOAD_OPEN: u16 = 0x0339;
    pub const DOWNLOAD_DELETE: u16 = 0x033A;
    pub const SHARE_WRITE: u16 = 0x033B;
    pub const SHARE: u16 = 0x033C;
    pub const SHARE_ABANDON: u16 = 0x033D;
    pub const TAKE_PICTURE: u16 = 0x033E;
    pub const LOCATION: u16 = 0x0350;
    pub const DRAG: u16 = 0x0351;
    pub const DRAG_ACCEPT: u16 = 0x0352;
    pub const INSTALL_COPY: u16 = 0x0353;
    pub const INSTALL_SYNC: u16 = 0x0354;
    pub const DRAG_START: u16 = 0x0355;
    pub const DRAG_FINISH: u16 = 0x0356;
    pub const BLUETOOTH: u16 = 0x0340;
    pub const SENSOR: u16 = 0x0378;
    pub const NSD: u16 = 0x037E;
    pub const NFC: u16 = 0x0341;
    pub const WIFI: u16 = 0x0342;
    pub const URI_HANDOFF: u16 = 0x0360;
    pub const PRINT_OPEN: u16 = 0x0361;
    pub const PRINT_PAGE: u16 = 0x0362;
    pub const PRINT_DRAW: u16 = 0x0363;
    pub const PRINT_END: u16 = 0x0364;
    pub const HELLO_STATUS: u16 = 0x0370;
    pub const HELLO_VERIFY: u16 = 0x0371;
    pub const HELLO_CANCEL: u16 = 0x0372;
    pub const PASSKEY: u16 = 0x0373;
    pub const PASSKEY_CANCEL: u16 = 0x0374;
    pub const ACCOUNT: u16 = 0x037A;
    pub const PASSWORDS: u16 = 0x037B;
    pub const CONTACTS: u16 = 0x037F;
    pub const SPEECH: u16 = 0x0343;
    pub const ACCESSIBILITY_UPDATE: u16 = 0x0344;

    pub const DONE: u16 = 0x0381;
    pub const CLIP: u16 = 0x0382;
    pub const HAS: u16 = 0x0384;
    pub const HANDLE: u16 = 0x0385;
    pub const DOCS: u16 = 0x0386;
    pub const GRANTS: u16 = 0x0387;
    pub const KEYSTORE_REPLY: u16 = 0x0388;
    pub const PERM_RESULTS: u16 = 0x0389;
    pub const DRAG_STARTED: u16 = 0x03A5;
    pub const LOCATION_REPLY: u16 = 0x038B;
    pub const BLUETOOTH_REPLY: u16 = 0x038A;
    pub const URI_HANDLER: u16 = 0x038C;
    pub const HELLO_STATE: u16 = 0x038D;
    pub const HELLO_RESULT: u16 = 0x038E;
    pub const SENSOR_REPLY: u16 = 0x038F;
    pub const NSD_REPLY: u16 = 0x039E;
    pub const NFC_REPLY: u16 = 0x0399;
    pub const WIFI_REPLY: u16 = 0x03A6;
    pub const PASSKEY_REPLY: u16 = 0x0393;
    pub const ACCOUNT_REPLY: u16 = 0x0394;
    pub const CHOSEN: u16 = 0x0395;
    pub const PASSWORDS_REPLY: u16 = 0x0396;
    pub const CONTACTS_REPLY: u16 = 0x039F;
    pub const SPEECH_REPLY: u16 = 0x03A0;
    pub const INSTALL_RESULT: u16 = 0x0397;
    pub const SHARE_RESULT: u16 = 0x0398;
    pub const PRINT_SETUP: u16 = 0x03A1;
    pub const PRINT_DRAWN: u16 = 0x03A2;
    pub const MEDIA_REPLY: u16 = 0x03A3;
    pub const INSTALL_SESSIONS: u16 = 0x03A4;
    pub const ERROR: u16 = 0x03FF;

    pub const CLIP_CHANGED: u16 = 0x03C0;
    pub const BLUETOOTH_EVENT: u16 = 0x03C1;
    pub const NSD_EVENT: u16 = 0x03CE;
    pub const NFC_EVENT: u16 = 0x03D0;
    pub const WIFI_EVENT: u16 = 0x03D1;
    pub const DOWNLOAD_EVENT: u16 = 0x03CF;
    pub const LOCATION_CHANGED: u16 = 0x03C2;
    pub const ACCOUNTS_CHANGED: u16 = 0x03C4;
    pub const PASSWORDS_CHANGED: u16 = 0x03C5;
    pub const CONTACTS_CHANGED: u16 = 0x03C6;
    pub const MEDIA_CHANGED: u16 = 0x03C7;
    pub const ACCESSIBILITY: u16 = 0x03C8;
    pub const SCREEN_READER: u16 = 0x03C9;
}

/// Why a message could not be decoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecodeError {
    Truncated,
    TrailingBytes,
    InvalidUtf8,
    UnsupportedVersion(u16),
    UnknownKind(u16),
    /// A part of another message arrived before this one was complete,
    /// or the message is longer than [`MAX_MESSAGE`].
    BadParts,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for DecodeError {}

/// The app a call is made for: the Binder caller of the system server.
///
/// Two callers are equal when they are the same app, whatever process of it
/// calls: an app may stop in one process what it began in another.
#[derive(Clone, Debug, Default)]
pub struct Caller {
    pub uid: u32,
    pub package: String,
    /// The process that asks (`Binder.getCallingPid`), or 0 when it is not
    /// known. sysd ends the question it asks the user with it (ADR 0262).
    pub pid: u32,
}

impl PartialEq for Caller {
    fn eq(&self, other: &Self) -> bool {
        self.uid == other.uid && self.package == other.package
    }
}

impl Eq for Caller {}

/// An image in a clip the app sets (an item whose URI is an image the
/// system server read as the app).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ClipImage {
    /// `image/png`, `image/jpeg`, `image/gif`, `image/bmp` or
    /// `image/webp`.
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

/// One `ClipData.Item`.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ClipItem {
    pub text: Option<String>,
    pub html: Option<String>,
    pub uri: Option<String>,
    /// Set by the system server only ([`Call::ClipSet`]); clips sysd
    /// returns name images by URI ([`CLIPBOARD_AUTHORITY`]).
    pub image: Option<ClipImage>,
}

/// A `ClipData` with its `ClipDescription`.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Clip {
    pub label: String,
    pub mime_types: Vec<String>,
    /// `ClipDescription.EXTRA_IS_SENSITIVE`: kept out of Windows clipboard
    /// history and cloud clipboard.
    pub sensitive: bool,
    /// When the clip was set, ms since the Unix epoch (filled by sysd).
    pub timestamp_ms: i64,
    /// The package that set the clip; empty when it came from Windows
    /// (filled by sysd).
    pub source: String,
    pub items: Vec<ClipItem>,
}

/// A document as `DocumentsContract.Document` describes it.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct DocumentInfo {
    /// The document's URI, under [`DOCUMENTS_AUTHORITY`].
    pub uri: String,
    /// `COLUMN_DOCUMENT_ID`.
    pub document_id: String,
    pub display_name: String,
    /// [`MIME_DIR`] for a folder.
    pub mime_type: String,
    pub size: u64,
    pub last_modified_ms: i64,
    /// [`doc_flags`].
    pub flags: u32,
}

/// A persisted grant (`UriPermission`).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Grant {
    pub uri: String,
    pub read: bool,
    pub write: bool,
    pub persisted_ms: i64,
}

/// What a [`Call::Location`] asks for (ADR 0136).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocationMode {
    /// Only whether location is on, a GNSS device, and the caller's
    /// manual location; no position.
    Status,
    /// The last position sysd has (no new fix is taken).
    Last,
    /// A position no older than `max_age_ms`, waiting up to `timeout_ms`
    /// for a new one.
    Current,
    /// No question: the caller gets the location through another app that
    /// may do so (microG), and its window shows the indicator (ADR 0145).
    /// Repeated while that goes on.
    Served,
}

impl LocationMode {
    fn to_u8(self) -> u8 {
        match self {
            Self::Status => 0,
            Self::Last => 1,
            Self::Current => 2,
            Self::Served => 3,
        }
    }

    fn from_u8(v: u8) -> Result<Self, DecodeError> {
        match v {
            0 => Ok(Self::Status),
            1 => Ok(Self::Last),
            2 => Ok(Self::Current),
            3 => Ok(Self::Served),
            _ => Err(DecodeError::UnknownKind(u16::from(v))),
        }
    }
}

/// Where a download's file is (ADR 0220).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownloadArea {
    /// The caller's shared storage (its `/sdcard`); the path is relative
    /// to it (`Download/app.apk`).
    Shared,
    /// The download provider's own cache (Android's
    /// `DESTINATION_CACHE_PARTITION_PURGEABLE`), one directory per
    /// package that only sysd and the system server open; the path is a
    /// file name.
    Cache,
}

impl DownloadArea {
    pub fn to_u8(self) -> u8 {
        match self {
            Self::Shared => 0,
            Self::Cache => 1,
        }
    }

    pub fn from_u8(v: u8) -> Result<Self, DecodeError> {
        match v {
            0 => Ok(Self::Shared),
            1 => Ok(Self::Cache),
            _ => Err(DecodeError::UnknownKind(u16::from(v))),
        }
    }
}

/// One package of an [`Call::InstallCommit`]: what one session holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallPart {
    /// The session whose files are installed.
    pub session: u32,
    /// The package the session names (`setAppPackageName`); empty when it
    /// names none.
    pub package: String,
    /// `MODE_INHERIT_EXISTING`: the files add to the installed version.
    pub inherit: bool,
    /// The names of installed splits to leave out (`removeSplit`).
    pub remove: Vec<String>,
}

/// A session the system server kept ([`Call::InstallSync`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeptInstall {
    /// The app whose session it is.
    pub owner: Caller,
    pub session: u32,
    /// Files were written to it.
    pub files: bool,
}

/// A download the system server's `downloads` provider hands to sysd
/// (ADR 0220): what the app's `DownloadManager.Request` asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadRequest {
    /// The provider's row id, which the app knows the download by.
    pub id: u64,
    /// An `http` or `https` URL.
    pub url: String,
    /// The request's headers, `Name: value` each.
    pub headers: Vec<String>,
    pub area: DownloadArea,
    /// The destination (relative to the area), or for [`DownloadArea::Cache`]
    /// empty: sysd names the file from the response, as Android does.
    pub path: String,
    /// The notification's title (`setTitle`), may be empty.
    pub title: String,
    /// `DownloadManager.Request.VISIBILITY_*`.
    pub visibility: u8,
    /// The media type the app set (`setMimeType`), may be empty.
    pub mime_type: String,
    /// What earlier attempts left: where this one goes on.
    pub part: DownloadPart,
}

/// What earlier attempts at a download left (ADR 0220): the state Android's
/// DownloadThread reads from its row. The default is a first attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadPart {
    /// The partial file (relative to the area), empty for none.
    pub path: String,
    /// The bytes of it that are on disk.
    pub bytes: u64,
    /// The size the first response announced, or -1.
    pub total: i64,
    /// The first response's `ETag`, empty for none.
    pub etag: String,
    /// Attempts that failed since the last one that got data.
    pub failed: u32,
}

impl Default for DownloadPart {
    fn default() -> Self {
        Self {
            path: String::new(),
            bytes: 0,
            total: -1,
            etag: String::new(),
            failed: 0,
        }
    }
}

/// What became of a download (ADR 0220), as the provider's row keeps it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadEvent {
    pub id: u64,
    /// The app whose download it is.
    pub package: String,
    /// `Downloads.Impl.STATUS_*`: 190 pending, 192 running, 200 success,
    /// 194 waiting to retry, 195 waiting for a network, 196 waiting for an
    /// unmetered one (this attempt ended and the file is kept: the system
    /// server starts the next one), 198 out of space, and the error statuses
    /// (an HTTP status of 400 to 599, or 488 to 499 for Android's own
    /// errors).
    pub status: u16,
    /// Bytes written so far.
    pub bytes: u64,
    /// The size from the response, or -1 when it did not say.
    pub total: i64,
    /// The file (relative to the request's area) once it is named; empty
    /// before, and after a failure deleted it.
    pub path: String,
    /// The response's media type, empty before the response.
    pub mime_type: String,
    /// Where the download moved to for good (a permanent redirect), or
    /// empty.
    pub url: String,
    /// The `ETag` of what the file holds, empty for none.
    pub etag: String,
    /// Attempts that failed since the last one that got data.
    pub failed: u32,
    /// Seconds a 503 asked to wait (30 to 86400), 0 without a 503.
    pub retry_after: u32,
}

/// Where a position came from.
pub mod fix_source {
    pub const UNKNOWN: u8 = 0;
    /// A satellite fix (GNSS).
    pub const SATELLITE: u8 = 1;
    pub const WIFI: u8 = 2;
    pub const CELLULAR: u8 = 3;
    pub const IP_ADDRESS: u8 = 4;
    /// A location the user chose by hand (served as a mock location).
    pub const MANUAL: u8 = 5;
    /// Windows' default location (Settings, Location, Default location).
    pub const DEFAULT: u8 = 6;
}

/// A position, in integer units so that messages compare exactly.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Fix {
    /// Degrees times 1e9.
    pub latitude_e9: i64,
    pub longitude_e9: i64,
    /// Horizontal accuracy (68% radius), millimeters.
    pub accuracy_mm: u32,
    /// Meters above the WGS84 ellipsoid, millimeters.
    pub altitude_mm: Option<i64>,
    pub vertical_accuracy_mm: Option<u32>,
    /// Millimeters per second.
    pub speed_mm_s: Option<u32>,
    /// Degrees east of true north, times 1000.
    pub bearing_mdeg: Option<u32>,
    /// When the position was measured, ms since the Unix epoch.
    pub time_ms: i64,
    /// See [`fix_source`].
    pub source: u8,
    /// Coarsened to about 2 km for an app with approximate location only.
    pub coarse: bool,
}

/// sysd's answer to a [`Call::Location`].
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct LocationAnswer {
    /// Windows' location is on for desktop apps, or the caller has a
    /// manual location: the providers are enabled.
    pub enabled: bool,
    /// Windows reports a satellite positioning (GNSS) device: the `gps`
    /// provider serves satellite fixes only (ADR 0210).
    pub gnss: bool,
    /// The caller is served a location the user chose by hand.
    pub manual: bool,
    pub fix: Option<Fix>,
}

/// Windows Hello for the apps (ADR 0169): what sysd saw of Windows'
/// user consent verifier, and how a verification ended.
pub mod hello {
    /// `UserConsentVerifierAvailability`: Windows Hello can verify the
    /// user (a PIN, a password or a biometric is set up).
    pub const AVAILABLE: u8 = 0;
    /// No Windows Hello verifier on this PC.
    pub const DEVICE_NOT_PRESENT: u8 = 1;
    /// Windows Hello is not set up for the user.
    pub const NOT_CONFIGURED: u8 = 2;
    /// A policy turned Windows Hello off.
    pub const DISABLED_BY_POLICY: u8 = 3;
    /// The verifier is busy with another operation.
    pub const DEVICE_BUSY: u8 = 4;
    /// Windows did not answer (the call failed or timed out).
    pub const UNKNOWN: u8 = 5;

    /// Biometric factors, as bits of [`super::HelloState`]'s `sensors`
    /// and `enrolled`.
    pub const FINGERPRINT: u8 = 1;
    pub const FACE: u8 = 2;
    pub const IRIS: u8 = 4;

    /// How a [`super::Call::HelloVerify`] ended: the user was verified.
    pub const VERIFIED: u8 = 0;
    // 1 to 4: the availability codes above, which Windows can also
    // answer a verification with.
    /// Too many failed attempts: Windows locked the verifier out.
    pub const RETRIES_EXHAUSTED: u8 = 5;
    /// The user closed the dialog, or the request was canceled.
    pub const CANCELED: u8 = 6;
    /// The caller has no task window to own the dialog.
    pub const NO_WINDOW: u8 = 7;
    /// Another verification is showing.
    pub const BUSY: u8 = 8;
    /// The verification could not be started or did not finish.
    pub const FAILED: u8 = 9;
}

/// The errors of a [`Reply::Passkey`] (ADR 0177): WebAuthn's DOM error
/// names, and three of Credential Manager's own.
pub mod passkey {
    /// The user closed Windows' dialog.
    pub const USER_CANCELED: &str = "UserCanceled";
    /// No passkey of the relying party (an assertion).
    pub const NO_CREDENTIAL: &str = "NoCredential";
    /// sysd stopped or the request could not reach Windows.
    pub const INTERRUPTED: &str = "Interrupted";
    pub const NOT_ALLOWED: &str = "NotAllowedError";
    pub const SECURITY: &str = "SecurityError";
    pub const INVALID_STATE: &str = "InvalidStateError";
    pub const NOT_SUPPORTED: &str = "NotSupportedError";
    pub const CONSTRAINT: &str = "ConstraintError";
    pub const ABORT: &str = "AbortError";
    pub const TIMEOUT: &str = "TimeoutError";
    pub const DATA: &str = "DataError";
    pub const ENCODING: &str = "EncodingError";
    pub const UNKNOWN: &str = "UnknownError";
}

/// Windows Hello as sysd sees it (ADR 0169), the answer to a
/// [`Call::HelloStatus`].
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct HelloState {
    /// [`hello::AVAILABLE`] and the other availability codes.
    pub availability: u8,
    /// Biometric sensors Windows has ([`hello::FINGERPRINT`] and so on).
    pub sensors: u8,
    /// Biometric factors the user enrolled in Windows Hello.
    pub enrolled: u8,
    /// The user's secure id (the gatekeeper's root SID keys requiring
    /// user authentication are bound to); 0 when Windows Hello cannot
    /// verify the user.
    pub secure_user_id: u64,
}

/// The Storage Access Framework intent a picker serves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickAction {
    /// `ACTION_OPEN_DOCUMENT` and `ACTION_GET_CONTENT`.
    Open,
    /// `ACTION_CREATE_DOCUMENT`.
    Create,
    /// `ACTION_OPEN_DOCUMENT_TREE`.
    OpenTree,
    /// `MediaStore.ACTION_PICK_IMAGES` and `ACTION_PICK` of images or
    /// videos: as [`PickAction::Open`], to read only.
    Media,
}

/// A call from the system server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Call {
    /// `setPrimaryClip`: answered with [`Reply::Done`].
    ClipSet { caller: Caller, clip: Clip },
    /// `getPrimaryClip`: [`Reply::Clip`], `None` when the clipboard is
    /// empty or the caller may not read it now (Android 10 and later: only
    /// the focused app).
    ClipGet { caller: Caller },
    /// `getPrimaryClipDescription`: [`Reply::Clip`] without items.
    ClipDescription { caller: Caller },
    /// `hasPrimaryClip` and `hasClipboardText`: [`Reply::Has`].
    ClipHas { caller: Caller },
    /// `clearPrimaryClip`: [`Reply::Done`].
    ClipClear { caller: Caller },
    /// `addPrimaryClipChangedListener` (`on`) and its removal: the caller's
    /// package is named in [`Notice::ClipChanged`] while it watches;
    /// [`Reply::Done`].
    ClipWatch { caller: Caller, on: bool },
    /// Opens clipboard content sysd named by URI (an image from Windows):
    /// [`Reply::Handle`], read-only.
    ClipOpen { caller: Caller, uri: String },
    /// A picker for the caller: [`Reply::Docs`] with the documents the
    /// user chose and sysd granted (empty: closed without a choice).
    DocPick {
        caller: Caller,
        action: PickAction,
        mime_types: Vec<String>,
        multiple: bool,
        /// `EXTRA_TITLE` (create).
        suggested_name: String,
        /// `EXTRA_INITIAL_URI`, empty when none.
        initial_uri: String,
    },
    /// `openDocument` / `ContentResolver.openFileDescriptor`, `mode` as
    /// `ParcelFileDescriptor.parseMode` takes it: [`Reply::Handle`].
    DocOpen {
        caller: Caller,
        uri: String,
        mode: String,
    },
    /// `queryDocument`: [`Reply::Docs`] with one document.
    DocQuery { caller: Caller, uri: String },
    /// `queryChildDocuments` of a folder in a granted tree:
    /// [`Reply::Docs`].
    DocChildren { caller: Caller, uri: String },
    /// `createDocument` in a folder of a granted tree: [`Reply::Docs`]
    /// with the new document.
    DocCreate {
        caller: Caller,
        parent_uri: String,
        mime_type: String,
        display_name: String,
    },
    /// `deleteDocument` in a granted tree: [`Reply::Done`].
    DocDelete { caller: Caller, uri: String },
    /// A media store item's file (ADR 0128): `path` relative to the
    /// caller's own shared storage (`DCIM/Camera/a.jpg`), `mode` as
    /// `ParcelFileDescriptor.parseMode` takes it; a write creates the file
    /// and its folders. `reader` is the package the file is for: the
    /// caller's, or the app the caller granted the item to, which reads it
    /// without the place it was taken unless it may know it (ADR 0255).
    /// [`Reply::Handle`].
    MediaOpen {
        caller: Caller,
        path: String,
        mode: String,
        reader: String,
    },
    /// Deletes a media store item's file in the caller's shared storage:
    /// [`Reply::Done`] (also when there was no file).
    MediaDelete { caller: Caller, path: String },
    /// `StorageManager.mkdirs`: makes the directory `path` (and those above
    /// it) in the caller's shared storage, an app directory of the caller
    /// (`Android/data/<package>/cache`): [`Reply::Done`], also when it is
    /// there already.
    StorageMkdirs { caller: Caller, path: String },
    /// A [`crate::media::Request`] of the media store about the shared
    /// storage of all apps (ADR 0255, ADR 0256).
    Media { caller: Caller, request: Vec<u8> },
    /// `takePersistableUriPermission` (`take`) or
    /// `releasePersistableUriPermission`: [`Reply::Done`].
    DocPersist {
        caller: Caller,
        uri: String,
        take: bool,
    },
    /// `getPersistedUriPermissions`: [`Reply::Grants`].
    DocPersisted { caller: Caller },
    /// A call of the system server's keystore service for the caller
    /// (ADR 0091): `request` is an `andruna_keystore::wire::Request`;
    /// answered with [`Reply::Keystore`].
    Keystore { caller: Caller, request: Vec<u8> },
    /// `requestPermissions` (ADR 0134): sysd asks the user for the
    /// caller's runtime permissions that need it (one dialog per
    /// permission group) and answers [`Reply::PermissionResults`], one
    /// result per permission, in order.
    PermissionRequest {
        caller: Caller,
        permissions: Vec<String>,
    },
    /// Which activity takes an intent of the caller that several handle,
    /// or that the app wants the user to choose for (ADR 0187): sysd asks
    /// the user and answers [`Reply::Chosen`]. `title` is the app's own
    /// (may be empty); `key` says what "Always" is about (the action and
    /// the scheme or type), empty when it is not offered.
    Choose {
        caller: Caller,
        title: String,
        key: String,
        targets: Vec<ChooseTarget>,
    },
    /// The `location` service for the caller (ADR 0136): the state of
    /// location and, with [`LocationMode::Last`] or
    /// [`LocationMode::Current`], a position (coarsened when the caller
    /// holds only approximate location); `satellite` asks for satellite
    /// fixes only (the `gps` provider on a PC with GNSS; a location chosen
    /// by hand is still served). Answered with
    /// [`Reply::Location`], or [`ErrorCode::Denied`] when the caller
    /// holds no location permission.
    Location {
        caller: Caller,
        mode: LocationMode,
        satellite: bool,
        max_age_ms: u32,
        timeout_ms: u32,
    },
    /// A request of the system server's Bluetooth services for the caller
    /// (ADR 0135): `request` is an `andruna_bluetooth::wire::Request`;
    /// answered with [`Reply::Bluetooth`].
    Bluetooth { caller: Caller, request: Vec<u8> },
    /// A request of the system server's sensor service (ADR 0167):
    /// `request` is an `andruna_sensors::wire::Request`; answered with
    /// [`Reply::Sensor`]. The caller is the app whose connection it is.
    Sensor { caller: Caller, request: Vec<u8> },
    /// A request of the system server's NsdService (ADR 0212): `request`
    /// is an `andruna_nsd::wire::Request`; answered with [`Reply::Nsd`].
    /// The caller is the app the request is for.
    Nsd { caller: Caller, request: Vec<u8> },
    /// A request of the system server's NFC service (ADR 0230):
    /// `request` is an `andruna_nfc::wire::Request`; answered with
    /// [`Reply::Nfc`]. The caller is the app the request is for.
    Nfc { caller: Caller, request: Vec<u8> },
    /// An implicit intent no installed Android app handles, for Windows'
    /// handler of its URI's scheme (ADR 0160). Without `open`, sysd only
    /// says whether Windows has a handler it would use; with `open`, it
    /// also checks the caller's rate and starts the handler with `uri`
    /// (outside the AppContainers). Answered with [`Reply::UriHandler`];
    /// [`ErrorCode::NotFound`] when Windows has no handler,
    /// [`ErrorCode::Invalid`] for a malformed, too long or denied URI,
    /// [`ErrorCode::Denied`] when the caller opened too many.
    UriHandoff {
        caller: Caller,
        uri: String,
        open: bool,
    },
    /// Whether Windows Hello can verify the user (ADR 0169): answered
    /// with [`Reply::HelloState`].
    HelloStatus { caller: Caller },
    /// Shows Windows Hello's dialog over the caller's task window with
    /// `message` and waits for the user (ADR 0169). On success sysd
    /// records the verification in the keystore: keys bound to the user's
    /// authentication with a timeout become usable, and with `challenge`
    /// (not 0) the caller's operation that has this challenge. Answered
    /// with [`Reply::HelloResult`]; `request` names it for
    /// [`Call::HelloCancel`].
    HelloVerify {
        caller: Caller,
        request: u32,
        message: String,
        challenge: u64,
    },
    /// Cancels the caller's verification `request`: its dialog closes and
    /// it ends with [`hello::CANCELED`], recording nothing. [`Reply::Done`]
    /// (also when it already ended).
    HelloCancel { caller: Caller, request: u32 },
    /// A passkey request of the `credential` service (ADR 0177): `json`
    /// is the app's WebAuthn request JSON (androidx.credentials'
    /// `requestJson`), a registration with `create`, else an assertion.
    /// sysd checks the relying party against the caller's asset links,
    /// writes the client data with the caller's origin and asks Windows'
    /// WebAuthn API over the caller's task window. Answered with
    /// [`Reply::Passkey`]; `request` names it for [`Call::PasskeyCancel`].
    Passkey {
        caller: Caller,
        request: u32,
        create: bool,
        json: String,
    },
    /// Cancels the caller's passkey `request` (the app's
    /// `CancellationSignal`): it ends with the error `AbortError`.
    /// [`Reply::Done`] (also when it already ended).
    PasskeyCancel { caller: Caller, request: u32 },
    /// An operation of the system server's account manager for the caller
    /// (ADR 0181): `request` is an [`crate::account::Request`]; answered
    /// with [`Reply::Account`], or [`ErrorCode::Denied`] when the caller
    /// may not do it. The request may carry a token: it is a [`Secret`],
    /// never shown by `Debug`.
    Account { caller: Caller, request: Secret },
    /// A request of the `wifi` and `connectivity` services for the caller
    /// (ADR 0267): `request` is an `andruna_wifi::wire::Request`; answered
    /// with [`Reply::Wifi`]. It may carry a network's password: it is a
    /// [`Secret`], never shown by `Debug`.
    Wifi { caller: Caller, request: Secret },
    /// What the `autofill` service asks about the caller's sign-in form
    /// (ADR 0208): `request` is a [`crate::passwords::Request`]; answered
    /// with [`Reply::Passwords`], an offer once the user chose.
    Passwords { caller: Caller, request: Secret },
    /// A read of Windows' contacts for the caller (ADR 0231): `request` is
    /// a [`crate::contacts::Request`]; answered with [`Reply::Contacts`],
    /// or [`ErrorCode::Denied`] when the caller may not read them. Names
    /// and numbers are the user's: it is a [`Secret`], never shown by
    /// `Debug`.
    Contacts { caller: Caller, request: Secret },
    /// A text to speech request of the caller, or of the system server
    /// (ADR 0239): `request` is a [`crate::speech::Request`]; answered with
    /// [`Reply::Speech`]. The text spoken is the app's: it is a
    /// [`Secret`], never shown by `Debug`.
    Speech { caller: Caller, request: Secret },
    /// An encoded [`crate::accessibility::Update`] for the task window
    /// `window` (its number, ADR 0270) of the app process `caller` (ADR
    /// 0269). It has no reply, and updates are
    /// passed on in the order they come.
    AccessibilityUpdate {
        caller: Caller,
        window: u32,
        update: Secret,
    },
    /// A file of the caller's install `session` (ADR 0211): sysd creates
    /// `name` in the session's staging directory unless it is there, and
    /// answers [`Reply::Handle`] opened for writing. The system server hands
    /// it to the app (`openWrite`) or copies an intent's APK into it. `name`
    /// is the app's name for the file (letters, digits, `.`, `-`, `_`).
    /// From an `offset` past 0 the handle only appends there: what the file
    /// had after it is cut. `length`: how much will be written, 0 when that
    /// is not known; refused when there is no room for it.
    InstallWrite {
        caller: Caller,
        session: u32,
        name: String,
        offset: u64,
        length: u64,
    },
    /// Copies the APK at the guest path `path` (a `file://` address of an
    /// app below API 24) into the file `base.apk` of the caller's
    /// `session`, when it is in the caller's own data or shared storage:
    /// [`Reply::Done`].
    InstallCopy {
        caller: Caller,
        session: u32,
        path: String,
    },
    /// The system server started and kept these install sessions of
    /// earlier runs: sysd deletes the files of all others, and answers
    /// [`Reply::InstallSessions`] with those that still have their app and
    /// their files. The caller is the system server (`android`).
    InstallSync {
        caller: Caller,
        kept: Vec<KeptInstall>,
    },
    /// Installs what the caller staged in the sessions of `parts` after the
    /// user's "Install" (and the caller's "install unknown apps" access),
    /// all or nothing: answered with [`Reply::InstallResult`] once it
    /// ended. The staged files are gone afterwards, whatever the result.
    /// `session`: the one that was committed, the only part's or the parent
    /// of the parts' sessions. `intent`: it holds the APK of an
    /// `ACTION_INSTALL_PACKAGE` or `ACTION_VIEW` intent.
    InstallCommit {
        caller: Caller,
        session: u32,
        intent: bool,
        parts: Vec<InstallPart>,
    },
    /// Deletes what the caller staged in `session`: [`Reply::Done`], also
    /// when there was nothing.
    InstallAbandon { caller: Caller, session: u32 },
    /// Uninstalls `package` for the caller after the user's "Uninstall"
    /// (`ACTION_DELETE`, `PackageInstaller.uninstall`): answered with
    /// [`Reply::InstallResult`] (`PackageManager.DELETE_*` codes).
    Uninstall { caller: Caller, package: String },
    /// Tells the user that the caller's install by intent failed (Android's
    /// "App not installed"), when the caller did not ask for the result:
    /// [`Reply::Done`] once the user closed the message or no manager
    /// showed it. `status` is `PackageInstaller`'s public `STATUS_FAILURE_*`
    /// code, `package` the app it was (empty when the APK was not read).
    InstallFailed {
        caller: Caller,
        status: i32,
        package: String,
    },
    /// Starts the caller's download (ADR 0220): sysd fetches the URL into
    /// the destination, outside the app, and tells the system server with
    /// [`Notice::Download`]. [`Reply::Done`] once it is queued;
    /// [`ErrorCode::Invalid`] for a URL or path it does not take.
    DownloadStart {
        caller: Caller,
        request: DownloadRequest,
    },
    /// Stops the caller's download `id`: [`Reply::Done`], also when it was
    /// not running. With `pause` 0 its partial file is deleted and nothing
    /// more is told; otherwise the file is kept and a last
    /// [`Notice::Download`] has `pause` as its status (195 or 196).
    DownloadCancel { caller: Caller, id: u64, pause: u16 },
    /// Opens a downloaded file of the caller in `mode`
    /// (`ParcelFileDescriptor.parseMode`'s): [`Reply::Handle`].
    DownloadOpen {
        caller: Caller,
        area: DownloadArea,
        path: String,
        mode: String,
    },
    /// Deletes a downloaded file of the caller: [`Reply::Done`], also when
    /// there was none.
    DownloadDelete {
        caller: Caller,
        area: DownloadArea,
        path: String,
    },
    /// The next file of the caller's `share` (ADR 0229): sysd creates it in
    /// its own data and answers [`Reply::Handle`] opened for writing, whose
    /// size is the most bytes the file may have. The system server copies
    /// into it what the app shares and may read; when that is more, it
    /// abandons the share.
    /// `name` is the provider's display name (sysd makes a file name of
    /// it), `mime_type` gives a name without an extension one.
    ShareWrite {
        caller: Caller,
        share: u32,
        name: String,
        mime_type: String,
    },
    /// Opens Windows' share sheet over the caller's window with the files
    /// written to `share`, in their order, and `text`: answered with
    /// [`Reply::ShareResult`] once the user chose or closed it. `title` is
    /// the app's subject, or empty.
    Share {
        caller: Caller,
        share: u32,
        title: String,
        text: String,
    },
    /// Deletes what was written to `share`, which is not shown:
    /// [`Reply::Done`], also when there was nothing.
    ShareAbandon { caller: Caller, share: u32 },
    /// Takes a picture for an app that asked the camera app for one (ADR
    /// 0240): [`Reply::Handle`] of a JPEG, open for reading, or
    /// [`Reply::Done`] when the user took none.
    TakePicture { caller: Caller },
    /// The system server's: a view under the drag `drag` takes (`on`) or no
    /// longer takes a drop (`dragRecipientEntered`, `dragRecipientExited`):
    /// what Windows shows at the pointer (ADR 0241). [`Reply::Done`].
    DragAccept { caller: Caller, drag: u64, on: bool },
    /// The system server's: the caller drags something of its own
    /// (`View.startDragAndDrop`, ADR 0274) with the pointer `pointer` of
    /// the Android device `device`, which is down in its window:
    /// [`Reply::DragStarted`]. The system server names the drag (`drag`,
    /// at least [`OWN_DRAG`]): [`Notice::Drag`] tells of it from here on,
    /// also before the answer. `shadow` is the app's surface with the
    /// picture shown at the pointer (0: none), `hot` that picture's pixel
    /// at the pointer, `per_mille` its opacity. `process` is the name of the
    /// caller's process whose window `window` drags (ADR 0262, ADR 0270).
    DragStart {
        caller: Caller,
        process: String,
        window: u32,
        drag: u64,
        device: i32,
        pointer: i32,
        shadow: u64,
        hot: (i32, i32),
        per_mille: u32,
    },
    /// The drag of [`Call::DragStart`] is over, its drop answered or not:
    /// its picture goes. [`Reply::Done`], also when there is none.
    DragFinish { caller: Caller, drag: u64 },
    /// Shows Windows' print dialog over the caller's window for the
    /// caller's print job `job` (ADR 0242): [`Reply::PrintSetup`] with the
    /// paper the user chose, or [`Reply::Done`] when they closed it.
    /// `width` and `height` are the paper the app asks for in thousandths
    /// of an inch as it lies (0: none), `mono` asks for no color.
    PrintOpen {
        caller: Caller,
        job: u32,
        title: String,
        width: u32,
        height: u32,
        mono: bool,
    },
    /// The next page of `job`: [`Reply::Handle`] of an empty file, open for
    /// writing, for `pixel_width` x `pixel_height` pixels of four bytes
    /// (blue, green, red, unused) from the top left.
    PrintPage { caller: Caller, job: u32 },
    /// Prints the page written last: [`Reply::PrintDrawn`].
    PrintDraw { caller: Caller, job: u32 },
    /// Ends `job`: [`Reply::Done`], also when it is not open.
    PrintEnd {
        caller: Caller,
        job: u32,
        outcome: PrintOutcome,
    },
}

/// The numbers of apps' own drags ([`Call::DragStart`]) start here; those
/// of drags from Windows, which sysd counts, stay below.
pub const OWN_DRAG: u64 = 1 << 62;

/// What happens to a drag over an app's window: one from Windows (ADR
/// 0241), or the app's own (ADR 0274), which has no clip here: the system
/// server knows it. A position is in the app's pixels from the task
/// window's corner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DragStep {
    /// The drag came over the window. The clip has no items: nothing is
    /// readable before the drop.
    Enter {
        x: i32,
        y: i32,
        clip: Clip,
    },
    Move {
        x: i32,
        y: i32,
    },
    /// It left the window; it can come back.
    Leave,
    /// Dropped: the clip with its items.
    Drop {
        x: i32,
        y: i32,
        clip: Clip,
    },
    /// The drag ended without a drop on this window.
    End,
}

/// How a print job ended ([`Call::PrintEnd`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrintOutcome {
    /// Every page was drawn.
    Finished,
    /// The app or the user gave it up.
    Canceled,
    /// It could not be done; the user is told.
    Failed,
}

impl PrintOutcome {
    fn to_u8(self) -> u8 {
        match self {
            Self::Finished => 0,
            Self::Canceled => 1,
            Self::Failed => 2,
        }
    }

    fn from_u8(v: u8) -> Result<Self, DecodeError> {
        match v {
            0 => Ok(Self::Finished),
            1 => Ok(Self::Canceled),
            2 => Ok(Self::Failed),
            _ => Err(DecodeError::UnknownKind(u16::from(v))),
        }
    }
}

/// The printer and the paper the user chose. Lengths are thousandths of an
/// inch of the paper as it lies (a landscape page is wider than high).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrintSetup {
    pub printer: String,
    pub width: u32,
    pub height: u32,
    /// What the printer cannot print on, at each edge.
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
    /// Dots per inch of the pages asked for.
    pub dpi: u32,
    /// The whole paper in those dots.
    pub pixel_width: u32,
    pub pixel_height: u32,
    pub color: bool,
    /// The pages chosen, first and last of each range from 0; empty: all.
    pub ranges: Vec<(u32, u32)>,
}

/// Error codes of [`Reply::Error`], with the exception the system server
/// throws for each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorCode {
    /// `SecurityException`: no grant for this URI and caller.
    Denied,
    /// `FileNotFoundException`.
    NotFound,
    /// `IllegalArgumentException`: a malformed URI, mode or name.
    Invalid,
    /// No manager could show the picker (`ActivityNotFoundException` to
    /// the app).
    NoDialogHost,
    /// `IOException`.
    Io,
    /// `UnsupportedOperationException`.
    Unsupported,
    /// The file is being made ready, which takes longer than a call may:
    /// the system server asks again. sysd ends it when it gets nowhere.
    Again,
    Other(u16),
}

impl ErrorCode {
    pub fn to_u16(self) -> u16 {
        match self {
            Self::Denied => 1,
            Self::NotFound => 2,
            Self::Invalid => 3,
            Self::NoDialogHost => 4,
            Self::Io => 5,
            Self::Unsupported => 6,
            Self::Again => 7,
            Self::Other(v) => v,
        }
    }

    pub fn from_u16(v: u16) -> Self {
        match v {
            1 => Self::Denied,
            2 => Self::NotFound,
            3 => Self::Invalid,
            4 => Self::NoDialogHost,
            5 => Self::Io,
            6 => Self::Unsupported,
            7 => Self::Again,
            v => Self::Other(v),
        }
    }
}

/// One activity a [`Call::Choose`] offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChooseTarget {
    /// The app's package; empty for Windows' own handler.
    pub package: String,
    pub activity: String,
    /// The name of Windows' handler; empty for an app, whose names sysd
    /// knows.
    pub label: String,
}

/// sysd's answer to a [`Call`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    Done,
    Clip(Option<Clip>),
    Has {
        has_clip: bool,
        has_text: bool,
    },
    /// A handle sysd duplicated into the system server (it owns it now).
    Handle {
        handle: u64,
        size: u64,
    },
    Docs(Vec<DocumentInfo>),
    Grants(Vec<Grant>),
    /// An `andruna_keystore::wire::Response` (keystore errors travel in
    /// it, with the codes keystore2 uses).
    Keystore(Vec<u8>),
    /// Whether each requested permission is granted now.
    PermissionResults(Vec<bool>),
    /// The target of [`Call::Choose`] the user chose, or `None` when the
    /// dialog was closed.
    Chosen(Option<u32>),
    /// How [`Call::Share`] ended: whether Windows gave it to the target the
    /// user chose (else the sheet was closed), and the target's name when
    /// Windows tells it.
    ShareResult {
        shared: bool,
        target: String,
    },
    /// What the user chose in the print dialog ([`Call::PrintOpen`]).
    PrintSetup(PrintSetup),
    /// Whether the page went to the printer; false: the user gave up a
    /// question of the printer's own (where to save the file).
    PrintDrawn {
        drawn: bool,
    },
    /// Where the pointer of [`Call::DragStart`] is, in the app's pixels
    /// from its window's corner; `None`: there is no drag, the pointer is
    /// not down.
    DragStarted(Option<(i32, i32)>),
    Location(LocationAnswer),
    /// An `andruna_bluetooth::wire::Response`.
    Bluetooth(Vec<u8>),
    /// An `andruna_sensors::wire::Response`.
    Sensor(Vec<u8>),
    /// An `andruna_nsd::wire::Response`.
    Nsd(Vec<u8>),
    /// An `andruna_nfc::wire::Response`.
    Nfc(Vec<u8>),
    /// Windows' handler of a [`Call::UriHandoff`]'s scheme: its display
    /// name (`Google Chrome`, `Outlook`), empty when Windows has none.
    UriHandler {
        app_name: String,
    },
    HelloState(HelloState),
    /// How a [`Call::HelloVerify`] ended ([`hello::VERIFIED`] and the
    /// other outcome codes).
    HelloResult {
        outcome: u8,
    },
    /// How a [`Call::Passkey`] ended: on success `error` is empty and
    /// `json` is the WebAuthn response JSON; else `error` names the error
    /// ([`passkey`]'s names) and `json` is empty.
    Passkey {
        error: String,
        json: String,
    },
    /// An [`crate::account::Response`].
    Account(Secret),
    /// An `andruna_wifi::wire::Response`; names the networks around the
    /// user, so it is a [`Secret`].
    Wifi(Secret),
    /// A [`crate::passwords::Response`].
    Passwords(Secret),
    /// A [`crate::contacts::Response`].
    Contacts(Secret),
    /// A [`crate::media::Response`].
    Media(Vec<u8>),
    /// A [`crate::speech::Response`].
    Speech(Secret),
    /// How an [`Call::InstallCommit`] or [`Call::Uninstall`] ended: Android's
    /// legacy code (`PackageManager.INSTALL_SUCCEEDED` (1) or an
    /// `INSTALL_FAILED_*` / `INSTALL_PARSE_FAILED_*` code; for an uninstall
    /// `DELETE_SUCCEEDED` (1) or a `DELETE_FAILED_*` code), the package
    /// (empty when it is not known, or for several), a message for the app
    /// (empty on success), and the packages that were installed.
    InstallResult {
        status: i32,
        package: String,
        message: String,
        installed: Vec<String>,
    },
    /// The sessions of an [`Call::InstallSync`] that can go on.
    InstallSessions(Vec<u32>),
    Error {
        code: ErrorCode,
        message: String,
    },
}

impl Reply {
    pub fn error(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::Error {
            code,
            message: message.into(),
        }
    }
}

/// Messages sysd sends on its own (sequence 0).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    /// The primary clip changed; the watching apps that may read it now
    /// (the focused one) are to be told
    /// (`IOnPrimaryClipChangedListener.dispatchPrimaryClipChanged`).
    ClipChanged { callers: Vec<Caller> },
    /// An `andruna_bluetooth::wire::Event` (ADR 0135).
    Bluetooth(Vec<u8>),
    /// An `andruna_nsd::wire::Event` (ADR 0212).
    Nsd(Vec<u8>),
    /// An `andruna_nfc::wire::Event` (ADR 0230).
    Nfc(Vec<u8>),
    /// An `andruna_wifi::wire::Event` (ADR 0267).
    Wifi(Vec<u8>),
    /// A download changed (ADR 0220).
    Download(DownloadEvent),
    /// The location sysd serves `package` changed without a new position
    /// from Windows: the user chose or cleared a location by hand (ADR
    /// 0136, ADR 0153). Empty: every app's. The location service asks
    /// again for the package's registrations at once.
    LocationChanged { package: String },
    /// A drag from Windows over the window `window` of `package`'s process
    /// `process` (ADR 0241, ADR 0270); `drag` is the same number for all of one drag.
    Drag {
        drag: u64,
        package: String,
        process: String,
        window: u32,
        step: DragStep,
    },
    /// The accounts sysd keeps changed without a call of the system
    /// server (the user signed out in the management app, ADR 0181): the
    /// account manager tells the apps (`LOGIN_ACCOUNTS_CHANGED`).
    AccountsChanged,
    /// The user switched saved passwords on or off (ADR 0208): the
    /// `autofill` service asks again and tells the apps that run.
    PasswordsChanged,
    /// Windows' contacts changed, or were turned on or off (ADR 0231): the
    /// contacts provider tells the apps that observe it.
    ContactsChanged,
    /// Files in the apps' folders came, went or changed (ADR 0256): the
    /// media store asks what, and tells the apps that observe it.
    MediaChanged,
    /// An encoded [`crate::accessibility::Request`] of the process that
    /// owns `package`'s window (ADR 0269), which came from its task window
    /// `window` (ADR 0270); sysd checked that it decodes.
    Accessibility {
        package: String,
        pid: u32,
        window: u32,
        request: Secret,
    },
    /// A screen reader started or ended in Windows (ADR 0269); told once
    /// at the start when one runs.
    ScreenReader { on: bool },
}

/// Anything on the channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    Call(Call),
    Reply(Reply),
    Notice(Notice),
}

struct W(Vec<u8>);

impl W {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn i64(&mut self, v: i64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn bool(&mut self, v: bool) {
        self.u8(u8::from(v));
    }
    fn bytes(&mut self, b: &[u8]) {
        self.u32(b.len() as u32);
        self.0.extend_from_slice(b);
    }
    fn str(&mut self, s: &str) {
        self.bytes(s.as_bytes());
    }
    fn strs(&mut self, v: &[String]) {
        self.u32(v.len() as u32);
        for s in v {
            self.str(s);
        }
    }
    fn opt_str(&mut self, s: &Option<String>) {
        match s {
            Some(s) => {
                self.u8(1);
                self.str(s);
            }
            None => self.u8(0),
        }
    }
    fn caller(&mut self, c: &Caller) {
        self.u32(c.uid);
        self.str(&c.package);
        self.u32(c.pid);
    }
    fn clip(&mut self, c: &Clip) {
        self.str(&c.label);
        self.strs(&c.mime_types);
        self.bool(c.sensitive);
        self.i64(c.timestamp_ms);
        self.str(&c.source);
        self.u32(c.items.len() as u32);
        for i in &c.items {
            self.opt_str(&i.text);
            self.opt_str(&i.html);
            self.opt_str(&i.uri);
            match &i.image {
                Some(img) => {
                    self.u8(1);
                    self.str(&img.mime_type);
                    self.bytes(&img.bytes);
                }
                None => self.u8(0),
            }
        }
    }
    fn opt_i64(&mut self, v: Option<i64>) {
        match v {
            Some(v) => {
                self.u8(1);
                self.i64(v);
            }
            None => self.u8(0),
        }
    }
    fn opt_u32(&mut self, v: Option<u32>) {
        match v {
            Some(v) => {
                self.u8(1);
                self.u32(v);
            }
            None => self.u8(0),
        }
    }
    fn fix(&mut self, f: &Fix) {
        self.i64(f.latitude_e9);
        self.i64(f.longitude_e9);
        self.u32(f.accuracy_mm);
        self.opt_i64(f.altitude_mm);
        self.opt_u32(f.vertical_accuracy_mm);
        self.opt_u32(f.speed_mm_s);
        self.opt_u32(f.bearing_mdeg);
        self.i64(f.time_ms);
        self.u8(f.source);
        self.bool(f.coarse);
    }
    fn doc(&mut self, d: &DocumentInfo) {
        self.str(&d.uri);
        self.str(&d.document_id);
        self.str(&d.display_name);
        self.str(&d.mime_type);
        self.u64(d.size);
        self.i64(d.last_modified_ms);
        self.u32(d.flags);
    }
}

struct R<'a>(&'a [u8]);

impl<'a> R<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        if self.0.len() < n {
            return Err(DecodeError::Truncated);
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, DecodeError> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }
    fn u32(&mut self) -> Result<u32, DecodeError> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn u64(&mut self) -> Result<u64, DecodeError> {
        let mut a = [0u8; 8];
        a.copy_from_slice(self.take(8)?);
        Ok(u64::from_le_bytes(a))
    }
    fn i64(&mut self) -> Result<i64, DecodeError> {
        Ok(self.u64()? as i64)
    }
    fn bool(&mut self) -> Result<bool, DecodeError> {
        Ok(self.u8()? != 0)
    }
    fn bytes(&mut self) -> Result<Vec<u8>, DecodeError> {
        let n = self.u32()? as usize;
        Ok(self.take(n)?.to_vec())
    }
    fn str(&mut self) -> Result<String, DecodeError> {
        String::from_utf8(self.bytes()?).map_err(|_| DecodeError::InvalidUtf8)
    }
    /// A list count, checked against the bytes left (`min` per item).
    fn count(&mut self, min: usize) -> Result<usize, DecodeError> {
        let n = self.u32()? as usize;
        if n > self.0.len() / min.max(1) {
            return Err(DecodeError::Truncated);
        }
        Ok(n)
    }
    fn strs(&mut self) -> Result<Vec<String>, DecodeError> {
        let n = self.count(4)?;
        (0..n).map(|_| self.str()).collect()
    }
    fn opt_str(&mut self) -> Result<Option<String>, DecodeError> {
        Ok(if self.bool()? {
            Some(self.str()?)
        } else {
            None
        })
    }
    fn install_part(&mut self) -> Result<InstallPart, DecodeError> {
        Ok(InstallPart {
            session: self.u32()?,
            package: self.str()?,
            inherit: self.bool()?,
            remove: self.strs()?,
        })
    }
    fn kept_install(&mut self) -> Result<KeptInstall, DecodeError> {
        Ok(KeptInstall {
            owner: self.caller()?,
            session: self.u32()?,
            files: self.bool()?,
        })
    }
    fn caller(&mut self) -> Result<Caller, DecodeError> {
        Ok(Caller {
            uid: self.u32()?,
            package: self.str()?,
            pid: self.u32()?,
        })
    }
    fn pixel(&mut self) -> Result<i32, DecodeError> {
        i32::try_from(self.i64()?).map_err(|_| DecodeError::UnknownKind(kind::DRAG))
    }
    fn clip(&mut self) -> Result<Clip, DecodeError> {
        let label = self.str()?;
        let mime_types = self.strs()?;
        let sensitive = self.bool()?;
        let timestamp_ms = self.i64()?;
        let source = self.str()?;
        let n = self.count(4)?;
        let mut items = Vec::with_capacity(n);
        for _ in 0..n {
            items.push(ClipItem {
                text: self.opt_str()?,
                html: self.opt_str()?,
                uri: self.opt_str()?,
                image: if self.bool()? {
                    Some(ClipImage {
                        mime_type: self.str()?,
                        bytes: self.bytes()?,
                    })
                } else {
                    None
                },
            });
        }
        Ok(Clip {
            label,
            mime_types,
            sensitive,
            timestamp_ms,
            source,
            items,
        })
    }
    fn doc(&mut self) -> Result<DocumentInfo, DecodeError> {
        Ok(DocumentInfo {
            uri: self.str()?,
            document_id: self.str()?,
            display_name: self.str()?,
            mime_type: self.str()?,
            size: self.u64()?,
            last_modified_ms: self.i64()?,
            flags: self.u32()?,
        })
    }
    fn opt_i64(&mut self) -> Result<Option<i64>, DecodeError> {
        Ok(if self.bool()? {
            Some(self.i64()?)
        } else {
            None
        })
    }
    fn opt_u32(&mut self) -> Result<Option<u32>, DecodeError> {
        Ok(if self.bool()? {
            Some(self.u32()?)
        } else {
            None
        })
    }
    fn fix(&mut self) -> Result<Fix, DecodeError> {
        Ok(Fix {
            latitude_e9: self.i64()?,
            longitude_e9: self.i64()?,
            accuracy_mm: self.u32()?,
            altitude_mm: self.opt_i64()?,
            vertical_accuracy_mm: self.opt_u32()?,
            speed_mm_s: self.opt_u32()?,
            bearing_mdeg: self.opt_u32()?,
            time_ms: self.i64()?,
            source: self.u8()?,
            coarse: self.bool()?,
        })
    }
    fn docs(&mut self) -> Result<Vec<DocumentInfo>, DecodeError> {
        let n = self.count(4 * 4 + 20)?;
        (0..n).map(|_| self.doc()).collect()
    }
    fn end(&self) -> Result<(), DecodeError> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(DecodeError::TrailingBytes)
        }
    }
}

fn action_u8(a: PickAction) -> u8 {
    match a {
        PickAction::Open => 1,
        PickAction::Create => 2,
        PickAction::OpenTree => 3,
        PickAction::Media => 4,
    }
}

impl Message {
    /// The kind and body of the message.
    fn body(&self) -> (u16, Vec<u8>) {
        let mut w = W(Vec::new());
        let k = match self {
            Message::Call(c) => match c {
                Call::ClipSet { caller, clip } => {
                    w.caller(caller);
                    w.clip(clip);
                    kind::CLIP_SET
                }
                Call::ClipGet { caller } => {
                    w.caller(caller);
                    kind::CLIP_GET
                }
                Call::ClipDescription { caller } => {
                    w.caller(caller);
                    kind::CLIP_DESCRIPTION
                }
                Call::ClipHas { caller } => {
                    w.caller(caller);
                    kind::CLIP_HAS
                }
                Call::ClipClear { caller } => {
                    w.caller(caller);
                    kind::CLIP_CLEAR
                }
                Call::ClipWatch { caller, on } => {
                    w.caller(caller);
                    w.bool(*on);
                    kind::CLIP_WATCH
                }
                Call::ClipOpen { caller, uri } => {
                    w.caller(caller);
                    w.str(uri);
                    kind::CLIP_OPEN
                }
                Call::DocPick {
                    caller,
                    action,
                    mime_types,
                    multiple,
                    suggested_name,
                    initial_uri,
                } => {
                    w.caller(caller);
                    w.u8(action_u8(*action));
                    w.strs(mime_types);
                    w.bool(*multiple);
                    w.str(suggested_name);
                    w.str(initial_uri);
                    kind::DOC_PICK
                }
                Call::DocOpen { caller, uri, mode } => {
                    w.caller(caller);
                    w.str(uri);
                    w.str(mode);
                    kind::DOC_OPEN
                }
                Call::DocQuery { caller, uri } => {
                    w.caller(caller);
                    w.str(uri);
                    kind::DOC_QUERY
                }
                Call::DocChildren { caller, uri } => {
                    w.caller(caller);
                    w.str(uri);
                    kind::DOC_CHILDREN
                }
                Call::DocCreate {
                    caller,
                    parent_uri,
                    mime_type,
                    display_name,
                } => {
                    w.caller(caller);
                    w.str(parent_uri);
                    w.str(mime_type);
                    w.str(display_name);
                    kind::DOC_CREATE
                }
                Call::DocDelete { caller, uri } => {
                    w.caller(caller);
                    w.str(uri);
                    kind::DOC_DELETE
                }
                Call::MediaOpen {
                    caller,
                    path,
                    mode,
                    reader,
                } => {
                    w.caller(caller);
                    w.str(path);
                    w.str(mode);
                    w.str(reader);
                    kind::MEDIA_OPEN
                }
                Call::MediaDelete { caller, path } => {
                    w.caller(caller);
                    w.str(path);
                    kind::MEDIA_DELETE
                }
                Call::StorageMkdirs { caller, path } => {
                    w.caller(caller);
                    w.str(path);
                    kind::STORAGE_MKDIRS
                }
                Call::Media { caller, request } => {
                    w.caller(caller);
                    w.bytes(request);
                    kind::MEDIA
                }
                Call::DocPersist { caller, uri, take } => {
                    w.caller(caller);
                    w.str(uri);
                    w.bool(*take);
                    kind::DOC_PERSIST
                }
                Call::DocPersisted { caller } => {
                    w.caller(caller);
                    kind::DOC_PERSISTED
                }
                Call::Keystore { caller, request } => {
                    w.caller(caller);
                    w.bytes(request);
                    kind::KEYSTORE
                }
                Call::PermissionRequest {
                    caller,
                    permissions,
                } => {
                    w.caller(caller);
                    w.strs(permissions);
                    kind::PERM_REQUEST
                }
                Call::Choose {
                    caller,
                    title,
                    key,
                    targets,
                } => {
                    w.caller(caller);
                    w.str(title);
                    w.str(key);
                    w.u32(targets.len() as u32);
                    for t in targets {
                        w.str(&t.package);
                        w.str(&t.activity);
                        w.str(&t.label);
                    }
                    kind::CHOOSE
                }
                Call::Location {
                    caller,
                    mode,
                    satellite,
                    max_age_ms,
                    timeout_ms,
                } => {
                    w.caller(caller);
                    w.u8(mode.to_u8());
                    w.bool(*satellite);
                    w.u32(*max_age_ms);
                    w.u32(*timeout_ms);
                    kind::LOCATION
                }
                Call::Bluetooth { caller, request } => {
                    w.caller(caller);
                    w.bytes(request);
                    kind::BLUETOOTH
                }
                Call::Sensor { caller, request } => {
                    w.caller(caller);
                    w.bytes(request);
                    kind::SENSOR
                }
                Call::Nsd { caller, request } => {
                    w.caller(caller);
                    w.bytes(request);
                    kind::NSD
                }
                Call::Nfc { caller, request } => {
                    w.caller(caller);
                    w.bytes(request);
                    kind::NFC
                }
                Call::UriHandoff { caller, uri, open } => {
                    w.caller(caller);
                    w.str(uri);
                    w.bool(*open);
                    kind::URI_HANDOFF
                }
                Call::HelloStatus { caller } => {
                    w.caller(caller);
                    kind::HELLO_STATUS
                }
                Call::HelloVerify {
                    caller,
                    request,
                    message,
                    challenge,
                } => {
                    w.caller(caller);
                    w.u32(*request);
                    w.str(message);
                    w.u64(*challenge);
                    kind::HELLO_VERIFY
                }
                Call::HelloCancel { caller, request } => {
                    w.caller(caller);
                    w.u32(*request);
                    kind::HELLO_CANCEL
                }
                Call::Passkey {
                    caller,
                    request,
                    create,
                    json,
                } => {
                    w.caller(caller);
                    w.u32(*request);
                    w.bool(*create);
                    w.str(json);
                    kind::PASSKEY
                }
                Call::PasskeyCancel { caller, request } => {
                    w.caller(caller);
                    w.u32(*request);
                    kind::PASSKEY_CANCEL
                }
                Call::Account { caller, request } => {
                    w.caller(caller);
                    w.bytes(request.expose());
                    kind::ACCOUNT
                }
                Call::Wifi { caller, request } => {
                    w.caller(caller);
                    w.bytes(request.expose());
                    kind::WIFI
                }
                Call::Passwords { caller, request } => {
                    w.caller(caller);
                    w.bytes(request.expose());
                    kind::PASSWORDS
                }
                Call::Contacts { caller, request } => {
                    w.caller(caller);
                    w.bytes(request.expose());
                    kind::CONTACTS
                }
                Call::Speech { caller, request } => {
                    w.caller(caller);
                    w.bytes(request.expose());
                    kind::SPEECH
                }
                Call::AccessibilityUpdate {
                    caller,
                    window,
                    update,
                } => {
                    w.caller(caller);
                    w.u32(*window);
                    w.bytes(update.expose());
                    kind::ACCESSIBILITY_UPDATE
                }
                Call::InstallWrite {
                    caller,
                    session,
                    name,
                    offset,
                    length,
                } => {
                    w.caller(caller);
                    w.u32(*session);
                    w.str(name);
                    w.u64(*offset);
                    w.u64(*length);
                    kind::INSTALL_WRITE
                }
                Call::InstallCopy {
                    caller,
                    session,
                    path,
                } => {
                    w.caller(caller);
                    w.u32(*session);
                    w.str(path);
                    kind::INSTALL_COPY
                }
                Call::InstallSync { caller, kept } => {
                    w.caller(caller);
                    w.u32(kept.len() as u32);
                    for k in kept {
                        w.caller(&k.owner);
                        w.u32(k.session);
                        w.bool(k.files);
                    }
                    kind::INSTALL_SYNC
                }
                Call::InstallCommit {
                    caller,
                    session,
                    intent,
                    parts,
                } => {
                    w.caller(caller);
                    w.u32(*session);
                    w.bool(*intent);
                    w.u32(parts.len() as u32);
                    for p in parts {
                        w.u32(p.session);
                        w.str(&p.package);
                        w.bool(p.inherit);
                        w.strs(&p.remove);
                    }
                    kind::INSTALL_COMMIT
                }
                Call::ShareWrite {
                    caller,
                    share,
                    name,
                    mime_type,
                } => {
                    w.caller(caller);
                    w.u32(*share);
                    w.str(name);
                    w.str(mime_type);
                    kind::SHARE_WRITE
                }
                Call::Share {
                    caller,
                    share,
                    title,
                    text,
                } => {
                    w.caller(caller);
                    w.u32(*share);
                    w.str(title);
                    w.str(text);
                    kind::SHARE
                }
                Call::ShareAbandon { caller, share } => {
                    w.caller(caller);
                    w.u32(*share);
                    kind::SHARE_ABANDON
                }
                Call::TakePicture { caller } => {
                    w.caller(caller);
                    kind::TAKE_PICTURE
                }
                Call::DragAccept { caller, drag, on } => {
                    w.caller(caller);
                    w.u64(*drag);
                    w.bool(*on);
                    kind::DRAG_ACCEPT
                }
                Call::DragStart {
                    caller,
                    process,
                    window,
                    drag,
                    device,
                    pointer,
                    shadow,
                    hot,
                    per_mille,
                } => {
                    w.caller(caller);
                    w.str(process);
                    w.u32(*window);
                    w.u64(*drag);
                    w.i64(i64::from(*device));
                    w.i64(i64::from(*pointer));
                    w.u64(*shadow);
                    w.i64(i64::from(hot.0));
                    w.i64(i64::from(hot.1));
                    w.u32(*per_mille);
                    kind::DRAG_START
                }
                Call::DragFinish { caller, drag } => {
                    w.caller(caller);
                    w.u64(*drag);
                    kind::DRAG_FINISH
                }
                Call::PrintOpen {
                    caller,
                    job,
                    title,
                    width,
                    height,
                    mono,
                } => {
                    w.caller(caller);
                    w.u32(*job);
                    w.str(title);
                    w.u32(*width);
                    w.u32(*height);
                    w.bool(*mono);
                    kind::PRINT_OPEN
                }
                Call::PrintPage { caller, job } => {
                    w.caller(caller);
                    w.u32(*job);
                    kind::PRINT_PAGE
                }
                Call::PrintDraw { caller, job } => {
                    w.caller(caller);
                    w.u32(*job);
                    kind::PRINT_DRAW
                }
                Call::PrintEnd {
                    caller,
                    job,
                    outcome,
                } => {
                    w.caller(caller);
                    w.u32(*job);
                    w.u8(outcome.to_u8());
                    kind::PRINT_END
                }
                Call::InstallAbandon { caller, session } => {
                    w.caller(caller);
                    w.u32(*session);
                    kind::INSTALL_ABANDON
                }
                Call::Uninstall { caller, package } => {
                    w.caller(caller);
                    w.str(package);
                    kind::UNINSTALL
                }
                Call::InstallFailed {
                    caller,
                    status,
                    package,
                } => {
                    w.caller(caller);
                    w.u32(*status as u32);
                    w.str(package);
                    kind::INSTALL_FAILED
                }
                Call::DownloadStart { caller, request } => {
                    w.caller(caller);
                    w.u64(request.id);
                    w.str(&request.url);
                    w.strs(&request.headers);
                    w.u8(request.area.to_u8());
                    w.str(&request.path);
                    w.str(&request.title);
                    w.u8(request.visibility);
                    w.str(&request.mime_type);
                    w.str(&request.part.path);
                    w.u64(request.part.bytes);
                    w.i64(request.part.total);
                    w.str(&request.part.etag);
                    w.u32(request.part.failed);
                    kind::DOWNLOAD_START
                }
                Call::DownloadCancel { caller, id, pause } => {
                    w.caller(caller);
                    w.u64(*id);
                    w.u16(*pause);
                    kind::DOWNLOAD_CANCEL
                }
                Call::DownloadOpen {
                    caller,
                    area,
                    path,
                    mode,
                } => {
                    w.caller(caller);
                    w.u8(area.to_u8());
                    w.str(path);
                    w.str(mode);
                    kind::DOWNLOAD_OPEN
                }
                Call::DownloadDelete { caller, area, path } => {
                    w.caller(caller);
                    w.u8(area.to_u8());
                    w.str(path);
                    kind::DOWNLOAD_DELETE
                }
            },
            Message::Reply(r) => match r {
                Reply::Done => kind::DONE,
                Reply::Clip(c) => {
                    match c {
                        Some(c) => {
                            w.u8(1);
                            w.clip(c);
                        }
                        None => w.u8(0),
                    }
                    kind::CLIP
                }
                Reply::Has { has_clip, has_text } => {
                    w.bool(*has_clip);
                    w.bool(*has_text);
                    kind::HAS
                }
                Reply::Handle { handle, size } => {
                    w.u64(*handle);
                    w.u64(*size);
                    kind::HANDLE
                }
                Reply::Docs(d) => {
                    w.u32(d.len() as u32);
                    for d in d {
                        w.doc(d);
                    }
                    kind::DOCS
                }
                Reply::Grants(g) => {
                    w.u32(g.len() as u32);
                    for g in g {
                        w.str(&g.uri);
                        w.bool(g.read);
                        w.bool(g.write);
                        w.i64(g.persisted_ms);
                    }
                    kind::GRANTS
                }
                Reply::Keystore(b) => {
                    w.bytes(b);
                    kind::KEYSTORE_REPLY
                }
                Reply::PermissionResults(v) => {
                    w.u32(v.len() as u32);
                    for g in v {
                        w.bool(*g);
                    }
                    kind::PERM_RESULTS
                }
                Reply::Chosen(i) => {
                    w.u32(i.map_or(0, |i| i.saturating_add(1)));
                    kind::CHOSEN
                }
                Reply::ShareResult { shared, target } => {
                    w.bool(*shared);
                    w.str(target);
                    kind::SHARE_RESULT
                }
                Reply::PrintSetup(s) => {
                    w.str(&s.printer);
                    for v in [
                        s.width,
                        s.height,
                        s.left,
                        s.top,
                        s.right,
                        s.bottom,
                        s.dpi,
                        s.pixel_width,
                        s.pixel_height,
                    ] {
                        w.u32(v);
                    }
                    w.bool(s.color);
                    w.u32(s.ranges.len() as u32);
                    for (first, last) in &s.ranges {
                        w.u32(*first);
                        w.u32(*last);
                    }
                    kind::PRINT_SETUP
                }
                Reply::PrintDrawn { drawn } => {
                    w.bool(*drawn);
                    kind::PRINT_DRAWN
                }
                Reply::DragStarted(at) => {
                    w.bool(at.is_some());
                    if let Some((x, y)) = at {
                        w.i64(i64::from(*x));
                        w.i64(i64::from(*y));
                    }
                    kind::DRAG_STARTED
                }
                Reply::Location(a) => {
                    w.bool(a.enabled);
                    w.bool(a.gnss);
                    w.bool(a.manual);
                    match &a.fix {
                        Some(f) => {
                            w.u8(1);
                            w.fix(f);
                        }
                        None => w.u8(0),
                    }
                    kind::LOCATION_REPLY
                }
                Reply::Bluetooth(b) => {
                    w.bytes(b);
                    kind::BLUETOOTH_REPLY
                }
                Reply::Sensor(b) => {
                    w.bytes(b);
                    kind::SENSOR_REPLY
                }
                Reply::Nsd(b) => {
                    w.bytes(b);
                    kind::NSD_REPLY
                }
                Reply::Nfc(b) => {
                    w.bytes(b);
                    kind::NFC_REPLY
                }
                Reply::UriHandler { app_name } => {
                    w.str(app_name);
                    kind::URI_HANDLER
                }
                Reply::HelloState(h) => {
                    w.u8(h.availability);
                    w.u8(h.sensors);
                    w.u8(h.enrolled);
                    w.u64(h.secure_user_id);
                    kind::HELLO_STATE
                }
                Reply::HelloResult { outcome } => {
                    w.u8(*outcome);
                    kind::HELLO_RESULT
                }
                Reply::Passkey { error, json } => {
                    w.str(error);
                    w.str(json);
                    kind::PASSKEY_REPLY
                }
                Reply::Account(b) => {
                    w.bytes(b.expose());
                    kind::ACCOUNT_REPLY
                }
                Reply::Wifi(b) => {
                    w.bytes(b.expose());
                    kind::WIFI_REPLY
                }
                Reply::Passwords(b) => {
                    w.bytes(b.expose());
                    kind::PASSWORDS_REPLY
                }
                Reply::Media(b) => {
                    w.bytes(b);
                    kind::MEDIA_REPLY
                }
                Reply::Contacts(b) => {
                    w.bytes(b.expose());
                    kind::CONTACTS_REPLY
                }
                Reply::Speech(b) => {
                    w.bytes(b.expose());
                    kind::SPEECH_REPLY
                }
                Reply::InstallResult {
                    status,
                    package,
                    message,
                    installed,
                } => {
                    w.u32(*status as u32);
                    w.str(package);
                    w.str(message);
                    w.strs(installed);
                    kind::INSTALL_RESULT
                }
                Reply::InstallSessions(ids) => {
                    w.u32(ids.len() as u32);
                    for id in ids {
                        w.u32(*id);
                    }
                    kind::INSTALL_SESSIONS
                }
                Reply::Error { code, message } => {
                    w.u16(code.to_u16());
                    w.str(message);
                    kind::ERROR
                }
            },
            Message::Notice(Notice::ClipChanged { callers }) => {
                w.u32(callers.len() as u32);
                for c in callers {
                    w.caller(c);
                }
                kind::CLIP_CHANGED
            }
            Message::Notice(Notice::Bluetooth(b)) => {
                w.bytes(b);
                kind::BLUETOOTH_EVENT
            }
            Message::Notice(Notice::Nsd(b)) => {
                w.bytes(b);
                kind::NSD_EVENT
            }
            Message::Notice(Notice::Wifi(b)) => {
                w.bytes(b);
                kind::WIFI_EVENT
            }
            Message::Notice(Notice::Nfc(b)) => {
                w.bytes(b);
                kind::NFC_EVENT
            }
            Message::Notice(Notice::Download(e)) => {
                w.u64(e.id);
                w.str(&e.package);
                w.u16(e.status);
                w.u64(e.bytes);
                w.i64(e.total);
                w.str(&e.path);
                w.str(&e.mime_type);
                w.str(&e.url);
                w.str(&e.etag);
                w.u32(e.failed);
                w.u32(e.retry_after);
                kind::DOWNLOAD_EVENT
            }
            Message::Notice(Notice::LocationChanged { package }) => {
                w.str(package);
                kind::LOCATION_CHANGED
            }
            Message::Notice(Notice::Drag {
                drag,
                package,
                process,
                window,
                step,
            }) => {
                w.u64(*drag);
                w.str(package);
                w.str(process);
                w.u32(*window);
                let (what, at, clip) = match step {
                    DragStep::Enter { x, y, clip } => (0, Some((x, y)), Some(clip)),
                    DragStep::Move { x, y } => (1, Some((x, y)), None),
                    DragStep::Leave => (2, None, None),
                    DragStep::Drop { x, y, clip } => (3, Some((x, y)), Some(clip)),
                    DragStep::End => (4, None, None),
                };
                w.u8(what);
                if let Some((x, y)) = at {
                    w.i64(i64::from(*x));
                    w.i64(i64::from(*y));
                }
                if let Some(c) = clip {
                    w.clip(c);
                }
                kind::DRAG
            }
            Message::Notice(Notice::AccountsChanged) => kind::ACCOUNTS_CHANGED,
            Message::Notice(Notice::PasswordsChanged) => kind::PASSWORDS_CHANGED,
            Message::Notice(Notice::ContactsChanged) => kind::CONTACTS_CHANGED,
            Message::Notice(Notice::MediaChanged) => kind::MEDIA_CHANGED,
            Message::Notice(Notice::Accessibility {
                package,
                pid,
                window,
                request,
            }) => {
                w.str(package);
                w.u32(*pid);
                w.u32(*window);
                w.bytes(request.expose());
                kind::ACCESSIBILITY
            }
            Message::Notice(Notice::ScreenReader { on }) => {
                w.bool(*on);
                kind::SCREEN_READER
            }
        };
        (k, w.0)
    }

    /// The message as pipe messages (parts).
    pub fn encode(&self, seq: u32) -> Vec<Vec<u8>> {
        let (k, body) = self.body();
        let mut parts = Vec::new();
        let mut chunks = body.chunks(PART_BODY).peekable();
        if chunks.peek().is_none() {
            parts.push(part(k, seq, false, &[]));
        }
        while let Some(c) = chunks.next() {
            parts.push(part(k, seq, chunks.peek().is_some(), c));
        }
        parts
    }

    fn decode_body(k: u16, b: &[u8]) -> Result<Self, DecodeError> {
        let mut r = R(b);
        let m = match k {
            kind::CLIP_SET => Message::Call(Call::ClipSet {
                caller: r.caller()?,
                clip: r.clip()?,
            }),
            kind::CLIP_GET => Message::Call(Call::ClipGet {
                caller: r.caller()?,
            }),
            kind::CLIP_DESCRIPTION => Message::Call(Call::ClipDescription {
                caller: r.caller()?,
            }),
            kind::CLIP_HAS => Message::Call(Call::ClipHas {
                caller: r.caller()?,
            }),
            kind::CLIP_CLEAR => Message::Call(Call::ClipClear {
                caller: r.caller()?,
            }),
            kind::CLIP_WATCH => Message::Call(Call::ClipWatch {
                caller: r.caller()?,
                on: r.bool()?,
            }),
            kind::CLIP_OPEN => Message::Call(Call::ClipOpen {
                caller: r.caller()?,
                uri: r.str()?,
            }),
            kind::DOC_PICK => {
                let caller = r.caller()?;
                let action = match r.u8()? {
                    1 => PickAction::Open,
                    2 => PickAction::Create,
                    3 => PickAction::OpenTree,
                    4 => PickAction::Media,
                    _ => return Err(DecodeError::UnknownKind(k)),
                };
                Message::Call(Call::DocPick {
                    caller,
                    action,
                    mime_types: r.strs()?,
                    multiple: r.bool()?,
                    suggested_name: r.str()?,
                    initial_uri: r.str()?,
                })
            }
            kind::DOC_OPEN => Message::Call(Call::DocOpen {
                caller: r.caller()?,
                uri: r.str()?,
                mode: r.str()?,
            }),
            kind::DOC_QUERY => Message::Call(Call::DocQuery {
                caller: r.caller()?,
                uri: r.str()?,
            }),
            kind::DOC_CHILDREN => Message::Call(Call::DocChildren {
                caller: r.caller()?,
                uri: r.str()?,
            }),
            kind::DOC_CREATE => Message::Call(Call::DocCreate {
                caller: r.caller()?,
                parent_uri: r.str()?,
                mime_type: r.str()?,
                display_name: r.str()?,
            }),
            kind::DOC_DELETE => Message::Call(Call::DocDelete {
                caller: r.caller()?,
                uri: r.str()?,
            }),
            kind::MEDIA_OPEN => Message::Call(Call::MediaOpen {
                caller: r.caller()?,
                path: r.str()?,
                mode: r.str()?,
                reader: r.str()?,
            }),
            kind::MEDIA_DELETE => Message::Call(Call::MediaDelete {
                caller: r.caller()?,
                path: r.str()?,
            }),
            kind::STORAGE_MKDIRS => Message::Call(Call::StorageMkdirs {
                caller: r.caller()?,
                path: r.str()?,
            }),
            kind::DOC_PERSIST => Message::Call(Call::DocPersist {
                caller: r.caller()?,
                uri: r.str()?,
                take: r.bool()?,
            }),
            kind::DOC_PERSISTED => Message::Call(Call::DocPersisted {
                caller: r.caller()?,
            }),
            kind::KEYSTORE => Message::Call(Call::Keystore {
                caller: r.caller()?,
                request: r.bytes()?,
            }),
            kind::KEYSTORE_REPLY => Message::Reply(Reply::Keystore(r.bytes()?)),
            kind::PERM_REQUEST => Message::Call(Call::PermissionRequest {
                caller: r.caller()?,
                permissions: r.strs()?,
            }),
            kind::CHOOSE => Message::Call(Call::Choose {
                caller: r.caller()?,
                title: r.str()?,
                key: r.str()?,
                targets: {
                    let n = r.count(12)?;
                    (0..n)
                        .map(|_| {
                            Ok(ChooseTarget {
                                package: r.str()?,
                                activity: r.str()?,
                                label: r.str()?,
                            })
                        })
                        .collect::<Result<_, DecodeError>>()?
                },
            }),
            kind::CHOSEN => Message::Reply(Reply::Chosen(r.u32()?.checked_sub(1))),
            kind::BLUETOOTH => Message::Call(Call::Bluetooth {
                caller: r.caller()?,
                request: r.bytes()?,
            }),
            kind::BLUETOOTH_REPLY => Message::Reply(Reply::Bluetooth(r.bytes()?)),
            kind::SENSOR => Message::Call(Call::Sensor {
                caller: r.caller()?,
                request: r.bytes()?,
            }),
            kind::SENSOR_REPLY => Message::Reply(Reply::Sensor(r.bytes()?)),
            kind::NSD => Message::Call(Call::Nsd {
                caller: r.caller()?,
                request: r.bytes()?,
            }),
            kind::NSD_REPLY => Message::Reply(Reply::Nsd(r.bytes()?)),
            kind::NSD_EVENT => Message::Notice(Notice::Nsd(r.bytes()?)),
            kind::NFC => Message::Call(Call::Nfc {
                caller: r.caller()?,
                request: r.bytes()?,
            }),
            kind::NFC_REPLY => Message::Reply(Reply::Nfc(r.bytes()?)),
            kind::NFC_EVENT => Message::Notice(Notice::Nfc(r.bytes()?)),
            kind::URI_HANDOFF => Message::Call(Call::UriHandoff {
                caller: r.caller()?,
                uri: r.str()?,
                open: r.bool()?,
            }),
            kind::URI_HANDLER => Message::Reply(Reply::UriHandler { app_name: r.str()? }),
            kind::HELLO_STATUS => Message::Call(Call::HelloStatus {
                caller: r.caller()?,
            }),
            kind::HELLO_VERIFY => Message::Call(Call::HelloVerify {
                caller: r.caller()?,
                request: r.u32()?,
                message: r.str()?,
                challenge: r.u64()?,
            }),
            kind::HELLO_CANCEL => Message::Call(Call::HelloCancel {
                caller: r.caller()?,
                request: r.u32()?,
            }),
            kind::HELLO_STATE => Message::Reply(Reply::HelloState(HelloState {
                availability: r.u8()?,
                sensors: r.u8()?,
                enrolled: r.u8()?,
                secure_user_id: r.u64()?,
            })),
            kind::HELLO_RESULT => Message::Reply(Reply::HelloResult { outcome: r.u8()? }),
            kind::PASSKEY => Message::Call(Call::Passkey {
                caller: r.caller()?,
                request: r.u32()?,
                create: r.bool()?,
                json: r.str()?,
            }),
            kind::PASSKEY_CANCEL => Message::Call(Call::PasskeyCancel {
                caller: r.caller()?,
                request: r.u32()?,
            }),
            kind::PASSKEY_REPLY => Message::Reply(Reply::Passkey {
                error: r.str()?,
                json: r.str()?,
            }),
            kind::ACCOUNT => Message::Call(Call::Account {
                caller: r.caller()?,
                request: Secret::new(r.bytes()?),
            }),
            kind::ACCOUNT_REPLY => Message::Reply(Reply::Account(Secret::new(r.bytes()?))),
            kind::ACCOUNTS_CHANGED => Message::Notice(Notice::AccountsChanged),
            kind::WIFI => Message::Call(Call::Wifi {
                caller: r.caller()?,
                request: Secret::new(r.bytes()?),
            }),
            kind::WIFI_REPLY => Message::Reply(Reply::Wifi(Secret::new(r.bytes()?))),
            kind::WIFI_EVENT => Message::Notice(Notice::Wifi(r.bytes()?)),
            kind::PASSWORDS => Message::Call(Call::Passwords {
                caller: r.caller()?,
                request: Secret::new(r.bytes()?),
            }),
            kind::PASSWORDS_REPLY => Message::Reply(Reply::Passwords(Secret::new(r.bytes()?))),
            kind::PASSWORDS_CHANGED => Message::Notice(Notice::PasswordsChanged),
            kind::ACCESSIBILITY_UPDATE => Message::Call(Call::AccessibilityUpdate {
                caller: r.caller()?,
                window: r.u32()?,
                update: Secret::new(r.bytes()?),
            }),
            kind::ACCESSIBILITY => Message::Notice(Notice::Accessibility {
                package: r.str()?,
                pid: r.u32()?,
                window: r.u32()?,
                request: Secret::new(r.bytes()?),
            }),
            kind::SCREEN_READER => Message::Notice(Notice::ScreenReader { on: r.bool()? }),
            kind::SPEECH => Message::Call(Call::Speech {
                caller: r.caller()?,
                request: Secret::new(r.bytes()?),
            }),
            kind::SPEECH_REPLY => Message::Reply(Reply::Speech(Secret::new(r.bytes()?))),
            kind::CONTACTS => Message::Call(Call::Contacts {
                caller: r.caller()?,
                request: Secret::new(r.bytes()?),
            }),
            kind::CONTACTS_REPLY => Message::Reply(Reply::Contacts(Secret::new(r.bytes()?))),
            kind::CONTACTS_CHANGED => Message::Notice(Notice::ContactsChanged),
            kind::MEDIA => Message::Call(Call::Media {
                caller: r.caller()?,
                request: r.bytes()?,
            }),
            kind::MEDIA_REPLY => Message::Reply(Reply::Media(r.bytes()?)),
            kind::MEDIA_CHANGED => Message::Notice(Notice::MediaChanged),
            kind::INSTALL_WRITE => Message::Call(Call::InstallWrite {
                caller: r.caller()?,
                session: r.u32()?,
                name: r.str()?,
                offset: r.u64()?,
                length: r.u64()?,
            }),
            kind::INSTALL_COPY => Message::Call(Call::InstallCopy {
                caller: r.caller()?,
                session: r.u32()?,
                path: r.str()?,
            }),
            kind::INSTALL_SYNC => Message::Call(Call::InstallSync {
                caller: r.caller()?,
                kept: {
                    let n = r.count(13)?;
                    (0..n).map(|_| r.kept_install()).collect::<Result<_, _>>()?
                },
            }),
            kind::INSTALL_COMMIT => Message::Call(Call::InstallCommit {
                caller: r.caller()?,
                session: r.u32()?,
                intent: r.bool()?,
                parts: {
                    let n = r.count(13)?;
                    (0..n).map(|_| r.install_part()).collect::<Result<_, _>>()?
                },
            }),
            kind::INSTALL_SESSIONS => Message::Reply(Reply::InstallSessions({
                let n = r.count(4)?;
                (0..n).map(|_| r.u32()).collect::<Result<_, _>>()?
            })),
            kind::SHARE_WRITE => Message::Call(Call::ShareWrite {
                caller: r.caller()?,
                share: r.u32()?,
                name: r.str()?,
                mime_type: r.str()?,
            }),
            kind::SHARE => Message::Call(Call::Share {
                caller: r.caller()?,
                share: r.u32()?,
                title: r.str()?,
                text: r.str()?,
            }),
            kind::SHARE_ABANDON => Message::Call(Call::ShareAbandon {
                caller: r.caller()?,
                share: r.u32()?,
            }),
            kind::TAKE_PICTURE => Message::Call(Call::TakePicture {
                caller: r.caller()?,
            }),
            kind::DRAG_ACCEPT => Message::Call(Call::DragAccept {
                caller: r.caller()?,
                drag: r.u64()?,
                on: r.bool()?,
            }),
            kind::DRAG_START => Message::Call(Call::DragStart {
                caller: r.caller()?,
                process: r.str()?,
                window: r.u32()?,
                drag: r.u64()?,
                device: r.pixel()?,
                pointer: r.pixel()?,
                shadow: r.u64()?,
                hot: (r.pixel()?, r.pixel()?),
                per_mille: r.u32()?,
            }),
            kind::DRAG_FINISH => Message::Call(Call::DragFinish {
                caller: r.caller()?,
                drag: r.u64()?,
            }),
            kind::DRAG => {
                let drag = r.u64()?;
                let package = r.str()?;
                let process = r.str()?;
                let window = r.u32()?;
                let what = r.u8()?;
                let (mut x, mut y) = (0, 0);
                if matches!(what, 0 | 1 | 3) {
                    x = r.pixel()?;
                    y = r.pixel()?;
                }
                let step = match what {
                    0 => DragStep::Enter {
                        x,
                        y,
                        clip: r.clip()?,
                    },
                    1 => DragStep::Move { x, y },
                    2 => DragStep::Leave,
                    3 => DragStep::Drop {
                        x,
                        y,
                        clip: r.clip()?,
                    },
                    4 => DragStep::End,
                    _ => return Err(DecodeError::UnknownKind(kind::DRAG)),
                };
                Message::Notice(Notice::Drag {
                    drag,
                    package,
                    process,
                    window,
                    step,
                })
            }
            kind::PRINT_OPEN => Message::Call(Call::PrintOpen {
                caller: r.caller()?,
                job: r.u32()?,
                title: r.str()?,
                width: r.u32()?,
                height: r.u32()?,
                mono: r.bool()?,
            }),
            kind::PRINT_PAGE => Message::Call(Call::PrintPage {
                caller: r.caller()?,
                job: r.u32()?,
            }),
            kind::PRINT_DRAW => Message::Call(Call::PrintDraw {
                caller: r.caller()?,
                job: r.u32()?,
            }),
            kind::PRINT_END => Message::Call(Call::PrintEnd {
                caller: r.caller()?,
                job: r.u32()?,
                outcome: PrintOutcome::from_u8(r.u8()?)?,
            }),
            kind::PRINT_SETUP => Message::Reply(Reply::PrintSetup(PrintSetup {
                printer: r.str()?,
                width: r.u32()?,
                height: r.u32()?,
                left: r.u32()?,
                top: r.u32()?,
                right: r.u32()?,
                bottom: r.u32()?,
                dpi: r.u32()?,
                pixel_width: r.u32()?,
                pixel_height: r.u32()?,
                color: r.bool()?,
                ranges: {
                    let n = r.count(8)?;
                    (0..n)
                        .map(|_| Ok((r.u32()?, r.u32()?)))
                        .collect::<Result<_, DecodeError>>()?
                },
            })),
            kind::PRINT_DRAWN => Message::Reply(Reply::PrintDrawn { drawn: r.bool()? }),
            kind::DRAG_STARTED => Message::Reply(Reply::DragStarted(if r.bool()? {
                Some((r.pixel()?, r.pixel()?))
            } else {
                None
            })),
            kind::SHARE_RESULT => Message::Reply(Reply::ShareResult {
                shared: r.bool()?,
                target: r.str()?,
            }),
            kind::INSTALL_ABANDON => Message::Call(Call::InstallAbandon {
                caller: r.caller()?,
                session: r.u32()?,
            }),
            kind::UNINSTALL => Message::Call(Call::Uninstall {
                caller: r.caller()?,
                package: r.str()?,
            }),
            kind::INSTALL_FAILED => Message::Call(Call::InstallFailed {
                caller: r.caller()?,
                status: r.u32()? as i32,
                package: r.str()?,
            }),
            kind::INSTALL_RESULT => Message::Reply(Reply::InstallResult {
                status: r.u32()? as i32,
                package: r.str()?,
                message: r.str()?,
                installed: r.strs()?,
            }),
            kind::DOWNLOAD_START => Message::Call(Call::DownloadStart {
                caller: r.caller()?,
                request: DownloadRequest {
                    id: r.u64()?,
                    url: r.str()?,
                    headers: r.strs()?,
                    area: DownloadArea::from_u8(r.u8()?)?,
                    path: r.str()?,
                    title: r.str()?,
                    visibility: r.u8()?,
                    mime_type: r.str()?,
                    part: DownloadPart {
                        path: r.str()?,
                        bytes: r.u64()?,
                        total: r.i64()?,
                        etag: r.str()?,
                        failed: r.u32()?,
                    },
                },
            }),
            kind::DOWNLOAD_CANCEL => Message::Call(Call::DownloadCancel {
                caller: r.caller()?,
                id: r.u64()?,
                pause: r.u16()?,
            }),
            kind::DOWNLOAD_OPEN => Message::Call(Call::DownloadOpen {
                caller: r.caller()?,
                area: DownloadArea::from_u8(r.u8()?)?,
                path: r.str()?,
                mode: r.str()?,
            }),
            kind::DOWNLOAD_DELETE => Message::Call(Call::DownloadDelete {
                caller: r.caller()?,
                area: DownloadArea::from_u8(r.u8()?)?,
                path: r.str()?,
            }),
            kind::DOWNLOAD_EVENT => Message::Notice(Notice::Download(DownloadEvent {
                id: r.u64()?,
                package: r.str()?,
                status: r.u16()?,
                bytes: r.u64()?,
                total: r.i64()?,
                path: r.str()?,
                mime_type: r.str()?,
                url: r.str()?,
                etag: r.str()?,
                failed: r.u32()?,
                retry_after: r.u32()?,
            })),
            kind::BLUETOOTH_EVENT => Message::Notice(Notice::Bluetooth(r.bytes()?)),
            kind::LOCATION_CHANGED => {
                Message::Notice(Notice::LocationChanged { package: r.str()? })
            }
            kind::PERM_RESULTS => {
                let n = r.count(1)?;
                let v = (0..n).map(|_| r.bool()).collect::<Result<_, _>>()?;
                Message::Reply(Reply::PermissionResults(v))
            }
            kind::LOCATION => Message::Call(Call::Location {
                caller: r.caller()?,
                mode: LocationMode::from_u8(r.u8()?)?,
                satellite: r.bool()?,
                max_age_ms: r.u32()?,
                timeout_ms: r.u32()?,
            }),
            kind::LOCATION_REPLY => Message::Reply(Reply::Location(LocationAnswer {
                enabled: r.bool()?,
                gnss: r.bool()?,
                manual: r.bool()?,
                fix: if r.bool()? { Some(r.fix()?) } else { None },
            })),
            kind::DONE => Message::Reply(Reply::Done),
            kind::CLIP => {
                Message::Reply(Reply::Clip(if r.bool()? { Some(r.clip()?) } else { None }))
            }
            kind::HAS => Message::Reply(Reply::Has {
                has_clip: r.bool()?,
                has_text: r.bool()?,
            }),
            kind::HANDLE => Message::Reply(Reply::Handle {
                handle: r.u64()?,
                size: r.u64()?,
            }),
            kind::DOCS => Message::Reply(Reply::Docs(r.docs()?)),
            kind::GRANTS => {
                let n = r.count(4 + 2 + 8)?;
                let mut g = Vec::with_capacity(n);
                for _ in 0..n {
                    g.push(Grant {
                        uri: r.str()?,
                        read: r.bool()?,
                        write: r.bool()?,
                        persisted_ms: r.i64()?,
                    });
                }
                Message::Reply(Reply::Grants(g))
            }
            kind::ERROR => Message::Reply(Reply::Error {
                code: ErrorCode::from_u16(r.u16()?),
                message: r.str()?,
            }),
            kind::CLIP_CHANGED => {
                let n = r.count(8)?;
                let callers = (0..n).map(|_| r.caller()).collect::<Result<_, _>>()?;
                Message::Notice(Notice::ClipChanged { callers })
            }
            k => return Err(DecodeError::UnknownKind(k)),
        };
        r.end()?;
        Ok(m)
    }
}

fn part(kind: u16, seq: u32, more: bool, body: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(PART_HEADER + body.len());
    v.extend_from_slice(&BROKER_VERSION.to_le_bytes());
    v.extend_from_slice(&kind.to_le_bytes());
    v.extend_from_slice(&seq.to_le_bytes());
    v.push(u8::from(more));
    v.extend_from_slice(body);
    v
}

/// Joins parts into messages, for one direction of the channel.
#[derive(Default)]
pub struct Assembler {
    pending: Option<(u16, u32, Vec<u8>)>,
}

impl Assembler {
    /// Takes one pipe message; returns the sequence number and message
    /// once its last part arrived.
    pub fn push(&mut self, part: &[u8]) -> Result<Option<(u32, Message)>, DecodeError> {
        if part.len() < PART_HEADER {
            self.pending = None;
            return Err(DecodeError::Truncated);
        }
        let version = u16::from_le_bytes([part[0], part[1]]);
        if version != BROKER_VERSION {
            self.pending = None;
            return Err(DecodeError::UnsupportedVersion(version));
        }
        let k = u16::from_le_bytes([part[2], part[3]]);
        let seq = u32::from_le_bytes([part[4], part[5], part[6], part[7]]);
        let more = part[8] != 0;
        let body = &part[PART_HEADER..];
        let mut buf = match self.pending.take() {
            Some((pk, ps, buf)) if pk == k && ps == seq => buf,
            Some(_) => return Err(DecodeError::BadParts),
            None => Vec::new(),
        };
        if buf.len() + body.len() > MAX_MESSAGE {
            return Err(DecodeError::BadParts);
        }
        buf.extend_from_slice(body);
        if more {
            self.pending = Some((k, seq, buf));
            return Ok(None);
        }
        Ok(Some((seq, Message::decode_body(k, &buf)?)))
    }
}

/// Decodes a message that came in one part (tests, small messages).
pub fn decode_single(part: &[u8]) -> Result<(u32, Message), DecodeError> {
    Assembler::default()
        .push(part)?
        .ok_or(DecodeError::Truncated)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> Caller {
        Caller {
            uid: 10_042,
            package: "com.example.notes".into(),
            pid: 0,
        }
    }

    fn clip() -> Clip {
        Clip {
            label: "\u{5e7}\u{5d9}\u{5e9}\u{5d5}\u{5e8}".into(),
            mime_types: vec!["text/plain".into(), "text/html".into()],
            sensitive: true,
            timestamp_ms: 1_795_000_000_000,
            source: "com.example.notes".into(),
            items: vec![ClipItem {
                text: Some("\u{5e9}\u{5dc}\u{5d5}\u{5dd} world".into()),
                html: Some("<b>\u{5e9}\u{5dc}\u{5d5}\u{5dd}</b>".into()),
                uri: None,
                image: Some(ClipImage {
                    mime_type: "image/png".into(),
                    bytes: vec![0x89, b'P', b'N', b'G'],
                }),
            }],
        }
    }

    pub(crate) fn all() -> Vec<Message> {
        let c = app();
        vec![
            Message::Call(Call::ClipSet {
                caller: c.clone(),
                clip: clip(),
            }),
            Message::Call(Call::ClipGet { caller: c.clone() }),
            Message::Call(Call::ClipDescription { caller: c.clone() }),
            Message::Call(Call::ClipHas { caller: c.clone() }),
            Message::Call(Call::ClipClear { caller: c.clone() }),
            Message::Call(Call::ClipWatch {
                caller: c.clone(),
                on: true,
            }),
            Message::Call(Call::ClipOpen {
                caller: c.clone(),
                uri: "content://org.andruna.clipboard/image/7".into(),
            }),
            Message::Call(Call::DocPick {
                caller: c.clone(),
                action: PickAction::Create,
                mime_types: vec!["text/plain".into()],
                multiple: false,
                suggested_name: "a.txt".into(),
                initial_uri: String::new(),
            }),
            Message::Call(Call::DocPick {
                caller: c.clone(),
                action: PickAction::Media,
                mime_types: vec!["image/*".into(), "video/*".into()],
                multiple: true,
                suggested_name: String::new(),
                initial_uri: String::new(),
            }),
            Message::Call(Call::DocOpen {
                caller: c.clone(),
                uri: "content://org.andruna.documents/document/ab".into(),
                mode: "rw".into(),
            }),
            Message::Call(Call::DocQuery {
                caller: c.clone(),
                uri: "u".into(),
            }),
            Message::Call(Call::DocChildren {
                caller: c.clone(),
                uri: "u".into(),
            }),
            Message::Call(Call::DocCreate {
                caller: c.clone(),
                parent_uri: "u".into(),
                mime_type: "text/plain".into(),
                display_name: "b.txt".into(),
            }),
            Message::Call(Call::DocDelete {
                caller: c.clone(),
                uri: "u".into(),
            }),
            Message::Call(Call::MediaOpen {
                caller: c.clone(),
                path: "DCIM/Camera/IMG_1.jpg".into(),
                mode: "rw".into(),
                reader: "com.example.gallery".into(),
            }),
            Message::Call(Call::MediaDelete {
                caller: c.clone(),
                path: "Pictures/a.png".into(),
            }),
            Message::Call(Call::StorageMkdirs {
                caller: c.clone(),
                path: "Android/data/com.example.notes/cache".into(),
            }),
            Message::Call(Call::DocPersist {
                caller: c.clone(),
                uri: "u".into(),
                take: true,
            }),
            Message::Call(Call::DocPersisted { caller: c.clone() }),
            Message::Call(Call::Keystore {
                caller: c.clone(),
                request: vec![4],
            }),
            Message::Reply(Reply::Keystore(vec![0x83, 1, 0, 0, 0])),
            Message::Call(Call::PermissionRequest {
                caller: c.clone(),
                permissions: vec!["android.permission.RECORD_AUDIO".into(), "x".into()],
            }),
            Message::Reply(Reply::PermissionResults(vec![true, false])),
            Message::Reply(Reply::PermissionResults(vec![])),
            Message::Call(Call::InstallWrite {
                caller: c.clone(),
                session: 0x7fff_0001,
                name: "base.apk".into(),
                offset: 1 << 33,
                length: 7,
            }),
            Message::Call(Call::InstallCopy {
                caller: c.clone(),
                session: 3,
                path: "/sdcard/a.apk".into(),
            }),
            Message::Call(Call::InstallSync {
                caller: c.clone(),
                kept: vec![],
            }),
            Message::Reply(Reply::InstallSessions(vec![])),
            Message::Call(Call::InstallCommit {
                caller: c.clone(),
                session: 3,
                intent: true,
                parts: vec![],
            }),
            Message::Call(Call::InstallAbandon {
                caller: c.clone(),
                session: 3,
            }),
            Message::Call(Call::Uninstall {
                caller: c.clone(),
                package: "org.example.notes".into(),
            }),
            Message::Call(Call::InstallFailed {
                caller: c.clone(),
                status: 4,
                package: String::new(),
            }),
            Message::Reply(Reply::InstallResult {
                status: -25,
                package: "org.example.notes".into(),
                message: "downgrade".into(),
                installed: vec![],
            }),
            Message::Call(Call::DownloadStart {
                caller: c.clone(),
                request: DownloadRequest {
                    id: 7,
                    url: "https://example.org/a.apk".into(),
                    headers: vec!["Cookie: a=b".into()],
                    area: DownloadArea::Shared,
                    path: "Download/a.apk".into(),
                    title: "\u{5e9}".into(),
                    visibility: 1,
                    mime_type: String::new(),
                    part: DownloadPart::default(),
                },
            }),
            Message::Call(Call::DownloadCancel {
                caller: c.clone(),
                id: 7,
                pause: 0,
            }),
            Message::Call(Call::DownloadOpen {
                caller: c.clone(),
                area: DownloadArea::Cache,
                path: "a.apk".into(),
                mode: "r".into(),
            }),
            Message::Call(Call::DownloadDelete {
                caller: c.clone(),
                area: DownloadArea::Shared,
                path: "Download/a.apk".into(),
            }),
            Message::Notice(Notice::Download(DownloadEvent {
                id: 7,
                package: "com.example.notes".into(),
                status: 200,
                bytes: 12,
                total: -1,
                path: "a.apk".into(),
                mime_type: "application/vnd.android.package-archive".into(),
                url: String::new(),
                etag: String::new(),
                failed: 0,
                retry_after: 0,
            })),
            Message::Call(Call::Choose {
                caller: c.clone(),
                title: "Share".into(),
                key: String::new(),
                targets: vec![],
            }),
            Message::Reply(Reply::Chosen(None)),
            Message::Reply(Reply::Chosen(Some(0))),
            Message::Call(Call::Location {
                caller: c.clone(),
                mode: LocationMode::Current,
                satellite: true,
                max_age_ms: 1_000,
                timeout_ms: 30_000,
            }),
            Message::Reply(Reply::Location(LocationAnswer {
                enabled: true,
                gnss: false,
                manual: false,
                fix: Some(Fix {
                    latitude_e9: 32_819_100_000,
                    longitude_e9: -34_998_300_000,
                    accuracy_mm: 25_000,
                    altitude_mm: Some(-12_000),
                    vertical_accuracy_mm: Some(8_000),
                    speed_mm_s: None,
                    bearing_mdeg: Some(359_000),
                    time_ms: 1_764_000_000_000,
                    source: fix_source::WIFI,
                    coarse: true,
                }),
            })),
            Message::Reply(Reply::Location(LocationAnswer::default())),
            Message::Call(Call::Bluetooth {
                caller: c.clone(),
                request: vec![1],
            }),
            Message::Reply(Reply::Bluetooth(vec![0, 0, 0, 0])),
            Message::Call(Call::Sensor {
                caller: c.clone(),
                request: vec![2, 7, 0, 0, 0],
            }),
            Message::Reply(Reply::Sensor(vec![0, 0, 0, 0])),
            Message::Notice(Notice::Bluetooth(vec![4, 2])),
            Message::Call(Call::Nsd {
                caller: c.clone(),
                request: vec![2, 7, 0, 0, 0],
            }),
            Message::Reply(Reply::Nsd(vec![0, 0, 0, 0])),
            Message::Notice(Notice::Nsd(vec![2, 7, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])),
            Message::Call(Call::Wifi {
                caller: c.clone(),
                request: Secret::new(vec![6, 7, 0, 0, 0]),
            }),
            Message::Reply(Reply::Wifi(Secret::new(vec![0, 0, 0, 0]))),
            Message::Notice(Notice::Wifi(vec![5])),
            Message::Call(Call::Nfc {
                caller: c.clone(),
                request: vec![2, 1],
            }),
            Message::Reply(Reply::Nfc(vec![0, 0, 0, 0])),
            Message::Notice(Notice::Nfc(vec![3, 7, 0, 0, 0])),
            Message::Call(Call::UriHandoff {
                caller: c.clone(),
                uri: "https://example.org/a?b=1".into(),
                open: true,
            }),
            Message::Reply(Reply::UriHandler {
                app_name: "Outlook".into(),
            }),
            Message::Call(Call::HelloStatus { caller: c.clone() }),
            Message::Call(Call::HelloVerify {
                caller: c.clone(),
                request: 3,
                message: "Sign in".into(),
                challenge: 0x0123_4567_89ab_cdef,
            }),
            Message::Call(Call::HelloCancel {
                caller: c.clone(),
                request: 3,
            }),
            Message::Reply(Reply::HelloState(HelloState {
                availability: hello::AVAILABLE,
                sensors: hello::FACE,
                enrolled: hello::FACE,
                secure_user_id: u64::MAX,
            })),
            Message::Reply(Reply::HelloResult {
                outcome: hello::CANCELED,
            }),
            Message::Call(Call::Passkey {
                caller: c.clone(),
                request: 4,
                create: true,
                json: "{\"challenge\":\"AAEC\"}".into(),
            }),
            Message::Call(Call::PasskeyCancel {
                caller: c.clone(),
                request: 4,
            }),
            Message::Reply(Reply::Passkey {
                error: String::new(),
                json: "{\"id\":\"AQ\"}".into(),
            }),
            Message::Reply(Reply::Passkey {
                error: passkey::SECURITY.into(),
                json: String::new(),
            }),
            Message::Reply(Reply::Done),
            Message::Reply(Reply::Clip(Some(clip()))),
            Message::Reply(Reply::Clip(None)),
            Message::Reply(Reply::Has {
                has_clip: true,
                has_text: false,
            }),
            Message::Reply(Reply::Handle {
                handle: 0x1A4,
                size: 12,
            }),
            Message::Reply(Reply::Docs(vec![DocumentInfo {
                uri: "content://org.andruna.documents/tree/ab/document/ab%2Fc.txt".into(),
                document_id: "ab/c.txt".into(),
                display_name: "c.txt".into(),
                mime_type: "text/plain".into(),
                size: 3,
                last_modified_ms: 5,
                flags: doc_flags::SUPPORTS_WRITE | doc_flags::SUPPORTS_DELETE,
            }])),
            Message::Reply(Reply::Grants(vec![Grant {
                uri: "u".into(),
                read: true,
                write: false,
                persisted_ms: 9,
            }])),
            Message::Reply(Reply::error(ErrorCode::Denied, "no grant")),
            Message::Notice(Notice::ClipChanged { callers: vec![c] }),
        ]
    }

    #[test]
    fn round_trips() {
        for m in all() {
            let parts = m.encode(17);
            assert_eq!(parts.len(), 1);
            assert_eq!(decode_single(&parts[0]).unwrap(), (17, m));
        }
    }

    #[test]
    fn a_caller_is_the_app_and_says_its_process() {
        let of = |pid| Caller { pid, ..app() };
        assert_eq!(of(7), of(8));
        assert_ne!(
            of(7),
            Caller {
                package: "org.example.b".into(),
                ..of(7)
            }
        );
        let m = Message::Call(Call::TakePicture { caller: of(4_321) });
        match decode_single(&m.encode(1)[0]).unwrap() {
            (1, Message::Call(Call::TakePicture { caller })) => assert_eq!(caller.pid, 4_321),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn long_messages_are_split_and_joined() {
        let text = "\u{5d0}".repeat(100_000);
        let m = Message::Reply(Reply::Clip(Some(Clip {
            items: vec![ClipItem {
                text: Some(text),
                ..ClipItem::default()
            }],
            ..Clip::default()
        })));
        let parts = m.encode(3);
        assert_eq!(parts.len(), 4);
        assert!(parts.iter().all(|p| p.len() <= PART_HEADER + PART_BODY));
        let mut a = Assembler::default();
        for p in &parts[..3] {
            assert_eq!(a.push(p).unwrap(), None);
        }
        assert_eq!(a.push(&parts[3]).unwrap(), Some((3, m)));
        // A part of another message in between is an error.
        let mut a = Assembler::default();
        a.push(&parts[0]).unwrap();
        let other = Message::Reply(Reply::Done).encode(4);
        assert_eq!(a.push(&other[0]), Err(DecodeError::BadParts));
    }

    #[test]
    fn bad_input_is_rejected() {
        assert_eq!(decode_single(&[1, 0]), Err(DecodeError::Truncated));
        let mut p = Message::Reply(Reply::Done).encode(1).remove(0);
        p[0] = 9;
        assert_eq!(decode_single(&p), Err(DecodeError::UnsupportedVersion(9)));
        let mut p = Message::Reply(Reply::Done).encode(1).remove(0);
        p.push(0);
        assert_eq!(decode_single(&p), Err(DecodeError::TrailingBytes));
        let mut p = part(kind::DOCS, 1, false, &[]);
        p.extend_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(decode_single(&p), Err(DecodeError::Truncated));
        assert_eq!(
            decode_single(&part(0x0999, 1, false, &[])),
            Err(DecodeError::UnknownKind(0x0999))
        );
        // Arbitrary bytes never panic.
        let mut x = 0x1234_5678u32;
        for _ in 0..2000 {
            let len = (x % 64) as usize;
            let mut v = Vec::with_capacity(len);
            for _ in 0..len {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                v.push(x as u8);
            }
            if v.len() >= 4 {
                v[0] = 1;
                v[1] = 0;
                v[2] = (x >> 8) as u8 & 0x1F;
                v[3] = 3;
            }
            let _ = decode_single(&v);
        }
    }
}
