//! Errors of the package manager, with stable codes.
//!
//! Every rejection of a package names one [`Code`]. The codes are stable:
//! sysd maps them to pipe protocol error codes and the manager maps those to
//! user-facing text. The message is English detail for logs and
//! diagnostics, never shown alone to a user.

use std::fmt;
use std::io;

/// Why an operation failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Code {
    /// Reading or writing a file failed.
    Io,
    /// The file is not a zip archive an APK can be, or the archive is
    /// damaged (bad central directory, overlapping entries, bad CRC,
    /// unsupported compression, zip64 in an APK, duplicate entry names).
    InvalidArchive,
    /// An entry is not aligned as Android requires (for example
    /// `resources.arsc` compressed or not 4-byte aligned in an APK that
    /// targets API 30 or later).
    Alignment,
    /// `AndroidManifest.xml` is missing or is not valid binary XML, or a
    /// required attribute is missing or invalid.
    InvalidManifest,
    /// `resources.arsc` is malformed.
    InvalidResources,
    /// The APK has no signature of a supported scheme.
    NoSignature,
    /// A signature, digest or certificate does not verify.
    InvalidSignature,
    /// The APK uses a signature algorithm or scheme feature that is not
    /// implemented.
    UnsupportedSignature,
    /// An update is not signed by the installed package's signer (or a
    /// signer the installed one rotated to).
    SignerMismatch,
    /// The set of APKs (base and splits) does not form one package: package
    /// names, version codes or signers differ, a split is missing or
    /// duplicated.
    InvalidSplits,
    /// A bundle file (`.apkm`, `.xapk`, `.apks`, `.zip`) is encrypted; only
    /// unencrypted bundles can be installed.
    EncryptedBundle,
    /// The files given belong to more than one app (different package
    /// names).
    MixedPackages,
    /// The parts of one app (base and splits) are signed by different
    /// keys.
    MixedSigners,
    /// The files given are splits only: the app's base APK is missing.
    MissingBase,
    /// The base APK says it cannot run without splits (`isSplitRequired`,
    /// `requiredSplitTypes`, the `com.android.vending.splits.required`
    /// meta-data) and the set lacks them: only part of the app was given
    /// (Android's `INSTALL_FAILED_MISSING_SPLIT`).
    MissingSplits,
    /// The package needs a newer Android API level than Andruna provides.
    SdkTooNew,
    /// The package contains native code only for CPU architectures this PC
    /// cannot run.
    IncompatibleAbi,
    /// The package declares a permission that an installed package of
    /// another signer declares (Android's
    /// `INSTALL_FAILED_DUPLICATE_PERMISSION`).
    DuplicatePermission,
    /// The update has a lower version code than the installed package.
    Downgrade,
    /// The data the user kept when the package was removed is of a newer
    /// version, which this one may not be able to read.
    KeptDataNewer,
    /// The update targets an API level below 23 while the installed package
    /// targets a later one: it would get every permission without asking
    /// (Android's `INSTALL_FAILED_PERMISSION_MODEL_DOWNGRADE`).
    PermissionDowngrade,
    /// The package is not installed.
    NotInstalled,
    /// The package database is damaged or of an unknown version.
    Database,
    /// The ahead-of-time compilation step failed.
    CompileFailed,
    /// Creating Start menu shortcuts, icons or the uninstall entry failed.
    Desktop,
    /// Something else has the package now: its data is being saved or put
    /// back ([`crate::store::Store::hold`]). Nothing was changed.
    Busy,
    /// A restore of the app's data was cut off and cannot be ended now
    /// ([`crate::hooks::InstallHooks::before_change`]). Nothing was changed.
    DataNotSettled,
    /// The install was cancelled ([`crate::progress`]); nothing of it was
    /// kept.
    Cancelled,
}

impl Code {
    /// A short stable identifier, used in logs.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Io => "io",
            Self::InvalidArchive => "invalid_archive",
            Self::Alignment => "alignment",
            Self::InvalidManifest => "invalid_manifest",
            Self::InvalidResources => "invalid_resources",
            Self::NoSignature => "no_signature",
            Self::InvalidSignature => "invalid_signature",
            Self::UnsupportedSignature => "unsupported_signature",
            Self::SignerMismatch => "signer_mismatch",
            Self::InvalidSplits => "invalid_splits",
            Self::EncryptedBundle => "encrypted_bundle",
            Self::MixedPackages => "mixed_packages",
            Self::MixedSigners => "mixed_signers",
            Self::MissingBase => "missing_base",
            Self::MissingSplits => "missing_splits",
            Self::SdkTooNew => "sdk_too_new",
            Self::IncompatibleAbi => "incompatible_abi",
            Self::DuplicatePermission => "duplicate_permission",
            Self::Downgrade => "downgrade",
            Self::KeptDataNewer => "kept_data_newer",
            Self::PermissionDowngrade => "permission_downgrade",
            Self::NotInstalled => "not_installed",
            Self::Database => "database",
            Self::CompileFailed => "compile_failed",
            Self::Desktop => "desktop",
            Self::Busy => "busy",
            Self::DataNotSettled => "data_not_settled",
            Self::Cancelled => "cancelled",
        }
    }
}

/// An error with its [`Code`] and an English detail message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    pub code: Code,
    pub message: String,
}

impl Error {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    /// Prefixes the message with context (for example the file name).
    pub fn context(mut self, what: impl fmt::Display) -> Self {
        self.message = format!("{what}: {}", self.message);
        self
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({})", self.message, self.code.as_str())
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::new(Code::Io, e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// Shorthand for an error of a given code.
pub(crate) fn err<T>(code: Code, message: impl Into<String>) -> Result<T> {
    Err(Error::new(code, message))
}
