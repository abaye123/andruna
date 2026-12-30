//! Messages of the kinds 0x0020..=0x002F: system dialogs that the
//! manager shows for sysd (ADR 0069, ADR 0070).
//!
//! sysd keeps a queue of dialogs. The manager long-polls it with
//! [`Request::WaitDialog`](super::Request::WaitDialog) on a connection of
//! its own and so claims the next dialog; it reports when the dialog is
//! on screen ([`Request::DialogShown`](super::Request::DialogShown)) and
//! the user's choice ([`Request::FinishDialog`](super::Request::FinishDialog)).
//! A dialog is
//!
//! ```text
//! u64 id
//! str package
//! str label      (in the locale of the WaitDialog request)
//! str icon PNG   (empty when the package has none)
//! u16 dialog type
//! u32 body length
//! ...  body
//! ```
//!
//! so a manager that does not know a type can skip it and answer
//! [`choice::DISMISSED`].
//!
//! A file picker (type 3) is answered with the paths the user chose
//! ([`Request::FinishPicker`](super::Request::FinishPicker)) or
//! dismissed with [`Request::FinishDialog`](super::Request::FinishDialog)
//! and [`choice::DISMISSED`]. The manager shows the Windows file dialog
//! outside the app's container; sysd grants the app the chosen files
//! (ADR 0074).
//!
//! A camera source question (type 4, ADR 0175) asks whether an app that
//! opens one of the PC's cameras gets the camera or an image file the
//! user chooses; sysd shows a file picker after "Choose an image".
//!
//! A chooser (type 5, ADR 0187) asks which app takes what an app opens or
//! shares.
//!
//! A sign-in offer (type 6, ADR 0208) is the list under a sign-in field of
//! an app: user names only, at a place on the screen sysd worked out from
//! the app's window. It is a window that does not take the foreground or
//! the keyboard. A question to save a sign-in (type 7) follows a form. Both
//! carry user names: their `Debug` does not show them.
//!
//! An install (type 8, ADR 0211) asks whether the app the dialog is for
//! may install or update another app; an uninstall (type 9) whether it may
//! remove one. The dialog's own package, label and icon are the requesting
//! app's. A failed install (type 10) tells the user that an install the
//! app asked for by intent did not happen, as Android's "App not
//! installed" does.

use std::fmt;

use super::location::WindowsLocation;
use super::{DecodeError, Reader, Writer};

mod dialog_type {
    pub const PERMISSION: u16 = 1;
    pub const CRASH: u16 = 2;
    pub const FILE_PICKER: u16 = 3;
    pub const CAMERA_SOURCE: u16 = 4;
    pub const CHOOSER: u16 = 5;
    pub const SIGN_IN_OFFER: u16 = 6;
    pub const SAVE_PASSWORD: u16 = 7;
    pub const INSTALL: u16 = 8;
    pub const UNINSTALL: u16 = 9;
    pub const INSTALL_FAILED: u16 = 10;
    pub const ACCOUNTS: u16 = 11;
    pub const TAKE_PICTURE: u16 = 12;
    pub const ACCOUNT_ACCESS: u16 = 13;
    pub const FRAME_IMAGE: u16 = 14;
    pub const MEDIA_REQUEST: u16 = 15;
    pub const INSTALL_SET: u16 = 16;
    pub const WIFI_JOIN: u16 = 17;
}

/// The user's choice in a dialog, by dialog type. 0 is always "closed
/// without a choice".
pub mod choice {
    /// The dialog was closed without a choice (Escape, the close button)
    /// or the manager could not show it.
    pub const DISMISSED: u16 = 0;
    /// Permission: allow ("Allow", or "While using the app" when
    /// [`PermissionDialog::one_time`] is offered).
    pub const ALLOW: u16 = 1;
    /// Permission: "Only this time" (offered only with
    /// [`PermissionDialog::one_time`]).
    pub const ALLOW_ONCE: u16 = 2;
    /// Permission: "Don't allow".
    pub const DENY: u16 = 3;
    /// Crash: "Close".
    pub const CRASH_CLOSE: u16 = 1;
    /// Crash: "Open again" (the manager opens the app).
    pub const CRASH_OPEN_AGAIN: u16 = 2;
    /// Crash: "Report a problem" (the manager opens diagnostics).
    pub const CRASH_REPORT: u16 = 3;
    /// File picker: the user chose files or a folder; only through
    /// `FinishPicker`, which carries the paths.
    pub const PICKED: u16 = 1;
    /// Camera source: "Use the camera" (ADR 0175).
    pub const CAMERA_USE: u16 = 1;
    /// Camera source: "Choose an image"; sysd then shows a file picker.
    pub const CAMERA_CHOOSE_IMAGE: u16 = 2;
    /// Take a picture (ADR 0240): the picture was written; only through
    /// `FinishPicker`, with its path.
    pub const PICTURE_TAKEN: u16 = 1;
    /// Take a picture: "Choose an image"; sysd then shows a file picker.
    pub const PICTURE_CHOOSE_IMAGE: u16 = 2;
    /// Chooser: added to the target's number for "Always".
    pub const CHOOSER_ALWAYS: u16 = 0x8000;

    /// Save password: "Save" or "Update".
    pub const PASSWORD_SAVE: u16 = 1;
    /// Save password: "Never for this app". Closing it is "Not now".
    pub const PASSWORD_NEVER: u16 = 2;

    /// Install (ADR 0211): "Install". Closing it is "Cancel".
    pub const INSTALL: u16 = 1;
    /// Install, with [`InstallDialog::newer_data_version_code`] and only
    /// then: delete the kept data and install.
    pub const INSTALL_DELETING_DATA: u16 = 2;
    /// Uninstall (ADR 0211): "Uninstall". Closing it is "Cancel".
    pub const UNINSTALL: u16 = 1;

