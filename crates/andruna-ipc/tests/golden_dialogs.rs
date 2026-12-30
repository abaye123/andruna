//! Golden payloads of the kinds 0x0020..=0x002F (system dialogs) and
//! 0x0040..=0x004F (location settings, ADR 0136), in
//! `tests/golden/v1-dialogs.txt`, in the format of `tests/golden.rs`. The
//! manager's codec (`ui/`) is tested against the same file.
//! `ANDRUNA_BLESS=1 cargo test -p andruna-ipc --test golden_dialogs`
//! rewrites it after an intended change.

use andruna_ipc::{
    AccountAccessDialog, AccountsDialog, CameraSourceDialog, ChooserDialog, ChooserTarget,
    CrashDialog, Dialog, DialogBody, ErrorCode, FilePickerDialog, FrameImageDialog, InstallDialog,
    InstallFailedDialog, InstallSetDialog, LocationUses, ManualLocation, MediaRequestDialog,
    PermissionDialog, PickedDocument, PickerMode, Request, Response, TakePictureDialog,
    UninstallDialog, WifiJoinDialog, WifiNetwork, WindowsLocation, choice,
};

fn haifa() -> ManualLocation {
    ManualLocation {
        latitude_e7: 328_191_000,
        longitude_e7: 349_983_000,
        accuracy_m: 9_000,
        label: "\u{5d7}\u{5d9}\u{5e4}\u{5d4}, Israel".into(),
    }
}

fn picker(mode: PickerMode) -> DialogBody {
    DialogBody::FilePicker(FilePickerDialog {
        mode,
        mime_types: vec!["image/*".into(), "application/pdf".into()],
        patterns: vec!["*.png".into(), "*.jpg".into(), "*.pdf".into()],
        multiple: mode == PickerMode::Open,
        suggested_name: if mode == PickerMode::Create {
            "\u{5d3}\u{5d5}\u{5d7}.pdf".into()
        } else {
            String::new()
        },
        initial_dir: r"C:\Users\user\Pictures".into(),
    })
}

fn camera() -> DialogBody {
    DialogBody::Permission(PermissionDialog {
        group: "android.permission-group.CAMERA".into(),
        permissions: vec!["android.permission.CAMERA".into()],
        one_time: true,
        windows_location: WindowsLocation::Unknown,
    })
}

fn camera_source() -> DialogBody {
    DialogBody::CameraSource(CameraSourceDialog {
        camera: "Integrated Camera".into(),
    })
}

fn chooser() -> DialogBody {
    DialogBody::Chooser(ChooserDialog {
        title: "\u{5e9}\u{5ea}\u{5e3}".into(),
        targets: vec![
            ChooserTarget {
                package: "com.example.mail".into(),
                activity: "com.example.mail.Compose".into(),
                label: "Mail".into(),
                detail: "New message".into(),
                icon_png: r"C:\x\icon.png".into(),
            },
            ChooserTarget {
                package: String::new(),
                activity: "org.andruna.windowshandlers.WindowsHandler".into(),
                label: "Outlook".into(),
                detail: String::new(),
                icon_png: String::new(),
            },
        ],
        offer_always: true,
    })
}

