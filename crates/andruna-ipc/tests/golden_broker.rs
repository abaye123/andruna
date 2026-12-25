//! Golden parts of the broker channel (`andruna_ipc::broker`), in
//! `tests/golden/v1-broker.txt`. The system server's Java codec
//! (`java/services/src/org/andruna/server/broker/BrokerCodec.java`) is
//! tested against the same file (`python java/services/build.py --test`).
//! `ANDRUNA_BLESS=1 cargo test -p andruna-ipc --test golden_broker`
//! rewrites it after an intended change.

use andruna_ipc::accessibility;
use andruna_ipc::account;
use andruna_ipc::broker::{
    Call, Caller, ChooseTarget, Clip, ClipImage, ClipItem, DocumentInfo, DownloadArea,
    DownloadEvent, DownloadPart, DownloadRequest, DragStep, ErrorCode, Fix, Grant, HelloState,
    InstallPart, KeptInstall, LocationAnswer, LocationMode, Message, Notice, OWN_DRAG, PickAction,
    PrintOutcome, PrintSetup, Reply, Secret, decode_single, doc_flags, fix_source, hello, passkey,
};
use andruna_ipc::contacts;
use andruna_ipc::passwords;
use andruna_ipc::speech;

const PATH: &str = "tests/golden/v1-broker.txt";

fn app() -> Caller {
    Caller {
        uid: 10_042,
        package: "com.example.notes".into(),
        pid: 4_321,
    }
}

fn clip() -> Clip {
    Clip {
        label: "\u{5e7}\u{5d9}\u{5e9}\u{5d5}\u{5e8}".into(),
        mime_types: vec!["text/plain".into(), "text/html".into()],
        sensitive: true,
        timestamp_ms: 1_795_000_000_000,
        source: "com.example.notes".into(),
        items: vec![
            ClipItem {
                text: Some("\u{5e9}\u{5dc}\u{5d5}\u{5dd} world".into()),
                html: Some("<b>\u{5e9}\u{5dc}\u{5d5}\u{5dd}</b>".into()),
                uri: None,
                image: None,
            },
            ClipItem {
                text: None,
                html: None,
                uri: Some("content://org.andruna.clipboard/image/7".into()),
                image: Some(ClipImage {
                    mime_type: "image/png".into(),
                    bytes: vec![0x89, b'P', b'N', b'G'],
                }),
            },
        ],
    }
}