    /// Sign-in offer: the user name `index` (its number is one more).
    pub fn sign_in(index: u16) -> u16 {
        index + 1
    }

    /// Accounts: the account `index` (its number is one more).
    pub fn account(index: u16) -> u16 {
        index + 1
    }

    /// Wi-Fi: the network `index` (its number is one more).
    pub fn wifi_network(index: u16) -> u16 {
        index + 1
    }

    /// Chooser: the target `index` (its number is one more).
    pub fn chooser_target(index: u16) -> u16 {
        index + 1
    }
}

/// What a file picker asks for (Android's Storage Access Framework
/// intents).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickerMode {
    /// `ACTION_OPEN_DOCUMENT` (and `ACTION_GET_CONTENT`): existing files.
    Open,
    /// `ACTION_CREATE_DOCUMENT`: a new file, named by the user.
    Create,
    /// `ACTION_OPEN_DOCUMENT_TREE`: a folder.
    OpenTree,
    /// A mode this version does not know.
    Unknown(u8),
}

impl PickerMode {
    pub fn to_u8(self) -> u8 {
        match self {
            Self::Open => 1,
            Self::Create => 2,
            Self::OpenTree => 3,
            Self::Unknown(v) => v,
        }
    }

    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Open,
            2 => Self::Create,
            3 => Self::OpenTree,
            v => Self::Unknown(v),
        }
    }
}

/// A file picker for an app (type 3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilePickerDialog {
    pub mode: PickerMode,
    /// The MIME types the app accepts (`Intent.getType` and
    /// `EXTRA_MIME_TYPES`), for example `image/*`; empty: any.
    pub mime_types: Vec<String>,
    /// The Windows filter patterns sysd derived from `mime_types`, for
    /// example `*.png`; empty: all files.
    pub patterns: Vec<String>,
    /// `EXTRA_ALLOW_MULTIPLE` (open only).
    pub multiple: bool,
    /// The file name the app suggests (`EXTRA_TITLE`, create only).
    pub suggested_name: String,
    /// The folder the dialog starts in (a Windows path); empty: the
    /// dialog's own choice.
    pub initial_dir: String,
}

impl FilePickerDialog {
    /// Whether `n` chosen paths are an answer to this picker.
    pub fn accepts_count(&self, n: usize) -> bool {
        match self.mode {
            PickerMode::Open => n == 1 || (n > 1 && self.multiple),
            PickerMode::Create | PickerMode::OpenTree => n == 1,
            PickerMode::Unknown(_) => false,
        }
    }
}

/// A runtime permission request (Android's `requestPermissions`): one
/// permission group, as the platform asks for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionDialog {
    /// The group, for example `android.permission-group.CAMERA`; the
    /// manager words the question by it.
    pub group: String,
    /// The permissions of the group the app asked for, for example
    /// `android.permission.CAMERA`.
    pub permissions: Vec<String>,
    /// Offer "While using the app", "Only this time" and "Don't allow"
    /// (camera, microphone, location) instead of "Allow" and "Don't
    /// allow".
    pub one_time: bool,
    /// For the location group: what Windows can tell about the PC's
    /// position. When it has none ([`WindowsLocation::offers_manual`]),
    /// the dialog says so and offers to choose a location by hand
    /// (ADR 0136). For the contacts group, [`WindowsLocation::Off`] when
    /// Windows' privacy settings turn contacts off (ADR 0231), else
    /// [`WindowsLocation::Unknown`], as for the other groups.
    pub windows_location: WindowsLocation,
}

/// An app process that ended abnormally (P-23), ended itself at once
/// (`closed`), or was not started (`not_opened`; ADR 0190).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrashDialog {
    pub pid: u32,
    pub exit_code: u32,
    /// The runtime's report (for example the uncaught exception); empty
    /// when the process ended without one.
    pub reason: String,
    /// The app ended itself, and the user saw little or nothing of it: not
    /// a crash, and not to be called one. Written only when set; older
    /// encoders do not know it.
    pub closed: bool,
    /// For a report about it: the app's version, ABI and splits, the whole
    /// exception with its causes, the native stack, the memory state. Not
    /// shown in the dialog itself. Written only when there is any, like
    /// `closed`.
    pub details: String,
    /// The app was not started: the system server refused it or its process
    /// never got to run the app. Set together with `closed`. Written only
    /// when set, after the two before it.
    pub not_opened: bool,
}

/// The question when an app opens one of the PC's cameras while the user
/// allows an image in place of a camera (type 4, ADR 0175): "<App> wants
/// to use the camera." Answered with [`choice::CAMERA_USE`],
/// [`choice::CAMERA_CHOOSE_IMAGE`] or [`choice::DISMISSED`] (Cancel).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CameraSourceDialog {
    /// The name of the camera the app opened, as Windows names it.
    pub camera: String,
}

/// One app a [`ChooserDialog`] offers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChooserTarget {
    /// Empty for Windows' own handler.
    pub package: String,
    pub activity: String,
    /// The app's label in the requested locale, or the name of Windows'
    /// handler.
    pub label: String,
    /// What the app calls this activity; empty when it is the label.
    pub detail: String,
    /// The app's icon (a PNG); empty when it has none.
    pub icon_png: String,
}

/// Which app takes what the app opens or shares (type 5, ADR 0187).
/// Answered with [`choice::chooser_target`], with
/// [`choice::CHOOSER_ALWAYS`] added to keep the answer, or
/// [`choice::DISMISSED`]. Without targets the dialog says that no app can
/// do it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChooserDialog {
    /// The app's own title; empty: the manager's.
    pub title: String,
    pub targets: Vec<ChooserTarget>,
    /// Offer "Always" (not for Windows' handler).
    pub offer_always: bool,
}