fn requests() -> Vec<(&'static str, u32, Request)> {
    vec![
        (
            "request.wait_dialog",
            20,
            Request::WaitDialog {
                locale: "he-IL".into(),
                timeout_ms: 25_000,
            },
        ),
        (
            "request.dialog_shown",
            21,
            Request::DialogShown {
                id: 0x0102_0304_0506_0708,
            },
        ),
        (
            "request.finish_dialog",
            22,
            Request::FinishDialog {
                id: 5,
                choice: choice::ALLOW_ONCE,
            },
        ),
        (
            "request.request_dialog_permission",
            23,
            Request::RequestDialog {
                package: "com.example.camera".into(),
                body: camera(),
                timeout_ms: 60_000,
            },
        ),
        (
            "request.request_dialog_crash",
            24,
            Request::RequestDialog {
                package: "com.example.app".into(),
                body: DialogBody::Crash(CrashDialog {
                    pid: 4242,
                    exit_code: 0xC000_0005,
                    reason: "java.lang.IllegalStateException: boom".into(),
                    closed: false,
                    not_opened: false,
                    details: String::new(),
                }),
                timeout_ms: 1000,
            },
        ),
        (
            "request.request_dialog_picker_open",
            25,
            Request::RequestDialog {
                package: "com.example.notes".into(),
                body: picker(PickerMode::Open),
                timeout_ms: 600_000,
            },
        ),
        (
            "request.request_dialog_picker_create",
            26,
            Request::RequestDialog {
                package: "com.example.notes".into(),
                body: picker(PickerMode::Create),
                timeout_ms: 600_000,
            },
        ),
        (
            "request.finish_picker",
            27,
            Request::FinishPicker {
                id: 9,
                paths: vec![
                    r"C:\Users\user\Pictures\a.png".into(),
                    "C:\\Users\\user\\Pictures\\\u{5ea}\u{5de}\u{5d5}\u{5e0}\u{5d4}.jpg".into(),
                ],
            },
        ),
        (
            "request.request_dialog_camera_source",
            28,
            Request::RequestDialog {
                package: "com.example.bank".into(),
                body: camera_source(),
                timeout_ms: 60_000,
            },
        ),
        (
            "request.request_dialog_chooser",
            29,
            Request::RequestDialog {
                package: "com.example.bank".into(),
                body: chooser(),
                timeout_ms: 60_000,
            },
        ),
        (
            "request.request_dialog_accounts",
            43,
            Request::RequestDialog {
                package: "com.example.mail".into(),
                body: accounts(),
                timeout_ms: 60_000,
            },
        ),
        (
            "request.request_dialog_take_picture",
            46,
            Request::RequestDialog {
                package: "com.example.chat".into(),
                body: take_picture(),
                timeout_ms: 60_000,
            },
        ),
        (
            "request.request_dialog_frame_image",
            48,
            Request::RequestDialog {
                package: "com.example.bank".into(),
                body: frame_image(),
                timeout_ms: 60_000,
            },
        ),
        (
            "request.get_location_settings",
            40,
            Request::GetLocationSettings {
                package: "com.example.maps".into(),
            },
        ),
        (
            "request.set_manual_location_app",
            41,
            Request::SetManualLocation {
                package: "com.example.maps".into(),
                location: Some(haifa()),
            },
        ),
        (
            "request.set_manual_location_all_clear",
            42,
            Request::SetManualLocation {
                package: String::new(),
                location: None,
            },
        ),
    ]
}

fn frame_image() -> DialogBody {
    DialogBody::FrameImage(FrameImageDialog {
        path: r"C:\Users\user\AppData\Local\Andruna\system\framing\1a2b.jpg".into(),
        width: 1920,
        height: 1080,
    })
}

fn take_picture() -> DialogBody {
    DialogBody::TakePicture(TakePictureDialog {
        folder: r"C:\Users\user\AppData\Local\Andruna\system\captures\1a2b".into(),
        image: true,
    })
}

fn accounts() -> DialogBody {
    DialogBody::Accounts(AccountsDialog {
        names: vec!["user@example.org".into(), "dana".into()],
        apps: vec![String::new(), "Notes".into()],
    })
}

