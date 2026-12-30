//! Golden payloads of protocol version 1.
//!
//! `tests/golden/v1.txt` lists one message per line: a name, the request id
//! and the payload (header and body, without the length prefix) in hex. This
//! test checks that the encoder produces exactly those bytes and that the
//! decoder reads them back. Clients written in other languages (the manager
//! in `ui/`) test their codec against the same file, so the two sides cannot
//! drift apart. `ANDRUNA_BLESS=1 cargo test -p andruna-ipc --test golden`
//! rewrites the file after an intended change.

use andruna_ipc::{
    CompileStatus, ErrorCode, InstallOutcome, InstallProgress, InstallStage, PackageDetails,
    PackageInfo, Request, Response, Status,
};

fn requests() -> Vec<(&'static str, u32, Request)> {
    vec![
        ("request.ping", 1, Request::Ping),
        ("request.status", 2, Request::Status),
        (
            "request.start_package",
            0x0102_0304,
            Request::StartPackage {
                package: "com.example.app".into(),
            },
        ),
        (
            "request.focus_window",
            7,
            Request::FocusWindow {
                package: "org.example.x_1".into(),
            },
        ),
        ("request.list_packages", 9, Request::ListPackages),
    ]
}

fn responses() -> Vec<(&'static str, u32, Response)> {
    vec![
        ("response.pong", 1, Response::Pong { protocol: 1 }),
        (
            "response.status",
            2,
            Response::Status(Status {
                pid: 1234,
                uptime_ms: 90_061_000,
                connections: 2,
                hosts: 1,
                idle_timeout_ms: 30_000,
                version: "0.1.0".into(),
            }),
        ),
        (
            "response.started",
            3,
            Response::Started {
                pid: 77,
                already_running: true,
            },
        ),
        ("response.focused", 4, Response::Focused),
        (
            "response.packages_empty",
            5,
            Response::Packages { packages: vec![] },
        ),
        (
            "response.packages",
            6,
            Response::Packages {
                packages: vec!["a.b".into(), "com.example.\u{5d0}".into()],
            },
        ),
        (
            "response.error_not_installed",
            7,
            Response::error(
                ErrorCode::NotInstalled,
                "package `org.example.none` is not installed",
            ),
        ),
        (
            "response.error_unknown_code",
            8,
            Response::error(ErrorCode::Other(999), ""),
        ),
    ]
}

/// The package manager messages (kinds 0x0006 to 0x000A, 0x8006 to 0x8009,
/// error codes 11 to 18). They are in their own file, `v1-pkg.txt`, so a
/// client that covers `v1.txt` exactly keeps passing until it adds them.
fn pkg_requests() -> Vec<(&'static str, u32, Request)> {
    vec![
        (
            "request.inspect_package",
            10,
            Request::InspectPackage {
                paths: vec![
                    "C:\\Users\\u\\Downloads\\base.apk".into(),
                    "C:\\Users\\u\\Downloads\\split_config.he.apk".into(),
                ],
                locale: "he-IL".into(),
            },
        ),
        (
            "request.install_package",
            11,
            Request::InstallPackage {
                paths: vec!["C:\\x\\app.apk".into()],
            },
        ),
        (
            "request.uninstall_package",
            12,
            Request::UninstallPackage {
                package: "com.example.app".into(),
                keep_data: true,
            },
        ),
        (
            "request.list_package_info",
            13,
            Request::ListPackageInfo {
                locale: "en-US".into(),
            },
        ),
        (
            "request.start_activity",
            14,
            Request::StartActivity {
                package: "com.example.app".into(),
                activity: "com.example.app.Second".into(),
            },
        ),
        (
            "request.clear_package_data",
            15,
            Request::ClearPackageData {
                package: "com.example.app".into(),
                cache_only: false,
            },
        ),
        (
            "request.clear_package_cache",
            16,
            Request::ClearPackageData {
                package: "com.example.app".into(),
                cache_only: true,
            },
        ),
        (
            "request.begin_install",
            17,
            Request::BeginInstall {
                paths: vec!["C:\\x\\app.apk".into(), "C:\\x\\split.apk".into()],
            },
        ),
        (
            "request.begin_install_deleting_data",
            17,
            Request::BeginInstallDeletingData {
                paths: vec!["C:\\x\\app.apk".into()],
                data_version_code: 9,
            },
        ),
        (
            "request.wait_install",
            18,
            Request::WaitInstall {
                install: 0x0102_0304_0506_0708,
                after: 7,
                timeout_ms: 500,
            },
        ),
        (
            "request.cancel_install",
            19,
            Request::CancelInstall {
                install: 0x0102_0304_0506_0708,
            },
        ),
        (
            "request.get_installer_source",
            20,
            Request::GetInstallerSource {
                package: "com.example.app".into(),
            },
        ),
        (
            "request.set_installer_source",
            21,
            Request::SetInstallerSource {
                package: "com.example.app".into(),
                choice: andruna_ipc::proto::INSTALLER_ON,
            },
        ),
        (
            "request.get_desktop_shortcut",
            22,
            Request::GetDesktopShortcut {
                package: "com.example.app".into(),
            },
        ),
        (
            "request.set_desktop_shortcut",
            23,
            Request::SetDesktopShortcut {
                package: "com.example.app".into(),
                on: true,
            },
        ),
    ]
}