impl ChooserDialog {
    /// The target `c` names, and whether it is to be kept.
    pub fn chosen(&self, c: u16) -> Option<(usize, bool)> {
        let always = c & choice::CHOOSER_ALWAYS != 0;
        let i = usize::from(c & !choice::CHOOSER_ALWAYS).checked_sub(1)?;
        let t = self.targets.get(i)?;
        (!always || (self.offer_always && !t.package.is_empty())).then_some((i, always))
    }
}

/// The saved sign-ins of an app, under one of its fields (type 6, ADR
/// 0208). Answered with [`choice::sign_in`] or [`choice::DISMISSED`].
#[derive(Clone, PartialEq, Eq)]
pub struct SignInOfferDialog {
    /// Where the list goes, in physical pixels of the screen.
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
    /// The field is laid out from right to left.
    pub rtl: bool,
    /// One per sign-in, in the order offered; one may be empty (a password
    /// saved without a user name).
    pub users: Vec<String>,
}

impl fmt::Debug for SignInOfferDialog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SignInOfferDialog")
            .field("left", &self.left)
            .field("top", &self.top)
            .field("width", &self.width)
            .field("height", &self.height)
            .finish_non_exhaustive()
    }
}

/// Whether to save what the user signed in with (type 7, ADR 0208).
/// Answered with [`choice::PASSWORD_SAVE`], [`choice::PASSWORD_NEVER`] or
/// [`choice::DISMISSED`] ("Not now").
#[derive(Clone, PartialEq, Eq)]
pub struct SavePasswordDialog {
    /// Empty when the form had no user name.
    pub user: String,
    /// The app has a sign-in with this user name and another password.
    pub update: bool,
}

impl fmt::Debug for SavePasswordDialog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SavePasswordDialog")
            .field("update", &self.update)
            .finish_non_exhaustive()
    }
}

/// Whether the requesting app may install or update an app (type 8, ADR
/// 0211). Answered with [`choice::INSTALL`] or [`choice::DISMISSED`]
/// ("Cancel").
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InstallDialog {
    /// The package to install.
    pub package: String,
    /// Its label in the first of the user's languages.
    pub label: String,
    /// A 256 x 256 PNG of its icon; empty when it has none.
    pub icon_png: String,
    pub version_name: String,
    pub version_code: u64,
    /// The installed version's, for an update; empty and 0 for a new app.
    pub installed_version_name: String,
    pub installed_version_code: u64,
    /// The permissions the package requests.
    pub permissions: Vec<String>,
    /// Of those, the ones the installed version does not request (an
    /// update only).
    pub new_permissions: Vec<String>,
    /// The version code and name of the data the user kept of the package,
    /// when it is newer than this version (0 and empty otherwise). The
    /// answers are then [`choice::INSTALL_DELETING_DATA`] and
    /// [`choice::DISMISSED`]. Never in an [`InstallSetDialog`].
    pub newer_data_version_code: u64,
    pub newer_data_version_name: String,
}

impl InstallDialog {
    pub fn is_update(&self) -> bool {
        self.installed_version_code != 0 || !self.installed_version_name.is_empty()
    }
}

/// Whether the requesting app may install or update several apps, all or
/// none of them (type 16, ADR 0211). Answered as [`InstallDialog`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InstallSetDialog {
    /// Every app that will be installed.
    pub apps: Vec<InstallDialog>,
}

/// Whether the requesting app may uninstall an app (type 9, ADR 0211).
/// Answered with [`choice::UNINSTALL`] or [`choice::DISMISSED`]
/// ("Cancel").
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UninstallDialog {
    pub package: String,
    pub label: String,
    /// Empty when it has none.
    pub icon_png: String,
}

/// An install the requesting app asked for by intent failed (type 10,
/// ADR 0211): a message with one answer, [`choice::DISMISSED`] ("OK").
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InstallFailedDialog {
    /// The app it was; empty when its APK could not be read.
    pub package: String,
    /// Empty when it is not known.
    pub label: String,
    /// Empty when it has none.
    pub icon_png: String,
    /// `PackageInstaller`'s public `STATUS_FAILURE_*` code, which says
    /// why (blocked, conflict, incompatible, invalid, storage, other).
    pub status: i32,
}

/// Which of the user's accounts the app gets (type 11, ADR 0238).
/// Answered with [`choice::account`] or [`choice::DISMISSED`].
#[derive(Clone, PartialEq, Eq)]
pub struct AccountsDialog {
    /// The accounts' names (e-mail addresses), in the order offered.
    pub names: Vec<String>,
    /// For each, the name of the app whose account it is; empty for a
    /// Google account.
    pub apps: Vec<String>,
}

/// Whether the app gets access to an account of another app (type 13, ADR
/// 0245). Answered with [`choice::ALLOW`], [`choice::DENY`] or
/// [`choice::DISMISSED`].
#[derive(Clone, PartialEq, Eq)]
pub struct AccountAccessDialog {
    pub account: String,
    /// The name of the app whose account it is.
    pub app: String,
}

impl fmt::Debug for AccountAccessDialog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccountAccessDialog")
            .field("app", &self.app)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for AccountsDialog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccountsDialog")
            .field("names", &self.names.len())
            .finish()
    }
}

/// Takes a picture for an app that asked the camera app for one (type 12,
/// ADR 0240). Answered with the picture's path (`FinishPicker`),
/// [`choice::PICTURE_CHOOSE_IMAGE`] or [`choice::DISMISSED`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TakePictureDialog {
    /// The folder the picture is written to, made for this dialog.
    pub folder: String,
    /// Whether the user may choose an image file instead (ADR 0175).
    pub image: bool,
}

