//! The broker channel end to end: sysd's `Broker::serve` on one end of a
//! real sequenced-packet pipe, this test as the system server on the
//! other. Documents are real files and pickers go through sysd's dialog
//! queue (a thread answers as the manager); file handles come back
//! duplicated into this process. The clipboard here is in memory (its
//! Windows side is tests/clipboard.rs).

use std::fs;
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use andruna_ipc::broker::{
    Assembler, Call, Caller, Clip, ClipItem, ErrorCode, Message, Notice, PickAction, Reply,
};
use andruna_ipc::{DialogBody, choice};
use andruna_seqpacket::{Send as How, SeqPacket};
use andruna_sysd::broker::{self, Broker, Peer};
use andruna_sysd::clipboard::{Backend, Clipboard, Content};
use andruna_sysd::dialogs::{AskerEnded, Dialogs};
use andruna_sysd::documents::Documents;

const APP: &str = "com.example.notes";
const MANAGER: u32 = 31;

/// The Windows clipboard's behavior in memory (sequence numbers, one
/// content), for this test only.
#[derive(Default)]
struct Memory {
    seq: AtomicU32,
    content: Mutex<Content>,
}

impl Backend for Memory {
    fn sequence(&self) -> u32 {
        self.seq.load(Ordering::SeqCst)
    }
    fn read(&self) -> io::Result<(u32, Content)> {
        Ok((self.sequence(), self.content.lock().unwrap().clone()))
    }
    fn write(&self, c: &Content) -> io::Result<u32> {
        *self.content.lock().unwrap() = c.clone();
        Ok(self.seq.fetch_add(1, Ordering::SeqCst) + 1)
    }
    fn clear(&self) -> io::Result<u32> {
        self.write(&Content::default())
    }
    fn watch(&self, _: Arc<dyn Fn(u32) + Send + Sync>) -> io::Result<()> {
        Ok(())
    }
    fn image_formats(&self, b: &[u8], _: &str) -> io::Result<(Vec<u8>, Vec<u8>)> {
        Ok((b.to_vec(), Vec::new()))
    }
}

struct Client {
    pipe: SeqPacket,
    seq: u32,
    asm: Assembler,
    notices: Vec<Notice>,
}

impl Client {
    fn send(&mut self, call: Call) -> u32 {
        self.seq += 1;
        for p in Message::Call(call).encode(self.seq) {
            self.pipe.send(&p, How::Block).unwrap();
        }
        self.seq
    }

    fn reply_to(&mut self, seq: u32) -> Reply {
        loop {
            let part = self.pipe.recv(Some(Duration::from_secs(20))).unwrap();
            match self.asm.push(&part).unwrap() {
                None => {}
                Some((s, Message::Reply(r))) if s == seq => return r,
                Some((0, Message::Notice(n))) => self.notices.push(n),
                Some(other) => panic!("unexpected {other:?}"),
            }
        }
    }

    fn call(&mut self, call: Call) -> Reply {
        let s = self.send(call);
        self.reply_to(s)
    }
}

fn caller(p: &str) -> Caller {
    Caller {
        uid: 10_050,
        package: p.into(),
        pid: 0,
    }
}

