//! Wire format of the sysd pipe protocol.
//!
//! Every message is one frame:
//!
//! ```text
//! u32 LE  payload length (header + body), 8..=MAX_FRAME
//! u16 LE  protocol version (PROTOCOL_VERSION)
//! u16 LE  message kind
//! u32 LE  request id (a response echoes the id of its request)
//! ...     body, defined per kind
//! ```
//!
//! Body fields are little-endian integers, `u8` booleans (0 or 1) and
//! strings as `u16 LE` byte length followed by UTF-8. Decoding never
//! panics: any malformed input is a [`DecodeError`]. Trailing bytes after a
//! body are an error, so a future version cannot be misread as this one.
//!
//! A server that receives a frame with another version answers with
//! [`ErrorCode::UnsupportedVersion`] in its own version and closes the
//! connection.

use std::fmt;
use std::io::{self, Read, Write};

mod accounts;
mod backup;
mod dialogs;
mod events;
pub mod google;
mod install;
pub mod links;
mod location;
pub mod network;
mod passwords;
pub mod permissions;
pub mod running;

pub use accounts::{AccountApp, AccountEntry, AccountsRequest, AccountsResponse};
pub use backup::{
    BackupKeys, BackupProgress, BackupRequest, BackupResponse, BackupStage, MAX_BACKUP_PASSWORD,
    MIN_BACKUP_PASSWORD,
};
pub use dialogs::{
    AccountAccessDialog, AccountsDialog, CameraSourceDialog, ChooserDialog, ChooserTarget,
    CrashDialog, Dialog, DialogBody, FilePickerDialog, FrameImageDialog, InstallDialog,
    InstallFailedDialog, InstallSetDialog, MediaRequestDialog, PermissionDialog, PickedDocument,
    PickerMode, SavePasswordDialog, SignInOfferDialog, TakePictureDialog, UninstallDialog,
    WifiJoinDialog, WifiNetwork, choice,
};
pub use events::{
    Event, EventKind, MAX_MISSING_FUNCTIONS, MAX_NOTIFICATION_ACTIONS, MAX_WAIT_MS,
    MissingFunction, Notification, NotificationAction, Progress, is_valid_activity_name,
};
pub use google::{GoogleAccountState, SignInOutcome, SignInState};
pub use install::{InstallProgress, InstallStage};
pub use links::{AppLink, LinkApp, LinkState, SiteLink, SiteState};
pub use location::{
    LocationUses, MAX_ACCURACY_M, ManualLocation, ROUGH_ACCURACY_M, WindowsLocation,
};
pub use network::{AdapterInfo, AppNetworkState, ProxyKind, ProxyMode};
pub use passwords::{PasswordApp, PasswordOwner, PasswordsRequest, PasswordsResponse, SavedSignIn};
pub use permissions::{PermissionSetting, PermissionState};
pub use running::{RunState, RunningApp};

/// The protocol version this crate speaks.
pub const PROTOCOL_VERSION: u16 = 1;

/// Largest accepted payload (header + body) in bytes.
pub const MAX_FRAME: usize = 1 << 20;

/// Longest text typed into a notification that is passed on, in UTF-8
/// bytes.
pub const MAX_REPLY: usize = 32 * 1024;

/// Size of the header that starts every payload.
pub const HEADER_LEN: usize = 8;

/// Longest accepted Android package name, in bytes.
pub const MAX_PACKAGE_NAME: usize = 255;

mod kind {
    pub const PING: u16 = 0x0001;
    pub const STATUS: u16 = 0x0002;
    pub const START_PACKAGE: u16 = 0x0003;
    pub const FOCUS_WINDOW: u16 = 0x0004;
    pub const LIST_PACKAGES: u16 = 0x0005;
    /// Defined with the package manager messages (same body there).
    pub const START_ACTIVITY: u16 = 0x000A;
    pub const CLEAR_PACKAGE_DATA: u16 = 0x000B;

    // 0x0010..=0x001F (responses 0x8010..=0x801F): events, crash reports,
    // diagnostics. See proto/events.rs.
    pub const WAIT_EVENTS: u16 = 0x0010;
    pub const GET_MISSING_FUNCTIONS: u16 = 0x0011;
    pub const REPORT_MISSING_FUNCTIONS: u16 = 0x0012;
    pub const INSPECT_PACKAGE: u16 = 0x0006;
    pub const INSTALL_PACKAGE: u16 = 0x0007;
    pub const UNINSTALL_PACKAGE: u16 = 0x0008;
    pub const LIST_PACKAGE_INFO: u16 = 0x0009;

    // 0x0020..=0x002F (responses 0x8020..=0x802F): system dialogs shown by
    // the manager. See proto/dialogs.rs.
    pub const WAIT_DIALOG: u16 = 0x0020;
    pub const DIALOG_SHOWN: u16 = 0x0021;
    pub const FINISH_DIALOG: u16 = 0x0022;
    pub const REQUEST_DIALOG: u16 = 0x0023;
    pub const FINISH_PICKER: u16 = 0x0024;

    // 0x0030..=0x003F (responses 0x8030..=0x803F): test automation of a
    // development or test instance (sysd with --root): input and the view
    // hierarchy of an app's window, for the app sweep's scripts.
    pub const INJECT_TOUCH: u16 = 0x0030;
    pub const DUMP_VIEWS: u16 = 0x0031;

    // 0x0040..=0x004F (responses 0x8040..=0x804F): location settings
    // (ADR 0136). See proto/location.rs.
    pub const GET_LOCATION_SETTINGS: u16 = 0x0040;
    pub const SET_MANUAL_LOCATION: u16 = 0x0041;

    // 0x0050..=0x005F (responses 0x8050..=0x805F): the starting window
    // the launcher shows until the app's task window (ADR 0165).
    pub const START_WITH_WINDOW: u16 = 0x0050;
    pub const WAIT_TASK_WINDOW: u16 = 0x0051;

    // 0x0060..=0x006F (responses 0x8060..=0x806F): installs with progress
    // and cancel. See proto/install.rs.
    pub const BEGIN_INSTALL: u16 = 0x0060;
    pub const WAIT_INSTALL: u16 = 0x0061;
    pub const CANCEL_INSTALL: u16 = 0x0062;
    pub const BEGIN_INSTALL_DELETING_DATA: u16 = 0x0063;
    // 0x0070..=0x007F (responses 0x8070..=0x807F): the installer of record
    // the user set (ADR 0174).
    pub const GET_INSTALLER_SOURCE: u16 = 0x0070;
    pub const SET_INSTALLER_SOURCE: u16 = 0x0071;
    // The app's shortcut on the desktop (ADR 0243).
    pub const GET_DESKTOP_SHORTCUT: u16 = 0x0072;
    pub const SET_DESKTOP_SHORTCUT: u16 = 0x0073;

    // 0x0080..=0x008F (responses 0x8080..=0x808F): the Google account
    // (ADR 0180, ADR 0181). See proto/google.rs.
    pub const GET_GOOGLE_ACCOUNT: u16 = 0x0080;
    pub const BEGIN_GOOGLE_SIGN_IN: u16 = 0x0081;
    pub const CANCEL_GOOGLE_SIGN_IN: u16 = 0x0082;
    pub const GOOGLE_SIGN_OUT: u16 = 0x0083;
    pub const WAIT_GOOGLE_ACCOUNT: u16 = 0x0084;
    pub const SET_GOOGLE_TIER: u16 = 0x0085;

    // 0x0090..=0x009F (responses 0x8090..=0x809F): links from Windows to
    // apps (ADR 0199). See proto/links.rs.
    pub const GET_APP_LINKS: u16 = 0x0090;
    pub const SET_APP_LINKS: u16 = 0x0091;
    pub const OPEN_LINK: u16 = 0x0092;
    pub const GET_SITE_LINKS: u16 = 0x0093;
    pub const SET_SITE_LINKS: u16 = 0x0094;
    pub const CHECK_SITE_LINKS: u16 = 0x0095;

    // 0x00A0..=0x00AF (responses 0x80A0..=0x80AF): what the user clicked
    // in the shell (ADR 0187).
    pub const CLICK_NOTIFICATION: u16 = 0x00A0;
    pub const PRESS_NOTIFICATION_ACTION: u16 = 0x00A1;
    pub const OPEN_SHORTCUT: u16 = 0x00A2;

    // 0x00B0..=0x00BF (responses 0x80B0..=0x80BF): what the user allowed
    // an app (ADR 0203). See proto/permissions.rs.
    pub const GET_PERMISSIONS: u16 = 0x00B0;
    pub const SET_PERMISSION: u16 = 0x00B1;

    // 0x00C0..=0x00CF (responses 0x80C0..=0x80CF): the apps that run (ADR
    // 0187). See proto/running.rs.
    pub const LIST_RUNNING_APPS: u16 = 0x00C0;
    pub const STOP_APP: u16 = 0x00C1;

    // 0x00D0..=0x00DF (responses 0x80D0..=0x80DF): the saved passwords
    // (ADR 0208). See proto/passwords.rs, which has the kinds.
    // 0x00E0..=0x00EF (responses 0x80E0..=0x80EF): the accounts (ADR 0245).
    // See proto/accounts.rs.

    // 0x00F0..=0x00FE (responses 0x80F0..=0x80FE): an app's proxy and
    // adapter (ADR 0250). See proto/network.rs.
    pub const GET_APP_NETWORK: u16 = 0x00F0;
    pub const SET_APP_PROXY: u16 = 0x00F1;
    pub const SET_APP_ADAPTER: u16 = 0x00F2;

    // 0x0100..=0x010F (responses 0x8100..=0x810F): saving and restoring an
    // app's data (ADR 0263). See proto/backup.rs, which has the kinds.

    pub const PONG: u16 = 0x8001;
    pub const STATUS_REPLY: u16 = 0x8002;
    pub const STARTED: u16 = 0x8003;
    pub const FOCUSED: u16 = 0x8004;
    pub const PACKAGES: u16 = 0x8005;
    pub const EVENTS: u16 = 0x8010;
    pub const MISSING_FUNCTIONS: u16 = 0x8011;
    pub const REPORTED: u16 = 0x8012;
    pub const PACKAGE_DETAILS: u16 = 0x8006;
    pub const INSTALLED: u16 = 0x8007;
    pub const UNINSTALLED: u16 = 0x8008;
    pub const PACKAGE_INFOS: u16 = 0x8009;
    pub const DATA_CLEARED: u16 = 0x800B;
    pub const DIALOGS: u16 = 0x8020;
    pub const DIALOG_SHOWN_NOTED: u16 = 0x8021;
    pub const DIALOG_FINISHED: u16 = 0x8022;
    pub const DIALOG_RESULT: u16 = 0x8023;
    pub const PICK_RESULT: u16 = 0x8024;
    pub const INJECTED: u16 = 0x8030;
    pub const VIEWS: u16 = 0x8031;
    pub const LOCATION_SETTINGS: u16 = 0x8040;
    pub const MANUAL_LOCATION_SET: u16 = 0x8041;
    pub const TASK_WINDOW: u16 = 0x8051;
    pub const INSTALL_BEGUN: u16 = 0x8060;
    pub const INSTALL_PROGRESS: u16 = 0x8061;
    pub const INSTALL_CANCEL_NOTED: u16 = 0x8062;
    pub const INSTALLER_SOURCE: u16 = 0x8070;
    pub const DESKTOP_SHORTCUT: u16 = 0x8072;
    pub const GOOGLE_ACCOUNT: u16 = 0x8080;
    pub const APP_LINKS: u16 = 0x8090;
    pub const LINK_OPENED: u16 = 0x8092;
    pub const SITE_LINKS: u16 = 0x8093;
    pub const PERMISSIONS: u16 = 0x80B0;
    pub const RUNNING_APPS: u16 = 0x80C0;
    pub const APP_NETWORK: u16 = 0x80F0;
    pub const ERROR: u16 = 0x80FF;
}