/// Lets the user zoom, move and turn the image they chose in place of a
/// camera before the app gets it (type 14, ADR 0252). Answered with the
/// part of it they framed (`FinishPicker`, one text:
/// `<turns> <left> <top> <width> <height>`, clockwise quarters and then
/// 1/65536 of the turned image) or [`choice::DISMISSED`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameImageDialog {
    /// The image as a JPEG, upright, made for this dialog.
    pub path: String,
    /// The shape of what the app gets; 0 by 0: the image's own.
    pub width: u32,
    pub height: u32,
}

/// Whether the app may do something with files of other apps (type 15, ADR
/// 0255). Answered with [`choice::ALLOW`], [`choice::DENY`] or
/// [`choice::DISMISSED`].
#[derive(Clone, PartialEq, Eq)]
pub struct MediaRequestDialog {
    /// [`crate::media::MediaAction`] as a number.
    pub action: u8,
    /// How many files.
    pub count: u32,
    /// The names of the first ones.
    pub names: Vec<String>,
}

impl fmt::Debug for MediaRequestDialog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MediaRequestDialog")
            .field("action", &self.action)
            .field("count", &self.count)
            .finish_non_exhaustive()
    }
}

/// One network a [`WifiJoinDialog`] offers.
#[derive(Clone, PartialEq, Eq)]
pub struct WifiNetwork {
    /// Its name as text; comes from the air, so sysd took out what could
    /// change how the dialog reads.
    pub name: String,
    /// It has a password (or encrypts without one).
    pub secured: bool,
    /// 0 to 4 bars; [`WifiNetwork::NOT_HEARD`] when it was not heard.
    pub bars: u8,
}

impl WifiNetwork {
    pub const NOT_HEARD: u8 = 255;
}

/// Whether the PC joins a Wi-Fi network for the app (type 17, ADR 0267).
/// Answered with [`choice::wifi_network`] or [`choice::DISMISSED`].
#[derive(Clone, PartialEq, Eq)]
pub struct WifiJoinDialog {
    /// The strongest first; at least one.
    pub networks: Vec<WifiNetwork>,
    /// The adapter is on a network now, which the PC leaves meanwhile.
    pub leaves: bool,
}

impl fmt::Debug for WifiJoinDialog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WifiJoinDialog")
            .field("networks", &self.networks.len())
            .field("leaves", &self.leaves)
            .finish()
    }
}

/// What a dialog asks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DialogBody {
    /// Type 1.
    Permission(PermissionDialog),
    /// Type 2.
    Crash(CrashDialog),
    /// Type 3.
    FilePicker(FilePickerDialog),
    /// Type 4.
    CameraSource(CameraSourceDialog),
    /// Type 5.
    Chooser(ChooserDialog),
    /// Type 6.
    SignInOffer(SignInOfferDialog),
    /// Type 7.
    SavePassword(SavePasswordDialog),
    /// Type 8.
    Install(InstallDialog),
    /// Type 9.
    Uninstall(UninstallDialog),
    /// Type 10.
    InstallFailed(InstallFailedDialog),
    /// Type 11.
    Accounts(AccountsDialog),
    /// Type 12.
    TakePicture(TakePictureDialog),
    /// Type 13.
    AccountAccess(AccountAccessDialog),
    /// Type 14.
    FrameImage(FrameImageDialog),
    /// Type 15.
    MediaRequest(MediaRequestDialog),
    /// Type 16.
    InstallSet(InstallSetDialog),
    /// Type 17.
    WifiJoin(WifiJoinDialog),
    /// A type this version does not know; its body was skipped.
    Unknown(u16),
}

impl DialogBody {
    /// Whether `choice` is an answer this dialog can have.
    pub fn accepts(&self, c: u16) -> bool {
        match self {
            Self::Permission(p) => {
                matches!(c, choice::DISMISSED | choice::ALLOW | choice::DENY)
                    || (c == choice::ALLOW_ONCE && p.one_time)
            }
            Self::Crash(_) => c <= choice::CRASH_REPORT,
            // PICKED comes with paths (`FinishPicker`).
            Self::FilePicker(_) => c == choice::DISMISSED || c == choice::PICKED,
            Self::CameraSource(_) => matches!(
                c,
                choice::DISMISSED | choice::CAMERA_USE | choice::CAMERA_CHOOSE_IMAGE
            ),
            Self::Chooser(d) => c == choice::DISMISSED || d.chosen(c).is_some(),
            Self::SignInOffer(d) => usize::from(c) <= d.users.len(),
            Self::SavePassword(_) => matches!(
                c,
                choice::DISMISSED | choice::PASSWORD_SAVE | choice::PASSWORD_NEVER
            ),
            // Data that goes is told by its own answer, so one that did not
            // show it cannot give it.
            Self::Install(d) if d.newer_data_version_code != 0 => {
                matches!(c, choice::DISMISSED | choice::INSTALL_DELETING_DATA)
            }
            Self::Install(_) | Self::InstallSet(_) => {
                matches!(c, choice::DISMISSED | choice::INSTALL)
            }
            Self::Uninstall(_) => matches!(c, choice::DISMISSED | choice::UNINSTALL),
            Self::InstallFailed(_) => c == choice::DISMISSED,
            Self::Accounts(d) => usize::from(c) <= d.names.len(),
            Self::WifiJoin(d) => usize::from(c) <= d.networks.len(),
            Self::AccountAccess(_) | Self::MediaRequest(_) => {
                matches!(c, choice::DISMISSED | choice::ALLOW | choice::DENY)
            }
            // PICTURE_TAKEN comes with a path (`FinishPicker`).
            Self::TakePicture(d) => {
                c == choice::DISMISSED || (c == choice::PICTURE_CHOOSE_IMAGE && d.image)
            }
            // The part comes with `FinishPicker`.
            Self::FrameImage(_) => c == choice::DISMISSED,
            Self::Unknown(_) => c == choice::DISMISSED,
        }
    }
}

