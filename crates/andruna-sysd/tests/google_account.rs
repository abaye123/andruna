//! The Google account end to end (ADR 0181): the account manager's calls
//! on a real broker channel (sysd's `Broker::serve` on one end of a
//! sequenced-packet pipe, this test as the system server on the other),
//! and the management app's requests answered by sysd's request handler.
//! The packages and their certificates are made up for the test; no
//! token here is real, and nothing connects to a server.

use std::fs;
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_ipc::account::{self, Account, Secret};
use andruna_ipc::broker::{Assembler, Call, Caller, ErrorCode, Message, Notice, Reply};
use andruna_ipc::proto::SignInOutcome;
use andruna_ipc::proto::google::tier;
use andruna_ipc::{Request, Response};
use andruna_seqpacket::{Send as How, SeqPacket};
use andruna_sysd::accounts::Accounts;
use andruna_sysd::apps::HostConfig;
use andruna_sysd::apps::store::RecordStore;
use andruna_sysd::broker::{Broker, Peer};
use andruna_sysd::clipboard::Clipboard;
use andruna_sysd::dialogs::Dialogs;
use andruna_sysd::documents::Documents;
use andruna_sysd::gms::{self, Authenticator, GoogleServices, Hooks, Identity};
use andruna_sysd::{Activity, Context, Layout, Supervisor};

const MICROG_CERT: &str = "0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d";
const APP_CERT: &str = "1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e";
const MASTER: &str = "aas_et/MADE-UP-MASTER-TOKEN";
const NOTES: &str = "com.example.notes";
const MAPS: &str = "com.example.maps";

fn identity(package: &str) -> Option<Identity> {
    let (uid, cert) = match package {
        gms::MICROG_PACKAGE => (10_020, MICROG_CERT),
        NOTES => (10_120, APP_CERT),
        MAPS => (10_121, APP_CERT),
        _ => return None,
    };
    Some(Identity {
        uid: Some(uid),
        signers: vec![cert.into()],
    })
}

fn caller(package: &str) -> Caller {
    Caller {
        uid: identity(package).and_then(|i| i.uid).unwrap_or(0),
        package: package.into(),
        pid: 0,
    }
}

struct Client {
    pipe: SeqPacket,
    seq: u32,
    asm: Assembler,
    notices: Vec<Notice>,
}

impl Client {
    fn call(&mut self, call: Call) -> Reply {
        self.seq += 1;
        for p in Message::Call(call).encode(self.seq) {
            self.pipe.send(&p, How::Block).unwrap();
        }
        loop {
            let part = self.pipe.recv(Some(Duration::from_secs(20))).unwrap();
            match self.asm.push(&part).unwrap() {
                None => {}
                Some((s, Message::Reply(r))) if s == self.seq => return r,
                Some((0, Message::Notice(n))) => self.notices.push(n),
                Some(other) => panic!("unexpected {other:?}"),
            }
        }
    }

    fn account(&mut self, from: &str, r: account::Request) -> Result<account::Response, ErrorCode> {
        match self.call(Call::Account {
            caller: caller(from),
            request: r.encode(),
        }) {
            Reply::Account(b) => Ok(account::Response::decode(b.expose()).unwrap()),
            Reply::Error { code, .. } => Err(code),
            r => panic!("{r:?}"),
        }
    }

    fn notice(&mut self, timeout: Duration) -> Option<Notice> {
        let until = Instant::now() + timeout;
        while self.notices.is_empty() && Instant::now() < until {
            let Ok(part) = self.pipe.recv(Some(Duration::from_millis(200))) else {
                continue;
            };
            if let Some((0, Message::Notice(n))) = self.asm.push(&part).unwrap() {
                self.notices.push(n);
            }
        }
        self.notices.pop()
    }
}

fn google_account() -> Account {
    Account::new("user@example.org", gms::GOOGLE_ACCOUNT_TYPE)
}

fn token_type() -> String {
    "oauth2:https://www.googleapis.com/auth/userinfo.email".into()
}

