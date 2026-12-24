//! Messages of the kinds 0x0100..=0x010F: saving an app's data to an
//! encrypted file and restoring it, on the app's page (ADR 0263).
//!
//! ```text
//! 0x0100 Check    str package                             -> Possible
//! 0x0101 Save     str package, str path, bytes password   -> Begun
//! 0x0102 Restore  str package, str path, bytes password   -> Begun
//! 0x0103 Wait     u64 job, u32 after, u32 timeout ms      -> Progress | Saved
//!                                                            | Restored
//! 0x0104 Cancel   u64 job                                 -> CancelNoted
//!
//! 0x8100 Possible
//! 0x8101 Begun        u64 job
//! 0x8102 Progress     u32 seq, u8 stage, u64 done, u64 total,
//!                     u8 cancellable
//! 0x8103 Saved        u64 files, u64 bytes, u64 file size, u64 left out
//! 0x8104 Restored     u64 files, u64 bytes, u8 keys, u32 missing keys
//! 0x8105 CancelNoted  u8 cancelling
//! ```
//!
//! `Check` says before the user chooses a file whether the app lets its data
//! be saved ([`ErrorCode::BackupNotAllowed`](super::ErrorCode) when not).
//! `Wait` answers at once when the job's sequence number is not `after`, and
//! gives the job's end, or its error, once. Only the process that began a
//! job can follow or cancel it. App processes are refused.
//!
//! A sysd without them answers `UnknownRequest`.

use super::{DecodeError, Reader, Writer};
use crate::account::Secret;

const CHECK: u16 = 0x0100;
const SAVE: u16 = 0x0101;
const RESTORE: u16 = 0x0102;
const WAIT: u16 = 0x0103;
const CANCEL: u16 = 0x0104;

const POSSIBLE: u16 = 0x8100;
const BEGUN: u16 = 0x8101;
const PROGRESS: u16 = 0x8102;
const SAVED: u16 = 0x8103;
const RESTORED: u16 = 0x8104;
const CANCEL_NOTED: u16 = 0x8105;

/// The fewest characters of a new backup's password.
pub const MIN_BACKUP_PASSWORD: usize = 10;
/// The most bytes of a password.
pub const MAX_BACKUP_PASSWORD: usize = 1024;

/// What the app's page asks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BackupRequest {
    Check {
        package: String,
    },
    Save {
        package: String,
        path: String,
        password: Secret,
    },
    Restore {
        package: String,
        path: String,
        password: Secret,
    },
    Wait {
        job: u64,
        after: u32,
        timeout_ms: u32,
    },
    Cancel {
        job: u64,
    },
}

/// What a job is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackupStage {
    /// Checking the password and the app, and ending the app.
    Preparing,
    /// Copying: `done` of `total` bytes.
    Copying,
    /// Putting the result in place.
    Finishing,
    /// A value this version does not know.
    Other(u8),
}

impl BackupStage {
    fn to_u8(self) -> u8 {
        match self {
            Self::Preparing => 0,
            Self::Copying => 1,
            Self::Finishing => 2,
            Self::Other(v) => v,
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Preparing,
            1 => Self::Copying,
            2 => Self::Finishing,
            v => Self::Other(v),
        }
    }
}

/// How far a job is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackupProgress {
    /// Changes with every report.
    pub seq: u32,
    pub stage: BackupStage,
    pub done: u64,
    pub total: u64,
    /// Whether a cancel still ends it.
    pub cancellable: bool,
}

/// Whether the Android Keystore keys the app had when it was saved are on
/// this PC. No backup contains them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackupKeys {
    /// The app had none.
    None,
    /// All of them are.
    Present,
    /// Some are not: what the app encrypted with them stays unreadable.
    Missing,
    /// They could not be compared.
    Unknown,
    /// A value this version does not know.
    Other(u8),
}

impl BackupKeys {
    fn to_u8(self) -> u8 {
        match self {
            Self::None => 0,
            Self::Present => 1,
            Self::Missing => 2,
            Self::Unknown => 3,
            Self::Other(v) => v,
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::None,
            1 => Self::Present,
            2 => Self::Missing,
            3 => Self::Unknown,
            v => Self::Other(v),
        }
    }
}