/// A dialog as the manager receives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dialog {
    /// Unique within a sysd instance.
    pub id: u64,
    pub package: String,
    /// The app's label in the requested locale (the package name when it
    /// has none).
    pub label: String,
    /// A 256 x 256 PNG of the app's icon; empty when it has none.
    pub icon_png: String,
    pub body: DialogBody,
}

fn write_install(w: &mut Writer, d: &InstallDialog) {
    w.str(&d.package);
    w.str(&d.label);
    w.str(&d.icon_png);
    w.str(&d.version_name);
    w.u64(d.version_code);
    w.str(&d.installed_version_name);
    w.u64(d.installed_version_code);
    w.strs(&d.permissions);
    w.strs(&d.new_permissions);
    w.u64(d.newer_data_version_code);
    w.str(&d.newer_data_version_name);
}

/// The least bytes [`write_install`] writes: six empty strings, two empty
/// lists and three numbers.
const INSTALL_MIN: usize = 6 * 2 + 2 * 4 + 3 * 8;

fn read_install(r: &mut Reader<'_>) -> Result<InstallDialog, DecodeError> {
    Ok(InstallDialog {
        package: r.str()?,
        label: r.str()?,
        icon_png: r.str()?,
        version_name: r.str()?,
        version_code: r.u64()?,
        installed_version_name: r.str()?,
        installed_version_code: r.u64()?,
        permissions: r.strs()?,
        new_permissions: r.strs()?,
        newer_data_version_code: r.u64()?,
        newer_data_version_name: r.str()?,
    })
}

pub(super) fn write_body(w: &mut Writer, b: &DialogBody) {
    let mut body = Writer(Vec::new());
    let ty = match b {
        DialogBody::Permission(p) => {
            body.str(&p.group);
            body.strs(&p.permissions);
            body.u8(u8::from(p.one_time));
            body.u8(p.windows_location.to_u8());
            dialog_type::PERMISSION
        }
        DialogBody::Crash(c) => {
            body.u32(c.pid);
            body.u32(c.exit_code);
            body.str(&c.reason);
            if c.closed || c.not_opened || !c.details.is_empty() {
                body.u8(c.closed.into());
            }
            if c.not_opened || !c.details.is_empty() {
                body.str(&c.details);
            }
            if c.not_opened {
                body.u8(1);
            }
            dialog_type::CRASH
        }
        DialogBody::FilePicker(f) => {
            body.u8(f.mode.to_u8());
            body.strs(&f.mime_types);
            body.strs(&f.patterns);
            body.u8(u8::from(f.multiple));
            body.str(&f.suggested_name);
            body.str(&f.initial_dir);
            dialog_type::FILE_PICKER
        }
        DialogBody::CameraSource(c) => {
            body.str(&c.camera);
            dialog_type::CAMERA_SOURCE
        }
        DialogBody::Chooser(c) => {
            body.str(&c.title);
            body.u8(u8::from(c.offer_always));
            body.u32(c.targets.len() as u32);
            for t in &c.targets {
                for s in [&t.package, &t.activity, &t.label, &t.detail, &t.icon_png] {
                    body.str(s);
                }
            }
            dialog_type::CHOOSER
        }
        DialogBody::SignInOffer(o) => {
            body.i32(o.left);
            body.i32(o.top);
            body.u32(o.width);
            body.u32(o.height);
            body.u8(u8::from(o.rtl));
            body.strs(&o.users);
            dialog_type::SIGN_IN_OFFER
        }
        DialogBody::SavePassword(s) => {
            body.str(&s.user);
            body.u8(u8::from(s.update));
            dialog_type::SAVE_PASSWORD
        }
        DialogBody::Install(d) => {
            write_install(&mut body, d);
            dialog_type::INSTALL
        }
        DialogBody::InstallSet(d) => {
            body.u32(d.apps.len() as u32);
            for a in &d.apps {
                write_install(&mut body, a);
            }
            dialog_type::INSTALL_SET
        }
        DialogBody::Uninstall(d) => {
            body.str(&d.package);
            body.str(&d.label);
            body.str(&d.icon_png);
            dialog_type::UNINSTALL
        }
        DialogBody::InstallFailed(d) => {
            body.str(&d.package);
            body.str(&d.label);
            body.str(&d.icon_png);
            body.u32(d.status as u32);
            dialog_type::INSTALL_FAILED
        }
        DialogBody::Accounts(d) => {
            body.strs(&d.names);
            body.strs(&d.apps);
            dialog_type::ACCOUNTS
        }
        DialogBody::WifiJoin(d) => {
            body.u32(d.networks.len() as u32);
            for n in &d.networks {
                body.str(&n.name);
                body.u8(u8::from(n.secured));
                body.u8(n.bars);
            }
            body.u8(u8::from(d.leaves));
            dialog_type::WIFI_JOIN
        }
        DialogBody::AccountAccess(d) => {
            body.str(&d.account);
            body.str(&d.app);
            dialog_type::ACCOUNT_ACCESS
        }
        DialogBody::MediaRequest(d) => {
            body.u8(d.action);
            body.u32(d.count);
            body.strs(&d.names);
            dialog_type::MEDIA_REQUEST
        }
        DialogBody::TakePicture(d) => {
            body.str(&d.folder);
            body.u8(u8::from(d.image));
            dialog_type::TAKE_PICTURE
        }
        DialogBody::FrameImage(d) => {
            body.str(&d.path);
            body.u32(d.width);
            body.u32(d.height);
            dialog_type::FRAME_IMAGE
        }
        // Never produced by a server; written with an empty body.
        DialogBody::Unknown(t) => *t,
    };
    w.u16(ty);
    w.u32(body.0.len() as u32);
    w.0.extend_from_slice(&body.0);
}

