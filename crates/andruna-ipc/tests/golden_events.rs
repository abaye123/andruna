//! Golden payloads of the kinds 0x0010..=0x001F (events, crash reports,
//! diagnostics), in `tests/golden/v1-events.txt`, in the
//! format of `tests/golden.rs`. A separate file, so kinds added by other
//! components do not touch it. The manager's codec (`ui/`) is tested
//! against the same file. `ANDRUNA_BLESS=1 cargo test -p andruna-ipc --test
//! golden_events` rewrites it after an intended change.

use andruna_ipc::{
    ErrorCode, Event, EventKind, MissingFunction, Notification, NotificationAction, Progress,
    Request, Response,
};

fn requests() -> Vec<(&'static str, u32, Request)> {
    vec![
        (
            "request.wait_events",
            10,
            Request::WaitEvents {
                epoch: 0x0102_0304_0506_0708,
                after: 41,
                timeout_ms: 25_000,
            },
        ),
        (
            "request.wait_events_now",
            11,
            Request::WaitEvents {
                epoch: 0,
                after: u64::MAX,
                timeout_ms: 0,
            },
        ),
        (
            "request.get_missing_functions",
            12,
            Request::GetMissingFunctions {
                package: "com.example.app".into(),
            },
        ),
        (
            "request.report_missing_functions",
            13,
            Request::ReportMissingFunctions {
                entries: vec![
                    MissingFunction {
                        name: "lx:epoll_pwait2".into(),
                        calls: 7,
                    },
                    MissingFunction {
                        name: "service:package.getInstalledModules".into(),
                        calls: 1,
                    },
                ],
            },
        ),
    ]
}

fn responses() -> Vec<(&'static str, u32, Response)> {
    vec![
        (
            "response.events_empty",
            10,
            Response::Events {
                epoch: 0x0102_0304_0506_0708,
                next: 41,
                missed: false,
                events: vec![],
            },
        ),
        (
            "response.events",
            11,
            Response::Events {
                epoch: 0x0102_0304_0506_0708,
                next: 44,
                missed: true,
                events: vec![
                    Event {
                        seq: 42,
                        time_ms: 1_795_000_000_000,
                        kind: EventKind::NotificationPosted(Notification {
                            package: "com.example.chat".into(),
                            id: 3,
                            tag: "".into(),
                            channel: "messages".into(),
                            title: "\u{5d3}\u{5e0}\u{5d4}".into(),
                            text: "Hello".into(),
                            importance: 4,
                            activity: "com.example.chat.MainActivity".into(),
                            icon_png: vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a],
                            sub_text: "dana@example.com".into(),
                            picture: vec![0xFF, 0xD8, 0xFF, 0xE0],
                            progress: Some(Progress::PerMille(425)),
                            alert_once: true,
                            actions: vec![
                                NotificationAction {
                                    index: 0,
                                    key: 0xFFFF_0001,
                                    title: "Reply".into(),
                                    reply: Some("Message \u{5d3}\u{5e0}\u{5d4}".into()),
                                },
                                NotificationAction {
                                    index: 2,
                                    key: 7,
                                    title: "Mark read".into(),
                                    reply: None,
                                },
                            ],
                        }),
                    },
                    Event {
                        seq: 43,
                        time_ms: 1_795_000_000_500,
                        kind: EventKind::NotificationRemoved {
                            package: "com.example.chat".into(),
                            id: -1,
                            tag: "t".into(),
                        },
                    },
                    Event {
                        seq: 44,
                        time_ms: 1_795_000_001_000,
                        kind: EventKind::AppCrashed {
                            package: "com.example.app".into(),
                            pid: 4242,
                            exit_code: 0xC000_0005,
                            reason: "java.lang.IllegalStateException: boom".into(),
                        },
                    },
                ],
            },
        ),
        (
            "response.missing_functions",
            12,
            Response::MissingFunctions {
                updated_ms: 1_795_000_000_000,
                entries: vec![MissingFunction {
                    name: "lx:epoll_pwait2".into(),
                    calls: 7,
                }],
            },
        ),
        ("response.reported", 13, Response::Reported),
        (
            "response.error_not_permitted",
            14,
            Response::error(ErrorCode::NotPermitted, "not a host"),
        ),
    ]
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn render() -> String {
    let mut out = String::from(
        "# Golden payloads of the sysd pipe protocol, version 1, kinds 0x0010..=0x001F.\n\
         # <name> <request id> <payload hex: header and body, no length prefix>\n\
         # Generated by crates/andruna-ipc/tests/golden_events.rs; do not edit by hand.\n",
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
fn golden_event_payloads() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/v1-events.txt");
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