fn pkg_responses() -> Vec<(&'static str, u32, Response)> {
    vec![
        (
            "response.package_details",
            10,
            Response::PackageDetails(PackageDetails {
                package: "com.example.app".into(),
                version_code: 0x1_0000_0007,
                version_name: "1.0".into(),
                label: "\u{05d3}\u{05d5}\u{05d2}\u{05de}\u{05d4}".into(),
                min_sdk: 21,
                target_sdk: 34,
                signer_sha256: "ab".repeat(32),
                signature_scheme: 3,
                permissions: vec!["android.permission.INTERNET".into()],
                native_abis: vec!["arm64-v8a".into(), "x86_64".into()],
                selected_abi: "x86_64".into(),
                installed_version_code: 0,
                icon_png: "C:\\a\\icon.png".into(),
                link_schemes: vec!["com.example.app".into(), "fb123".into()],
                newer_data_version_code: 9,
                newer_data_version_name: "1.9".into(),
            }),
        ),
        (
            "response.installed",
            11,
            Response::Installed(InstallOutcome {
                package: "com.example.app".into(),
                version_code: 7,
                version_name: "1.0".into(),
                updated: false,
                compile: CompileStatus::Unavailable,
                compile_message: "andruna-app.exe not found".into(),
                shortcuts: 1,
            }),
        ),
        ("response.uninstalled", 12, Response::Uninstalled),
        (
            "response.package_infos",
            13,
            Response::PackageInfos {
                packages: vec![PackageInfo {
                    package: "com.example.app".into(),
                    label: "Example".into(),
                    version_code: 7,
                    version_name: "1.0".into(),
                    icon_ico: "C:\\a\\icon.ico".into(),
                    icon_png: "C:\\a\\icon.png".into(),
                    launcher_activities: vec!["com.example.app.Main".into()],
                    installed_ms: 1_795_000_000_000,
                    size_bytes: 123_456,
                    app_user_model_id: "Andruna.com.example.app".into(),
                }],
            },
        ),
        (
            "response.error_invalid_signature",
            14,
            Response::error(
                ErrorCode::InvalidSignature,
                "APK Signature Scheme v2 digest of chunked contents does not match",
            ),
        ),
        (
            "response.data_cleared",
            15,
            Response::DataCleared {
                freed_bytes: 5_000_000_123,
            },
        ),
        (
            "response.install_begun",
            17,
            Response::InstallBegun {
                install: 0x0102_0304_0506_0708,
            },
        ),
        (
            "response.install_progress",
            18,
            Response::InstallProgress(InstallProgress {
                seq: 7,
                stage: InstallStage::ExtractingLibraries,
                done: 3_000_000_000,
                total: 5_000_000_123,
                cancellable: true,
            }),
        ),
        (
            "response.install_progress_compiling",
            18,
            Response::InstallProgress(InstallProgress {
                seq: 9,
                stage: InstallStage::Compiling,
                done: 0,
                total: 0,
                cancellable: true,
            }),
        ),
        (
            "response.install_cancel_noted",
            19,
            Response::InstallCancelNoted { cancelling: true },
        ),
        (
            "response.installer_source",
            21,
            Response::InstallerSource {
                choice: andruna_ipc::proto::INSTALLER_ON,
                listed: false,
                version_code: 4012,
                signers: "ab".repeat(32),
            },
        ),
        (
            "response.desktop_shortcut",
            23,
            Response::DesktopShortcut {
                available: true,
                present: false,
            },
        ),
        (
            "response.error_cancelled",
            18,
            Response::error(
                ErrorCode::Cancelled,
                "the install was cancelled (cancelled)",
            ),
        ),
    ]
}

