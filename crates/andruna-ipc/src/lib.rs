//! `andruna-ipc`: the named-pipe protocol between clients (andruna-launch,
//! later the manager) and andruna-sysd.
//!
//! [architecture](../../docs/spec/02-architecture.md#ipc) puts a minimal
//! named-pipe protocol between the launcher and sysd. This crate holds both
//! halves of it so they cannot drift apart:
//!
//! - [`proto`]: versioned, length-prefixed messages and their encoding.
//! - [`account`]: the account manager's requests on the broker channel
//!   (ADR 0181).
//! - [`media`]: the shared storage of all apps, on the broker and the host
//!   channel (ADR 0255);
//! - [`contacts`]: the contacts provider's requests on the broker channel
//!   (ADR 0231).
//! - [`host`]: the channel between sysd and an app host process
//!   (inherited anonymous pipes).
//! - [`pipe`]: endpoint names, the pipe's security descriptor, the server
//!   listener used by sysd and the client used by the launcher.
//! - [`drive`]: the background driver's control channel (ADR 0164).
//! - [`speech`]: the text to speech requests on the broker channel (ADR
//!   0239).
//! - [`window`]: the window channel of an app-owned window (ADR 0172).
//! - `sys`: the Windows API wrappers; all `unsafe` code of the crate.
//!
//! See README.md for the message list.

pub mod accessibility;
pub mod account;
pub mod broker;
pub mod contacts;
pub mod drive;
pub mod host;
pub mod media;
pub mod passwords;
pub mod pipe;
pub mod proto;
pub mod speech;
mod sys;
pub mod window;

pub use pipe::{
    Client, Connection, DEFAULT_INSTANCE, Endpoint, Error, PipeListener, PipeSecurity, Waker,
};
pub use proto::{
    AccountAccessDialog, AccountApp, AccountEntry, AccountsDialog, AccountsRequest,
    AccountsResponse, AppLink, CameraSourceDialog, ChooserDialog, ChooserTarget, CompileStatus,
    CrashDialog, Dialog, DialogBody, ErrorCode, Event, EventKind, FilePickerDialog,
    FrameImageDialog, InstallDialog, InstallFailedDialog, InstallOutcome, InstallProgress,
    InstallSetDialog, InstallStage, LinkApp, LinkState, LocationUses, MAX_NOTIFICATION_ACTIONS,
    MAX_REPLY, ManualLocation, MediaRequestDialog, MissingFunction, Notification,
    NotificationAction, PROTOCOL_VERSION, PackageDetails, PackageInfo, PasswordApp, PasswordOwner,
    PasswordsRequest, PasswordsResponse, PermissionDialog, PermissionSetting, PermissionState,
    PickedDocument, PickerMode, Progress, Request, Response, RunState, RunningApp,
    SavePasswordDialog, SavedSignIn, SignInOfferDialog, SiteLink, SiteState, Status,
    TakePictureDialog, TaskWindowState, UninstallDialog, WifiJoinDialog, WifiNetwork,
    WindowsLocation, choice, is_valid_activity_name, is_valid_package_name,
};
pub use proto::{AdapterInfo, AppNetworkState, ProxyKind, ProxyMode};
pub use proto::{
    BackupKeys, BackupProgress, BackupRequest, BackupResponse, BackupStage, MAX_BACKUP_PASSWORD,
    MIN_BACKUP_PASSWORD,
};
pub use sys::{Sid, process_is_app_container};

/// The name of an enum's variant, for a log that must not have what the
/// message holds (typed text, names, pictures).
pub fn variant(m: &impl std::fmt::Debug) -> String {
    let all = format!("{m:?}");
    let end = all
        .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .unwrap_or(all.len());
    all[..end].to_string()
}