/// What [`Request::InspectPackage`] reports about an APK set before it is
/// installed (the install confirmation screen, P-12).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct PackageDetails {
    pub package: String,
    pub version_code: u64,
    pub version_name: String,
    /// The application label in the requested locale.
    pub label: String,
    pub min_sdk: u32,
    pub target_sdk: u32,
    /// SHA-256 of the signing certificate, lowercase hex.
    pub signer_sha256: String,
    /// Signature scheme that verified: 1, 2, 3 or 31 (v3.1).
    pub signature_scheme: u8,
    /// Requested permissions, in manifest order.
    pub permissions: Vec<String>,
    /// Native ABIs in the APK set (`lib/<abi>/`), empty for pure Java.
    pub native_abis: Vec<String>,
    /// The ABI that would be installed, empty for pure Java.
    pub selected_abi: String,
    /// Version code of the installed package of the same name; 0 when it
    /// is not installed.
    pub installed_version_code: u64,
    /// A PNG of the launcher icon (256 x 256) that sysd wrote to its cache
    /// directory; empty when the APK has no icon sysd can render.
    pub icon_png: String,
    /// The URI schemes of links in a browser that can open the app (ADR
    /// 0199), sorted; never `http` or `https`.
    pub link_schemes: Vec<String>,
    /// The version code and name of the data the user kept of the package,
    /// which is not installed, when it is newer than this version; 0 and
    /// empty otherwise. The install then takes
    /// [`Request::BeginInstallDeletingData`].
    pub newer_data_version_code: u64,
    pub newer_data_version_name: String,
}

/// How the ahead-of-time compilation step of an install ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompileStatus {
    /// dex2oat compiled the package.
    Compiled,
    /// The package has no code.
    NoCode,
    /// The compiler is not available (no andruna-app or ART root); the
    /// package runs with the JIT.
    Unavailable,
    /// dex2oat failed; the package is installed and runs with the JIT.
    Failed,
    /// A value this version does not know.
    Other(u8),
}

impl CompileStatus {
    pub fn to_u8(self) -> u8 {
        match self {
            Self::Compiled => 0,
            Self::NoCode => 1,
            Self::Unavailable => 2,
            Self::Failed => 3,
            Self::Other(v) => v,
        }
    }
    pub fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Compiled,
            1 => Self::NoCode,
            2 => Self::Unavailable,
            3 => Self::Failed,
            v => Self::Other(v),
        }
    }
}

/// The result of [`Request::InstallPackage`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallOutcome {
    pub package: String,
    pub version_code: u64,
    pub version_name: String,
    /// True when an installed version was replaced.
    pub updated: bool,
    pub compile: CompileStatus,
    /// Detail of the compile step (empty when compiled).
    pub compile_message: String,
    /// Start menu shortcuts created (one per launcher activity).
    pub shortcuts: u32,
}

/// One installed package, as [`Request::ListPackageInfo`] reports it.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct PackageInfo {
    pub package: String,
    /// Label in the requested locale.
    pub label: String,
    pub version_code: u64,
    pub version_name: String,
    /// The package's `.ico` (16 to 256 px), empty when it has none.
    pub icon_ico: String,
    /// A 256 x 256 PNG of the icon, empty when it has none.
    pub icon_png: String,
    /// Fully qualified launcher activity names, in manifest order.
    pub launcher_activities: Vec<String>,
    /// Install or last update time, milliseconds since the Unix epoch.
    pub installed_ms: u64,
    /// Bytes used by the installed APKs and compiled code (not app data).
    pub size_bytes: u64,
    /// The AppUserModelID of the package's windows and shortcuts.
    pub app_user_model_id: String,
}

/// A request from a client (launcher, manager) to sysd.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// Liveness check; answered with [`Response::Pong`].
    Ping,
    /// Server state; answered with [`Response::Status`].
    Status,
    /// Start the package's launcher activity, or bring its window forward
    /// when it already runs; answered with [`Response::Started`].
    StartPackage { package: String },
    /// Bring the package's window to the foreground; answered with
    /// [`Response::Focused`].
    FocusWindow { package: String },
    /// The installed packages; answered with [`Response::Packages`].
    ListPackages,
    /// Parses and verifies an APK set (a base APK and optional split APKs,
    /// absolute paths) without installing it; answered with
    /// [`Response::PackageDetails`]. `locale` (for example `he-IL`; empty
    /// for sysd's UI language) selects the label.
    InspectPackage { paths: Vec<String>, locale: String },
    /// Installs or updates a package from an APK set; answered with
    /// [`Response::Installed`] when the package is installed (also when
    /// only the compile step failed, see [`CompileStatus`]).
    InstallPackage { paths: Vec<String> },
    /// Removes a package, its shortcuts and its compiled code, and its data
    /// unless `keep_data`; a running app is stopped first, as Android does.
    /// Answered with [`Response::Uninstalled`].
    UninstallPackage { package: String, keep_data: bool },
    /// The installed packages with their details; answered with
    /// [`Response::PackageInfos`].
    ListPackageInfo { locale: String },
    /// Events after `after` (the sequence number of the last event the
    /// client saw) of the sysd instance `epoch`; answered with
    /// [`Response::Events`] as soon as there is one, or empty after
    /// `timeout_ms` (at most [`MAX_WAIT_MS`]). `after == u64::MAX` asks for
    /// the current position only. A connection that sends this is passive:
    /// it does not keep sysd running.
    WaitEvents {
        epoch: u64,
        after: u64,
        timeout_ms: u32,
    },
    /// The missing-function counters recorded for a package; answered with
    /// [`Response::MissingFunctions`].
    GetMissingFunctions { package: String },
    /// Test instances only: one touch for the package's task window, in
    /// the app's window coordinates (pixels); ction is 0 down, 1 move,
    /// 2 up. It goes through the compositor's touch tracking and the app's
    /// InputChannel, as Windows' touch input does, without the window
    /// being in front. Answered with [Response::Injected].
    InjectTouch {
        package: String,
        action: u8,
        x: i32,
        y: i32,
    },
    /// Test instances only: the view hierarchy of the package's windows
    /// (ViewDebug's DUMP); answered with [Response::Views].
    DumpViews { package: String },
    /// From a host process: the missing functions its app called since the
    /// last report. sysd takes the package from the caller's process id,
    /// never from the message; answered with [`Response::Reported`].
    ReportMissingFunctions { entries: Vec<MissingFunction> },
    /// Start one activity of a package (`activity` as in the manifest,
    /// either fully qualified or starting with `.`); answered with
    /// [`Response::Started`].
    StartActivity { package: String, activity: String },
    /// Clears a package's data, as Android's "Clear storage" and "Clear
    /// cache" do. `cache_only`: the contents of its cache directories
    /// (`cache`, `code_cache`); the app may keep running. Otherwise all of
    /// its data: the app is stopped first, then its data directory is
    /// emptied, its keystore keys deleted and its URI grants revoked.
    /// Answered with [`Response::DataCleared`].
    ClearPackageData { package: String, cache_only: bool },
    /// From the manager: the next system dialog to show, and the dialogs
    /// it holds that were cancelled (their requester gave up); answered
    /// with [`Response::Dialogs`] as soon as there is either, or empty
    /// after `timeout_ms` (at most [`MAX_WAIT_MS`]). The dialog is the
    /// caller's from then on: only its process may report it shown or
    /// finished. `locale` selects the app label. A connection that sends
    /// this is passive, as with [`Request::WaitEvents`].
    WaitDialog { locale: String, timeout_ms: u32 },
    /// From the manager: dialog `id` is on screen; answered with
    /// [`Response::DialogShownNoted`].
    DialogShown { id: u64 },
    /// From the manager: the user's choice in dialog `id` (see
    /// [`choice`]); answered with [`Response::DialogFinished`].
    FinishDialog { id: u64, choice: u16 },
    /// Test trigger (sysd started with `--test-dialogs` only): queue a
    /// dialog for `package` and wait up to `timeout_ms` for the choice;
    /// answered with [`Response::DialogResult`]. In the product, sysd's
    /// own services queue dialogs (crashes now, the permission service
    /// later).
    RequestDialog {
        package: String,
        body: DialogBody,
        timeout_ms: u32,
    },
    /// From the manager: the user chose `paths` (Windows paths) in file
    /// picker `id`; answered with [`Response::DialogFinished`]. A picker
    /// closed without a choice is answered with
    /// [`Request::FinishDialog`] and [`choice::DISMISSED`].
    FinishPicker { id: u64, paths: Vec<String> },
    /// From the manager: what Windows can tell about the PC's position,
    /// and the locations chosen by hand for `package` and for all apps;
    /// answered with [`Response::LocationSettings`] (ADR 0136).
    GetLocationSettings { package: String },
    /// From the manager: serve `location` to `package` (all apps when
    /// `package` is empty) instead of Windows' position; `None` removes
    /// the choice. Answered with [`Response::ManualLocationSet`].
    SetManualLocation {
        package: String,
        location: Option<ManualLocation>,
    },
    /// From the launcher: start the package's launcher activity (or
    /// `activity`, when not empty), as [`Request::StartPackage`] and
    /// [`Request::StartActivity`] do, and let its task window replace the
    /// launcher's starting window `starting_window` (an HWND of the
    /// caller's process): the task window opens hidden at the starting
    /// window's place and shows over it with the app's first frame
    /// (ADR 0165). Answered with [`Response::Started`].
    StartWithWindow {
        package: String,
        activity: String,
        starting_window: u64,
    },
    /// From the launcher: the user clicked the Windows notification of the
    /// package's notification `id` with `tag`. Its content intent is sent,
    /// which starts the package or brings it forward; when the notification
    /// is not known any more, the package is opened as
    /// [`Request::StartPackage`] does. Answered with
    /// [`Response::Started`], with process id 0 when the package is yet to
    /// start.
    ClickNotification {
        package: String,
        id: i32,
        tag: String,
    },
    /// From the launcher: the user pressed the button of an action of the
    /// package's notification `id` with `tag`, named as in its event
    /// ([`NotificationAction`]). `text` is what they typed for it (at most
    /// [`MAX_REPLY`] bytes), empty for an action that takes no text. The
    /// action's intent is sent; when the notification or the action is not
    /// known any more, the package is opened. Answered as
    /// [`Request::ClickNotification`] (ADR 0207).
    PressNotificationAction {
        package: String,
        id: i32,
        tag: String,
        index: u8,
        key: u32,
        text: String,
    },
    /// From the launcher: the user chose the package's own shortcut `id`
    /// in its jump list. The shortcut's intents are started as the app's;
    /// when it is not known any more, the package is opened. Answered as
    /// [`Request::ClickNotification`] (ADR 0251).
    OpenShortcut { package: String, id: String },
    /// From the launcher: wait up to `timeout_ms` (at most
    /// [`MAX_WAIT_MS`]) until the package's task window shows. Answered
    /// with [`Response::TaskWindow`].
    WaitTaskWindow { package: String, timeout_ms: u32 },
    /// From the manager: installs or updates a package from an APK set as
    /// [`Request::InstallPackage`] does, in the background; answered at
    /// once with [`Response::InstallBegun`] (see proto/install.rs).
    BeginInstall { paths: Vec<String> },
    /// [`Request::BeginInstall`] of an app whose kept data is of the newer
    /// version `data_version_code`
    /// ([`PackageDetails::newer_data_version_code`]), which the user agreed
    /// to delete. Data of another version is not deleted.
    BeginInstallDeletingData {
        paths: Vec<String>,
        data_version_code: u64,
    },
    /// From the process that began `install`: its progress once there is
    /// a report after `after` (a sequence number; 0 for the first), or the
    /// current one after `timeout_ms` (at most [`MAX_WAIT_MS`]). Answered
    /// with [`Response::InstallProgress`] while it runs; when it has ended,
    /// with [`Response::Installed`] or the [`Response::Error`]
    /// [`Request::InstallPackage`] would have given
    /// ([`ErrorCode::Cancelled`] after a cancel). An unknown or ended and
    /// reported install: [`ErrorCode::UnknownInstall`].
    WaitInstall {
        install: u64,
        after: u32,
        timeout_ms: u32,
    },
    /// From the process that began `install`: stop it and remove what it
    /// wrote; answered with [`Response::InstallCancelNoted`].
    CancelInstall { install: u64 },
    /// The package's "installed from Google Play" setting (ADR 0174);
    /// answered with [`Response::InstallerSource`].
    GetInstallerSource { package: String },
    /// Sets it: `choice` is [`INSTALLER_DEFAULT`] (the curated list
    /// decides), [`INSTALLER_ON`] or [`INSTALLER_OFF`]; answered with
    /// [`Response::InstallerSource`].
    SetInstallerSource { package: String, choice: u8 },
    /// Whether the app has a shortcut on the desktop (ADR 0243); answered
    /// with [`Response::DesktopShortcut`].
    GetDesktopShortcut { package: String },
    /// Makes or removes it; answered with [`Response::DesktopShortcut`].
    SetDesktopShortcut { package: String, on: bool },
    /// The Google account and tier (ADR 0181): answered with
    /// [`Response::GoogleAccount`]. From the management app only.
    GetGoogleAccount,
    /// Opens Google's sign-in page (ADR 0180); answered at once with
    /// [`Response::GoogleAccount`] (running, or why it cannot start). The
    /// end comes through [`Request::WaitGoogleAccount`].
    BeginGoogleSignIn,
    /// Closes the running sign-in: it ends as cancelled.
    CancelGoogleSignIn,
    /// Removes the account, its tokens and microG's check-in state; the
    /// tier stays as it is (ADR 0182).
    GoogleSignOut,
    /// Waits until the state's `seq` is past `after`, or `timeout_ms`.
    WaitGoogleAccount { after: u32, timeout_ms: u32 },
    /// The user's choice of tier (ADR 0182): [`google::tier::NONE`] or
    /// [`google::tier::MICROG`], applied at once; answered with
    /// [`Response::GoogleAccount`].
    SetGoogleTier { tier: u8 },
    /// Which links in a browser open the package (ADR 0199); answered with
    /// [`Response::AppLinks`].
    GetAppLinks { package: String },
    /// The user's choice: `choice` is [`links::LINKS_ON`] or
    /// [`links::LINKS_OFF`]; answered with [`Response::AppLinks`]. Not from
    /// an app process.
    SetAppLinks { package: String, choice: u8 },
    /// Which links of the web open the package (ADR 0249); answered with
    /// [`Response::SiteLinks`].
    GetSiteLinks { package: String },
    /// Whether they may; answered with [`Response::SiteLinks`]. Not from an
    /// app process.
    SetSiteLinks { package: String, on: bool },
    /// Reads the sites again; answered at once with
    /// [`Response::SiteLinks`]. Not from an app process.
    CheckSiteLinks { package: String },
    /// The package's proxy and adapter (ADR 0250); answered with
    /// [`Response::AppNetwork`], as the two that change them. Not from an
    /// app process.
    GetAppNetwork { package: String },
    /// Sets the package's proxy; `password` `None` keeps the one there is.
    SetAppProxy {
        package: String,
        mode: ProxyMode,
        host: String,
        port: u16,
        user: String,
        password: Option<crate::account::Secret>,
        /// Its kind, and whether all connections of the app go through it
        /// (ADR 0289); `None`: not said, what was chosen before stays.
        kind: Option<(ProxyKind, bool)>,
    },
    /// Sets the package's adapter; an empty `id` is Windows' choice.
    SetAppAdapter {
        package: String,
        id: String,
        fall_back: bool,
    },
    /// What the user allowed the package (ADR 0203); answered with
    /// [`Response::Permissions`].
    GetPermissions { package: String },
    /// The user allows the permission group or special app access `name`,
    /// or takes it back; answered with [`Response::Permissions`]. Not from
    /// an app process.
    SetPermission {
        package: String,
        name: String,
        allowed: bool,
    },
    /// A link Windows handed to Andruna, for `package` or (empty) the app
    /// that takes it; answered with [`Response::LinkOpened`]. Not from an
    /// app process.
    OpenLink { package: String, uri: String },
    /// The saved passwords' page (ADR 0208); answered with
    /// [`Response::Passwords`]. Not from an app process.
    Passwords(PasswordsRequest),
    /// The accounts' page (ADR 0245); answered with [`Response::Accounts`].
    /// Not from an app process.
    Accounts(AccountsRequest),
    /// Saves an app's data to a file, or restores it (ADR 0263); answered
    /// with [`Response::Backup`]. Not from an app process.
    Backup(BackupRequest),
    /// The apps that run, with a window or without (ADR 0187); answered
    /// with [`Response::RunningApps`]. Not from an app process.
    ListRunningApps,
    /// Ends the package's process, with its services, if it runs; answered
    /// with [`Response::RunningApps`]. Not from an app process.
    StopApp { package: String },
}