#[test]
fn apps_get_only_their_own_tokens_over_the_broker_channel() {
    let root = andruna_sysd::appcontainer::ledger::test_data_dir("google-broker");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let data = root.join("data");
    let google = GoogleServices::new(
        &root.join("system"),
        Authenticator {
            package: gms::MICROG_PACKAGE.into(),
            signers: vec![MICROG_CERT.into()],
        },
        Hooks {
            identity: Box::new(identity),
            data_dir: Box::new(move |p: &str| data.join(p)),
            hold_data: Box::new(|_| Ok(Box::new(()))),
            stop: Box::new(|_: &str| {}),
        },
    );
    let dialogs = Arc::new(Dialogs::default());
    let b = Arc::new(
        Broker::new(
            Arc::new(Clipboard::windows(root.join("clip"))),
            Arc::new(Documents::new(root.join("documents"), dialogs)),
        )
        .with_accounts(Accounts::new(
            &root.join("system"),
            google.clone(),
            andruna_sysd::accounts::Hooks {
                packages: Box::new(Default::default),
                label: Box::new(|p: &str| p.to_string()),
                choose: Box::new(|_: &str, _: &[String], _: &[String]| None),
                grant: Box::new(|_: &str, _: &str, _: &str| false),
            },
        )),
    );
    let (ours, theirs) = SeqPacket::pair().unwrap();
    let served = b.serve(ours, Peer::current().unwrap()).unwrap();
    let mut c = Client {
        pipe: theirs,
        seq: 0,
        asm: Assembler::default(),
        notices: Vec::new(),
    };

    // microG adds the account at the end of its sign-in.
    let add = c.account(
        gms::MICROG_PACKAGE,
        account::Request::Add {
            account: google_account(),
            password: Secret::from(MASTER),
            user_data: vec![],
        },
    );
    assert_eq!(add, Ok(account::Response::Done));
    assert_eq!(google.tier(), tier::MICROG);

    // It keeps a token it issued for each app.
    for (pkg, tok) in [(NOTES, "ya29.MADE-UP-NOTES"), (MAPS, "ya29.MADE-UP-MAPS")] {
        let r = c.account(
            gms::MICROG_PACKAGE,
            account::Request::SetToken {
                account: google_account(),
                token_type: token_type(),
                package: pkg.into(),
                token: Some(Secret::from(tok)),
            },
        );
        assert_eq!(r, Ok(account::Response::Done));
    }
    let token = |c: &mut Client, from: &str, of: &str| {
        c.account(
            from,
            account::Request::Token {
                account: google_account(),
                token_type: token_type(),
                package: of.into(),
            },
        )
    };
    assert_eq!(
        token(&mut c, NOTES, NOTES),
        Ok(account::Response::Value(Some(Secret::from(
            "ya29.MADE-UP-NOTES"
        ))))
    );
    assert_eq!(token(&mut c, NOTES, MAPS), Err(ErrorCode::Denied));
    assert_eq!(token(&mut c, MAPS, NOTES), Err(ErrorCode::Denied));
    // The master token is microG's alone.
    let master = c.account(
        NOTES,
        account::Request::Get {
            account: google_account(),
            key: String::new(),
        },
    );
    assert_eq!(master, Err(ErrorCode::Denied));
    // A caller whose uid is not its package's is refused.
    let r = c.call(Call::Account {
        caller: Caller {
            uid: 10_121,
            package: NOTES.into(),
            pid: 0,
        },
        request: account::Request::List.encode(),
    });
    assert!(matches!(
        r,
        Reply::Error {
            code: ErrorCode::Denied,
            ..
        }
    ));

    // The user signs out in the management app: the system server hears
    // that the accounts changed.
    google.sign_out().unwrap();
    assert_eq!(
        c.notice(Duration::from_secs(10)),
        Some(Notice::AccountsChanged)
    );
    assert_eq!(
        c.account(NOTES, account::Request::List),
        Ok(account::Response::Accounts(vec![]))
    );
    // Signing out keeps microG on (ADR 0182).
    assert_eq!(google.tier(), tier::MICROG);

    drop(c);
    served.join().unwrap();
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_management_app_reads_the_account_and_signs_out() {
    let root = andruna_sysd::appcontainer::ledger::test_data_dir("google-control");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let layout = Layout::new(root.clone());
    let activity = Arc::new(Activity::new(Duration::from_secs(3600)));
    let store = Arc::new(andruna_sysd::open_store(&layout, false).unwrap());
    let supervisor = Arc::new(
        Supervisor::with(
            HostConfig::beside(&root.join("missing")),
            layout.clone(),
            Box::new(RecordStore::new(layout.clone())),
            activity.clone(),
        )
        .unwrap(),
    );
    let ctx = Context {
        layout,
        activity,
        supervisor,
        store,
        started: Instant::now(),
        test_dialogs: false,
        test_automation: false,
        installs: Default::default(),
    };
    let state = |r: Response| match r {
        Response::GoogleAccount(s) => s,
        r => panic!("{r:?}"),
    };
    // No choice kept: microG is the tier, without an account (ADR 0182).
    let s = state(ctx.handle(Request::GetGoogleAccount));
    assert_eq!(s.tier, tier::MICROG);
    assert!(s.email.is_empty());
    assert!(s.avatar_png.is_empty());
    // microG is not installed here: the sign-in says so.
    let s = state(ctx.handle(Request::BeginGoogleSignIn));
    assert_eq!(s.outcome, SignInOutcome::Unavailable);
    assert_eq!(s.message, "microG is not installed");
    // The wait returns at its timeout when nothing changes.
    let t = Instant::now();
    let w = state(ctx.handle(Request::WaitGoogleAccount {
        after: s.seq,
        timeout_ms: 100,
    }));
    assert_eq!(w.seq, s.seq);
    assert!(t.elapsed() >= Duration::from_millis(90));
    let s = state(ctx.handle(Request::CancelGoogleSignIn));
    assert_eq!(s.outcome, SignInOutcome::Unavailable);
    let s = state(ctx.handle(Request::GoogleSignOut));
    assert_eq!(s.tier, tier::MICROG);
    assert!(s.seq > w.seq);
    // The user turns microG off, then on again.
    let s = state(ctx.handle(Request::SetGoogleTier { tier: tier::NONE }));
    assert_eq!(s.tier, tier::NONE);
    let s = state(ctx.handle(Request::SetGoogleTier { tier: tier::MICROG }));
    assert_eq!(s.tier, tier::MICROG);
    // Not a tier: refused, nothing changes.
    assert!(matches!(
        ctx.handle(Request::SetGoogleTier { tier: 9 }),
        Response::Error { .. }
    ));
    assert_eq!(
        state(ctx.handle(Request::GetGoogleAccount)).tier,
        tier::MICROG
    );
    let _ = fs::remove_dir_all(&root);
}