/// sysd's answers to a [`BackupRequest`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackupResponse {
    Possible,
    Begun {
        job: u64,
    },
    Progress(BackupProgress),
    Saved {
        files: u64,
        bytes: u64,
        /// The length of the backup file.
        length: u64,
        /// Links and sockets, which no backup contains.
        left_out: u64,
    },
    Restored {
        files: u64,
        bytes: u64,
        keys: BackupKeys,
        missing_keys: u32,
    },
    CancelNoted {
        /// False: it has ended, or can no longer be cancelled.
        cancelling: bool,
    },
}

/// Whether `kind` is a request of this family.
pub(super) fn is_request(kind: u16) -> bool {
    (CHECK..=CANCEL).contains(&kind)
}

/// Whether `kind` is a response of this family.
pub(super) fn is_response(kind: u16) -> bool {
    (POSSIBLE..=CANCEL_NOTED).contains(&kind)
}

impl BackupRequest {
    pub(super) fn write(&self, id: u32) -> Writer {
        let mut w;
        match self {
            Self::Check { package } => {
                w = Writer::new(CHECK, id);
                w.str(package);
            }
            Self::Save {
                package,
                path,
                password,
            } => {
                w = Writer::new(SAVE, id);
                w.str(package);
                w.str(path);
                w.bytes(password.expose());
            }
            Self::Restore {
                package,
                path,
                password,
            } => {
                w = Writer::new(RESTORE, id);
                w.str(package);
                w.str(path);
                w.bytes(password.expose());
            }
            Self::Wait {
                job,
                after,
                timeout_ms,
            } => {
                w = Writer::new(WAIT, id);
                w.u64(*job);
                w.u32(*after);
                w.u32(*timeout_ms);
            }
            Self::Cancel { job } => {
                w = Writer::new(CANCEL, id);
                w.u64(*job);
            }
        }
        w
    }

    pub(super) fn read(kind: u16, r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(match kind {
            CHECK => Self::Check { package: r.str()? },
            SAVE => Self::Save {
                package: r.str()?,
                path: r.str()?,
                password: Secret::new(r.bytes()?),
            },
            RESTORE => Self::Restore {
                package: r.str()?,
                path: r.str()?,
                password: Secret::new(r.bytes()?),
            },
            WAIT => Self::Wait {
                job: r.u64()?,
                after: r.u32()?,
                timeout_ms: r.u32()?,
            },
            CANCEL => Self::Cancel { job: r.u64()? },
            k => return Err(DecodeError::UnknownKind(k)),
        })
    }
}

impl BackupResponse {
    pub(super) fn write(&self, id: u32) -> Writer {
        let mut w;
        match self {
            Self::Possible => w = Writer::new(POSSIBLE, id),
            Self::Begun { job } => {
                w = Writer::new(BEGUN, id);
                w.u64(*job);
            }
            Self::Progress(p) => {
                w = Writer::new(PROGRESS, id);
                w.u32(p.seq);
                w.u8(p.stage.to_u8());
                w.u64(p.done);
                w.u64(p.total);
                w.u8(u8::from(p.cancellable));
            }
            Self::Saved {
                files,
                bytes,
                length,
                left_out,
            } => {
                w = Writer::new(SAVED, id);
                w.u64(*files);
                w.u64(*bytes);
                w.u64(*length);
                w.u64(*left_out);
            }
            Self::Restored {
                files,
                bytes,
                keys,
                missing_keys,
            } => {
                w = Writer::new(RESTORED, id);
                w.u64(*files);
                w.u64(*bytes);
                w.u8(keys.to_u8());
                w.u32(*missing_keys);
            }
            Self::CancelNoted { cancelling } => {
                w = Writer::new(CANCEL_NOTED, id);
                w.u8(u8::from(*cancelling));
            }
        }
        w
    }

    pub(super) fn read(kind: u16, r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(match kind {
            POSSIBLE => Self::Possible,
            BEGUN => Self::Begun { job: r.u64()? },
            PROGRESS => Self::Progress(BackupProgress {
                seq: r.u32()?,
                stage: BackupStage::from_u8(r.u8()?),
                done: r.u64()?,
                total: r.u64()?,
                cancellable: r.bool()?,
            }),
            SAVED => Self::Saved {
                files: r.u64()?,
                bytes: r.u64()?,
                length: r.u64()?,
                left_out: r.u64()?,
            },
            RESTORED => Self::Restored {
                files: r.u64()?,
                bytes: r.u64()?,
                keys: BackupKeys::from_u8(r.u8()?),
                missing_keys: r.u32()?,
            },
            CANCEL_NOTED => Self::CancelNoted {
                cancelling: r.bool()?,
            },
            k => return Err(DecodeError::UnknownKind(k)),
        })
    }
}