/// [`Request::SetInstallerSource`]: no choice of the user, the list decides.
pub const INSTALLER_DEFAULT: u8 = 0;
/// [`Request::SetInstallerSource`]: set as installed from Google Play.
pub const INSTALLER_ON: u8 = 1;
/// [`Request::SetInstallerSource`]: turned off, also for an app on the list.
pub const INSTALLER_OFF: u8 = 2;

/// The state of a task window that replaces a starting window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskWindowState {
    /// Still hidden (the wait timed out).
    Pending,
    /// Shown: the starting window can go.
    Shown,
    /// There is no task window (the app ended, the launch was cancelled,
    /// or the package opens none).
    Gone,
}

impl TaskWindowState {
    fn to_u8(self) -> u8 {
        match self {
            Self::Pending => 0,
            Self::Shown => 1,
            Self::Gone => 2,
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Pending,
            1 => Self::Shown,
            _ => Self::Gone,
        }
    }
}

/// State reported by [`Response::Status`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    /// Process id of sysd.
    pub pid: u32,
    /// Milliseconds since sysd started.
    pub uptime_ms: u64,
    /// Open client connections, including the one that asked.
    pub connections: u32,
    /// Running host processes.
    pub hosts: u32,
    /// Idle time after which sysd exits, in milliseconds.
    pub idle_timeout_ms: u64,
    /// The sysd build version (Cargo package version).
    pub version: String,
}

/// A response from sysd.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Response {
    Pong {
        /// The server's protocol version.
        protocol: u16,
    },
    Status(Status),
    Started {
        /// Process id of the host process that runs the package.
        pid: u32,
        /// True when the package was already running and was focused.
        already_running: bool,
    },
    Focused,
    Packages {
        /// Installed package names, sorted.
        packages: Vec<String>,
    },
    Events {
        /// Identifies the sysd instance; sequence numbers restart with it.
        epoch: u64,
        /// The `after` to send next: the last event's sequence number.
        next: u64,
        /// True when events between the requested `after` and the first
        /// event returned were dropped, or the epoch changed.
        missed: bool,
        events: Vec<Event>,
    },
    MissingFunctions {
        /// When the counters were last updated, in milliseconds since the
        /// Unix epoch; 0 when nothing was recorded.
        updated_ms: u64,
        /// Most-called first.
        entries: Vec<MissingFunction>,
    },
    Reported,
    Injected,
    /// The view hierarchy dump (UTF-8, ViewDebug's format).
    Views {
        text: Vec<u8>,
    },
    PackageDetails(PackageDetails),
    Installed(InstallOutcome),
    Uninstalled,
    /// The answer to [`Request::ClearPackageData`]: how many bytes of
    /// files were deleted.
    DataCleared {
        freed_bytes: u64,
    },
    PackageInfos {
        /// Sorted by package name.
        packages: Vec<PackageInfo>,
    },
    Dialogs {
        /// Dialogs this caller holds that were cancelled: the manager
        /// closes them without a choice.
        cancelled: Vec<u64>,
        /// The next dialog to show, now held by the caller.
        dialog: Option<Dialog>,
    },
    DialogShownNoted,
    DialogFinished,
    DialogResult {
        /// The user's choice (see [`choice`]).
        choice: u16,
        /// From the request to the manager's report that the dialog was
        /// on screen, in microseconds; 0 when it never reported it.
        shown_us: u64,
    },
    /// The answer to [`Request::RequestDialog`] with a file picker: the
    /// documents sysd granted to the package (empty when the user closed
    /// the picker).
    PickResult {
        shown_us: u64,
        documents: Vec<PickedDocument>,
    },
    /// The answer to [`Request::GetLocationSettings`].
    LocationSettings {
        windows: WindowsLocation,
        /// Windows reports a satellite positioning (GNSS) device.
        gnss: bool,
        /// The location chosen for the package.
        app: Option<ManualLocation>,
        /// The location chosen for all apps.
        all: Option<ManualLocation>,
        /// How the package was seen to ask for its location.
        uses: LocationUses,
    },
    ManualLocationSet,
    /// The answer to [`Request::WaitTaskWindow`].
    TaskWindow {
        state: TaskWindowState,
    },
    /// The answer to [`Request::BeginInstall`]: the install's handle.
    InstallBegun {
        install: u64,
    },
    /// The answer to [`Request::WaitInstall`] while the install runs.
    InstallProgress(InstallProgress),
    /// The answer to [`Request::CancelInstall`]: true when the install
    /// will stop; false when it can no longer be stopped (it registers the
    /// package) or has ended.
    InstallCancelNoted {
        cancelling: bool,
    },
    /// The answer to [`Request::GetInstallerSource`] and
    /// [`Request::SetInstallerSource`]: the user's choice, whether
    /// Andruna's curated list names the package with its signing
    /// certificate, the package's version code and the SHA-256 digests of
    /// its signing certificates (lowercase hex, comma-separated), which the
    /// manager's report uses.
    InstallerSource {
        choice: u8,
        listed: bool,
        version_code: u64,
        signers: String,
    },
    /// The answer to [`Request::GetDesktopShortcut`] and
    /// [`Request::SetDesktopShortcut`]: whether the app can have a shortcut
    /// on the desktop (it has a launcher activity), and whether it has one.
    DesktopShortcut {
        available: bool,
        present: bool,
    },
    /// The answer to the Google account requests: e-mail, picture, tier
    /// and sign-in state; never a token.
    GoogleAccount(GoogleAccountState),
    /// The answer to [`Request::GetAppLinks`] and [`Request::SetAppLinks`].
    AppLinks {
        choice: u8,
        links: Vec<AppLink>,
    },
    /// The answer to [`Request::GetSiteLinks`], [`Request::SetSiteLinks`]
    /// and [`Request::CheckSiteLinks`]; `checking`: the sites are being
    /// read.
    SiteLinks {
        on: bool,
        checking: bool,
        links: Vec<SiteLink>,
    },
    /// The answer to [`Request::GetAppNetwork`] and the two that change it.
    AppNetwork(AppNetworkState),
    /// The answer to [`Request::GetPermissions`] and
    /// [`Request::SetPermission`].
    Permissions {
        settings: Vec<PermissionSetting>,
    },
    /// The answer to [`Request::OpenLink`]: the app that got the link, or
    /// (empty) the apps the user chooses from.
    LinkOpened {
        package: String,
        apps: Vec<LinkApp>,
    },
    /// The answer to [`Request::ListRunningApps`] and [`Request::StopApp`],
    /// by package.
    RunningApps(Vec<RunningApp>),
    /// The answer to [`Request::Passwords`].
    Passwords(PasswordsResponse),
    /// The answer to [`Request::Accounts`].
    Accounts(AccountsResponse),
    /// The answer to [`Request::Backup`].
    Backup(BackupResponse),
    Error {
        code: ErrorCode,
        message: String,
    },
}