fn responses() -> Vec<(&'static str, u32, Response)> {
    vec![
        (
            "response.dialogs_account_access",
            45,
            Response::Dialogs {
                cancelled: vec![],
                dialog: Some(Dialog {
                    id: 17,
                    package: "com.example.tasks".into(),
                    label: "Tasks".into(),
                    icon_png: String::new(),
                    body: DialogBody::AccountAccess(AccountAccessDialog {
                        account: "dana".into(),
                        app: "Notes".into(),
                    }),
                }),
            },
        ),
        (
            "response.dialogs_media_request",
            50,
            Response::Dialogs {
                cancelled: vec![],
                dialog: Some(Dialog {
                    id: 18,
                    package: "com.example.gallery".into(),
                    label: "Gallery".into(),
                    icon_png: String::new(),
                    body: DialogBody::MediaRequest(MediaRequestDialog {
                        action: 5,
                        count: 3,
                        names: vec!["a.jpg".into(), "\u{5d3}.jpg".into()],
                    }),
                }),
            },
        ),
        (
            "response.dialogs_accounts",
            44,
            Response::Dialogs {
                cancelled: vec![],
                dialog: Some(Dialog {
                    id: 15,
                    package: "com.example.mail".into(),
                    label: "Mail".into(),
                    icon_png: String::new(),
                    body: accounts(),
                }),
            },
        ),
        (
            "response.dialogs_take_picture",
            47,
            Response::Dialogs {
                cancelled: vec![],
                dialog: Some(Dialog {
                    id: 16,
                    package: "com.example.chat".into(),
                    label: "Chat".into(),
                    icon_png: String::new(),
                    body: take_picture(),
                }),
            },
        ),
        (
            "response.dialogs_frame_image",
            49,
            Response::Dialogs {
                cancelled: vec![],
                dialog: Some(Dialog {
                    id: 17,
                    package: "com.example.bank".into(),
                    label: "Bank".into(),
                    icon_png: String::new(),
                    body: frame_image(),
                }),
            },
        ),
        (
            "response.dialogs_permission",
            20,
            Response::Dialogs {
                cancelled: vec![3, 4],
                dialog: Some(Dialog {
                    id: 5,
                    package: "com.example.camera".into(),
                    label: "\u{5de}\u{5e6}\u{5dc}\u{5de}\u{5d4}".into(),
                    icon_png: r"C:\Andruna\app\com.example.camera\icon.png".into(),
                    body: DialogBody::Permission(PermissionDialog {
                        group: "android.permission-group.CONTACTS".into(),
                        permissions: vec![
                            "android.permission.READ_CONTACTS".into(),
                            "android.permission.WRITE_CONTACTS".into(),
                        ],
                        one_time: false,
                        windows_location: WindowsLocation::Unknown,
                    }),
                }),
            },
        ),
        (
            "response.dialogs_location",
            33,
            Response::Dialogs {
                cancelled: vec![],
                dialog: Some(Dialog {
                    id: 10,
                    package: "com.example.maps".into(),
                    label: "Maps".into(),
                    icon_png: String::new(),
                    body: DialogBody::Permission(PermissionDialog {
                        group: "android.permission-group.LOCATION".into(),
                        permissions: vec![
                            "android.permission.ACCESS_FINE_LOCATION".into(),
                            "android.permission.ACCESS_COARSE_LOCATION".into(),
                        ],
                        one_time: true,
                        windows_location: WindowsLocation::NoPosition,
                    }),
                }),
            },
        ),
        (
            "response.dialogs_install",
            44,
            Response::Dialogs {
                cancelled: vec![],
                dialog: Some(Dialog {
                    id: 12,
                    package: "org.example.store".into(),
                    label: "Store".into(),
                    icon_png: r"C:\Andruna\app\org.example.store\icon.png".into(),
                    body: DialogBody::Install(InstallDialog {
                        package: "org.example.notes".into(),
                        label: "\u{5e4}\u{5ea}\u{5e7}\u{5d9}\u{5dd}".into(),
                        icon_png: r"C:\Andruna\cache\inspect\0a1b\icon.png".into(),
                        version_name: "2.1".into(),
                        version_code: 21,
                        installed_version_name: "2.0".into(),
                        installed_version_code: 20,
                        permissions: vec![
                            "android.permission.INTERNET".into(),
                            "android.permission.CAMERA".into(),
                        ],
                        new_permissions: vec!["android.permission.CAMERA".into()],
                        ..InstallDialog::default()
                    }),
                }),
            },
        ),
        (
            "response.dialogs_install_newer_data",
            44,
            Response::Dialogs {
                cancelled: vec![],
                dialog: Some(Dialog {
                    id: 18,
                    package: "org.example.store".into(),
                    label: "Store".into(),
                    icon_png: String::new(),
                    body: DialogBody::Install(InstallDialog {
                        package: "org.example.notes".into(),
                        label: "Notes".into(),
                        version_name: "2.1".into(),
                        version_code: 21,
                        newer_data_version_code: 30,
                        newer_data_version_name: "3.0".into(),
                        ..InstallDialog::default()
                    }),
                }),
            },
        ),
        (
            "response.dialogs_install_set",
            44,
            Response::Dialogs {
                cancelled: vec![],
                dialog: Some(Dialog {
                    id: 15,
                    package: "org.example.store".into(),
                    label: "Store".into(),
                    icon_png: String::new(),
                    body: DialogBody::InstallSet(InstallSetDialog {
                        apps: vec![
                            InstallDialog {
                                package: "org.example.notes".into(),
                                label: "Notes".into(),
                                icon_png: r"C:\Andruna\cache\inspect\0a1b\icon.png".into(),
                                version_name: "2.1".into(),
                                version_code: 21,
                                installed_version_name: "2.0".into(),
                                installed_version_code: 20,
                                permissions: vec!["android.permission.CAMERA".into()],
                                new_permissions: vec!["android.permission.CAMERA".into()],
                                ..InstallDialog::default()
                            },
                            InstallDialog {
                                package: "org.example.extra".into(),
                                label: "Extra".into(),
                                version_name: "1".into(),
                                version_code: 1,
                                ..InstallDialog::default()
                            },
                        ],
                    }),
                }),
            },
        ),
        (
            "response.dialogs_wifi_join",
            46,
            Response::Dialogs {
                cancelled: vec![],
                dialog: Some(Dialog {
                    id: 17,
                    package: "org.example.lamp".into(),
                    label: "Lamp".into(),
                    icon_png: String::new(),
                    body: DialogBody::WifiJoin(WifiJoinDialog {
                        networks: vec![
                            WifiNetwork {
                                name: "Lamp-1".into(),
                                secured: false,
                                bars: 4,
                            },
                            WifiNetwork {
                                name: "\u{5de}\u{5e0}\u{5d5}\u{5e8}\u{5d4}".into(),
                                secured: true,
                                bars: WifiNetwork::NOT_HEARD,
                            },
                        ],
                        leaves: true,
                    }),
                }),
            },
        ),
        (
            "response.dialogs_uninstall",
            45,
            Response::Dialogs {
                cancelled: vec![],
                dialog: Some(Dialog {
                    id: 13,
                    package: "org.example.store".into(),
                    label: "Store".into(),
                    icon_png: String::new(),
                    body: DialogBody::Uninstall(UninstallDialog {
                        package: "org.example.notes".into(),
                        label: "Notes".into(),
                        icon_png: String::new(),
                    }),
                }),
            },
        ),
        (
            "response.dialogs_install_failed",
            45,
            Response::Dialogs {
                cancelled: vec![],
                dialog: Some(Dialog {
                    id: 14,
                    package: "org.example.store".into(),
                    label: "Store".into(),
                    icon_png: String::new(),
                    body: DialogBody::InstallFailed(InstallFailedDialog {
                        package: "org.example.notes".into(),
                        label: "Notes".into(),
                        icon_png: String::new(),
                        status: 5,
                    }),
                }),
            },
        ),
        (
            "response.location_settings",
            40,
            Response::LocationSettings {
                windows: WindowsLocation::Off,
                gnss: true,
                app: Some(haifa()),
                all: None,
                uses: LocationUses::DIRECT.with(LocationUses::MICROG),
            },
        ),
        (
            "response.location_settings_empty",
            41,
            Response::LocationSettings {
                windows: WindowsLocation::Available,
                gnss: false,
                app: None,
                all: Some(haifa()),
                uses: LocationUses::default(),
            },
        ),
        (
            "response.manual_location_set",
            42,
            Response::ManualLocationSet,
        ),
        (
            "response.dialogs_crash",
            21,
            Response::Dialogs {
                cancelled: vec![],
                dialog: Some(Dialog {
                    id: 6,
                    package: "com.example.app".into(),
                    label: "Example".into(),
                    icon_png: String::new(),
                    body: DialogBody::Crash(CrashDialog {
                        pid: 4242,
                        exit_code: 1,
                        reason: String::new(),
                        closed: false,
                        not_opened: false,
                        details: String::new(),
                    }),
                }),
            },
        ),
        (
            "response.dialogs_crash_details",
            28,
            Response::Dialogs {
                cancelled: vec![],
                dialog: Some(Dialog {
                    id: 8,
                    package: "com.example.app".into(),
                    label: "Example".into(),
                    icon_png: String::new(),
                    body: DialogBody::Crash(CrashDialog {
                        pid: 4244,
                        exit_code: 0xE0A0_0086,
                        reason: "fdsan".into(),
                        closed: false,
                        not_opened: false,
                        details: "Version: 1.2 (34)\n#0 0x1 libc.so+0x1".into(),
                    }),
                }),
            },
        ),
        (
            "response.dialogs_closed",
            27,
            Response::Dialogs {
                cancelled: vec![],
                dialog: Some(Dialog {
                    id: 7,
                    package: "com.example.app".into(),
                    label: "Example".into(),
                    icon_png: String::new(),
                    body: DialogBody::Crash(CrashDialog {
                        pid: 4243,
                        exit_code: 3,
                        reason: "the app closed itself".into(),
                        closed: true,
                        not_opened: false,
                        details: String::new(),
                    }),
                }),
            },
        ),
        (
            "response.dialogs_not_opened",
            36,
            Response::Dialogs {
                cancelled: vec![],
                dialog: Some(Dialog {
                    id: 14,
                    package: "com.example.app".into(),
                    label: "Example".into(),
                    icon_png: String::new(),
                    body: DialogBody::Crash(CrashDialog {
                        pid: 4245,
                        exit_code: 1,
                        reason: "the app was not started: the app is disabled".into(),
                        closed: true,
                        not_opened: true,
                        details: "Version: 1.2 (34)".into(),
                    }),
                }),
            },
        ),
        (
            "response.dialogs_empty",
            22,
            Response::Dialogs {
                cancelled: vec![],
                dialog: None,
            },
        ),
        (
            "response.dialog_shown_noted",
            23,
            Response::DialogShownNoted,
        ),
        ("response.dialog_finished", 24, Response::DialogFinished),
        (
            "response.dialog_result",
            25,
            Response::DialogResult {
                choice: choice::DENY,
                shown_us: 41_250,
            },
        ),
        (
            "response.dialogs_picker_tree",
            30,
            Response::Dialogs {
                cancelled: vec![],
                dialog: Some(Dialog {
                    id: 9,
                    package: "com.example.notes".into(),
                    label: "Notes".into(),
                    icon_png: String::new(),
                    body: picker(PickerMode::OpenTree),
                }),
            },
        ),
        (
            "response.pick_result",
            31,
            Response::PickResult {
                shown_us: 52_000,
                documents: vec![PickedDocument {
                    uri:
                        "content://org.andruna.documents/document/0123456789abcdef0123456789abcdef"
                            .into(),
                    display_name: "\u{5ea}\u{5de}\u{5d5}\u{5e0}\u{5d4}.jpg".into(),
                    mime_type: "image/jpeg".into(),
                    size: 48_213,
                }],
            },
        ),
        (
            "response.pick_result_cancelled",
            32,
            Response::PickResult {
                shown_us: 0,
                documents: vec![],
            },
        ),
        (
            "response.dialogs_camera_source",
            34,
            Response::Dialogs {
                cancelled: vec![],
                dialog: Some(Dialog {
                    id: 11,
                    package: "com.example.bank".into(),
                    label: "Bank".into(),
                    icon_png: String::new(),
                    body: camera_source(),
                }),
            },
        ),
        (
            "response.dialogs_chooser",
            35,
            Response::Dialogs {
                cancelled: vec![],
                dialog: Some(Dialog {
                    id: 12,
                    package: "com.example.bank".into(),
                    label: "Bank".into(),
                    icon_png: String::new(),
                    body: chooser(),
                }),
            },
        ),
        (
            "response.error_no_dialog_host",
            26,
            Response::error(ErrorCode::NoDialogHost, "no manager"),
        ),
        (
            "response.error_unknown_dialog",
            27,
            Response::error(ErrorCode::UnknownDialog, "x"),
        ),
        (
            "response.error_invalid_choice",
            28,
            Response::error(ErrorCode::InvalidChoice, "x"),
        ),
        (
            "response.error_dialog_timed_out",
            29,
            Response::error(ErrorCode::DialogTimedOut, "x"),
        ),
    ]
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn render() -> String {
    let mut out = String::from(
        "# Golden payloads of the sysd pipe protocol, version 1, kinds 0x0020..=0x002F and 0x0040..=0x004F.\n\
         # <name> <request id> <payload hex: header and body, no length prefix>\n\
         # Generated by crates/andruna-ipc/tests/golden_dialogs.rs; do not edit by hand.\n",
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
fn golden_dialog_payloads() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/v1-dialogs.txt");
    let expected = render();
    if std::env::var_os("ANDRUNA_BLESS").is_some() {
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
