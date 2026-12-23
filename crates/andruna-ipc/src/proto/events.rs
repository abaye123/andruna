//! Messages of the kinds 0x0010..=0x001F: the event stream (notifications,
//! app crashes) and the missing-function counters.
//!
//! The event stream is a long poll: a client sends
//! [`Request::WaitEvents`](super::Request::WaitEvents) with the sequence
//! number of the last event it saw, and sysd answers as soon as a newer
//! event exists or the wait times out. sysd keeps the most recent events in
//! a ring; a client that fell behind gets `missed = true`.
//!
//! Every event is
//!
//! ```text
//! u64 sequence number (1, 2, ... per sysd instance)
//! u64 time, milliseconds since the Unix epoch
//! u16 event type
//! u32 body length
//! ...  body
//! ```
//!
//! so a client skips the types it does not know.

use super::{DecodeError, Reader, Writer};

/// Longest wait a [`Request::WaitEvents`](super::Request::WaitEvents) may
/// ask for; longer requests are cut to this.
pub const MAX_WAIT_MS: u32 = 30_000;

/// Most missing-function entries in one message.
pub const MAX_MISSING_FUNCTIONS: usize = 4096;

mod event_type {
    pub const NOTIFICATION_POSTED: u16 = 1;
    pub const NOTIFICATION_REMOVED: u16 = 2;
    pub const APP_CRASHED: u16 = 3;
    pub const MICROPHONE_IN_USE: u16 = 4;
    pub const MICROPHONE_BLOCKED: u16 = 5;
}

/// One entry of the missing-function counters
/// ([03-components.md](../../../../docs/spec/03-components.md#cross-cutting-missing-function-counters)).
/// `name` is `<area>:<entry point>`, for example `lx:epoll_pwait2` or
/// `service:package.getInstalledModules`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MissingFunction {
    pub name: String,
    /// How often the app called it.
    pub calls: u64,
}

/// An Android notification as the Windows notification bridge needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notification {
    pub package: String,
    /// The app's notification id (Android `int`).
    pub id: i32,
    /// The app's notification tag; empty when it has none.
    pub tag: String,
    /// The notification channel id.
    pub channel: String,
    pub title: String,
    pub text: String,
    /// The channel's importance, Android's `IMPORTANCE_*` (0 none to 5
    /// max; 3 default). Older encoders do not write it: 3.
    pub importance: u8,
    /// The activity the content intent starts (a class name), empty for
    /// the app's launcher activity.
    pub activity: String,
    /// Its logo as a PNG (the app's icons composed, ADR 0200), empty when
    /// there is none.
    pub icon_png: Vec<u8>,
    /// What the app adds beside its name (`setSubText`), or empty.
    pub sub_text: String,
    /// The big picture as a PNG or JPEG, or empty.
    pub picture: Vec<u8>,
    pub progress: Option<Progress>,
    /// An update of this notification does not alert again
    /// (`FLAG_ONLY_ALERT_ONCE`).
    pub alert_once: bool,
    /// Its buttons, in the order to show them (ADR 0207); at most
    /// [`MAX_NOTIFICATION_ACTIONS`].
    pub actions: Vec<NotificationAction>,
}

/// Most buttons a notification has: Windows shows no more.
pub const MAX_NOTIFICATION_ACTIONS: usize = 5;

/// A button of a notification. A press on it goes back with
/// [`Request::PressNotificationAction`](super::Request::PressNotificationAction).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotificationAction {
    /// Its place in the app's list of actions.
    pub index: u8,
    /// Tells it from another action an update of the notification puts at
    /// the same place.
    pub key: u32,
    pub title: String,
    /// The label of the text the user types for it, which may be empty;
    /// `None` for an action that takes none.
    pub reply: Option<String>,
}

/// A notification's progress bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress {
    /// Work of unknown length.
    Busy,
    /// Thousandths done, 0 to 1000.
    PerMille(u16),
}