/// Reason codes of [`Response::Error`]. Unknown codes from a newer server
/// decode as [`ErrorCode::Other`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorCode {
    /// The frame's protocol version is not supported.
    UnsupportedVersion,
    /// The frame could not be decoded.
    Malformed,
    /// The message kind is not a request this server knows.
    UnknownRequest,
    /// The package name is not a valid Android package name.
    InvalidPackageName,
    /// The package is not installed.
    NotInstalled,
    /// The package has no running process.
    NotRunning,
    /// The package runs but has no window to focus.
    NoWindow,
    /// The host process could not be started.
    HostStartFailed,
    /// The server is at its connection or process limit, or (for a start)
    /// still starting after the time a start waits for it (ADR 0098).
    Busy,
    /// Any other failure inside sysd.
    Internal,
    /// The caller may not make this request (for example a report from a
    /// process that is not a host sysd started).
    NotPermitted,
    /// The package is part of Andruna (microG's packages): it is updated
    /// with Andruna and not uninstalled, as on Android.
    SystemPackage,
    /// The file is not a valid APK: damaged archive, manifest or resources,
    /// misaligned entries, or a file that cannot be read.
    InvalidPackage,
    /// The APK is unsigned, its signature does not verify, or it uses a
    /// signature algorithm that is not supported.
    InvalidSignature,
    /// An update is signed by another key than the installed package.
    SignerMismatch,
    /// The package's native code cannot run on this PC (P-14).
    IncompatibleAbi,
    /// The package needs a newer Android version than Andruna provides.
    SdkTooNew,
    /// The update's version code is lower than the installed one.
    Downgrade,
    /// The APKs given do not form one package (splits).
    InvalidSplits,
    /// Writing the package to disk, the database or the Start menu failed.
    InstallFailed,
    /// A bundle file (`.apkm`, `.xapk`, `.apks`, `.zip`) is encrypted.
    EncryptedBundle,
    /// The files given belong to more than one app.
    MixedPackages,
    /// The parts of one app (base and splits) are signed by different
    /// keys.
    MixedSigners,
    /// The files given are splits only: the base APK is missing.
    MissingBase,
    /// The base APK cannot run without splits the files given lack: only
    /// part of the app was given.
    MissingSplits,
    /// The package declares a permission that another signer's installed
    /// package owns.
    DuplicatePermission,
    /// The update targets an API level below 23, the installed package a
    /// later one: it would get its permissions without asking.
    PermissionDowngrade,
    /// The data the user kept when the package was removed is of a newer
    /// version (see [`Request::BeginInstallDeletingData`]).
    KeptDataNewer,
    /// No manager took the dialog in time (none runs, or it cannot be
    /// started).
    NoDialogHost,
    /// The dialog does not exist or the caller does not hold it.
    UnknownDialog,
    /// The choice is not an answer this dialog can have.
    InvalidChoice,
    /// The manager showed the dialog but the user did not choose in time;
    /// the dialog was cancelled.
    DialogTimedOut,
    /// The install was cancelled; nothing of it was kept.
    Cancelled,
    /// No install of the caller has this handle (never begun, begun by
    /// another process, or ended and its result already given).
    UnknownInstall,
    /// The app does not let its data be saved or restored, or what it says
    /// about that cannot be read (ADR 0263).
    BackupNotAllowed,
    /// The password of a backup file is wrong.
    WrongPassword,
    /// A backup file is cut off, was changed, or is invalid.
    BackupDamaged,
    /// The chosen file is not a backup.
    NotABackup,
    /// The backup is of another app.
    BackupOfOtherApp,
    /// The backup is of an app of the same name by another signer.
    BackupOfOtherSigner,
    /// The backup is of a later version of the app than the installed one.
    BackupOfNewerVersion,
    /// A later version of Andruna wrote the backup.
    BackupNewerFormat,
    /// The drive has not enough room.
    NoSpace,
    /// The chosen file cannot be read or written.
    BackupFile,
    /// The app's data is in use, or changed meanwhile.
    AppDataInUse,
    /// The app's data cannot be read or written, or has something in it
    /// that cannot be saved.
    AppDataUnusable,
    /// A restore was cut off and cannot be ended now: the app's data is
    /// aside, whole, and the app does not start until it is back.
    AppDataNotSettled,
    /// A code this version does not know.
    Other(u16),
}

impl ErrorCode {
    pub fn to_u16(self) -> u16 {
        match self {
            Self::UnsupportedVersion => 1,
            Self::Malformed => 2,
            Self::UnknownRequest => 3,
            Self::InvalidPackageName => 4,
            Self::NotInstalled => 5,
            Self::NotRunning => 6,
            Self::NoWindow => 7,
            Self::HostStartFailed => 8,
            Self::Busy => 9,
            Self::Internal => 10,
            Self::NotPermitted => 32,
            Self::SystemPackage => 33,
            Self::InvalidPackage => 11,
            Self::InvalidSignature => 12,
            Self::SignerMismatch => 13,
            Self::IncompatibleAbi => 14,
            Self::SdkTooNew => 15,
            Self::Downgrade => 16,
            Self::InvalidSplits => 17,
            Self::InstallFailed => 18,
            Self::EncryptedBundle => 19,
            Self::MixedPackages => 20,
            Self::MixedSigners => 21,
            Self::MissingBase => 22,
            Self::MissingSplits => 25,
            Self::DuplicatePermission => 26,
            Self::PermissionDowngrade => 27,
            Self::KeptDataNewer => 28,
            Self::NoDialogHost => 48,
            Self::UnknownDialog => 49,
            Self::InvalidChoice => 50,
            Self::DialogTimedOut => 51,
            Self::Cancelled => 23,
            Self::UnknownInstall => 24,
            Self::BackupNotAllowed => 34,
            Self::WrongPassword => 35,
            Self::BackupDamaged => 36,
            Self::NotABackup => 37,
            Self::BackupOfOtherApp => 38,
            Self::BackupOfOtherSigner => 39,
            Self::BackupOfNewerVersion => 40,
            Self::BackupNewerFormat => 41,
            Self::NoSpace => 42,
            Self::BackupFile => 43,
            Self::AppDataInUse => 44,
            Self::AppDataUnusable => 45,
            Self::AppDataNotSettled => 46,
            Self::Other(c) => c,
        }
    }

    pub fn from_u16(c: u16) -> Self {
        match c {
            1 => Self::UnsupportedVersion,
            2 => Self::Malformed,
            3 => Self::UnknownRequest,
            4 => Self::InvalidPackageName,
            5 => Self::NotInstalled,
            6 => Self::NotRunning,
            7 => Self::NoWindow,
            8 => Self::HostStartFailed,
            9 => Self::Busy,
            10 => Self::Internal,
            32 => Self::NotPermitted,
            33 => Self::SystemPackage,
            11 => Self::InvalidPackage,
            12 => Self::InvalidSignature,
            13 => Self::SignerMismatch,
            14 => Self::IncompatibleAbi,
            15 => Self::SdkTooNew,
            16 => Self::Downgrade,
            17 => Self::InvalidSplits,
            18 => Self::InstallFailed,
            19 => Self::EncryptedBundle,
            20 => Self::MixedPackages,
            21 => Self::MixedSigners,
            22 => Self::MissingBase,
            25 => Self::MissingSplits,
            26 => Self::DuplicatePermission,
            27 => Self::PermissionDowngrade,
            28 => Self::KeptDataNewer,
            48 => Self::NoDialogHost,
            49 => Self::UnknownDialog,
            50 => Self::InvalidChoice,
            51 => Self::DialogTimedOut,
            23 => Self::Cancelled,
            24 => Self::UnknownInstall,
            34 => Self::BackupNotAllowed,
            35 => Self::WrongPassword,
            36 => Self::BackupDamaged,
            37 => Self::NotABackup,
            38 => Self::BackupOfOtherApp,
            39 => Self::BackupOfOtherSigner,
            40 => Self::BackupOfNewerVersion,
            41 => Self::BackupNewerFormat,
            42 => Self::NoSpace,
            43 => Self::BackupFile,
            44 => Self::AppDataInUse,
            45 => Self::AppDataUnusable,
            46 => Self::AppDataNotSettled,
            c => Self::Other(c),
        }
    }
}

/// Why a payload could not be decoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecodeError {
    /// Shorter than the header, or a field runs past the end.
    Truncated,
    /// Bytes left after the body.
    TrailingBytes,
    /// The header's version is not [`PROTOCOL_VERSION`].
    UnsupportedVersion(u16),
    /// The kind is not known in this direction.
    UnknownKind(u16),
    /// A string is not UTF-8.
    InvalidUtf8,
    /// A boolean is neither 0 nor 1.
    InvalidBool(u8),
    /// The payload length in the frame prefix is out of range.
    BadLength(usize),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => write!(f, "message is truncated"),
            Self::TrailingBytes => write!(f, "message has trailing bytes"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported protocol version {v}"),
            Self::UnknownKind(k) => write!(f, "unknown message kind {k:#06x}"),
            Self::InvalidUtf8 => write!(f, "string is not UTF-8"),
            Self::InvalidBool(b) => write!(f, "invalid boolean {b}"),
            Self::BadLength(n) => write!(f, "frame length {n} is out of range"),
        }
    }
}

impl std::error::Error for DecodeError {}

/// Checks an Android package name: two or more dot-separated segments, each
/// starting with an ASCII letter and continuing with ASCII letters, digits
/// or `_`, at most [`MAX_PACKAGE_NAME`] bytes. This is the rule Android's
/// package parser applies to `package` in the manifest.
pub fn is_valid_package_name(name: &str) -> bool {
    if name.is_empty() || name.len() > MAX_PACKAGE_NAME {
        return false;
    }
    let mut segments = 0;
    for seg in name.split('.') {
        let mut chars = seg.chars();
        match chars.next() {
            Some(c) if c.is_ascii_alphabetic() => {}
            _ => return false,
        }
        if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return false;
        }
        segments += 1;
    }
    segments >= 2
}

struct Writer(Vec<u8>);