fn render_pkg() -> String {
    let mut out = String::from(
        "# Golden payloads of the sysd pipe protocol, version 1: package manager messages.\n\
         # <name> <request id> <payload hex: header and body, no length prefix>\n\
         # Generated by crates/andruna-ipc/tests/golden.rs; do not edit by hand.\n",
    );
    for (name, id, req) in pkg_requests() {
        out.push_str(&format!("{name} {id} {}\n", hex(&req.encode(id))));
    }
    for (name, id, resp) in pkg_responses() {
        out.push_str(&format!("{name} {id} {}\n", hex(&resp.encode(id))));
    }
    out
}

#[test]
fn golden_package_payloads() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/v1-pkg.txt");
    let expected = render_pkg();
    if std::env::var_os("ANDRUNA_BLESS").is_some() {
        std::fs::write(&path, &expected).unwrap();
    }
    let actual = std::fs::read_to_string(&path)
        .unwrap()
        .replace("\r\n", "\n");
    assert_eq!(actual, expected, "{} is out of date", path.display());
    for (_, id, req) in pkg_requests() {
        assert_eq!(Request::decode(&req.encode(id)), Ok((id, req)));
    }
    for (_, id, resp) in pkg_responses() {
        assert_eq!(Response::decode(&resp.encode(id)), Ok((id, resp)));
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn google_requests() -> Vec<(&'static str, u32, Request)> {
    vec![
        ("request.get_google_account", 30, Request::GetGoogleAccount),
        (
            "request.begin_google_sign_in",
            31,
            Request::BeginGoogleSignIn,
        ),
        (
            "request.cancel_google_sign_in",
            32,
            Request::CancelGoogleSignIn,
        ),
        ("request.google_sign_out", 33, Request::GoogleSignOut),
        (
            "request.wait_google_account",
            34,
            Request::WaitGoogleAccount {
                after: 7,
                timeout_ms: 30_000,
            },
        ),
        (
            "request.set_google_tier",
            35,
            Request::SetGoogleTier { tier: 0 },
        ),
    ]
}

fn google_responses() -> Vec<(&'static str, u32, Response)> {
    use andruna_ipc::proto::google::tier;
    use andruna_ipc::proto::{GoogleAccountState, SignInOutcome, SignInState};
    vec![
        (
            "response.google_account",
            34,
            Response::GoogleAccount(GoogleAccountState {
                seq: 8,
                tier: tier::MICROG,
                sign_in: SignInState::Idle,
                outcome: SignInOutcome::SignedIn,
                email: "user@example.org".into(),
                avatar_png: vec![0x89, b'P', b'N', b'G'],
                message: String::new(),
            }),
        ),
        (
            "response.google_account_running",
            31,
            Response::GoogleAccount(GoogleAccountState {
                seq: 2,
                tier: tier::NONE,
                sign_in: SignInState::Running,
                ..Default::default()
            }),
        ),
        (
            "response.google_account_failed",
            32,
            Response::GoogleAccount(GoogleAccountState {
                seq: 3,
                tier: tier::NONE,
                sign_in: SignInState::Idle,
                outcome: SignInOutcome::Failed,
                message: "the sign-in page could not be shown".into(),
                ..Default::default()
            }),
        ),
    ]
}

#[test]
fn golden_google_payloads() {
    let mut expected = String::from(
        "# Golden payloads of the sysd pipe protocol, version 1: the Google account messages.\n\
         # <name> <request id> <payload hex: header and body, no length prefix>\n\
         # Generated by crates/andruna-ipc/tests/golden.rs; do not edit by hand.\n",
    );
    for (name, id, req) in google_requests() {
        expected.push_str(&format!("{name} {id} {}\n", hex(&req.encode(id))));
    }
    for (name, id, resp) in google_responses() {
        expected.push_str(&format!("{name} {id} {}\n", hex(&resp.encode(id))));
    }
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/v1-google.txt");
    if std::env::var_os("ANDRUNA_BLESS").is_some() {
        std::fs::write(&path, &expected).unwrap();
    }
    let actual = std::fs::read_to_string(&path)
        .unwrap()
        .replace("\r\n", "\n");
    assert_eq!(actual, expected, "{} is out of date", path.display());
    for (_, id, req) in google_requests() {
        assert_eq!(Request::decode(&req.encode(id)), Ok((id, req)));
    }
    for (_, id, resp) in google_responses() {
        assert_eq!(Response::decode(&resp.encode(id)), Ok((id, resp)));
    }
}

fn link_requests() -> Vec<(&'static str, u32, Request)> {
    vec![
        (
            "request.get_app_links",
            40,
            Request::GetAppLinks {
                package: "com.example.app".into(),
            },
        ),
        (
            "request.set_app_links",
            41,
            Request::SetAppLinks {
                package: "com.example.app".into(),
                choice: andruna_ipc::proto::links::LINKS_ON,
            },
        ),
        (
            "request.get_site_links",
            44,
            Request::GetSiteLinks {
                package: "com.example.app".into(),
            },
        ),
        (
            "request.set_site_links",
            45,
            Request::SetSiteLinks {
                package: "com.example.app".into(),
                on: false,
            },
        ),
        (
            "request.check_site_links",
            46,
            Request::CheckSiteLinks {
                package: "com.example.app".into(),
            },
        ),
        (
            "request.open_link",
            42,
            Request::OpenLink {
                package: String::new(),
                uri: "com.example.app://oauth?code=1%202".into(),
            },
        ),
    ]
}

fn link_responses() -> Vec<(&'static str, u32, Response)> {
    use andruna_ipc::{AppLink, LinkApp, LinkState};
    let link = |scheme: &str, state| AppLink {
        scheme: scheme.into(),
        state,
    };
    let app = |package: &str, label: &str| LinkApp {
        package: package.into(),
        label: label.into(),
    };
    vec![
        (
            "response.app_links",
            41,
            Response::AppLinks {
                choice: andruna_ipc::proto::links::LINKS_ON,
                links: vec![
                    link("com.example.app", LinkState::Registered),
                    link("example", LinkState::Taken),
                    link("fb123", LinkState::Off),
                ],
            },
        ),
        (
            "response.site_links",
            44,
            Response::SiteLinks {
                on: true,
                checking: true,
                links: [
                    ("example.com", andruna_ipc::SiteState::Verified),
                    ("*.example.org", andruna_ipc::SiteState::Refused),
                    ("example.net", andruna_ipc::SiteState::Unread),
                    ("new.example", andruna_ipc::SiteState::Unchecked),
                ]
                .into_iter()
                .map(|(host, state)| andruna_ipc::SiteLink {
                    host: host.into(),
                    state,
                })
                .collect(),
            },
        ),
        (
            "response.link_opened",
            42,
            Response::LinkOpened {
                package: "com.example.app".into(),
                apps: vec![],
            },
        ),
        (
            "response.link_choice",
            43,
            Response::LinkOpened {
                package: String::new(),
                apps: vec![
                    app("com.example.app", "Example"),
                    app("com.example.other", "\u{05d0}\u{05d7}\u{05e8}"),
                ],
            },
        ),
    ]
}

#[test]
fn golden_link_payloads() {
    let mut expected = String::from(
        "# Golden payloads of the sysd pipe protocol, version 1: links from Windows to apps.\n\
         # <name> <request id> <payload hex: header and body, no length prefix>\n\
         # Generated by crates/andruna-ipc/tests/golden.rs; do not edit by hand.\n",
    );
    for (name, id, req) in link_requests() {
        expected.push_str(&format!("{name} {id} {}\n", hex(&req.encode(id))));
        assert_eq!(Request::decode(&req.encode(id)), Ok((id, req)));
    }
    for (name, id, resp) in link_responses() {
        expected.push_str(&format!("{name} {id} {}\n", hex(&resp.encode(id))));
        assert_eq!(Response::decode(&resp.encode(id)), Ok((id, resp)));
    }
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/v1-links.txt");
    if std::env::var_os("ANDRUNA_BLESS").is_some() {
        std::fs::write(&path, &expected).unwrap();
    }
    let actual = std::fs::read_to_string(&path)
        .unwrap()
        .replace("\r\n", "\n");
    assert_eq!(actual, expected, "{} is out of date", path.display());
}

#[test]
fn golden_running_payloads() {
    use andruna_ipc::{RunState, RunningApp};
    let mut expected = String::from(
        "# Golden payloads of the sysd pipe protocol, version 1: the apps that run.\n\
         # <name> <request id> <payload hex: header and body, no length prefix>\n\
         # Generated by crates/andruna-ipc/tests/golden.rs; do not edit by hand.\n",
    );
    let requests = [
        ("request.list_running_apps", 44, Request::ListRunningApps),
        (
            "request.stop_app",
            45,
            Request::StopApp {
                package: "com.example.app".into(),
            },
        ),
    ];
    for (name, id, req) in requests {
        expected.push_str(&format!("{name} {id} {}\n", hex(&req.encode(id))));
        assert_eq!(Request::decode(&req.encode(id)), Ok((id, req)));
    }
    let resp = Response::RunningApps(
        [
            ("com.example.app", RunState::Window),
            ("com.example.music", RunState::Background),
            ("com.example.kept", RunState::Cached),
        ]
        .map(|(package, state)| RunningApp {
            package: package.into(),
            state,
        })
        .into(),
    );
    let bytes = resp.encode(45);
    expected.push_str(&format!("response.running_apps 45 {}\n", hex(&bytes)));
    assert_eq!(Response::decode(&bytes), Ok((45, resp)));
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/v1-running.txt");
    if std::env::var_os("ANDRUNA_BLESS").is_some() {
        std::fs::write(&path, &expected).unwrap();
    }
    let actual = std::fs::read_to_string(&path)
        .unwrap()
        .replace("\r\n", "\n");
    assert_eq!(actual, expected, "{} is out of date", path.display());
}

#[test]
fn golden_permission_payloads() {
    use andruna_ipc::{PermissionSetting, PermissionState};
    let package = || "com.example.app".to_string();
    let overlay = "android.permission.SYSTEM_ALERT_WINDOW";
    let requests = [
        (
            "request.get_permissions",
            50,
            Request::GetPermissions { package: package() },
        ),
        (
            "request.set_permission",
            51,
            Request::SetPermission {
                package: package(),
                name: overlay.into(),
                allowed: true,
            },
        ),
    ];
    let setting = |name: &str, state| PermissionSetting {
        name: name.into(),
        state,
    };
    let responses = [(
        "response.permissions",
        51,
        Response::Permissions {
            settings: vec![
                setting("android.permission-group.CAMERA", PermissionState::Once),
                setting("android.permission-group.LOCATION", PermissionState::Off),
                setting(
                    "android.permission-group.CONTACTS",
                    PermissionState::OnButOffInWindows,
                ),
                setting(overlay, PermissionState::On),
            ],
        },
    )];
    let mut expected = String::from(
        "# Golden payloads of the sysd pipe protocol, version 1: what the user allowed an app.\n\
         # <name> <request id> <payload hex: header and body, no length prefix>\n\
         # Generated by crates/andruna-ipc/tests/golden.rs; do not edit by hand.\n",
    );
    for (name, id, req) in requests {
        expected.push_str(&format!("{name} {id} {}\n", hex(&req.encode(id))));
        assert_eq!(Request::decode(&req.encode(id)), Ok((id, req)));
    }
    for (name, id, resp) in responses {
        expected.push_str(&format!("{name} {id} {}\n", hex(&resp.encode(id))));
        assert_eq!(Response::decode(&resp.encode(id)), Ok((id, resp)));
    }
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/v1-permissions.txt");
    if std::env::var_os("ANDRUNA_BLESS").is_some() {
        std::fs::write(&path, &expected).unwrap();
    }
    let actual = std::fs::read_to_string(&path)
        .unwrap()
        .replace("\r\n", "\n");
    assert_eq!(actual, expected, "{} is out of date", path.display());
}

fn render() -> String {
    let mut out = String::from(
        "# Golden payloads of the sysd pipe protocol, version 1.\n\
         # <name> <request id> <payload hex: header and body, no length prefix>\n\
         # Generated by crates/andruna-ipc/tests/golden.rs; do not edit by hand.\n",
    );
    for (name, id, req) in requests() {
        out.push_str(&format!("{name} {id} {}\n", hex(&req.encode(id))));
    }
    for (name, id, resp) in responses() {
        out.push_str(&format!("{name} {id} {}\n", hex(&resp.encode(id))));
    }
    out
}

#[test]
fn golden_payloads() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/v1.txt");
    let expected = render();
    if std::env::var_os("ANDRUNA_BLESS").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &expected).unwrap();
    }
    let actual = std::fs::read_to_string(&path)
        .unwrap()
        .replace("\r\n", "\n");
    assert_eq!(actual, expected, "{} is out of date", path.display());

    for (_, id, req) in requests() {
        assert_eq!(Request::decode(&req.encode(id)), Ok((id, req)));
    }
    for (_, id, resp) in responses() {
        assert_eq!(Response::decode(&resp.encode(id)), Ok((id, resp)));
    }
}