/// [`Progress`] on the wire: thousandths, or one of these.
const PROGRESS_NONE: u16 = 0xFFFF;
const PROGRESS_BUSY: u16 = 0xFFFE;

/// Importance of a notification whose encoder did not send one
/// (`IMPORTANCE_DEFAULT`).
pub const DEFAULT_IMPORTANCE: u8 = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EventKind {
    /// An app posted or updated a notification (type 1).
    NotificationPosted(Notification),
    /// An app cancelled a notification, or it was removed with the app
    /// (type 2).
    NotificationRemoved {
        package: String,
        id: i32,
        tag: String,
    },
    /// An app's host process ended abnormally (type 3).
    AppCrashed {
        package: String,
        /// Process id of the host that ended.
        pid: u32,
        /// Its exit code.
        exit_code: u32,
        /// What the runtime reported (for example the uncaught exception);
        /// empty when the process ended without a report.
        reason: String,
    },
    /// An app started using the microphone (its first capture started,
    /// `active`), or stopped (its last capture stopped or closed, or its
    /// process ended) (type 4; ADR 0176).
    MicrophoneInUse { package: String, active: bool },
    /// An app's own code opened the microphone without asking sysd, and sysd
    /// ended the app (type 5; ADR 0254).
    MicrophoneBlocked { package: String },
    /// An event type this version does not know; its body was skipped.
    Unknown(u16),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub seq: u64,
    /// Milliseconds since the Unix epoch.
    pub time_ms: u64,
    pub kind: EventKind,
}

/// Checks an activity class name as written in a manifest: dot-separated
/// Java identifiers (ASCII letters, digits, `_` and `$`, not starting with
/// a digit), optionally starting with `.` (relative to the package), at
/// most 255 bytes.
pub fn is_valid_activity_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 255 {
        return false;
    }
    let rest = name.strip_prefix('.').unwrap_or(name);
    !rest.is_empty()
        && rest.split('.').all(|seg| {
            let mut chars = seg.chars();
            matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_' || c == '$')
                && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
        })
}

pub(super) fn write_missing(w: &mut Writer, entries: &[MissingFunction]) {
    let n = entries.len().min(MAX_MISSING_FUNCTIONS);
    w.u32(n as u32);
    for e in &entries[..n] {
        w.str(&e.name);
        w.u64(e.calls);
    }
}

pub(super) fn read_missing(r: &mut Reader<'_>) -> Result<Vec<MissingFunction>, DecodeError> {
    let n = r.u32()? as usize;
    // Each entry needs at least 10 bytes (string length and count).
    if n > MAX_MISSING_FUNCTIONS || n > r.0.len() / 10 {
        return Err(DecodeError::Truncated);
    }
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        out.push(MissingFunction {
            name: r.str()?,
            calls: r.u64()?,
        });
    }
    Ok(out)
}

pub(super) fn write_event(w: &mut Writer, e: &Event) {
    let mut body = Writer(Vec::new());
    let ty = match &e.kind {
        EventKind::NotificationPosted(n) => {
            body.str(&n.package);
            body.i32(n.id);
            body.str(&n.tag);
            body.str(&n.channel);
            body.str(&n.title);
            body.str(&n.text);
            // Added after the first six fields; readers take them when the
            // body has them.
            body.u8(n.importance);
            body.str(&n.activity);
            body.bytes(&n.icon_png);
            body.str(&n.sub_text);
            body.bytes(&n.picture);
            body.u16(match n.progress {
                None => PROGRESS_NONE,
                Some(Progress::Busy) => PROGRESS_BUSY,
                Some(Progress::PerMille(p)) => p.min(1000),
            });
            body.u8(u8::from(n.alert_once));
            let actions = &n.actions[..n.actions.len().min(MAX_NOTIFICATION_ACTIONS)];
            body.u8(actions.len() as u8);
            for a in actions {
                body.u8(a.index);
                body.u32(a.key);
                body.str(&a.title);
                body.u8(u8::from(a.reply.is_some()));
                body.str(a.reply.as_deref().unwrap_or_default());
            }
            event_type::NOTIFICATION_POSTED
        }
        EventKind::NotificationRemoved { package, id, tag } => {
            body.str(package);
            body.i32(*id);
            body.str(tag);
            event_type::NOTIFICATION_REMOVED
        }
        EventKind::AppCrashed {
            package,
            pid,
            exit_code,
            reason,
        } => {
            body.str(package);
            body.u32(*pid);
            body.u32(*exit_code);
            body.str(reason);
            event_type::APP_CRASHED
        }
        EventKind::MicrophoneInUse { package, active } => {
            body.str(package);
            body.u8(u8::from(*active));
            event_type::MICROPHONE_IN_USE
        }
        EventKind::MicrophoneBlocked { package } => {
            body.str(package);
            event_type::MICROPHONE_BLOCKED
        }
        // Never produced by a server; written with an empty body.
        EventKind::Unknown(t) => *t,
    };
    w.u64(e.seq);
    w.u64(e.time_ms);
    w.u16(ty);
    w.u32(body.0.len() as u32);
    w.0.extend_from_slice(&body.0);
}

