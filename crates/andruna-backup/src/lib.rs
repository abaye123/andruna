//! Encrypted backups of an app's data, and their restore (ADR 0263).
//!
//! - [`stream`]: the encrypted stream of a backup file: a header, a key
//!   from the user's password, authenticated chunks.
//! - [`archive`]: what is in the stream: what was saved, then directories
//!   and files, then the end with its counts.
//! - [`names`]: which names a backup file may contain.
//! - [`walk`]: an app's saved files, read without following a link.
//! - [`backup`]: writes a backup file.
//! - [`restore`]: reads one into a new data directory beside the present
//!   one, and puts it in place once the whole file was good.
//! - [`swap`]: that last step, with a journal that makes it all or nothing.
//!
//! The crate knows nothing of processes and of the package database: the
//! caller (sysd) keeps the app stopped and unchanged meanwhile, and
//! decides whether the backup is one of the installed app.

use std::io;

pub mod archive;
pub mod backup;
pub mod names;
pub mod restore;
pub mod stream;
pub mod swap;
pub mod walk;
mod win;

/// Why a backup or a restore failed. No error says anything about the
/// password or a key.
#[derive(Debug)]
pub enum Error {
    /// The chosen file is not a backup of Andruna.
    NotABackup,
    /// A later version of Andruna wrote the file.
    NewerFormat,
    /// The password is wrong (or the file's header was changed).
    WrongPassword,
    /// The file is a backup, but it is cut off, was changed, or does not
    /// hold what a backup can hold.
    Damaged(String),
    /// Reading or writing the chosen file failed.
    ChosenFile(io::Error),
    /// Reading or writing the app's data failed, or something is in it that
    /// cannot be saved.
    Data(String),
    /// The app's data is in use, or changed while it was read.
    InUse(String),
    /// A restore was cut off, or failed half way, and what it left cannot
    /// be put right now: the app's data is not in its place. Nothing of it
    /// was deleted, and [`swap::settle`] tries again.
    NotSettled(String),
    /// The drive has not enough room.
    NoSpace,
    /// The user cancelled.
    Cancelled,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotABackup => f.write_str("the file is not a backup"),
            Self::NewerFormat => f.write_str("a later version wrote the backup"),
            Self::WrongPassword => f.write_str("the password is wrong"),
            Self::Damaged(m) => write!(f, "the backup is damaged: {m}"),
            Self::ChosenFile(e) => write!(f, "the backup file: {e}"),
            Self::Data(m) => write!(f, "the app's data: {m}"),
            Self::InUse(m) => write!(f, "the app's data is in use: {m}"),
            Self::NotSettled(m) => write!(f, "the app's data is not back in its place: {m}"),
            Self::NoSpace => f.write_str("the drive is full"),
            Self::Cancelled => f.write_str("cancelled"),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

/// `ERROR_HANDLE_DISK_FULL`, `ERROR_DISK_FULL`, `ERROR_DISK_QUOTA_EXCEEDED`.
fn is_full(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(39 | 112 | 1295)) || e.kind() == io::ErrorKind::StorageFull
}

/// An error of the chosen file.
fn chosen(e: io::Error) -> Error {
    if is_full(&e) {
        Error::NoSpace
    } else {
        Error::ChosenFile(e)
    }
}

/// An error at `what` in the app's data.
fn data_error(what: impl std::fmt::Display) -> impl FnOnce(io::Error) -> Error {
    move |e| {
        if is_full(&e) {
            Error::NoSpace
        } else if andruna_pkg::tree::is_held(&e) {
            Error::InUse(format!("{what}: {e}"))
        } else {
            Error::Data(format!("{what}: {e}"))
        }
    }
}

/// What a backup or restore is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// Counting the files, or making the key.
    Preparing,
    /// Copying, `done` of `total` bytes.
    Copying,
    /// Putting the result in place. It cannot be cancelled any more.
    Finishing,
}

/// Hears how far a backup or restore is, and can end it.
pub trait Observer {
    fn progress(&self, stage: Stage, done: u64, total: u64);
    fn cancelled(&self) -> bool;
}

/// Hears nothing and never cancels.
pub struct NoObserver;

impl Observer for NoObserver {
    fn progress(&self, _: Stage, _: u64, _: u64) {}
    fn cancelled(&self) -> bool {
        false
    }
}

fn check(observer: &dyn Observer) -> Result<()> {
    if observer.cancelled() {
        return Err(Error::Cancelled);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