pub(super) fn read_body(r: &mut Reader<'_>) -> Result<DialogBody, DecodeError> {
    let ty = r.u16()?;
    let len = r.u32()? as usize;
    let mut b = Reader(r.take(len)?);
    let body = match ty {
        dialog_type::PERMISSION => DialogBody::Permission(PermissionDialog {
            group: b.str()?,
            permissions: b.strs()?,
            one_time: b.bool()?,
            windows_location: WindowsLocation::from_u8(b.u8()?),
        }),
        dialog_type::CRASH => DialogBody::Crash(CrashDialog {
            pid: b.u32()?,
            exit_code: b.u32()?,
            reason: b.str()?,
            closed: !b.0.is_empty() && b.bool()?,
            details: if b.0.is_empty() {
                String::new()
            } else {
                b.str()?
            },
            not_opened: !b.0.is_empty() && b.bool()?,
        }),
        dialog_type::FILE_PICKER => DialogBody::FilePicker(FilePickerDialog {
            mode: PickerMode::from_u8(b.u8()?),
            mime_types: b.strs()?,
            patterns: b.strs()?,
            multiple: b.bool()?,
            suggested_name: b.str()?,
            initial_dir: b.str()?,
        }),
        dialog_type::CAMERA_SOURCE => {
            DialogBody::CameraSource(CameraSourceDialog { camera: b.str()? })
        }
        dialog_type::CHOOSER => {
            let title = b.str()?;
            let offer_always = b.bool()?;
            let n = b.count(10)?;
            let mut targets = Vec::with_capacity(n);
            for _ in 0..n {
                targets.push(ChooserTarget {
                    package: b.str()?,
                    activity: b.str()?,
                    label: b.str()?,
                    detail: b.str()?,
                    icon_png: b.str()?,
                });
            }
            DialogBody::Chooser(ChooserDialog {
                title,
                targets,
                offer_always,
            })
        }
        dialog_type::ACCOUNTS => DialogBody::Accounts(AccountsDialog {
            names: b.strs()?,
            apps: b.strs()?,
        }),
        dialog_type::WIFI_JOIN => {
            let n = b.count(6)?;
            let mut networks = Vec::with_capacity(n);
            for _ in 0..n {
                networks.push(WifiNetwork {
                    name: b.str()?,
                    secured: b.bool()?,
                    bars: b.u8()?,
                });
            }
            DialogBody::WifiJoin(WifiJoinDialog {
                networks,
                leaves: b.bool()?,
            })
        }
        dialog_type::ACCOUNT_ACCESS => DialogBody::AccountAccess(AccountAccessDialog {
            account: b.str()?,
            app: b.str()?,
        }),
        dialog_type::MEDIA_REQUEST => DialogBody::MediaRequest(MediaRequestDialog {
            action: b.u8()?,
            count: b.u32()?,
            names: b.strs()?,
        }),
        dialog_type::TAKE_PICTURE => DialogBody::TakePicture(TakePictureDialog {
            folder: b.str()?,
            image: b.bool()?,
        }),
        dialog_type::FRAME_IMAGE => DialogBody::FrameImage(FrameImageDialog {
            path: b.str()?,
            width: b.u32()?,
            height: b.u32()?,
        }),
        dialog_type::SIGN_IN_OFFER => DialogBody::SignInOffer(SignInOfferDialog {
            left: b.i32()?,
            top: b.i32()?,
            width: b.u32()?,
            height: b.u32()?,
            rtl: b.bool()?,
            users: b.strs()?,
        }),
        dialog_type::SAVE_PASSWORD => DialogBody::SavePassword(SavePasswordDialog {
            user: b.str()?,
            update: b.bool()?,
        }),
        dialog_type::INSTALL => DialogBody::Install(read_install(&mut b)?),
        dialog_type::INSTALL_SET => {
            let n = b.count(INSTALL_MIN)?;
            DialogBody::InstallSet(InstallSetDialog {
                apps: (0..n)
                    .map(|_| read_install(&mut b))
                    .collect::<Result<_, _>>()?,
            })
        }
        dialog_type::UNINSTALL => DialogBody::Uninstall(UninstallDialog {
            package: b.str()?,
            label: b.str()?,
            icon_png: b.str()?,
        }),
        dialog_type::INSTALL_FAILED => DialogBody::InstallFailed(InstallFailedDialog {
            package: b.str()?,
            label: b.str()?,
            icon_png: b.str()?,
            status: b.u32()? as i32,
        }),
        t => {
            b.0 = &[];
            DialogBody::Unknown(t)
        }
    };
    b.end()?;
    Ok(body)
}

pub(super) fn write_dialog(w: &mut Writer, d: &Dialog) {
    w.u64(d.id);
    w.str(&d.package);
    w.str(&d.label);
    w.str(&d.icon_png);
    write_body(w, &d.body);
}

pub(super) fn read_dialog(r: &mut Reader<'_>) -> Result<Dialog, DecodeError> {
    Ok(Dialog {
        id: r.u64()?,
        package: r.str()?,
        label: r.str()?,
        icon_png: r.str()?,
        body: read_body(r)?,
    })
}