impl Writer {
    fn new(kind: u16, id: u32) -> Self {
        let mut v = Vec::with_capacity(64);
        v.extend_from_slice(&PROTOCOL_VERSION.to_le_bytes());
        v.extend_from_slice(&kind.to_le_bytes());
        v.extend_from_slice(&id.to_le_bytes());
        Self(v)
    }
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
    fn i32(&mut self, v: i32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    /// Strings longer than `u16::MAX` bytes are cut at a character boundary;
    /// no field this protocol defines gets near that.
    fn str(&mut self, s: &str) {
        let mut end = s.len().min(u16::MAX as usize);
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        self.u16(end as u16);
        self.0.extend_from_slice(&s.as_bytes()[..end]);
    }
    /// Bytes: `u32` length, then the bytes.
    fn bytes(&mut self, v: &[u8]) {
        self.u32(v.len() as u32);
        self.0.extend_from_slice(v);
    }
    /// A list of strings: `u32` count, then each string.
    fn strs(&mut self, v: &[String]) {
        self.u32(v.len() as u32);
        for s in v {
            self.str(s);
        }
    }
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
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
    fn i32(&mut self) -> Result<i32, DecodeError> {
        Ok(self.u32()? as i32)
    }
    fn bool(&mut self) -> Result<bool, DecodeError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            b => Err(DecodeError::InvalidBool(b)),
        }
    }
    fn str(&mut self) -> Result<String, DecodeError> {
        let n = self.u16()? as usize;
        let b = self.take(n)?;
        String::from_utf8(b.to_vec()).map_err(|_| DecodeError::InvalidUtf8)
    }
    /// A count of items that each take at least `min` bytes, checked
    /// against the remaining bytes before anything is allocated.
    fn count(&mut self, min: usize) -> Result<usize, DecodeError> {
        let n = self.u32()? as usize;
        if n > self.0.len() / min.max(1) {
            return Err(DecodeError::Truncated);
        }
        Ok(n)
    }
    fn bytes(&mut self) -> Result<Vec<u8>, DecodeError> {
        let n = self.u32()? as usize;
        Ok(self.take(n)?.to_vec())
    }
    fn strs(&mut self) -> Result<Vec<String>, DecodeError> {
        let n = self.count(2)?;
        let mut v = Vec::with_capacity(n);
        for _ in 0..n {
            v.push(self.str()?);
        }
        Ok(v)
    }
    fn end(&self) -> Result<(), DecodeError> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(DecodeError::TrailingBytes)
        }
    }
}

/// The header of a payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub version: u16,
    pub kind: u16,
    pub id: u32,
}

/// Reads the header without checking the version, so a server can answer a
/// request of another version with the right id.
pub fn decode_header(payload: &[u8]) -> Result<Header, DecodeError> {
    let mut r = Reader(payload);
    Ok(Header {
        version: r.u16()?,
        kind: r.u16()?,
        id: r.u32()?,
    })
}

fn body(payload: &[u8]) -> Result<(Header, Reader<'_>), DecodeError> {
    let h = decode_header(payload)?;
    if h.version != PROTOCOL_VERSION {
        return Err(DecodeError::UnsupportedVersion(h.version));
    }
    Ok((h, Reader(&payload[HEADER_LEN..])))
}

impl Request {
    pub fn encode(&self, id: u32) -> Vec<u8> {
        let w = match self {
            Self::Ping => Writer::new(kind::PING, id),
            Self::Status => Writer::new(kind::STATUS, id),
            Self::StartPackage { package } => {
                let mut w = Writer::new(kind::START_PACKAGE, id);
                w.str(package);
                w
            }
            Self::FocusWindow { package } => {
                let mut w = Writer::new(kind::FOCUS_WINDOW, id);
                w.str(package);
                w
            }
            Self::ListPackages => Writer::new(kind::LIST_PACKAGES, id),
            Self::WaitEvents {
                epoch,
                after,
                timeout_ms,
            } => {
                let mut w = Writer::new(kind::WAIT_EVENTS, id);
                w.u64(*epoch);
                w.u64(*after);
                w.u32(*timeout_ms);
                w
            }
            Self::GetMissingFunctions { package } => {
                let mut w = Writer::new(kind::GET_MISSING_FUNCTIONS, id);
                w.str(package);
                w
            }
            Self::InjectTouch {
                package,
                action,
                x,
                y,
            } => {
                let mut w = Writer::new(kind::INJECT_TOUCH, id);
                w.str(package);
                w.u8(*action);
                w.i32(*x);
                w.i32(*y);
                w
            }
            Self::DumpViews { package } => {
                let mut w = Writer::new(kind::DUMP_VIEWS, id);
                w.str(package);
                w
            }
            Self::ReportMissingFunctions { entries } => {
                let mut w = Writer::new(kind::REPORT_MISSING_FUNCTIONS, id);
                events::write_missing(&mut w, entries);
                w
            }
            Self::InspectPackage { paths, locale } => {
                let mut w = Writer::new(kind::INSPECT_PACKAGE, id);
                w.strs(paths);
                w.str(locale);
                w
            }
            Self::InstallPackage { paths } => {
                let mut w = Writer::new(kind::INSTALL_PACKAGE, id);
                w.strs(paths);
                w
            }
            Self::UninstallPackage { package, keep_data } => {
                let mut w = Writer::new(kind::UNINSTALL_PACKAGE, id);
                w.str(package);
                w.u8(u8::from(*keep_data));
                w
            }
            Self::ListPackageInfo { locale } => {
                let mut w = Writer::new(kind::LIST_PACKAGE_INFO, id);
                w.str(locale);
                w
            }
            Self::StartActivity { package, activity } => {
                let mut w = Writer::new(kind::START_ACTIVITY, id);
                w.str(package);
                w.str(activity);
                w
            }
            Self::ClearPackageData {
                package,
                cache_only,
            } => {
                let mut w = Writer::new(kind::CLEAR_PACKAGE_DATA, id);
                w.str(package);
                w.u8(u8::from(*cache_only));
                w
            }
            Self::WaitDialog { locale, timeout_ms } => {
                let mut w = Writer::new(kind::WAIT_DIALOG, id);
                w.str(locale);
                w.u32(*timeout_ms);
                w
            }
            Self::DialogShown { id: d } => {
                let mut w = Writer::new(kind::DIALOG_SHOWN, id);
                w.u64(*d);
                w
            }
            Self::FinishDialog { id: d, choice } => {
                let mut w = Writer::new(kind::FINISH_DIALOG, id);
                w.u64(*d);
                w.u16(*choice);
                w
            }
            Self::RequestDialog {
                package,
                body,
                timeout_ms,
            } => {
                let mut w = Writer::new(kind::REQUEST_DIALOG, id);
                w.str(package);
                dialogs::write_body(&mut w, body);
                w.u32(*timeout_ms);
                w
            }
            Self::FinishPicker { id: d, paths } => {
                let mut w = Writer::new(kind::FINISH_PICKER, id);
                w.u64(*d);
                w.strs(paths);
                w
            }
            Self::GetLocationSettings { package } => {
                let mut w = Writer::new(kind::GET_LOCATION_SETTINGS, id);
                w.str(package);
                w
            }
            Self::SetManualLocation { package, location } => {
                let mut w = Writer::new(kind::SET_MANUAL_LOCATION, id);
                w.str(package);
                location::write_manual(&mut w, location.as_ref());
                w
            }
            Self::StartWithWindow {
                package,
                activity,
                starting_window,
            } => {
                let mut w = Writer::new(kind::START_WITH_WINDOW, id);
                w.str(package);
                w.str(activity);
                w.u64(*starting_window);
                w
            }
            Self::ClickNotification {
                package,
                id: notification,
                tag,
            } => {
                let mut w = Writer::new(kind::CLICK_NOTIFICATION, id);
                w.str(package);
                w.i32(*notification);
                w.str(tag);
                w
            }
            Self::PressNotificationAction {
                package,
                id: notification,
                tag,
                index,
                key,
                text,
            } => {
                let mut w = Writer::new(kind::PRESS_NOTIFICATION_ACTION, id);
                w.str(package);
                w.i32(*notification);
                w.str(tag);
                w.u8(*index);
                w.u32(*key);
                w.str(text);
                w
            }
            Self::OpenShortcut {
                package,
                id: shortcut,
            } => {
                let mut w = Writer::new(kind::OPEN_SHORTCUT, id);
                w.str(package);
                w.str(shortcut);
                w
            }
            Self::WaitTaskWindow {
                package,
                timeout_ms,
            } => {
                let mut w = Writer::new(kind::WAIT_TASK_WINDOW, id);
                w.str(package);
                w.u32(*timeout_ms);
                w
            }
            Self::BeginInstall { paths } => {
                let mut w = Writer::new(kind::BEGIN_INSTALL, id);
                w.strs(paths);
                w
            }
            Self::BeginInstallDeletingData {
                paths,
                data_version_code,
            } => {
                let mut w = Writer::new(kind::BEGIN_INSTALL_DELETING_DATA, id);
                w.strs(paths);
                w.u64(*data_version_code);
                w
            }
            Self::WaitInstall {
                install,
                after,
                timeout_ms,
            } => {
                let mut w = Writer::new(kind::WAIT_INSTALL, id);
                w.u64(*install);
                w.u32(*after);
                w.u32(*timeout_ms);
                w
            }
            Self::CancelInstall { install } => {
                let mut w = Writer::new(kind::CANCEL_INSTALL, id);
                w.u64(*install);
                w
            }
            Self::GetInstallerSource { package } => {
                let mut w = Writer::new(kind::GET_INSTALLER_SOURCE, id);
                w.str(package);
                w
            }
            Self::SetInstallerSource { package, choice } => {
                let mut w = Writer::new(kind::SET_INSTALLER_SOURCE, id);
                w.str(package);
                w.u8(*choice);
                w
            }
            Self::GetDesktopShortcut { package } => {
                let mut w = Writer::new(kind::GET_DESKTOP_SHORTCUT, id);
                w.str(package);
                w
            }
            Self::SetDesktopShortcut { package, on } => {
                let mut w = Writer::new(kind::SET_DESKTOP_SHORTCUT, id);
                w.str(package);
                w.u8(u8::from(*on));
                w
            }
            Self::GetAppLinks { package } => {
                let mut w = Writer::new(kind::GET_APP_LINKS, id);
                w.str(package);
                w
            }
            Self::SetAppLinks { package, choice } => {
                let mut w = Writer::new(kind::SET_APP_LINKS, id);
                w.str(package);
                w.u8(*choice);
                w
            }
            Self::GetSiteLinks { package } => {
                let mut w = Writer::new(kind::GET_SITE_LINKS, id);
                w.str(package);
                w
            }
            Self::SetSiteLinks { package, on } => {
                let mut w = Writer::new(kind::SET_SITE_LINKS, id);
                w.str(package);
                w.u8(u8::from(*on));
                w
            }
            Self::CheckSiteLinks { package } => {
                let mut w = Writer::new(kind::CHECK_SITE_LINKS, id);
                w.str(package);
                w
            }
            Self::GetAppNetwork { package } => {
                let mut w = Writer::new(kind::GET_APP_NETWORK, id);
                w.str(package);
                w
            }
            Self::SetAppProxy {
                package,
                mode,
                host,
                port,
                user,
                password,
                kind: speaks,
            } => {
                let mut w = Writer::new(kind::SET_APP_PROXY, id);
                w.str(package);
                w.u8(mode.to_u8());
                w.str(host);
                w.u16(*port);
                w.str(user);
                w.u8(u8::from(password.is_some()));
                if let Some(p) = password {
                    w.str(&String::from_utf8_lossy(p.expose()));
                }
                if let Some((speaks, all)) = speaks {
                    w.u8(speaks.to_u8());
                    w.u8(u8::from(*all));
                }
                w
            }
            Self::SetAppAdapter {
                package,
                id: adapter,
                fall_back,
            } => {
                let mut w = Writer::new(kind::SET_APP_ADAPTER, id);
                w.str(package);
                w.str(adapter);
                w.u8(u8::from(*fall_back));
                w
            }
            Self::GetPermissions { package } => {
                let mut w = Writer::new(kind::GET_PERMISSIONS, id);
                w.str(package);
                w
            }
            Self::SetPermission {
                package,
                name,
                allowed,
            } => {
                let mut w = Writer::new(kind::SET_PERMISSION, id);
                w.str(package);
                w.str(name);
                w.u8(u8::from(*allowed));
                w
            }
            Self::OpenLink { package, uri } => {
                let mut w = Writer::new(kind::OPEN_LINK, id);
                w.str(package);
                w.str(uri);
                w
            }
            Self::Passwords(p) => p.write(id),
            Self::Accounts(a) => a.write(id),
            Self::Backup(b) => b.write(id),
            Self::ListRunningApps => Writer::new(kind::LIST_RUNNING_APPS, id),
            Self::StopApp { package } => {
                let mut w = Writer::new(kind::STOP_APP, id);
                w.str(package);
                w
            }
            Self::GetGoogleAccount => Writer::new(kind::GET_GOOGLE_ACCOUNT, id),
            Self::BeginGoogleSignIn => Writer::new(kind::BEGIN_GOOGLE_SIGN_IN, id),
            Self::CancelGoogleSignIn => Writer::new(kind::CANCEL_GOOGLE_SIGN_IN, id),
            Self::GoogleSignOut => Writer::new(kind::GOOGLE_SIGN_OUT, id),
            Self::WaitGoogleAccount { after, timeout_ms } => {
                let mut w = Writer::new(kind::WAIT_GOOGLE_ACCOUNT, id);
                w.u32(*after);
                w.u32(*timeout_ms);
                w
            }
            Self::SetGoogleTier { tier } => {
                let mut w = Writer::new(kind::SET_GOOGLE_TIER, id);
                w.u8(*tier);
                w
            }
        };
        w.0
    }

