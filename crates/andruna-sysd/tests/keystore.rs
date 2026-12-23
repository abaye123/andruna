//! The keystore service through the broker channel (ADR 0091): this test
//! is the system server's keystore service, sysd's `Broker` with its
//! `KeystoreService` is on the other end of a real sequenced-packet pipe.
//! The software provider is used so the test runs on any machine;
//! andruna-keystore's own tests cover the TPM.

use std::sync::Arc;
use std::time::Duration;

use andruna_ipc::broker::{Assembler, Call, Caller, Message, Reply};
use andruna_keystore::params::{algorithm, block_mode, error, padding, purpose, tag};
use andruna_keystore::wire::{Request, Response};
use andruna_keystore::{Choice, KeyParam, KeyRef};
use andruna_seqpacket::{Send as How, SeqPacket};
use andruna_sysd::Layout;
use andruna_sysd::broker::{Broker, Peer};
use andruna_sysd::clipboard::Clipboard;
use andruna_sysd::dialogs::Dialogs;
use andruna_sysd::documents::Documents;
use andruna_sysd::keystore::KeystoreService;

struct Client {
    pipe: SeqPacket,
    seq: u32,
    asm: Assembler,
}

impl Client {
    fn keystore(&mut self, package: &str, req: Request) -> Response {
        self.seq += 1;
        let call = Call::Keystore {
            caller: Caller {
                uid: 10_077,
                package: package.into(),
                pid: 0,
            },
            request: req.encode(),
        };
        for p in Message::Call(call).encode(self.seq) {
            self.pipe.send(&p, How::Block).unwrap();
        }
        loop {
            let part = self.pipe.recv(Some(Duration::from_secs(60))).unwrap();
            if let Some((s, m)) = self.asm.push(&part).unwrap() {
                assert_eq!(s, self.seq);
                match m {
                    Message::Reply(Reply::Keystore(b)) => return Response::decode(&b).unwrap(),
                    other => panic!("{other:?}"),
                }
            }
        }
    }
}

#[test]
fn apps_use_the_keystore_through_the_system_server() {
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("sysd-keystore-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let layout = Layout::new(root.clone());
    let service = KeystoreService::with_choice(layout.clone(), Choice::Software);
    service.start();
    let dialogs = Arc::new(Dialogs::new(Box::new(|_| true)));
    let documents = Arc::new(Documents::new(root.join("documents"), dialogs));
    let clipboard = Arc::new(Clipboard::windows(root.join("clip")));
    let broker = Arc::new(Broker::new(clipboard, documents).with_keystore(service.clone()));
    let (ours, theirs) = SeqPacket::pair().unwrap();
    let served = broker.serve(ours, Peer::current().unwrap()).unwrap();
    let mut c = Client {
        pipe: theirs,
        seq: 0,
        asm: Assembler::default(),
    };

    let params = vec![
        KeyParam::int(tag::ALGORITHM, algorithm::AES),
        KeyParam::int(tag::KEY_SIZE, 256),
        KeyParam::int(tag::PURPOSE, purpose::ENCRYPT),
        KeyParam::int(tag::PURPOSE, purpose::DECRYPT),
        KeyParam::int(tag::BLOCK_MODE, block_mode::GCM),
        KeyParam::int(tag::PADDING, padding::NONE),
        KeyParam::int(tag::MIN_MAC_LENGTH, 128),
    ];
    let m = match c.keystore(
        "com.example.wallet",
        Request::Generate {
            alias: "master".into(),
            attestation_key: false,
            params,
        },
    ) {
        Response::Metadata(m) => m,
        r => panic!("{r:?}"),
    };
    let started = match c.keystore(
        "com.example.wallet",
        Request::Begin {
            key: KeyRef::Id(m.id),
            params: vec![
                KeyParam::int(tag::PURPOSE, purpose::ENCRYPT),
                KeyParam::int(tag::BLOCK_MODE, block_mode::GCM),
                KeyParam::int(tag::MAC_LENGTH, 128),
            ],
        },
    ) {
        Response::Started(s) => s,
        r => panic!("{r:?}"),
    };
    let ct = match c.keystore(
        "com.example.wallet",
        Request::Finish {
            op: started.op,
            input: Some(b"card number".to_vec()),
            signature: None,
        },
    ) {
        Response::Data(Some(d)) => d,
        r => panic!("{r:?}"),
    };
    assert_eq!(ct.len(), 11 + 16);
    // Another package sees no key.
    match c.keystore(
        "com.example.other",
        Request::GetKeyEntry {
            key: KeyRef::Alias("master".into()),
        },
    ) {
        Response::Error { code, .. } => assert_eq!(code, error::KEY_NOT_FOUND),
        r => panic!("{r:?}"),
    }
    // Malformed request bytes.
    c.seq += 1;
    let call = Call::Keystore {
        caller: Caller {
            uid: 10_077,
            package: "com.example.wallet".into(),
            pid: 0,
        },
        request: vec![0xEE],
    };
    for p in Message::Call(call).encode(c.seq) {
        c.pipe.send(&p, How::Block).unwrap();
    }
    let part = c.pipe.recv(Some(Duration::from_secs(10))).unwrap();
    let Some((_, Message::Reply(Reply::Keystore(b)))) = c.asm.push(&part).unwrap() else {
        panic!()
    };
    assert!(matches!(
        Response::decode(&b).unwrap(),
        Response::Error {
            code: error::INVALID_ARGUMENT_RESPONSE,
            ..
        }
    ));
    // Uninstalling the package removes its keys.
    service.forget_package("com.example.wallet");
    assert_eq!(
        c.keystore("com.example.wallet", Request::Count),
        Response::Count(0)
    );

    // Diagnostics records the backend.
    let p = andruna_sysd::protection::read(&layout);
    assert_eq!(p["keystore"], "software");

    drop(c);
    served.join().unwrap();
    let ks = service.get(Duration::from_secs(1)).unwrap();
    drop(service);
    drop(broker);
    // The keystore's wrapping key is the test's own; remove it.
    let dir = andruna_sysd::keystore::keystore_dir(&layout);
    drop(ks);
    let _ = andruna_keystore::backend::destroy(&dir);
    let _ = std::fs::remove_dir_all(&root);
}