fn messages() -> Vec<(&'static str, u32, Message)> {
    let c = app();
    vec![
        (
            "call.clip_set",
            1,
            Message::Call(Call::ClipSet {
                caller: c.clone(),
                clip: clip(),
            }),
        ),
        (
            "call.clip_get",
            2,
            Message::Call(Call::ClipGet { caller: c.clone() }),
        ),
        (
            "call.clip_description",
            3,
            Message::Call(Call::ClipDescription { caller: c.clone() }),
        ),
        (
            "call.clip_has",
            4,
            Message::Call(Call::ClipHas { caller: c.clone() }),
        ),
        (
            "call.clip_clear",
            5,
            Message::Call(Call::ClipClear { caller: c.clone() }),
        ),
        (
            "call.clip_watch",
            6,
            Message::Call(Call::ClipWatch {
                caller: c.clone(),
                on: true,
            }),
        ),
        (
            "call.clip_open",
            7,
            Message::Call(Call::ClipOpen {
                caller: c.clone(),
                uri: "content://org.andruna.clipboard/image/7".into(),
            }),
        ),
        (
            "call.doc_pick",
            8,
            Message::Call(Call::DocPick {
                caller: c.clone(),
                action: PickAction::Create,
                mime_types: vec!["text/plain".into()],
                multiple: false,
                suggested_name: "\u{5d3}\u{5d5}\u{5d7}.txt".into(),
                initial_uri: String::new(),
            }),
        ),
        (
            "call.doc_pick_tree",
            9,
            Message::Call(Call::DocPick {
                caller: c.clone(),
                action: PickAction::OpenTree,
                mime_types: vec![],
                multiple: false,
                suggested_name: String::new(),
                initial_uri: "content://org.andruna.documents/tree/ab".into(),
            }),
        ),
        (
            "call.doc_open",
            10,
            Message::Call(Call::DocOpen {
                caller: c.clone(),
                uri: "content://org.andruna.documents/document/ab".into(),
                mode: "rw".into(),
            }),
        ),
        (
            "call.doc_query",
            11,
            Message::Call(Call::DocQuery {
                caller: c.clone(),
                uri: "u".into(),
            }),
        ),
        (
            "call.doc_children",
            12,
            Message::Call(Call::DocChildren {
                caller: c.clone(),
                uri: "u".into(),
            }),
        ),
        (
            "call.doc_create",
            13,
            Message::Call(Call::DocCreate {
                caller: c.clone(),
                parent_uri: "u".into(),
                mime_type: "text/plain".into(),
                display_name: "b.txt".into(),
            }),
        ),
        (
            "call.doc_delete",
            14,
            Message::Call(Call::DocDelete {
                caller: c.clone(),
                uri: "u".into(),
            }),
        ),
        (
            "call.media_open",
            60,
            Message::Call(Call::MediaOpen {
                caller: c.clone(),
                path: "DCIM/Camera/IMG_1.jpg".into(),
                mode: "rw".into(),
                reader: "com.example.gallery".into(),
            }),
        ),
        (
            "call.media_delete",
            61,
            Message::Call(Call::MediaDelete {
                caller: c.clone(),
                path: "Pictures/a.png".into(),
            }),
        ),
        (
            "call.storage_mkdirs",
            62,
            Message::Call(Call::StorageMkdirs {
                caller: c.clone(),
                path: "Android/data/com.example.notes/cache".into(),
            }),
        ),
        (
            "call.doc_persist",
            15,
            Message::Call(Call::DocPersist {
                caller: c.clone(),
                uri: "u".into(),
                take: false,
            }),
        ),
        (
            "call.doc_persisted",
            16,
            Message::Call(Call::DocPersisted { caller: c.clone() }),
        ),
        (
            "call.keystore",
            40,
            Message::Call(Call::Keystore {
                caller: c.clone(),
                // andruna-keystore's Count request; the broker carries it
                // as bytes.
                request: vec![4],
            }),
        ),
        (
            "reply.keystore",
            41,
            Message::Reply(Reply::Keystore(vec![0x83, 2, 0, 0, 0])),
        ),
        (
            "call.permission_request",
            42,
            Message::Call(Call::PermissionRequest {
                caller: c.clone(),
                permissions: vec![
                    "android.permission.RECORD_AUDIO".into(),
                    "android.permission.INTERNET".into(),
                ],
            }),
        ),
        (
            "reply.permission_results",
            43,
            Message::Reply(Reply::PermissionResults(vec![true, false])),
        ),
        (
            "call.share_write",
            100,
            Message::Call(Call::ShareWrite {
                caller: c.clone(),
                share: 0x1234_5678,
                name: "holiday.png".into(),
                mime_type: "image/png".into(),
            }),
        ),
        (
            "call.share",
            101,
            Message::Call(Call::Share {
                caller: c.clone(),
                share: 0x1234_5678,
                title: "\u{5d0} subject".into(),
                text: "a shared word".into(),
            }),
        ),
        (
            "call.share_abandon",
            102,
            Message::Call(Call::ShareAbandon {
                caller: c.clone(),
                share: 0x1234_5678,
            }),
        ),
        (
            "call.take_picture",
            151,
            Message::Call(Call::TakePicture { caller: c.clone() }),
        ),
        (
            "call.print_open",
            180,
            Message::Call(Call::PrintOpen {
                caller: c.clone(),
                job: 9,
                title: "Notes".into(),
                width: 11_690,
                height: 8_270,
                mono: true,
            }),
        ),
        (
            "call.print_page",
            181,
            Message::Call(Call::PrintPage {
                caller: c.clone(),
                job: 9,
            }),
        ),
        (
            "call.print_draw",
            182,
            Message::Call(Call::PrintDraw {
                caller: c.clone(),
                job: 9,
            }),
        ),
        (
            "call.print_end",
            183,
            Message::Call(Call::PrintEnd {
                caller: c.clone(),
                job: 9,
                outcome: PrintOutcome::Failed,
            }),
        ),
        (
            "reply.print_setup",
            180,
            Message::Reply(Reply::PrintSetup(PrintSetup {
                printer: "Office".into(),
                width: 8_270,
                height: 11_690,
                left: 160,
                top: 170,
                right: 180,
                bottom: 190,
                dpi: 300,
                pixel_width: 2_481,
                pixel_height: 3_507,
                color: true,
                ranges: vec![(0, 1), (4, 4)],
            })),
        ),
        (
            "reply.print_drawn",
            182,
            Message::Reply(Reply::PrintDrawn { drawn: true }),
        ),
        (
            "reply.share_result",
            103,
            Message::Reply(Reply::ShareResult {
                shared: true,
                target: "Mail".into(),
            }),
        ),
        (
            "call.install_write",
            90,
            Message::Call(Call::InstallWrite {
                caller: c.clone(),
                session: 0x1234_5678,
                name: "base.apk".into(),
                offset: 0x1_0000_0002,
                length: 0x2_0000_0003,
            }),
        ),
        (
            "call.install_copy",
            90,
            Message::Call(Call::InstallCopy {
                caller: c.clone(),
                session: 0x1234_5678,
                path: "/sdcard/Download/a.apk".into(),
            }),
        ),
        (
            "call.install_sync",
            90,
            Message::Call(Call::InstallSync {
                caller: Caller {
                    uid: 1000,
                    pid: 0,
                    package: "android".into(),
                },
                kept: vec![
                    KeptInstall {
                        owner: c.clone(),
                        session: 0x1234_5678,
                        files: true,
                    },
                    KeptInstall {
                        owner: Caller {
                            uid: 10_050,
                            pid: 0,
                            package: "org.example.b".into(),
                        },
                        session: 7,
                        files: false,
                    },
                ],
            }),
        ),
        (
            "reply.install_sessions",
            90,
            Message::Reply(Reply::InstallSessions(vec![0x1234_5678, 7])),
        ),
        (
            "call.install_commit",
            91,
            Message::Call(Call::InstallCommit {
                caller: c.clone(),
                session: 0x1234_5678,
                intent: true,
                parts: vec![
                    InstallPart {
                        session: 0x1234_5679,
                        package: "org.example.notes".into(),
                        inherit: true,
                        remove: vec!["config.de".into(), "extra".into()],
                    },
                    InstallPart {
                        session: 0x1234_567a,
                        package: String::new(),
                        inherit: false,
                        remove: vec![],
                    },
                ],
            }),
        ),
        (
            "call.install_abandon",
            92,
            Message::Call(Call::InstallAbandon {
                caller: c.clone(),
                session: 0x1234_5678,
            }),
        ),
        (
            "call.uninstall",
            93,
            Message::Call(Call::Uninstall {
                caller: c.clone(),
                package: "org.example.notes".into(),
            }),
        ),
        (
            "reply.install_result",
            94,
            Message::Reply(Reply::InstallResult {
                status: -25,
                package: "org.example.notes".into(),
                message: "INSTALL_FAILED_VERSION_DOWNGRADE: 3 is older than 4".into(),
                installed: vec![],
            }),
        ),
        (
            "reply.install_result_set",
            94,
            Message::Reply(Reply::InstallResult {
                status: 1,
                package: String::new(),
                message: String::new(),
                installed: vec!["org.example.notes".into(), "org.example.b".into()],
            }),
        ),
        (
            "call.install_failed",
            95,
            Message::Call(Call::InstallFailed {
                caller: c.clone(),
                status: 4,
                package: "org.example.notes".into(),
            }),
        ),
        (
            "call.download_start",
            96,
            Message::Call(Call::DownloadStart {
                caller: c.clone(),
                request: DownloadRequest {
                    id: 12,
                    url: "https://example.org/app.apk".into(),
                    headers: vec!["Cookie: s=1".into(), "X-Token: \u{5d0}".into()],
                    area: DownloadArea::Shared,
                    path: "Download/app.apk".into(),
                    title: "\u{5d0}\u{5e4}\u{5dc}\u{5d9}\u{5e7}\u{5e6}\u{5d9}\u{5d4}".into(),
                    visibility: 1,
                    mime_type: "application/vnd.android.package-archive".into(),
                    part: DownloadPart {
                        path: "Download/app-1.apk".into(),
                        bytes: 0x1_0000_0002,
                        total: 0x2_0000_0003,
                        etag: "\"v1\"".into(),
                        failed: 3,
                    },
                },
            }),
        ),
        (
            "call.download_cancel",
            97,
            Message::Call(Call::DownloadCancel {
                caller: c.clone(),
                id: 12,
                pause: 196,
            }),
        ),
        (
            "call.download_open",
            98,
            Message::Call(Call::DownloadOpen {
                caller: c.clone(),
                area: DownloadArea::Cache,
                path: "app.apk".into(),
                mode: "r".into(),
            }),
        ),
        (
            "call.download_delete",
            99,
            Message::Call(Call::DownloadDelete {
                caller: c.clone(),
                area: DownloadArea::Shared,
                path: "Download/app.apk".into(),
            }),
        ),
        (
            "notice.download",
            0,
            Message::Notice(Notice::Download(DownloadEvent {
                id: 12,
                package: "com.example.notes".into(),
                status: 404,
                bytes: 0x1_0000_0001,
                total: -1,
                path: String::new(),
                mime_type: "text/html".into(),
                url: "https://example.org/moved.apk".into(),
                etag: "\"v2\"".into(),
                failed: 5,
                retry_after: 120,
            })),
        ),
        (
            "call.choose",
            63,
            Message::Call(Call::Choose {
                caller: c.clone(),
                title: "\u{5e9}\u{5ea}\u{5e3}".into(),
                key: "android.intent.action.VIEW geo:".into(),
                targets: vec![
                    ChooseTarget {
                        package: "com.example.maps".into(),
                        activity: "com.example.maps.Show".into(),
                        label: String::new(),
                    },
                    ChooseTarget {
                        package: String::new(),
                        activity: "org.andruna.windowshandlers.WindowsHandler".into(),
                        label: "Maps".into(),
                    },
                ],
            }),
        ),
        ("reply.chosen", 64, Message::Reply(Reply::Chosen(Some(1)))),
        ("reply.chosen_none", 65, Message::Reply(Reply::Chosen(None))),
        (
            "call.bluetooth",
            44,
            Message::Call(Call::Bluetooth {
                caller: c.clone(),
                // andruna-bluetooth's Info request.
                request: vec![1],
            }),
        ),
        (
            "reply.bluetooth",
            45,
            Message::Reply(Reply::Bluetooth(vec![0, 0, 0, 0])),
        ),
        (
            "call.uri_handoff",
            46,
            Message::Call(Call::UriHandoff {
                caller: c.clone(),
                uri: "mailto:a@example.org?subject=%D7%A9%D7%9C%D7%95%D7%9D".into(),
                open: true,
            }),
        ),
        (
            "call.uri_handoff_query",
            47,
            Message::Call(Call::UriHandoff {
                caller: c.clone(),
                uri: "https://example.org/".into(),
                open: false,
            }),
        ),
        (
            "reply.uri_handler",
            46,
            Message::Reply(Reply::UriHandler {
                app_name: "Google Chrome".into(),
            }),
        ),
        (
            "call.hello_status",
            48,
            Message::Call(Call::HelloStatus { caller: c.clone() }),
        ),
        (
            "call.hello_verify",
            49,
            Message::Call(Call::HelloVerify {
                caller: c.clone(),
                request: 7,
                message: "\u{5db}\u{5e0}\u{5d9}\u{5e1}\u{5d4} Notes".into(),
                challenge: 0x8877_6655_4433_2211,
            }),
        ),
        (
            "call.hello_cancel",
            50,
            Message::Call(Call::HelloCancel {
                caller: c.clone(),
                request: 7,
            }),
        ),
        (
            "reply.hello_state",
            48,
            Message::Reply(Reply::HelloState(HelloState {
                availability: hello::AVAILABLE,
                sensors: hello::FINGERPRINT | hello::FACE,
                enrolled: hello::FACE,
                secure_user_id: 0x1122_3344_5566_7788,
            })),
        ),
        (
            "reply.hello_result",
            49,
            Message::Reply(Reply::HelloResult {
                outcome: hello::RETRIES_EXHAUSTED,
            }),
        ),
        (
            "call.passkey",
            51,
            Message::Call(Call::Passkey {
                caller: c.clone(),
                request: 9,
                create: true,
                json: "{\"challenge\":\"AAEC\"}".into(),
            }),
        ),
        (
            "call.passkey_cancel",
            52,
            Message::Call(Call::PasskeyCancel {
                caller: c.clone(),
                request: 9,
            }),
        ),
        (
            "reply.passkey",
            51,
            Message::Reply(Reply::Passkey {
                error: String::new(),
                json: "{\"id\":\"AQ\"}".into(),
            }),
        ),
        (
            "reply.passkey_error",
            52,
            Message::Reply(Reply::Passkey {
                error: passkey::SECURITY.into(),
                json: String::new(),
            }),
        ),
        (
            "notice.bluetooth",
            0,
            Message::Notice(Notice::Bluetooth(vec![4, 2])),
        ),
        (
            "call.wifi",
            149,
            Message::Call(Call::Wifi {
                caller: c.clone(),
                // andruna-wifi's Leave request.
                request: Secret::new(vec![6, 7, 0, 0, 0]),
            }),
        ),
        (
            "reply.wifi",
            150,
            Message::Reply(Reply::Wifi(Secret::new(vec![0, 0, 0, 0]))),
        ),
        ("notice.wifi", 0, Message::Notice(Notice::Wifi(vec![5]))),
        (
            "call.nsd",
            147,
            Message::Call(Call::Nsd {
                caller: c.clone(),
                // andruna-nsd's StopBrowse request.
                request: vec![2, 7, 0, 0, 0],
            }),
        ),
        (
            "reply.nsd",
            148,
            Message::Reply(Reply::Nsd(vec![0, 0, 0, 0])),
        ),
        (
            "notice.nsd",
            0,
            Message::Notice(Notice::Nsd(vec![2, 7, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])),
        ),
        (
            "call.nfc",
            149,
            Message::Call(Call::Nfc {
                caller: c.clone(),
                // andruna-nfc's Poll request.
                request: vec![2, 1, 0],
            }),
        ),
        (
            "reply.nfc",
            150,
            Message::Reply(Reply::Nfc(vec![0, 0, 0, 0])),
        ),
        (
            "notice.nfc",
            0,
            Message::Notice(Notice::Nfc(vec![3, 7, 0, 0, 0])),
        ),
        (
            "notice.location_changed",
            0,
            Message::Notice(Notice::LocationChanged {
                package: "com.example.maps".into(),
            }),
        ),
        ("reply.done", 17, Message::Reply(Reply::Done)),
        ("reply.clip", 18, Message::Reply(Reply::Clip(Some(clip())))),
        ("reply.clip_none", 19, Message::Reply(Reply::Clip(None))),
        (
            "reply.has",
            20,
            Message::Reply(Reply::Has {
                has_clip: true,
                has_text: false,
            }),
        ),
        (
            "reply.handle",
            21,
            Message::Reply(Reply::Handle {
                handle: 0x1A4,
                size: 12,
            }),
        ),
        (
            "reply.docs",
            22,
            Message::Reply(Reply::Docs(vec![
                DocumentInfo {
                    uri: "content://org.andruna.documents/tree/ab/document/ab%2Fc.txt".into(),
                    document_id: "ab/c.txt".into(),
                    display_name: "c.txt".into(),
                    mime_type: "text/plain".into(),
                    size: 3,
                    last_modified_ms: 1_795_000_000_123,
                    flags: doc_flags::SUPPORTS_WRITE | doc_flags::SUPPORTS_DELETE,
                },
                DocumentInfo {
                    uri: "content://org.andruna.documents/tree/ab".into(),
                    document_id: "ab".into(),
                    display_name: "\u{5de}\u{5e1}\u{5de}\u{5db}\u{5d9}\u{5dd}".into(),
                    mime_type: "vnd.android.document/directory".into(),
                    size: 0,
                    last_modified_ms: -1,
                    flags: doc_flags::DIR_SUPPORTS_CREATE,
                },
            ])),
        ),
        (
            "reply.grants",
            23,
            Message::Reply(Reply::Grants(vec![Grant {
                uri: "u".into(),
                read: true,
                write: false,
                persisted_ms: 9,
            }])),
        ),
        (
            "call.location_current",
            30,
            Message::Call(Call::Location {
                caller: c.clone(),
                mode: LocationMode::Current,
                satellite: false,
                max_age_ms: 5_000,
                timeout_ms: 30_000,
            }),
        ),
        (
            "call.location_status",
            31,
            Message::Call(Call::Location {
                caller: c.clone(),
                mode: LocationMode::Status,
                satellite: true,
                max_age_ms: 0,
                timeout_ms: 0,
            }),
        ),
        (
            "call.location_served",
            32,
            Message::Call(Call::Location {
                caller: c.clone(),
                mode: LocationMode::Served,
                satellite: false,
                max_age_ms: 0,
                timeout_ms: 0,
            }),
        ),
        (
            "reply.location",
            30,
            Message::Reply(Reply::Location(LocationAnswer {
                enabled: true,
                gnss: true,
                manual: false,
                fix: Some(Fix {
                    latitude_e9: 32_819_100_123,
                    longitude_e9: -34_998_300_456,
                    accuracy_mm: 35_500,
                    altitude_mm: Some(-12_250),
                    vertical_accuracy_mm: Some(8_000),
                    speed_mm_s: Some(1_250),
                    bearing_mdeg: None,
                    time_ms: 1_795_000_000_000,
                    source: fix_source::WIFI,
                    coarse: false,
                }),
            })),
        ),
        (
            "reply.location_none",
            31,
            Message::Reply(Reply::Location(LocationAnswer {
                enabled: false,
                gnss: false,
                manual: true,
                fix: None,
            })),
        ),
        (
            "reply.error",
            24,
            Message::Reply(Reply::error(ErrorCode::Denied, "no grant")),
        ),
        (
            "call.account",
            60,
            Message::Call(Call::Account {
                caller: c.clone(),
                request: account::Request::Token {
                    account: account::Account::new("user@example.org", "com.google"),
                    token_type: "oauth2:email".into(),
                    package: "com.example.notes".into(),
                }
                .encode(),
            }),
        ),
        (
            "reply.account",
            60,
            Message::Reply(Reply::Account(
                account::Response::Value(Some(Secret::from("ya29.made-up-token"))).encode(),
            )),
        ),
        (
            "notice.accounts_changed",
            0,
            Message::Notice(Notice::AccountsChanged),
        ),
        (
            "call.passwords",
            61,
            Message::Call(Call::Passwords {
                caller: c.clone(),
                request: passwords::Request::State.encode(),
            }),
        ),
        (
            "reply.passwords",
            61,
            Message::Reply(Reply::Passwords(
                passwords::Response::Closed { by_user: true }.encode(),
            )),
        ),
        (
            "notice.passwords_changed",
            0,
            Message::Notice(Notice::PasswordsChanged),
        ),
        (
            "call.contacts",
            62,
            Message::Call(Call::Contacts {
                caller: c.clone(),
                request: contacts::Request::List { known: 7 }.encode(),
            }),
        ),
        (
            "reply.contacts",
            62,
            Message::Reply(Reply::Contacts(contacts::Response::Unchanged.encode())),
        ),
        (
            "notice.contacts_changed",
            0,
            Message::Notice(Notice::ContactsChanged),
        ),
        (
            "call.media",
            63,
            Message::Call(Call::Media {
                caller: c.clone(),
                request: vec![1],
            }),
        ),
        ("reply.media", 63, Message::Reply(Reply::Media(vec![0x83]))),
        (
            "notice.media_changed",
            0,
            Message::Notice(Notice::MediaChanged),
        ),
        (
            "call.accessibility_update",
            64,
            Message::Call(Call::AccessibilityUpdate {
                caller: c.clone(),
                window: 2,
                update: Secret::new(accessibility::Update::Acted { seq: 5, done: true }.encode()),
            }),
        ),
        (
            "notice.accessibility",
            0,
            Message::Notice(Notice::Accessibility {
                package: c.package.clone(),
                pid: 4242,
                window: 2,
                request: Secret::new(accessibility::Request::Windows { seq: 1 }.encode()),
            }),
        ),
        (
            "notice.screen_reader",
            0,
            Message::Notice(Notice::ScreenReader { on: true }),
        ),
        (
            "call.drag_accept",
            170,
            Message::Call(Call::DragAccept {
                caller: c.clone(),
                drag: 0x1_0000_0002,
                on: true,
            }),
        ),
        (
            "call.drag_start",
            171,
            Message::Call(Call::DragStart {
                caller: c.clone(),
                process: "com.example.notes:mail".into(),
                window: 1,
                drag: OWN_DRAG + 1,
                device: 4,
                pointer: 1,
                shadow: 9,
                hot: (-3, 40),
                per_mille: 707,
            }),
        ),
        (
            "reply.drag_started",
            171,
            Message::Reply(Reply::DragStarted(Some((-1, 640)))),
        ),
        (
            "reply.drag_not_started",
            172,
            Message::Reply(Reply::DragStarted(None)),
        ),
        (
            "call.drag_finish",
            173,
            Message::Call(Call::DragFinish {
                caller: c.clone(),
                drag: OWN_DRAG + 1,
            }),
        ),
        (
            "notice.drag_enter",
            0,
            Message::Notice(Notice::Drag {
                drag: 0x1_0000_0002,
                package: c.package.clone(),
                process: format!("{}:mail", c.package),
                window: 2,
                step: DragStep::Enter {
                    x: -3,
                    y: 640,
                    clip: Clip {
                        mime_types: vec!["image/png".into()],
                        ..Clip::default()
                    },
                },
            }),
        ),
        (
            "notice.drag_move",
            0,
            Message::Notice(Notice::Drag {
                drag: 0x1_0000_0002,
                package: c.package.clone(),
                process: format!("{}:mail", c.package),
                window: 2,
                step: DragStep::Move { x: 12, y: 13 },
            }),
        ),
        (
            "notice.drag_leave",
            0,
            Message::Notice(Notice::Drag {
                drag: 0x1_0000_0002,
                package: c.package.clone(),
                process: format!("{}:mail", c.package),
                window: 2,
                step: DragStep::Leave,
            }),
        ),
        (
            "notice.drag_drop",
            0,
            Message::Notice(Notice::Drag {
                drag: 0x1_0000_0002,
                package: c.package.clone(),
                process: format!("{}:mail", c.package),
                window: 2,
                step: DragStep::Drop {
                    x: 14,
                    y: 15,
                    clip: clip(),
                },
            }),
        ),
        (
            "notice.drag_end",
            0,
            Message::Notice(Notice::Drag {
                drag: 0x1_0000_0002,
                package: c.package.clone(),
                process: format!("{}:mail", c.package),
                window: 2,
                step: DragStep::End,
            }),
        ),
        (
            "call.speech",
            160,
            Message::Call(Call::Speech {
                caller: c.clone(),
                request: speech::Request::Speak {
                    voice: "voice-1".into(),
                    text: "Hello".into(),
                    rate: 100,
                    pitch: 100,
                }
                .encode(),
            }),
        ),
        (
            "reply.speech",
            160,
            Message::Reply(Reply::Speech(
                speech::Response::Speaking { handle: 0x1A4 }.encode(),
            )),
        ),
        (
            "notice.clip_changed",
            0,
            Message::Notice(Notice::ClipChanged {
                callers: vec![
                    c,
                    Caller {
                        uid: 10_050,
                        package: "org.example.b".into(),
                        pid: 0,
                    },
                ],
            }),
        ),
    ]
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn render() -> String {
    let mut s = String::from(
        "# Golden parts of the broker channel, version 2 (crates/andruna-ipc/src/broker.rs).\n\
         # <name> <seq> <part hex: header and body>\n\
         # Generated by crates/andruna-ipc/tests/golden_broker.rs; do not edit by hand.\n",
    );
    for (name, seq, m) in messages() {
        let parts = m.encode(seq);
        assert_eq!(parts.len(), 1, "{name} fits one part");
        assert_eq!(decode_single(&parts[0]).unwrap(), (seq, m), "{name}");
        s.push_str(&format!("{name} {seq} {}\n", hex(&parts[0])));
    }
    s
}

#[test]
fn golden_broker_parts() {
    let want = render();
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(PATH);
    if std::env::var_os("ANDRUNA_BLESS").is_some() {
        std::fs::write(&path, &want).unwrap();
        return;
    }
    let have = std::fs::read_to_string(&path)
        .unwrap_or_default()
        .replace("\r\n", "\n");
    assert_eq!(
        have, want,
        "{PATH} differs; ANDRUNA_BLESS=1 rewrites it after an intended change"
    );
}