#[test]
fn the_system_server_brokers_documents_and_the_clipboard() {
    let root = andruna_sysd::appcontainer::ledger::test_data_dir("broker");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let file = root.join("\u{5d3}\u{5d5}\u{5d7}.txt");
    fs::write(&file, "\u{5ea}\u{5d5}\u{5db}\u{5df}").unwrap();

    let dialogs = Arc::new(Dialogs::new(Box::new(|_| true)));
    let documents = Arc::new(Documents::new(root.join("state"), dialogs.clone()));
    let clipboard = Arc::new(Clipboard::new(
        Box::new(Memory::default()),
        root.join("clip"),
    ));
    clipboard.set_focus(Box::new(|p| p == APP));
    let b = Arc::new(Broker::new(clipboard, documents));
    let (ours, theirs) = SeqPacket::pair().unwrap();
    let served = b.serve(ours, Peer::current().unwrap()).unwrap();
    let mut c = Client {
        pipe: theirs,
        seq: 0,
        asm: Assembler::default(),
        notices: Vec::new(),
    };

    // ACTION_OPEN_DOCUMENT: the picker call waits for the user while
    // other calls are answered.
    let pick = c.send(Call::DocPick {
        caller: caller(APP),
        action: PickAction::Open,
        mime_types: vec!["text/*".into()],
        multiple: false,
        suggested_name: String::new(),
        initial_uri: String::new(),
    });
    assert_eq!(
        c.call(Call::DocPersisted {
            caller: caller(APP)
        }),
        Reply::Grants(vec![])
    );
    let d2 = dialogs.clone();
    let path = file.display().to_string();
    let manager = thread::spawn(move || {
        let claimed = d2.wait(MANAGER, Duration::from_secs(10)).1.unwrap();
        let DialogBody::FilePicker(p) = &claimed.body else {
            panic!()
        };
        assert!(p.patterns.contains(&"*.txt".to_string()));
        assert_eq!(claimed.package, APP);
        d2.finish_picked(MANAGER, claimed.id, vec![path]).unwrap();
    });
    let docs = match c.reply_to(pick) {
        Reply::Docs(d) => d,
        r => panic!("{r:?}"),
    };
    manager.join().unwrap();
    let uri = docs[0].uri.clone();

    // openFileDescriptor(uri, "rw"): a handle in this process.
    let (h, size) = match c.call(Call::DocOpen {
        caller: caller(APP),
        uri: uri.clone(),
        mode: "rw".into(),
    }) {
        Reply::Handle { handle, size } => (handle, size),
        r => panic!("{r:?}"),
    };
    assert_eq!(size, 8);
    // SAFETY: sysd duplicated this handle into this process for us.
    let mut f = unsafe { broker::adopt(h) };
    let mut s = String::new();
    f.read_to_string(&mut s).unwrap();
    assert_eq!(s, "\u{5ea}\u{5d5}\u{5db}\u{5df}");
    f.write_all(b"!").unwrap();
    drop(f);
    assert!(fs::read_to_string(&file).unwrap().ends_with('!'));
    // Another app, or a bad package name, gets nothing.
    match c.call(Call::DocOpen {
        caller: caller("com.example.other"),
        uri: uri.clone(),
        mode: "r".into(),
    }) {
        Reply::Error { code, .. } => assert_eq!(code, ErrorCode::Denied),
        r => panic!("{r:?}"),
    }
    match c.call(Call::DocQuery {
        caller: caller("nodots"),
        uri: uri.clone(),
    }) {
        Reply::Error { code, .. } => assert_eq!(code, ErrorCode::Invalid),
        r => panic!("{r:?}"),
    }
    assert_eq!(
        c.call(Call::DocPersist {
            caller: caller(APP),
            uri: uri.clone(),
            take: true,
        }),
        Reply::Done
    );
    match c.call(Call::DocPersisted {
        caller: caller(APP),
    }) {
        Reply::Grants(g) => assert_eq!(g[0].uri, uri),
        r => panic!("{r:?}"),
    }

    // A dismissed picker: no documents.
    let pick = c.send(Call::DocPick {
        caller: caller(APP),
        action: PickAction::OpenTree,
        mime_types: vec![],
        multiple: false,
        suggested_name: String::new(),
        initial_uri: String::new(),
    });
    let claimed = dialogs.wait(MANAGER, Duration::from_secs(10)).1.unwrap();
    dialogs
        .finish(MANAGER, claimed.id, choice::DISMISSED)
        .unwrap();
    assert_eq!(c.reply_to(pick), Reply::Docs(vec![]));

    // The clipboard: a long Hebrew text travels in several parts; the
    // focused app reads it and its listener is told.
    assert_eq!(
        c.call(Call::ClipWatch {
            caller: caller(APP),
            on: true,
        }),
        Reply::Done
    );
    let long = "\u{5d0}\u{5d1}\u{5d2} ".repeat(40_000);
    assert_eq!(
        c.call(Call::ClipSet {
            caller: caller(APP),
            clip: Clip {
                label: "l".into(),
                mime_types: vec!["text/plain".into()],
                items: vec![ClipItem {
                    text: Some(long.clone()),
                    ..ClipItem::default()
                }],
                ..Clip::default()
            },
        }),
        Reply::Done
    );
    match c.call(Call::ClipGet {
        caller: caller(APP),
    }) {
        Reply::Clip(Some(clip)) => {
            assert_eq!(clip.items[0].text.as_deref(), Some(long.as_str()));
            assert_eq!(clip.source, APP);
        }
        r => panic!("{r:?}"),
    }
    assert_eq!(
        c.call(Call::ClipGet {
            caller: caller("com.example.background")
        }),
        Reply::Clip(None)
    );
    assert_eq!(
        c.call(Call::ClipHas {
            caller: caller(APP)
        }),
        Reply::Has {
            has_clip: true,
            has_text: true
        }
    );
    assert_eq!(
        c.notices,
        vec![Notice::ClipChanged {
            callers: vec![caller(APP)]
        }]
    );

    drop(c);
    served.join().unwrap();
}

