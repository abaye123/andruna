//! org.andruna.oldinstalls (tests/install-requests-app/old-requester) is
//! the app of app_installs.rs for API 25 without REQUEST_INSTALL_PACKAGES:
//! it is asked for the access to install apps the same way, as Android
//! before 8 asked such apps through its "unknown sources" setting (ADR
//! 0211, Q2), and the rest goes as for app_installs.rs.
//!
//! Needs what crates/andruna-sysd/tests/headless.rs needs; skipped without
//! it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

mod common;
#[path = "app_installs/run.rs"]
mod run;

#[test]
fn an_app_older_than_android_8_installs_another() {
    run::run(
        "app-installs-old",
        "old-requester.apk",
        "org.andruna.oldinstalls",
    );
}