    /// Decodes a request payload, returning the request id with it.
    pub fn decode(payload: &[u8]) -> Result<(u32, Self), DecodeError> {
        let (h, mut r) = body(payload)?;
        let req = match h.kind {
            kind::PING => Self::Ping,
            kind::STATUS => Self::Status,
            kind::START_PACKAGE => Self::StartPackage { package: r.str()? },
            kind::FOCUS_WINDOW => Self::FocusWindow { package: r.str()? },
            kind::LIST_PACKAGES => Self::ListPackages,
            kind::WAIT_EVENTS => Self::WaitEvents {
                epoch: r.u64()?,
                after: r.u64()?,
                timeout_ms: r.u32()?,
            },
            kind::GET_MISSING_FUNCTIONS => Self::GetMissingFunctions { package: r.str()? },
            kind::INJECT_TOUCH => Self::InjectTouch {
                package: r.str()?,
                action: r.u8()?,
                x: r.i32()?,
                y: r.i32()?,
            },
            kind::DUMP_VIEWS => Self::DumpViews { package: r.str()? },
            kind::REPORT_MISSING_FUNCTIONS => Self::ReportMissingFunctions {
                entries: events::read_missing(&mut r)?,
            },
            kind::INSPECT_PACKAGE => Self::InspectPackage {
                paths: r.strs()?,
                locale: r.str()?,
            },
            kind::INSTALL_PACKAGE => Self::InstallPackage { paths: r.strs()? },
            kind::UNINSTALL_PACKAGE => Self::UninstallPackage {
                package: r.str()?,
                keep_data: r.bool()?,
            },
            kind::LIST_PACKAGE_INFO => Self::ListPackageInfo { locale: r.str()? },
            kind::START_ACTIVITY => Self::StartActivity {
                package: r.str()?,
                activity: r.str()?,
            },
            kind::CLEAR_PACKAGE_DATA => Self::ClearPackageData {
                package: r.str()?,
                cache_only: r.bool()?,
            },
            kind::WAIT_DIALOG => Self::WaitDialog {
                locale: r.str()?,
                timeout_ms: r.u32()?,
            },
            kind::DIALOG_SHOWN => Self::DialogShown { id: r.u64()? },
            kind::FINISH_DIALOG => Self::FinishDialog {
                id: r.u64()?,
                choice: r.u16()?,
            },
            kind::REQUEST_DIALOG => Self::RequestDialog {
                package: r.str()?,
                body: dialogs::read_body(&mut r)?,
                timeout_ms: r.u32()?,
            },
            kind::FINISH_PICKER => Self::FinishPicker {
                id: r.u64()?,
                paths: r.strs()?,
            },
            kind::GET_LOCATION_SETTINGS => Self::GetLocationSettings { package: r.str()? },
            kind::SET_MANUAL_LOCATION => Self::SetManualLocation {
                package: r.str()?,
                location: location::read_manual(&mut r)?,
            },
            kind::START_WITH_WINDOW => Self::StartWithWindow {
                package: r.str()?,
                activity: r.str()?,
                starting_window: r.u64()?,
            },
            kind::CLICK_NOTIFICATION => Self::ClickNotification {
                package: r.str()?,
                id: r.i32()?,
                tag: r.str()?,
            },
            kind::PRESS_NOTIFICATION_ACTION => Self::PressNotificationAction {
                package: r.str()?,
                id: r.i32()?,
                tag: r.str()?,
                index: r.u8()?,
                key: r.u32()?,
                text: r.str()?,
            },
            kind::OPEN_SHORTCUT => Self::OpenShortcut {
                package: r.str()?,
                id: r.str()?,
            },
            kind::WAIT_TASK_WINDOW => Self::WaitTaskWindow {
                package: r.str()?,
                timeout_ms: r.u32()?,
            },
            kind::BEGIN_INSTALL => Self::BeginInstall { paths: r.strs()? },
            kind::BEGIN_INSTALL_DELETING_DATA => Self::BeginInstallDeletingData {
                paths: r.strs()?,
                data_version_code: r.u64()?,
            },
            kind::WAIT_INSTALL => Self::WaitInstall {
                install: r.u64()?,
                after: r.u32()?,
                timeout_ms: r.u32()?,
            },
            kind::CANCEL_INSTALL => Self::CancelInstall { install: r.u64()? },
            kind::GET_INSTALLER_SOURCE => Self::GetInstallerSource { package: r.str()? },
            kind::SET_INSTALLER_SOURCE => Self::SetInstallerSource {
                package: r.str()?,
                choice: r.u8()?,
            },
            kind::GET_DESKTOP_SHORTCUT => Self::GetDesktopShortcut { package: r.str()? },
            kind::SET_DESKTOP_SHORTCUT => Self::SetDesktopShortcut {
                package: r.str()?,
                on: r.bool()?,
            },
            kind::GET_APP_LINKS => Self::GetAppLinks { package: r.str()? },
            kind::SET_APP_LINKS => Self::SetAppLinks {
                package: r.str()?,
                choice: r.u8()?,
            },
            kind::GET_SITE_LINKS => Self::GetSiteLinks { package: r.str()? },
            kind::SET_SITE_LINKS => Self::SetSiteLinks {
                package: r.str()?,
                on: r.bool()?,
            },
            kind::CHECK_SITE_LINKS => Self::CheckSiteLinks { package: r.str()? },
            kind::GET_APP_NETWORK => Self::GetAppNetwork { package: r.str()? },
            kind::SET_APP_PROXY => {
                let package = r.str()?;
                let mode = ProxyMode::from_u8(r.u8()?);
                let (host, port, user) = (r.str()?, r.u16()?, r.str()?);
                let password = if r.bool()? {
                    Some(r.str()?.as_str().into())
                } else {
                    None
                };
                let kind = ProxyKind::read_last(&mut r)?;
                Self::SetAppProxy {
                    package,
                    mode,
                    host,
                    port,
                    user,
                    password,
                    kind,
                }
            }
            kind::SET_APP_ADAPTER => Self::SetAppAdapter {
                package: r.str()?,
                id: r.str()?,
                fall_back: r.bool()?,
            },
            kind::GET_PERMISSIONS => Self::GetPermissions { package: r.str()? },
            kind::SET_PERMISSION => Self::SetPermission {
                package: r.str()?,
                name: r.str()?,
                allowed: r.bool()?,
            },
            kind::OPEN_LINK => Self::OpenLink {
                package: r.str()?,
                uri: r.str()?,
            },
            kind::LIST_RUNNING_APPS => Self::ListRunningApps,
            kind::STOP_APP => Self::StopApp { package: r.str()? },
            kind::GET_GOOGLE_ACCOUNT => Self::GetGoogleAccount,
            kind::BEGIN_GOOGLE_SIGN_IN => Self::BeginGoogleSignIn,
            kind::CANCEL_GOOGLE_SIGN_IN => Self::CancelGoogleSignIn,
            kind::GOOGLE_SIGN_OUT => Self::GoogleSignOut,
            kind::WAIT_GOOGLE_ACCOUNT => Self::WaitGoogleAccount {
                after: r.u32()?,
                timeout_ms: r.u32()?,
            },
            kind::SET_GOOGLE_TIER => Self::SetGoogleTier { tier: r.u8()? },
            k if backup::is_request(k) => Self::Backup(BackupRequest::read(k, &mut r)?),
            k if accounts::is_request(k) => Self::Accounts(AccountsRequest::read(k, &mut r)?),
            k if passwords::is_request(k) => Self::Passwords(PasswordsRequest::read(k, &mut r)?),
            k => return Err(DecodeError::UnknownKind(k)),
        };
        r.end()?;
        Ok((h.id, req))
    }
}

impl Response {
    pub fn error(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::Error {
            code,
            message: message.into(),
        }
    }