/// A document sysd granted to the app after a file picker, as
/// [`Response::PickResult`](super::Response::PickResult) reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickedDocument {
    /// `content://org.andruna.documents/...`, the URI the app receives.
    pub uri: String,
    pub display_name: String,
    /// `vnd.android.document/directory` for a folder.
    pub mime_type: String,
    /// Bytes; 0 for a folder or a new file.
    pub size: u64,
}

pub(super) fn write_documents(w: &mut Writer, docs: &[PickedDocument]) {
    w.u32(docs.len() as u32);
    for d in docs {
        w.str(&d.uri);
        w.str(&d.display_name);
        w.str(&d.mime_type);
        w.u64(d.size);
    }
}

pub(super) fn read_documents(r: &mut Reader<'_>) -> Result<Vec<PickedDocument>, DecodeError> {
    let n = r.count(14)?;
    let mut v = Vec::with_capacity(n);
    for _ in 0..n {
        v.push(PickedDocument {
            uri: r.str()?,
            display_name: r.str()?,
            mime_type: r.str()?,
            size: r.u64()?,
        });
    }
    Ok(v)
}

pub(super) fn write_ids(w: &mut Writer, ids: &[u64]) {
    w.u32(ids.len() as u32);
    for id in ids {
        w.u64(*id);
    }
}

