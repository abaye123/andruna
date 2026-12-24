//! `andruna-pkg`: the package manager backend used by andruna-sysd.
//!
//! [components](../../docs/spec/03-components.md#andruna-pkg-package-manager-backend):
//! APK, split and bundle handling, signature verification, ABI and split
//! selection, dex2oat at install, Start menu shortcut, icon,
//! AppUserModelID and uninstall entry. See README.md and
//! `docs/plan/phase2/pkg.md`.
//!
//! - [`zip`]: the archive reader (with the checks Android applies).
//! - [`axml`]: Android binary XML (`AndroidManifest.xml`, compiled XML
//!   resources).
//! - [`arsc`]: the resource table (`resources.arsc`) and resource lookup by
//!   configuration (locale, density).
//! - [`manifest`]: the manifest model (package, versions, SDKs,
//!   activities, permissions).
//! - [`bundle`]: bundle files (`.apks`, `.xapk`, `.apkm`, zip of
//!   splits) and the choice of the APKs this PC installs.
//! - [`proto`]: a minimal protocol buffers reader (`toc.pb`).
//! - [`sig`]: APK signature verification (schemes v1, v2, v3, v3.1).
//! - [`accounts`]: the account authenticators and sync adapters a package
//!   offers (ADR 0245, ADR 0246).
//! - [`icon`]: the launcher icon rendered to `.ico` and `.png`.
//! - [`theme`]: the starting window's colors from the app's theme
//!   (`starting-window.txt`, ADR 0165).
//! - [`progress`]: an install's progress reports and its cancel.
//! - `transaction`: the journal that makes an install all or nothing.
//! - [`tree`]: file moves between directories (the install swap).
//! - `sys`: Windows API wrappers; all `unsafe` code of the crate.

pub mod accounts;
pub mod apk;
pub mod arsc;
pub mod axml;
pub mod backup_rules;
pub mod bundle;
pub mod compile;
pub mod db;
pub mod desktop;
pub mod error;
pub mod held;
pub mod hooks;
pub mod icon;
pub mod links;
pub mod manifest;
pub mod permissions;
pub mod process;
pub mod progress;
pub mod protection;
pub mod proto;
pub mod sig;
pub mod store;
pub mod sys;
pub mod theme;
pub(crate) mod transaction;
pub mod tree;
pub mod zip;

#[cfg(feature = "testkit")]
pub mod testkit;
#[cfg(all(test, not(feature = "testkit")))]
compile_error!("andruna-pkg's tests need the `testkit` feature (enabled by its dev-dependency)");

pub use error::{Code, Error, Result};

/// The Android API level Andruna presents (ADR 0019:
/// `ro.build.version.sdk=37`).
pub const PLATFORM_SDK: u32 = 37;
