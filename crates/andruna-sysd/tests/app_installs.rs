//! Installs and uninstalls an app asks for, through the real guest (ADR
//! 0211). org.andruna.installs (tests/install-requests-app) carries three
//! versions of org.andruna.installtarget, one signing key, and asks the
//! ways a store app does: ACTION_INSTALL_PACKAGE of an address of its own
//! provider (the user first allows it to install apps, in sysd's access
//! dialog), a PackageInstaller session with an update, a session with an
//! older version (refused before anyone is asked), ACTION_VIEW of an APK
//! the user cancels, ACTION_DELETE, ACTION_INSTALL_PACKAGE of an APK it
//! saved in the media store's Downloads (read from the system's provider
//! with the app's own access), and ACTION_INSTALL_PACKAGE of a
//! DownloadManager download that has no file (nothing listens at its
//! address, so it fails; download_app.rs installs one that succeeded)
//! without asking for the result (the user is told it was not installed,
//! dialog type 10). Then a partial session adds a split and another removes
//! it, a multi-package session installs two apps together, an app below API
//! 24 installs its own file:// address and not one of the system's, and a
//! session with half a file goes on after the system server started again.
//! Each confirmation is answered here
//! as the manager answers it; the store and the app's results say what
//! happened. app_installs_old.rs runs org.andruna.oldinstalls, the same
//! app for API 23 without REQUEST_INSTALL_PACKAGES.
//!
//! Needs what crates/andruna-sysd/tests/headless.rs needs; skipped without
//! it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

mod common;
#[path = "app_installs/run.rs"]
mod run;

#[test]
fn an_app_installs_updates_and_uninstalls_another() {
    run::run("app-installs", "requester.apk", "org.andruna.installs");
}