pub(super) fn read_ids(r: &mut Reader<'_>) -> Result<Vec<u64>, DecodeError> {
    let n = r.count(8)?;
    let mut v = Vec::with_capacity(n);
    for _ in 0..n {
        v.push(r.u64()?);
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::super::{Request, Response};
    use super::*;

    fn camera() -> DialogBody {
        DialogBody::Permission(PermissionDialog {
            group: "android.permission-group.CAMERA".into(),
            permissions: vec!["android.permission.CAMERA".into()],
            one_time: true,
            windows_location: WindowsLocation::Unknown,
        })
    }

    fn picker() -> DialogBody {
        DialogBody::FilePicker(FilePickerDialog {
            mode: PickerMode::Open,
            mime_types: vec!["text/plain".into()],
            patterns: vec!["*.txt".into()],
            multiple: true,
            suggested_name: String::new(),
            initial_dir: r"C:\Users\u\Documents".into(),
        })
    }

    #[test]
    fn picker_answers() {
        let DialogBody::FilePicker(mut f) = picker() else {
            unreachable!()
        };
        assert!(f.accepts_count(3));
        assert!(!f.accepts_count(0));
        f.multiple = false;
        assert!(!f.accepts_count(2));
        f.mode = PickerMode::OpenTree;
        assert!(f.accepts_count(1));
        f.mode = PickerMode::Unknown(9);
        assert!(!f.accepts_count(1));
        assert_eq!(PickerMode::from_u8(9), PickerMode::Unknown(9));
        let b = DialogBody::FilePicker(f);
        assert!(b.accepts(choice::PICKED));
        assert!(!b.accepts(2));
    }

    #[test]
    fn round_trips() {
        let reqs = [
            Request::WaitDialog {
                locale: "he-IL".into(),
                timeout_ms: 25_000,
            },
            Request::DialogShown { id: 7 },
            Request::FinishDialog {
                id: 7,
                choice: choice::ALLOW_ONCE,
            },
            Request::RequestDialog {
                package: "com.example.cam".into(),
                body: camera(),
                timeout_ms: 60_000,
            },
            Request::RequestDialog {
                package: "com.example.notes".into(),
                body: picker(),
                timeout_ms: 60_000,
            },
            Request::FinishPicker {
                id: 7,
                paths: vec!["C:\\Users\\u\\\u{5de}\u{5e1}\u{5de}\u{5da}.txt".into()],
            },
        ];
        for r in reqs {
            assert_eq!(Request::decode(&r.encode(3)).unwrap(), (3, r));
        }
        let resps = [
            Response::Dialogs {
                cancelled: vec![1, 2],
                dialog: Some(Dialog {
                    id: 3,
                    package: "com.example.cam".into(),
                    label: "\u{5de}\u{5e6}\u{5dc}\u{5de}\u{5d4}".into(),
                    icon_png: r"C:\x\icon.png".into(),
                    body: camera(),
                }),
            },
            Response::Dialogs {
                cancelled: vec![],
                dialog: None,
            },
            Response::DialogShownNoted,
            Response::DialogFinished,
            Response::DialogResult {
                choice: choice::DENY,
                shown_us: 41_250,
            },
            Response::PickResult {
                shown_us: 12,
                documents: vec![PickedDocument {
                    uri: "content://org.andruna.documents/document/ab".into(),
                    display_name: "a.txt".into(),
                    mime_type: "text/plain".into(),
                    size: 3,
                }],
            },
        ];
        for r in resps {
            assert_eq!(Response::decode(&r.encode(9)).unwrap(), (9, r));
        }
    }

    #[test]
    fn unknown_dialog_types_are_skipped() {
        let mut w = Writer(Vec::new());
        w.u16(77);
        w.u32(3);
        w.0.extend_from_slice(&[1, 2, 3]);
        let mut r = Reader(&w.0);
        assert_eq!(read_body(&mut r).unwrap(), DialogBody::Unknown(77));
        r.end().unwrap();
    }

    #[test]
    fn choices_depend_on_the_dialog() {
        let cam = camera();
        assert!(cam.accepts(choice::ALLOW_ONCE));
        assert!(!cam.accepts(9));
        let contacts = DialogBody::Permission(PermissionDialog {
            group: "android.permission-group.CONTACTS".into(),
            permissions: vec!["android.permission.READ_CONTACTS".into()],
            one_time: false,
            windows_location: WindowsLocation::Unknown,
        });
        assert!(!contacts.accepts(choice::ALLOW_ONCE));
        assert!(contacts.accepts(choice::DENY));
        let crash = DialogBody::Crash(CrashDialog {
            pid: 1,
            exit_code: 2,
            reason: String::new(),
            closed: false,
            not_opened: false,
            details: String::new(),
        });
        assert!(crash.accepts(choice::CRASH_REPORT));
        assert!(!crash.accepts(4));
        assert!(DialogBody::Unknown(9).accepts(choice::DISMISSED));
        assert!(!DialogBody::Unknown(9).accepts(1));
        let source = DialogBody::CameraSource(CameraSourceDialog {
            camera: "Integrated Camera".into(),
        });
        for c in [
            choice::DISMISSED,
            choice::CAMERA_USE,
            choice::CAMERA_CHOOSE_IMAGE,
        ] {
            assert!(source.accepts(c), "{c}");
        }
        assert!(!source.accepts(3));
        let mut w = Writer(Vec::new());
        write_body(&mut w, &source);
        let mut r = Reader(&w.0);
        assert_eq!(read_body(&mut r).unwrap(), source);
        r.end().unwrap();
    }

    #[test]
    fn a_chooser_is_answered_with_one_of_its_targets() {
        let target = |package: &str| ChooserTarget {
            package: package.into(),
            activity: "a".into(),
            ..Default::default()
        };
        let mut d = ChooserDialog {
            title: String::new(),
            targets: vec![target("com.example.mail"), target("")],
            offer_always: true,
        };
        let always = choice::CHOOSER_ALWAYS;
        assert_eq!(d.chosen(choice::chooser_target(1)), Some((1, false)));
        assert_eq!(
            d.chosen(choice::chooser_target(0) | always),
            Some((0, true))
        );
        // Windows' handler is not kept: no app's page could clear it.
        assert_eq!(d.chosen(choice::chooser_target(1) | always), None);
        assert_eq!(d.chosen(always), None);
        assert_eq!(d.chosen(choice::chooser_target(2)), None);
        d.offer_always = false;
        assert_eq!(d.chosen(choice::chooser_target(0) | always), None);
        let b = DialogBody::Chooser(d);
        assert!(b.accepts(choice::DISMISSED));
        assert!(b.accepts(2));
        assert!(!b.accepts(3));
    }

    #[test]
    fn install_and_uninstall_questions_round_trip() {
        let install = DialogBody::Install(InstallDialog {
            package: "org.example.app".into(),
            label: "App".into(),
            icon_png: r"C:\x\icon.png".into(),
            version_name: "2.0".into(),
            version_code: 2,
            installed_version_name: "1.0".into(),
            installed_version_code: 1,
            permissions: vec![
                "android.permission.INTERNET".into(),
                "android.permission.CAMERA".into(),
            ],
            new_permissions: vec!["android.permission.CAMERA".into()],
            newer_data_version_code: 0,
            newer_data_version_name: String::new(),
        });
        let uninstall = DialogBody::Uninstall(UninstallDialog {
            package: "org.example.app".into(),
            label: "App".into(),
            icon_png: String::new(),
        });
        let DialogBody::Install(one) = &install else {
            unreachable!()
        };
        let set = DialogBody::InstallSet(InstallSetDialog {
            apps: vec![one.clone(), InstallDialog::default()],
        });
        for b in [&install, &uninstall, &set] {
            let mut w = Writer(Vec::new());
            write_body(&mut w, b);
            let mut r = Reader(&w.0);
            assert_eq!(&read_body(&mut r).unwrap(), b);
            r.end().unwrap();
            assert!(b.accepts(choice::DISMISSED));
            assert!(b.accepts(1));
            assert!(!b.accepts(2));
        }
        let failed = DialogBody::InstallFailed(InstallFailedDialog {
            package: String::new(),
            label: String::new(),
            icon_png: String::new(),
            status: 4,
        });
        let mut w = Writer(Vec::new());
        write_body(&mut w, &failed);
        let mut r = Reader(&w.0);
        assert_eq!(read_body(&mut r).unwrap(), failed);
        assert!(failed.accepts(choice::DISMISSED));
        assert!(!failed.accepts(1));
        let DialogBody::Install(mut d) = install else {
            unreachable!()
        };
        assert!(d.is_update());
        d.installed_version_code = 0;
        d.installed_version_name.clear();
        assert!(!d.is_update());
    }

    #[test]
    fn a_wifi_question_is_answered_with_one_of_its_networks() {
        let network = |name: &str, bars| WifiNetwork {
            name: name.into(),
            secured: bars == 4,
            bars,
        };
        for n in 0..4u16 {
            let all = [
                network("Lamp-1", 4),
                network("\u{5de}\u{5e0}\u{5d5}\u{5e8}\u{5d4}", 1),
                network("", WifiNetwork::NOT_HEARD),
            ];
            let b = DialogBody::WifiJoin(WifiJoinDialog {
                networks: all[..usize::from(n.min(3))].to_vec(),
                leaves: n % 2 == 1,
            });
            let mut w = Writer(Vec::new());
            write_body(&mut w, &b);
            let mut r = Reader(&w.0);
            assert_eq!(read_body(&mut r).unwrap(), b);
            r.end().unwrap();
            assert!(b.accepts(choice::DISMISSED));
            assert!(n == 0 || b.accepts(choice::wifi_network(n.min(3) - 1)));
            assert!(!b.accepts(choice::wifi_network(n.min(3))));
            assert!(!format!("{b:?}").contains("Lamp"));
        }
    }

    #[test]
    fn a_huge_id_count_is_rejected_before_allocating() {
        let mut w = Writer(Vec::new());
        w.u32(u32::MAX);
        assert_eq!(read_ids(&mut Reader(&w.0)), Err(DecodeError::Truncated));
    }
}