pub(super) fn read_events(r: &mut Reader<'_>) -> Result<Vec<Event>, DecodeError> {
    let n = r.u32()? as usize;
    // Each event needs at least its 22-byte head.
    if n > r.0.len() / 22 {
        return Err(DecodeError::Truncated);
    }
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let seq = r.u64()?;
        let time_ms = r.u64()?;
        let ty = r.u16()?;
        let len = r.u32()? as usize;
        let mut b = Reader(r.take(len)?);
        let kind = match ty {
            event_type::NOTIFICATION_POSTED => {
                let mut n = Notification {
                    package: b.str()?,
                    id: b.i32()?,
                    tag: b.str()?,
                    channel: b.str()?,
                    title: b.str()?,
                    text: b.str()?,
                    importance: DEFAULT_IMPORTANCE,
                    activity: String::new(),
                    icon_png: Vec::new(),
                    sub_text: String::new(),
                    picture: Vec::new(),
                    progress: None,
                    alert_once: false,
                    actions: Vec::new(),
                };
                if !b.0.is_empty() {
                    n.importance = b.u8()?;
                    n.activity = b.str()?;
                    n.icon_png = b.bytes()?;
                }
                if !b.0.is_empty() {
                    n.sub_text = b.str()?;
                    n.picture = b.bytes()?;
                    n.progress = match b.u16()? {
                        PROGRESS_BUSY => Some(Progress::Busy),
                        p @ 0..=1000 => Some(Progress::PerMille(p)),
                        _ => None,
                    };
                    n.alert_once = b.bool()?;
                }
                if !b.0.is_empty() {
                    for _ in 0..b.u8()? {
                        let (index, key, title) = (b.u8()?, b.u32()?, b.str()?);
                        let (typed, label) = (b.bool()?, b.str()?);
                        n.actions.push(NotificationAction {
                            index,
                            key,
                            title,
                            reply: typed.then_some(label),
                        });
                    }
                }
                EventKind::NotificationPosted(n)
            }
            event_type::NOTIFICATION_REMOVED => EventKind::NotificationRemoved {
                package: b.str()?,
                id: b.i32()?,
                tag: b.str()?,
            },
            event_type::APP_CRASHED => EventKind::AppCrashed {
                package: b.str()?,
                pid: b.u32()?,
                exit_code: b.u32()?,
                reason: b.str()?,
            },
            event_type::MICROPHONE_IN_USE => EventKind::MicrophoneInUse {
                package: b.str()?,
                active: b.bool()?,
            },
            event_type::MICROPHONE_BLOCKED => EventKind::MicrophoneBlocked { package: b.str()? },
            t => {
                b.0 = &[];
                EventKind::Unknown(t)
            }
        };
        b.end()?;
        out.push(Event { seq, time_ms, kind });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::super::{Request, Response};
    use super::*;

    /// A NotificationPosted body of an encoder from before the importance,
    /// activity and icon fields still decodes, with their defaults.
    #[test]
    fn notification_without_the_later_fields() {
        let mut body = Writer(Vec::new());
        body.str("com.example.chat");
        body.i32(3);
        body.str("");
        body.str("messages");
        body.str("title");
        body.str("text");
        let mut w = Writer(Vec::new());
        w.u32(1);
        w.u64(9);
        w.u64(10);
        w.u16(event_type::NOTIFICATION_POSTED);
        w.u32(body.0.len() as u32);
        w.0.extend_from_slice(&body.0);
        let events = read_events(&mut Reader(&w.0)).unwrap();
        let EventKind::NotificationPosted(n) = &events[0].kind else {
            panic!("{events:?}");
        };
        assert_eq!(n.importance, DEFAULT_IMPORTANCE);
        assert!(n.activity.is_empty() && n.icon_png.is_empty());
        assert!(n.picture.is_empty() && n.progress.is_none() && !n.alert_once);
        assert!(n.actions.is_empty());
        assert_eq!(n.title, "title");
    }

    fn sample_events() -> Vec<Event> {
        vec![
            Event {
                seq: 1,
                time_ms: 1_700_000_000_000,
                kind: EventKind::NotificationPosted(Notification {
                    package: "com.example.chat".into(),
                    id: -5,
                    tag: String::new(),
                    channel: "messages".into(),
                    title: "\u{5e9}\u{5dc}\u{5d5}\u{5dd}".into(),
                    text: "hi".into(),
                    importance: 4,
                    activity: "com.example.chat.MainActivity".into(),
                    icon_png: vec![0x89, b'P', b'N', b'G'],
                    sub_text: "dana@example.com".into(),
                    picture: vec![0xFF, 0xD8, 0xFF],
                    progress: Some(Progress::Busy),
                    alert_once: true,
                    actions: vec![
                        NotificationAction {
                            index: 0,
                            key: 0xFFFF_0001,
                            title: "Reply".into(),
                            reply: Some(String::new()),
                        },
                        NotificationAction {
                            index: 4,
                            key: 2,
                            title: "Mark read".into(),
                            reply: None,
                        },
                    ],
                }),
            },
            Event {
                seq: 2,
                time_ms: 1,
                kind: EventKind::NotificationRemoved {
                    package: "com.example.chat".into(),
                    id: 7,
                    tag: "t".into(),
                },
            },
            Event {
                seq: 3,
                time_ms: 2,
                kind: EventKind::AppCrashed {
                    package: "org.example.app".into(),
                    pid: 4242,
                    exit_code: 0xC000_0005,
                    reason: "java.lang.IllegalStateException".into(),
                },
            },
            Event {
                seq: 4,
                time_ms: 3,
                kind: EventKind::MicrophoneInUse {
                    package: "org.example.notes".into(),
                    active: true,
                },
            },
            Event {
                seq: 5,
                time_ms: 4,
                kind: EventKind::MicrophoneInUse {
                    package: "org.example.notes".into(),
                    active: false,
                },
            },
            Event {
                seq: 6,
                time_ms: 5,
                kind: EventKind::MicrophoneBlocked {
                    package: "org.example.notes".into(),
                },
            },
        ]
    }

    /// The microphone event's body: the package, then 1 or 0.
    #[test]
    fn microphone_in_use_body() {
        let mut w = Writer(Vec::new());
        let e = Event {
            seq: 7,
            time_ms: 8,
            kind: EventKind::MicrophoneInUse {
                package: "a.b".into(),
                active: true,
            },
        };
        write_event(&mut w, &e);
        // seq, time, type 4, body length 6: "a.b" (u16 length 3), 1.
        let mut want = Vec::new();
        want.extend_from_slice(&7u64.to_le_bytes());
        want.extend_from_slice(&8u64.to_le_bytes());
        want.extend_from_slice(&4u16.to_le_bytes());
        want.extend_from_slice(&6u32.to_le_bytes());
        want.extend_from_slice(&[3, 0, b'a', b'.', b'b', 1]);
        assert_eq!(w.0, want);
    }

    #[test]
    fn events_and_counters_round_trip() {
        let resp = Response::Events {
            epoch: 99,
            next: 3,
            missed: true,
            events: sample_events(),
        };
        assert_eq!(Response::decode(&resp.encode(4)), Ok((4, resp)));
        let resp = Response::MissingFunctions {
            updated_ms: 5,
            entries: vec![MissingFunction {
                name: "lx:epoll_pwait2".into(),
                calls: 12,
            }],
        };
        assert_eq!(Response::decode(&resp.encode(5)), Ok((5, resp)));
        for resp in [
            Response::Injected,
            Response::Views {
                text: b"v".to_vec(),
            },
        ] {
            assert_eq!(Response::decode(&resp.encode(7)), Ok((7, resp)));
        }
        for req in [
            Request::WaitEvents {
                epoch: 1,
                after: u64::MAX,
                timeout_ms: 0,
            },
            Request::GetMissingFunctions {
                package: "a.b".into(),
            },
            Request::ReportMissingFunctions { entries: vec![] },
            Request::InjectTouch {
                package: "a.b".into(),
                action: 2,
                x: -3,
                y: 1200,
            },
            Request::DumpViews {
                package: "a.b".into(),
            },
            Request::StartActivity {
                package: "a.b".into(),
                activity: ".Main".into(),
            },
        ] {
            assert_eq!(Request::decode(&req.encode(6)), Ok((6, req)));
        }
    }

    #[test]
    fn unknown_event_types_are_skipped() {
        let mut w = Writer::new(super::super::kind::EVENTS, 1);
        w.u64(1);
        w.u64(2);
        w.u8(0);
        w.u32(2);
        // Type 99 with a 3-byte body, then a known event.
        w.u64(1);
        w.u64(0);
        w.u16(99);
        w.u32(3);
        w.0.extend_from_slice(&[1, 2, 3]);
        write_event(&mut w, &sample_events()[1]);
        let (_, resp) = Response::decode(&w.0).unwrap();
        let Response::Events { events, .. } = resp else {
            panic!("{resp:?}")
        };
        assert_eq!(events[0].kind, EventKind::Unknown(99));
        assert_eq!(events[1], sample_events()[1]);
    }

    #[test]
    fn rejects_bad_bodies_and_counts() {
        // A known event whose body is longer than its fields.
        let mut w = Writer::new(super::super::kind::EVENTS, 1);
        w.u64(1);
        w.u64(2);
        w.u8(0);
        w.u32(1);
        w.u64(1);
        w.u64(0);
        w.u16(event_type::NOTIFICATION_REMOVED);
        w.u32(10);
        w.str("a.b");
        w.i32(1);
        w.u16(0);
        w.u8(0);
        assert!(Response::decode(&w.0).is_err());

        let mut bytes = Response::MissingFunctions {
            updated_ms: 0,
            entries: vec![],
        }
        .encode(1);
        let at = super::super::HEADER_LEN + 8;
        bytes[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(Response::decode(&bytes), Err(DecodeError::Truncated));

        let full = Response::Events {
            epoch: 1,
            next: 3,
            missed: false,
            events: sample_events(),
        }
        .encode(1);
        for cut in 0..full.len() {
            assert!(Response::decode(&full[..cut]).is_err(), "cut at {cut}");
        }
    }

    #[test]
    fn activity_names() {
        for ok in [".Main", "com.example.Main", "Main", "a.b$Inner", "_x.Y1"] {
            assert!(is_valid_activity_name(ok), "{ok}");
        }
        for bad in [
            "", ".", "..Main", "a..b", "1a", "a.1b", "a/b", "a b", "a.", "\u{5d0}",
        ] {
            assert!(!is_valid_activity_name(bad), "{bad}");
        }
        assert!(!is_valid_activity_name(&"a".repeat(256)));
    }
}