/// A location chosen or cleared by hand reaches the system server at once
/// as a `LocationChanged` notice (ADR 0153), so the location service asks
/// again for that app's registrations instead of waiting for their next
/// interval.
#[test]
fn a_manual_location_change_is_a_notice() {
    let root = andruna_sysd::appcontainer::ledger::test_data_dir("broker-loc");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let dialogs = Arc::new(Dialogs::new(Box::new(|_| true)));
    let documents = Arc::new(Documents::new(root.join("state"), dialogs));
    let clipboard = Arc::new(Clipboard::new(
        Box::new(Memory::default()),
        root.join("clip"),
    ));
    let location = Arc::new(andruna_sysd::location::LocationService::windows(&root));
    let l2 = location.clone();
    let b = Arc::new(
        Broker::new(clipboard, documents)
            .with_location_changes(Box::new(move |sink| l2.set_change_sink(sink))),
    );
    let (ours, theirs) = SeqPacket::pair().unwrap();
    let served = b.serve(ours, Peer::current().unwrap()).unwrap();
    let mut asm = Assembler::default();
    let mut next_notice = || loop {
        let part = theirs.recv(Some(Duration::from_secs(10))).unwrap();
        if let Some((0, Message::Notice(n))) = asm.push(&part).unwrap() {
            return n;
        }
    };

    let haifa = andruna_ipc::ManualLocation {
        latitude_e7: 327_940_000,
        longitude_e7: 349_896_000,
        accuracy_m: 6_600,
        label: "Haifa, Israel".into(),
    };
    location
        .set_manual("com.example.maps", Some(haifa.clone()))
        .unwrap();
    assert_eq!(
        next_notice(),
        Notice::LocationChanged {
            package: "com.example.maps".into()
        }
    );
    // For every app, and cleared: told too.
    location.set_manual("", Some(haifa)).unwrap();
    assert_eq!(
        next_notice(),
        Notice::LocationChanged {
            package: String::new()
        }
    );
    location.set_manual("com.example.maps", None).unwrap();
    assert_eq!(
        next_notice(),
        Notice::LocationChanged {
            package: "com.example.maps".into()
        }
    );
    // An invalid location changes nothing and tells nothing.
    let bad = andruna_ipc::ManualLocation {
        latitude_e7: 999_999_999,
        longitude_e7: 0,
        accuracy_m: 1,
        label: String::new(),
    };
    assert!(location.set_manual("com.example.maps", Some(bad)).is_err());
    assert!(theirs.recv(Some(Duration::from_millis(300))).is_err());

    drop(theirs);
    served.join().unwrap();
    let _ = fs::remove_dir_all(&root);
}