    pub fn encode(&self, id: u32) -> Vec<u8> {
        let w = match self {
            Self::Pong { protocol } => {
                let mut w = Writer::new(kind::PONG, id);
                w.u16(*protocol);
                w
            }
            Self::Status(s) => {
                let mut w = Writer::new(kind::STATUS_REPLY, id);
                w.u32(s.pid);
                w.u64(s.uptime_ms);
                w.u32(s.connections);
                w.u32(s.hosts);
                w.u64(s.idle_timeout_ms);
                w.str(&s.version);
                w
            }
            Self::Started {
                pid,
                already_running,
            } => {
                let mut w = Writer::new(kind::STARTED, id);
                w.u32(*pid);
                w.u8(u8::from(*already_running));
                w
            }
            Self::Focused => Writer::new(kind::FOCUSED, id),
            Self::Packages { packages } => {
                let mut w = Writer::new(kind::PACKAGES, id);
                w.u32(packages.len() as u32);
                for p in packages {
                    w.str(p);
                }
                w
            }
            Self::Events {
                epoch,
                next,
                missed,
                events,
            } => {
                let mut w = Writer::new(kind::EVENTS, id);
                w.u64(*epoch);
                w.u64(*next);
                w.u8(u8::from(*missed));
                w.u32(events.len() as u32);
                for e in events {
                    events::write_event(&mut w, e);
                }
                w
            }
            Self::MissingFunctions {
                updated_ms,
                entries,
            } => {
                let mut w = Writer::new(kind::MISSING_FUNCTIONS, id);
                w.u64(*updated_ms);
                events::write_missing(&mut w, entries);
                w
            }
            Self::Reported => Writer::new(kind::REPORTED, id),
            Self::Injected => Writer::new(kind::INJECTED, id),
            Self::Views { text } => {
                let mut w = Writer::new(kind::VIEWS, id);
                w.bytes(text);
                w
            }
            Self::PackageDetails(d) => {
                let mut w = Writer::new(kind::PACKAGE_DETAILS, id);
                w.str(&d.package);
                w.u64(d.version_code);
                w.str(&d.version_name);
                w.str(&d.label);
                w.u32(d.min_sdk);
                w.u32(d.target_sdk);
                w.str(&d.signer_sha256);
                w.u8(d.signature_scheme);
                w.strs(&d.permissions);
                w.strs(&d.native_abis);
                w.str(&d.selected_abi);
                w.u64(d.installed_version_code);
                w.str(&d.icon_png);
                w.strs(&d.link_schemes);
                w.u64(d.newer_data_version_code);
                w.str(&d.newer_data_version_name);
                w
            }
            Self::Installed(o) => {
                let mut w = Writer::new(kind::INSTALLED, id);
                w.str(&o.package);
                w.u64(o.version_code);
                w.str(&o.version_name);
                w.u8(u8::from(o.updated));
                w.u8(o.compile.to_u8());
                w.str(&o.compile_message);
                w.u32(o.shortcuts);
                w
            }
            Self::Uninstalled => Writer::new(kind::UNINSTALLED, id),
            Self::DataCleared { freed_bytes } => {
                let mut w = Writer::new(kind::DATA_CLEARED, id);
                w.u64(*freed_bytes);
                w
            }
            Self::PackageInfos { packages } => {
                let mut w = Writer::new(kind::PACKAGE_INFOS, id);
                w.u32(packages.len() as u32);
                for p in packages {
                    w.str(&p.package);
                    w.str(&p.label);
                    w.u64(p.version_code);
                    w.str(&p.version_name);
                    w.str(&p.icon_ico);
                    w.str(&p.icon_png);
                    w.strs(&p.launcher_activities);
                    w.u64(p.installed_ms);
                    w.u64(p.size_bytes);
                    w.str(&p.app_user_model_id);
                }
                w
            }
            Self::Dialogs { cancelled, dialog } => {
                let mut w = Writer::new(kind::DIALOGS, id);
                dialogs::write_ids(&mut w, cancelled);
                match dialog {
                    Some(d) => {
                        w.u8(1);
                        dialogs::write_dialog(&mut w, d);
                    }
                    None => w.u8(0),
                }
                w
            }
            Self::DialogShownNoted => Writer::new(kind::DIALOG_SHOWN_NOTED, id),
            Self::DialogFinished => Writer::new(kind::DIALOG_FINISHED, id),
            Self::DialogResult { choice, shown_us } => {
                let mut w = Writer::new(kind::DIALOG_RESULT, id);
                w.u16(*choice);
                w.u64(*shown_us);
                w
            }
            Self::PickResult {
                shown_us,
                documents,
            } => {
                let mut w = Writer::new(kind::PICK_RESULT, id);
                w.u64(*shown_us);
                dialogs::write_documents(&mut w, documents);
                w
            }
            Self::LocationSettings {
                windows,
                gnss,
                app,
                all,
                uses,
            } => {
                let mut w = Writer::new(kind::LOCATION_SETTINGS, id);
                w.u8(windows.to_u8());
                w.u8(u8::from(*gnss));
                location::write_manual(&mut w, app.as_ref());
                location::write_manual(&mut w, all.as_ref());
                w.u8(uses.0);
                w
            }
            Self::ManualLocationSet => Writer::new(kind::MANUAL_LOCATION_SET, id),
            Self::TaskWindow { state } => {
                let mut w = Writer::new(kind::TASK_WINDOW, id);
                w.u8(state.to_u8());
                w
            }
            Self::InstallBegun { install } => {
                let mut w = Writer::new(kind::INSTALL_BEGUN, id);
                w.u64(*install);
                w
            }
            Self::InstallProgress(p) => {
                let mut w = Writer::new(kind::INSTALL_PROGRESS, id);
                install::write_progress(&mut w, p);
                w
            }
            Self::InstallCancelNoted { cancelling } => {
                let mut w = Writer::new(kind::INSTALL_CANCEL_NOTED, id);
                w.u8(u8::from(*cancelling));
                w
            }
            Self::InstallerSource {
                choice,
                listed,
                version_code,
                signers,
            } => {
                let mut w = Writer::new(kind::INSTALLER_SOURCE, id);
                w.u8(*choice);
                w.u8(u8::from(*listed));
                w.u64(*version_code);
                w.str(signers);
                w
            }
            Self::DesktopShortcut { available, present } => {
                let mut w = Writer::new(kind::DESKTOP_SHORTCUT, id);
                w.u8(u8::from(*available));
                w.u8(u8::from(*present));
                w
            }
            Self::AppLinks { choice, links } => {
                let mut w = Writer::new(kind::APP_LINKS, id);
                w.u8(*choice);
                links::write_links(&mut w, links);
                w
            }
            Self::SiteLinks {
                on,
                checking,
                links,
            } => {
                let mut w = Writer::new(kind::SITE_LINKS, id);
                w.u8(u8::from(*on));
                w.u8(u8::from(*checking));
                links::write_sites(&mut w, links);
                w
            }
            Self::AppNetwork(s) => {
                let mut w = Writer::new(kind::APP_NETWORK, id);
                network::write(&mut w, s);
                w
            }
            Self::Permissions { settings } => {
                let mut w = Writer::new(kind::PERMISSIONS, id);
                permissions::write(&mut w, settings);
                w
            }
            Self::LinkOpened { package, apps } => {
                let mut w = Writer::new(kind::LINK_OPENED, id);
                w.str(package);
                links::write_apps(&mut w, apps);
                w
            }
            Self::RunningApps(apps) => {
                let mut w = Writer::new(kind::RUNNING_APPS, id);
                running::write_apps(&mut w, apps);
                w
            }
            Self::Passwords(p) => p.write(id),
            Self::Accounts(a) => a.write(id),
            Self::Backup(b) => b.write(id),
            Self::GoogleAccount(s) => {
                let mut w = Writer::new(kind::GOOGLE_ACCOUNT, id);
                google::write_state(&mut w, s);
                w
            }
            Self::Error { code, message } => {
                let mut w = Writer::new(kind::ERROR, id);
                w.u16(code.to_u16());
                w.str(message);
                w
            }
        };
        w.0
    }

    /// Decodes a response payload, returning the request id with it.
    pub fn decode(payload: &[u8]) -> Result<(u32, Self), DecodeError> {
        let (h, mut r) = body(payload)?;
        let resp = match h.kind {
            kind::PONG => Self::Pong { protocol: r.u16()? },
            kind::STATUS_REPLY => Self::Status(Status {
                pid: r.u32()?,
                uptime_ms: r.u64()?,
                connections: r.u32()?,
                hosts: r.u32()?,
                idle_timeout_ms: r.u64()?,
                version: r.str()?,
            }),
            kind::STARTED => Self::Started {
                pid: r.u32()?,
                already_running: r.bool()?,
            },
            kind::FOCUSED => Self::Focused,
            kind::PACKAGES => {
                let n = r.u32()? as usize;
                // Each entry needs at least its two length bytes, so a
                // count larger than that is rejected before allocating.
                if n > r.0.len() / 2 {
                    return Err(DecodeError::Truncated);
                }
                let mut packages = Vec::with_capacity(n);
                for _ in 0..n {
                    packages.push(r.str()?);
                }
                Self::Packages { packages }
            }
            kind::EVENTS => {
                let epoch = r.u64()?;
                let next = r.u64()?;
                let missed = r.bool()?;
                Self::Events {
                    epoch,
                    next,
                    missed,
                    events: events::read_events(&mut r)?,
                }
            }
            kind::MISSING_FUNCTIONS => Self::MissingFunctions {
                updated_ms: r.u64()?,
                entries: events::read_missing(&mut r)?,
            },
            kind::REPORTED => Self::Reported,
            kind::INJECTED => Self::Injected,
            kind::VIEWS => Self::Views { text: r.bytes()? },
            kind::PACKAGE_DETAILS => Self::PackageDetails(PackageDetails {
                package: r.str()?,
                version_code: r.u64()?,
                version_name: r.str()?,
                label: r.str()?,
                min_sdk: r.u32()?,
                target_sdk: r.u32()?,
                signer_sha256: r.str()?,
                signature_scheme: r.u8()?,
                permissions: r.strs()?,
                native_abis: r.strs()?,
                selected_abi: r.str()?,
                installed_version_code: r.u64()?,
                icon_png: r.str()?,
                link_schemes: r.strs()?,
                newer_data_version_code: r.u64()?,
                newer_data_version_name: r.str()?,
            }),
            kind::INSTALLED => Self::Installed(InstallOutcome {
                package: r.str()?,
                version_code: r.u64()?,
                version_name: r.str()?,
                updated: r.bool()?,
                compile: CompileStatus::from_u8(r.u8()?),
                compile_message: r.str()?,
                shortcuts: r.u32()?,
            }),
            kind::UNINSTALLED => Self::Uninstalled,
            kind::DATA_CLEARED => Self::DataCleared {
                freed_bytes: r.u64()?,
            },
            kind::PACKAGE_INFOS => {
                // An entry is at least 7 strings, 3 u64 and a u32 count.
                let n = r.count(7 * 2 + 3 * 8 + 4)?;
                let mut packages = Vec::with_capacity(n);
                for _ in 0..n {
                    packages.push(PackageInfo {
                        package: r.str()?,
                        label: r.str()?,
                        version_code: r.u64()?,
                        version_name: r.str()?,
                        icon_ico: r.str()?,
                        icon_png: r.str()?,
                        launcher_activities: r.strs()?,
                        installed_ms: r.u64()?,
                        size_bytes: r.u64()?,
                        app_user_model_id: r.str()?,
                    });
                }
                Self::PackageInfos { packages }
            }
            kind::DIALOGS => {
                let cancelled = dialogs::read_ids(&mut r)?;
                let dialog = if r.bool()? {
                    Some(dialogs::read_dialog(&mut r)?)
                } else {
                    None
                };
                Self::Dialogs { cancelled, dialog }
            }
            kind::DIALOG_SHOWN_NOTED => Self::DialogShownNoted,
            kind::DIALOG_FINISHED => Self::DialogFinished,
            kind::DIALOG_RESULT => Self::DialogResult {
                choice: r.u16()?,
                shown_us: r.u64()?,
            },
            kind::PICK_RESULT => Self::PickResult {
                shown_us: r.u64()?,
                documents: dialogs::read_documents(&mut r)?,
            },
            kind::LOCATION_SETTINGS => Self::LocationSettings {
                windows: WindowsLocation::from_u8(r.u8()?),
                gnss: r.bool()?,
                app: location::read_manual(&mut r)?,
                all: location::read_manual(&mut r)?,
                uses: LocationUses(r.u8()?),
            },
            kind::MANUAL_LOCATION_SET => Self::ManualLocationSet,
            kind::TASK_WINDOW => Self::TaskWindow {
                state: TaskWindowState::from_u8(r.u8()?),
            },
            kind::INSTALL_BEGUN => Self::InstallBegun { install: r.u64()? },
            kind::INSTALL_PROGRESS => Self::InstallProgress(install::read_progress(&mut r)?),
            kind::INSTALL_CANCEL_NOTED => Self::InstallCancelNoted {
                cancelling: r.bool()?,
            },
            kind::INSTALLER_SOURCE => Self::InstallerSource {
                choice: r.u8()?,
                listed: r.bool()?,
                version_code: r.u64()?,
                signers: r.str()?,
            },
            kind::DESKTOP_SHORTCUT => Self::DesktopShortcut {
                available: r.bool()?,
                present: r.bool()?,
            },
            kind::APP_LINKS => Self::AppLinks {
                choice: r.u8()?,
                links: links::read_links(&mut r)?,
            },
            kind::SITE_LINKS => Self::SiteLinks {
                on: r.bool()?,
                checking: r.bool()?,
                links: links::read_sites(&mut r)?,
            },
            kind::APP_NETWORK => Self::AppNetwork(network::read(&mut r)?),
            kind::PERMISSIONS => Self::Permissions {
                settings: permissions::read(&mut r)?,
            },
            kind::LINK_OPENED => Self::LinkOpened {
                package: r.str()?,
                apps: links::read_apps(&mut r)?,
            },
            kind::RUNNING_APPS => Self::RunningApps(running::read_apps(&mut r)?),
            kind::GOOGLE_ACCOUNT => Self::GoogleAccount(google::read_state(&mut r)?),
            k if backup::is_response(k) => Self::Backup(BackupResponse::read(k, &mut r)?),
            k if accounts::is_response(k) => Self::Accounts(AccountsResponse::read(k, &mut r)?),
            k if passwords::is_response(k) => Self::Passwords(PasswordsResponse::read(k, &mut r)?),
            kind::ERROR => Self::Error {
                code: ErrorCode::from_u16(r.u16()?),
                message: r.str()?,
            },
            k => return Err(DecodeError::UnknownKind(k)),
        };
        r.end()?;
        Ok((h.id, resp))
    }
}

