//! The system server's notification lines (ADR 0096), as the Java side
//! writes them (`tests/golden/v1-notify.txt`, written by
//! java/services/test/org/andruna/server/NotificationCodecTest.java with
//! the same cases), parsed by sysd's control channel reader.

use andruna_ipc::{Notification, NotificationAction, Progress};
use andruna_sysd::framework::{REPLY_PREFIX, Reply, parse_reply};
use andruna_sysd::notifications::{IconSource, Posted};

const PNG: &[u8] = &[
    0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xae, 0x42,
    0x60, 0x82,
];

fn golden() -> Vec<(String, String)> {
    let text = include_str!("golden/v1-notify.txt");
    text.lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .map(|l| {
            let (name, line) = l.split_once(' ').unwrap();
            (name.to_string(), line.to_string())
        })
        .collect()
}

fn parse(line: &str) -> Reply {
    parse_reply(&format!("{REPLY_PREFIX}{line}")).unwrap_or_else(|| panic!("not parsed: {line}"))
}

#[test]
fn golden_lines() {
    let cases = golden();
    let names: Vec<&str> = cases.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        [
            "notify.full",
            "notify.bare",
            "notify.busy",
            "notify.actions",
            "notify.cut",
            "unnotify.plain",
            "unnotify.tag",
            "toast.text",
            "toast.cancel"
        ]
    );
    for (name, line) in &cases {
        let r = parse(line);
        match name.as_str() {
            "notify.full" => assert_eq!(
                r,
                Reply::Notify(Box::new(Posted {
                    notification: Notification {
                        package: "com.example.chat".into(),
                        id: 7,
                        tag: String::new(),
                        channel: "messages".into(),
                        title: "\u{5e9}\u{5dc}\u{5d5}\u{5dd}".into(),
                        text: "hi there".into(),
                        importance: 3,
                        activity: "com.example.chat.MainActivity".into(),
                        icon_png: Vec::new(),
                        sub_text: "dana@example.com".into(),
                        picture: PNG.to_vec(),
                        progress: Some(Progress::PerMille(425)),
                        alert_once: true,
                        actions: Vec::new(),
                    },
                    small: Some(IconSource::Resource {
                        package: "com.example.chat".into(),
                        id: 0x7f08_0012,
                    }),
                    large: Some(IconSource::Image {
                        bytes: PNG.to_vec(),
                        adaptive: true,
                    }),
                    color: 0xff00_aa55,
                }))
            ),
            "notify.bare" => assert_eq!(
                r,
                Reply::Notify(Box::new(Posted {
                    notification: Notification {
                        package: "org.example.app".into(),
                        id: -5,
                        tag: "t 1".into(),
                        channel: String::new(),
                        title: String::new(),
                        text: String::new(),
                        importance: 5,
                        activity: String::new(),
                        icon_png: Vec::new(),
                        sub_text: String::new(),
                        picture: Vec::new(),
                        progress: None,
                        alert_once: false,
                        actions: Vec::new(),
                    },
                    small: None,
                    large: None,
                    color: 0,
                }))
            ),
            "notify.busy" => {
                let Reply::Notify(p) = r else { panic!("{r:?}") };
                assert_eq!(p.notification.progress, Some(Progress::Busy));
                assert_eq!(
                    p.small,
                    Some(IconSource::Resource {
                        package: "android".into(),
                        id: 0x0108_0081
                    })
                );
                assert_eq!(
                    p.large,
                    Some(IconSource::Image {
                        bytes: PNG.to_vec(),
                        adaptive: false
                    })
                );
            }
            "notify.actions" => {
                let Reply::Notify(p) = r else { panic!("{r:?}") };
                let got: Vec<(u8, &str, Option<&str>)> = p
                    .notification
                    .actions
                    .iter()
                    .map(|a| (a.index, a.title.as_str(), a.reply.as_deref()))
                    .collect();
                let long = "a".repeat(255);
                assert_eq!(
                    got,
                    [
                        (0, "Reply", Some("Message Dana")),
                        (
                            2,
                            "\u{5e1}\u{5de}\u{5df} \u{5db}\u{5e0}\u{5e7}\u{5e8}\u{5d0}",
                            None
                        ),
                        (255, "Note", Some("")),
                        (3, long.as_str(), None),
                        (4, "<&\">;=", None),
                    ]
                );
                // Java's hash of the title: the key only has to come back
                // as it went.
                assert_eq!(
                    p.notification.actions[4],
                    NotificationAction {
                        index: 4,
                        key: p.notification.actions[4].key,
                        title: "<&\">;=".into(),
                        reply: None,
                    }
                );
            }
            "notify.cut" => {
                let Reply::Notify(p) = r else { panic!("{r:?}") };
                let n = p.notification;
                assert_eq!(n.title, "x".repeat(1023));
                assert_eq!(n.text, "y");
                assert_eq!(n.channel, "c");
                assert_eq!(n.importance, 0);
            }
            "unnotify.plain" => assert_eq!(
                r,
                Reply::Unnotify {
                    package: "com.example.chat".into(),
                    id: 7,
                    tag: String::new()
                }
            ),
            "unnotify.tag" => assert_eq!(
                r,
                Reply::Unnotify {
                    package: "org.example.app".into(),
                    id: -5,
                    tag: "t 1".into()
                }
            ),
            "toast.text" => assert_eq!(
                r,
                Reply::Toast {
                    package: "com.example.chat".into(),
                    text: "Saved \u{2713}".into(),
                    duration_ms: 2000
                }
            ),
            "toast.cancel" => assert_eq!(
                r,
                Reply::ToastCancel {
                    package: "com.example.chat".into()
                }
            ),
            other => panic!("unknown case {other}"),
        }
    }
}

#[test]
fn malformed_lines_are_ignored() {
    for line in [
        // A package name that is not one.
        "notify com..x 1 - - 3 - - -",
        // Importance out of range.
        "notify a.b 1 - - 6 - - -",
        // Odd hex, invalid UTF-8.
        "notify a.b 1 abc - 3 - - -",
        "notify a.b 1 ff - 3 - - -",
        // A relative activity name (the Java side sends full names).
        "notify a.b 1 - - 3 .Main - -",
        // Missing and extra words.
        "notify a.b 1 - - 3 - -",
        "notify a.b 1 - - 3 - - - x",
        "unnotify a.b x -",
        "unnotify a.b 1 - extra",
        "toast-cancel a.b extra",
        "toast-cancel ..",
    ] {
        assert_eq!(
            parse_reply(&format!("{REPLY_PREFIX}{line}")),
            None,
            "{line}"
        );
    }
}