#[test]
fn golden_network_payloads() {
    use andruna_ipc::{AdapterInfo, AppNetworkState, ProxyKind, ProxyMode};
    let package = || "com.example.app".to_string();
    let proxy = |password: Option<&str>, kind| Request::SetAppProxy {
        package: package(),
        mode: ProxyMode::Own,
        host: "proxy.example".into(),
        port: 3128,
        user: "me".into(),
        password: password.map(Into::into),
        kind: Some((kind, kind == ProxyKind::Socks5)),
    };
    let requests = [
        (
            "request.get_app_network",
            60,
            Request::GetAppNetwork { package: package() },
        ),
        (
            "request.set_app_proxy",
            61,
            proxy(Some("s3cret"), ProxyKind::Http),
        ),
        (
            "request.set_app_proxy_keep",
            62,
            proxy(None, ProxyKind::Http),
        ),
        (
            "request.set_app_proxy_socks5",
            64,
            proxy(Some("s3cret"), ProxyKind::Socks5),
        ),
        (
            "request.set_app_adapter",
            63,
            Request::SetAppAdapter {
                package: package(),
                id: "{A1}".into(),
                fall_back: true,
            },
        ),
    ];
    assert!(!format!("{:?}", requests[1].2).contains("s3cret"));
    let state = |mode| AppNetworkState {
        mode,
        kind: ProxyKind::Http,
        all: false,
        host: "proxy.example".into(),
        port: 3128,
        user: "me".into(),
        has_password: true,
        adapter: "{A1}".into(),
        adapter_name: "Work VPN".into(),
        fall_back: true,
        connected: false,
        adapters: vec![AdapterInfo {
            id: "{B2}".into(),
            name: "Wi-Fi".into(),
        }],
    };
    let responses = [
        (
            "response.app_network",
            60,
            Response::AppNetwork(state(ProxyMode::Own)),
        ),
        (
            "response.app_network_unreadable",
            61,
            Response::AppNetwork(AppNetworkState {
                adapters: vec![],
                ..state(ProxyMode::Unreadable)
            }),
        ),
        (
            "response.app_network_socks5",
            62,
            Response::AppNetwork(AppNetworkState {
                kind: ProxyKind::Socks5,
                all: true,
                ..state(ProxyMode::Own)
            }),
        ),
    ];
    let mut expected = String::from(
        "# Golden payloads of the sysd pipe protocol, version 1: an app's proxy and adapter.\n\
         # <name> <request id> <payload hex: header and body, no length prefix>\n\
         # Generated by crates/andruna-ipc/tests/golden.rs; do not edit by hand.\n",
    );
    for (name, id, req) in &requests {
        expected.push_str(&format!("{name} {id} {}\n", hex(&req.encode(*id))));
        assert_eq!(Request::decode(&req.encode(*id)), Ok((*id, req.clone())));
    }
    for (name, id, resp) in responses {
        expected.push_str(&format!("{name} {id} {}\n", hex(&resp.encode(id))));
        assert_eq!(Response::decode(&resp.encode(id)), Ok((id, resp)));
    }
    // From before there was a kind: nothing is said of it, and what sysd
    // answers is an HTTP proxy.
    let (_, id, now) = &requests[1];
    let mut before = now.encode(*id);
    before.truncate(before.len() - 2);
    let (_, old) = Request::decode(&before).unwrap();
    assert!(
        matches!(&old, Request::SetAppProxy { kind: None, .. }),
        "{old:?}"
    );
    assert_eq!(old.encode(*id), before);
    let now = Response::AppNetwork(state(ProxyMode::Own));
    let mut before = now.encode(60);
    before.truncate(before.len() - 2);
    assert_eq!(Response::decode(&before), Ok((60, now)));
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/v1-network.txt");
    if std::env::var_os("ANDRUNA_BLESS").is_some() {
        std::fs::write(&path, &expected).unwrap();
    }
    let actual = std::fs::read_to_string(&path)
        .unwrap()
        .replace("\r\n", "\n");
    assert_eq!(actual, expected, "{} is out of date", path.display());
}