/// A new system server's channel opens before the old one's end is seen
/// (its thread reads it later): that end leaves the new one's services.
#[test]
fn an_old_channels_end_leaves_the_new_one() {
    let root = andruna_sysd::appcontainer::ledger::test_data_dir("broker-two");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let dialogs = Arc::new(Dialogs::new(Box::new(|_| true)));
    let documents = Arc::new(Documents::new(root.join("state"), dialogs));
    let clipboard = Arc::new(Clipboard::new(
        Box::new(Memory::default()),
        root.join("clip"),
    ));
    let b = Arc::new(Broker::new(clipboard, documents));
    let client = |pipe| Client {
        pipe,
        seq: 0,
        asm: Assembler::default(),
        notices: vec![],
    };
    let sensors = |c: &mut Client| {
        c.call(Call::Sensor {
            caller: caller("android"),
            request: vec![],
        })
    };
    let missing = |r: &Reply| {
        matches!(
            r,
            Reply::Error {
                code: ErrorCode::Unsupported,
                ..
            }
        )
    };
    let (ours, theirs) = SeqPacket::pair().unwrap();
    let first = b.serve(ours, Peer::current().unwrap()).unwrap();
    let mut old = client(theirs);
    assert!(!missing(&sensors(&mut old)));
    let (ours, theirs) = SeqPacket::pair().unwrap();
    let second = b.serve(ours, Peer::current().unwrap()).unwrap();
    let mut new = client(theirs);
    drop(old);
    first.join().unwrap();
    let r = sensors(&mut new);
    assert!(!missing(&r), "{r:?}");
    drop(new);
    second.join().unwrap();
    let _ = fs::remove_dir_all(&root);
}

/// Two processes of one app each open a picker: the one that ends closes
/// its own only.
#[test]
fn a_picker_ends_with_the_process_that_asked() {
    let root = andruna_sysd::appcontainer::ledger::test_data_dir("broker-pids");
    let _ = fs::remove_dir_all(&root);
    let dialogs = Arc::new(Dialogs::new(Box::new(|_| true)));
    let documents = Arc::new(Documents::new(root.join("state"), dialogs.clone()));
    let memory = Box::new(Memory::default());
    let clipboard = Arc::new(Clipboard::new(memory, root.join("clip")));
    let b = Arc::new(Broker::new(clipboard, documents));
    let (ours, theirs) = SeqPacket::pair().unwrap();
    let served = b.serve(ours, Peer::current().unwrap()).unwrap();
    let mut c = Client {
        pipe: theirs,
        seq: 0,
        asm: Assembler::default(),
        notices: Vec::new(),
    };
    let mut pick = |pid| {
        let caller = Caller { pid, ..caller(APP) };
        let seq = c.send(Call::DocPick {
            caller,
            action: PickAction::Open,
            mime_types: vec![],
            multiple: false,
            suggested_name: String::new(),
            initial_uri: String::new(),
        });
        (
            seq,
            dialogs.wait(MANAGER, Duration::from_secs(10)).1.unwrap(),
        )
    };
    let (first, second) = (pick(41), pick(42));
    let one = |pid| AskerEnded {
        pid,
        all_before: None,
    };
    assert_eq!(dialogs.withdraw(APP, one(43)), 0);
    assert_eq!(dialogs.withdraw(APP, one(41)), 1);
    let ended = c.reply_to(first.0);
    assert!(matches!(ended, Reply::Error { .. }), "{ended:?}");
    let (closed, _) = dialogs.wait(MANAGER, Duration::from_secs(10));
    assert_eq!(closed, [first.1.id]);
    dialogs
        .finish(MANAGER, second.1.id, choice::DISMISSED)
        .unwrap();
    assert_eq!(c.reply_to(second.0), Reply::Docs(vec![]));
    drop(c);
    served.join().unwrap();
    let _ = fs::remove_dir_all(&root);
}