/// Writes one frame (length prefix and payload) in a single write call, so
/// a message pipe reader never sees half a frame from one writer.
pub fn write_frame<W: Write>(w: &mut W, payload: &[u8]) -> io::Result<()> {
    if payload.len() < HEADER_LEN || payload.len() > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            DecodeError::BadLength(payload.len()),
        ));
    }
    let mut buf = Vec::with_capacity(4 + payload.len());
    buf.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    buf.extend_from_slice(payload);
    w.write_all(&buf)?;
    w.flush()
}

/// Reads one frame and returns its payload. A clean end of stream before
/// the first byte is `Ok(None)`.
pub fn read_frame<R: Read>(r: &mut R) -> io::Result<Option<Vec<u8>>> {
    let mut len = [0u8; 4];
    let mut got = 0;
    while got < len.len() {
        match r.read(&mut len[got..]) {
            Ok(0) if got == 0 => return Ok(None),
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    let n = u32::from_le_bytes(len) as usize;
    if !(HEADER_LEN..=MAX_FRAME).contains(&n) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            DecodeError::BadLength(n),
        ));
    }
    let mut payload = vec![0u8; n];
    r.read_exact(&mut payload)?;
    Ok(Some(payload))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_requests() -> Vec<Request> {
        vec![
            Request::Ping,
            Request::Status,
            Request::StartPackage {
                package: "com.example.app".into(),
            },
            Request::FocusWindow {
                package: "org.example.x_1".into(),
            },
            Request::ListPackages,
        ]
    }

    fn all_responses() -> Vec<Response> {
        vec![
            Response::Pong {
                protocol: PROTOCOL_VERSION,
            },
            Response::Status(Status {
                pid: 1234,
                uptime_ms: u64::MAX,
                connections: 2,
                hosts: 1,
                idle_timeout_ms: 30_000,
                version: "0.0.0".into(),
            }),
            Response::Started {
                pid: 77,
                already_running: true,
            },
            Response::Focused,
            Response::Packages { packages: vec![] },
            Response::Packages {
                packages: vec!["a.b".into(), "com.example.\u{5d0}".into()],
            },
            Response::error(ErrorCode::NotInstalled, "not installed"),
            Response::error(ErrorCode::Other(999), ""),
        ]
    }

    #[test]
    fn package_messages_round_trip_and_bound_counts() {
        let reqs = [
            Request::InspectPackage {
                paths: vec!["C:\\a.apk".into(), "C:\\b.apk".into()],
                locale: "he-IL".into(),
            },
            Request::InstallPackage { paths: vec![] },
            Request::UninstallPackage {
                package: "a.b".into(),
                keep_data: true,
            },
            Request::ListPackageInfo { locale: "".into() },
            Request::StartActivity {
                package: "a.b".into(),
                activity: "a.b.Main".into(),
            },
            Request::ClearPackageData {
                package: "a.b".into(),
                cache_only: true,
            },
            Request::StartWithWindow {
                package: "a.b".into(),
                activity: "".into(),
                starting_window: 0x1234_5678_9abc,
            },
            Request::ClickNotification {
                package: "a.b".into(),
                id: -42,
                tag: "chat \u{5d0};".into(),
            },
            Request::PressNotificationAction {
                package: "a.b".into(),
                id: -42,
                tag: "chat".into(),
                index: 255,
                key: 0xFFFF_0001,
                text: "yes \u{5d0}\n".into(),
            },
            Request::OpenShortcut {
                package: "a.b".into(),
                id: "chat \u{5d0}".into(),
            },
            Request::WaitTaskWindow {
                package: "a.b".into(),
                timeout_ms: 2500,
            },
        ];
        for r in reqs {
            assert_eq!(Request::decode(&r.encode(3)), Ok((3, r)));
        }
        for state in [
            TaskWindowState::Pending,
            TaskWindowState::Shown,
            TaskWindowState::Gone,
        ] {
            let r = Response::TaskWindow { state };
            assert_eq!(Response::decode(&r.encode(5)), Ok((5, r)));
        }
        let infos = Response::PackageInfos {
            packages: vec![PackageInfo {
                package: "a.b".into(),
                launcher_activities: vec!["a.b.Main".into()],
                ..Default::default()
            }],
        };
        assert_eq!(Response::decode(&infos.encode(4)), Ok((4, infos)));
        let mut bytes = Response::PackageInfos { packages: vec![] }.encode(1);
        bytes[HEADER_LEN..HEADER_LEN + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(Response::decode(&bytes), Err(DecodeError::Truncated));
        let mut bytes = Request::InstallPackage { paths: vec![] }.encode(1);
        bytes[HEADER_LEN..HEADER_LEN + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(Request::decode(&bytes), Err(DecodeError::Truncated));
        for c in 1..=20u16 {
            assert_eq!(ErrorCode::from_u16(c).to_u16(), c);
        }
        assert_eq!(CompileStatus::from_u8(9), CompileStatus::Other(9));
    }

    #[test]
    fn requests_round_trip() {
        for (i, req) in all_requests().into_iter().enumerate() {
            let bytes = req.encode(i as u32 + 10);
            assert_eq!(Request::decode(&bytes), Ok((i as u32 + 10, req)));
        }
    }

    #[test]
    fn responses_round_trip() {
        for (i, resp) in all_responses().into_iter().enumerate() {
            let bytes = resp.encode(i as u32);
            assert_eq!(Response::decode(&bytes), Ok((i as u32, resp)));
        }
    }

    #[test]
    fn exact_wire_layout() {
        let bytes = Request::StartPackage {
            package: "a.b".into(),
        }
        .encode(0x0102_0304);
        assert_eq!(
            bytes,
            [1, 0, 3, 0, 4, 3, 2, 1, 3, 0, b'a', b'.', b'b'],
            "version, kind, id, string length, string"
        );
        let mut framed = Vec::new();
        write_frame(&mut framed, &bytes).unwrap();
        assert_eq!(&framed[..4], &(bytes.len() as u32).to_le_bytes());
    }

    #[test]
    fn rejects_other_version_and_kinds() {
        let mut bytes = Request::Ping.encode(5);
        bytes[0] = 2;
        assert_eq!(
            Request::decode(&bytes),
            Err(DecodeError::UnsupportedVersion(2))
        );
        assert_eq!(decode_header(&bytes).unwrap().id, 5);
        // A response kind is not a request.
        let pong = Response::Pong { protocol: 1 }.encode(1);
        assert_eq!(
            Request::decode(&pong),
            Err(DecodeError::UnknownKind(0x8001))
        );
        assert_eq!(
            Response::decode(&Request::Ping.encode(1)),
            Err(DecodeError::UnknownKind(1))
        );
    }

    #[test]
    fn rejects_trailing_and_truncated() {
        let mut bytes = Request::Ping.encode(1);
        bytes.push(0);
        assert_eq!(Request::decode(&bytes), Err(DecodeError::TrailingBytes));
        let bytes = Request::StartPackage {
            package: "com.example".into(),
        }
        .encode(1);
        for cut in 0..bytes.len() {
            assert!(Request::decode(&bytes[..cut]).is_err(), "cut at {cut}");
        }
        let mut bad_bool = Response::Started {
            pid: 1,
            already_running: false,
        }
        .encode(1);
        *bad_bool.last_mut().unwrap() = 2;
        assert_eq!(
            Response::decode(&bad_bool),
            Err(DecodeError::InvalidBool(2))
        );
    }

    #[test]
    fn huge_package_count_is_rejected_without_allocating() {
        let mut bytes = Response::Packages { packages: vec![] }.encode(1);
        bytes[HEADER_LEN..HEADER_LEN + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(Response::decode(&bytes), Err(DecodeError::Truncated));
    }

    #[test]
    fn arbitrary_bytes_never_panic() {
        // A small deterministic generator (xorshift) stands in for a fuzzer.
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        for _ in 0..20_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let len = (x % 40) as usize;
            let mut buf = Vec::with_capacity(len);
            let mut y = x;
            for _ in 0..len {
                y = y.wrapping_mul(6364136223846793005).wrapping_add(1);
                buf.push((y >> 56) as u8);
            }
            if len >= 2 {
                buf[0] = 1;
                buf[1] = 0;
            }
            let _ = Request::decode(&buf);
            let _ = Response::decode(&buf);
        }
    }

    #[test]
    fn frames_round_trip_and_bounds() {
        let payload = Request::ListPackages.encode(9);
        let mut wire = Vec::new();
        write_frame(&mut wire, &payload).unwrap();
        write_frame(&mut wire, &payload).unwrap();
        let mut r = &wire[..];
        assert_eq!(read_frame(&mut r).unwrap().unwrap(), payload);
        assert_eq!(read_frame(&mut r).unwrap().unwrap(), payload);
        assert!(read_frame(&mut r).unwrap().is_none());

        let too_big = ((MAX_FRAME + 1) as u32).to_le_bytes();
        assert!(read_frame(&mut &too_big[..]).is_err());
        let too_small = 3u32.to_le_bytes();
        assert!(read_frame(&mut &too_small[..]).is_err());
        assert!(read_frame(&mut &[1u8, 0][..]).is_err(), "cut in the prefix");
        assert!(write_frame(&mut Vec::new(), &[0u8; 3]).is_err());
    }

    #[test]
    fn package_names() {
        for ok in ["com.example", "a.b", "com.example.app_2", "A.B9"] {
            assert!(is_valid_package_name(ok), "{ok}");
        }
        for bad in [
            "",
            "com",
            "com.",
            ".com",
            "com..x",
            "com.9x",
            "com.ex-ample",
            "com.ex ample",
            "com.\u{5d0}",
            "..",
            "c:\\x.y",
            "a.b/../c.d",
        ] {
            assert!(!is_valid_package_name(bad), "{bad}");
        }
        let long = format!("a.{}", "b".repeat(MAX_PACKAGE_NAME));
        assert!(!is_valid_package_name(&long));
    }
}
