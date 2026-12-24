//! The rules of ADR 0245, with packages installed from signed APKs.

use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

use andruna_pkg::store::{Store, StoreConfig};
use andruna_pkg::testkit::apk::{ApkSpec, ServiceSpec};
use andruna_pkg::testkit::sign::{KeyKind, SignConfig, TestKey};

use super::*;
use crate::gms::{Authenticator, Hooks as GoogleHooks, Identity};

const TYPE: &str = "org.example.account";
const AUTH: &str = "org.example.auth";
const SISTER: &str = "org.example.sister";
const STRANGER: &str = "org.example.stranger";
const PASSWORD: &str = "made-up-password";

fn key(n: usize) -> &'static SignConfig {
    static KEYS: [OnceLock<SignConfig>; 2] = [const { OnceLock::new() }; 2];
    KEYS[n].get_or_init(|| SignConfig::new(TestKey::generate(KeyKind::P256, &format!("key{n}"))))
}

/// The answers of the user, and what they were asked.
#[derive(Default)]
struct User {
    choice: Mutex<Option<usize>>,
    grants: Mutex<bool>,
    asked: Mutex<Vec<String>>,
}

struct Fixture {
    dir: PathBuf,
    store: Arc<Store>,
    accounts: Arc<Accounts>,
    user: Arc<User>,
    changed: Arc<AtomicU32>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn service(store: &Arc<Store>, dir: &Path, user: &Arc<User>) -> Arc<Accounts> {
    let (a, b) = (store.clone(), store.clone());
    let (u, v) = (user.clone(), user.clone());
    let google = GoogleServices::new(
        &dir.join("system"),
        Authenticator {
            package: crate::gms::MICROG_PACKAGE.into(),
            signers: vec!["aa".into()],
        },
        GoogleHooks {
            identity: Box::new(move |p| {
                if p == crate::gms::MICROG_PACKAGE {
                    return Some(Identity {
                        uid: Some(10_999),
                        signers: vec!["aa".into()],
                    });
                }
                let r = a.get(p)?;
                Some(Identity {
                    uid: Some(r.uid),
                    signers: r.signing.signers,
                })
            }),
            data_dir: Box::new(|p: &str| PathBuf::from(p)),
            hold_data: Box::new(|_| Ok(Box::new(()))),
            stop: Box::new(|_| {}),
        },
    );
    Accounts::new(
        &dir.join("system"),
        google,
        Hooks {
            packages: Box::new(move || b.packages()),
            label: Box::new(|p| format!("App {p}")),
            choose: Box::new(move |p, names, apps| {
                u.asked.lock().unwrap().push(format!(
                    "{p}: {} | {}",
                    names.join(","),
                    apps.join(",")
                ));
                *u.choice.lock().unwrap()
            }),
            grant: Box::new(move |p, name, app| {
                v.asked
                    .lock()
                    .unwrap()
                    .push(format!("{p}: {name} of {app}"));
                *v.grants.lock().unwrap()
            }),
        },
    )
}

/// The authenticator, a sister with its certificate and a stranger that
/// declares the same type later.
fn fixture(name: &str) -> Fixture {
    let dir = std::env::temp_dir().join(format!("andruna-accounts-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let store = Arc::new(Store::open(StoreConfig::new(dir.join("root"))).unwrap());
    let user = Arc::new(User::default());
    let accounts = service(&store, &dir, &user);
    let changed = Arc::new(AtomicU32::new(0));
    let c = changed.clone();
    accounts.set_accounts_changed_sink(Box::new(move || {
        c.fetch_add(1, Ordering::SeqCst);
    }));
    let f = Fixture {
        dir,
        store,
        accounts,
        user,
        changed,
    };
    f.install(AUTH, 0, &[TYPE]);
    f.install(SISTER, 0, &[]);
    f.install(STRANGER, 1, &[TYPE]);
    f
}

fn dana() -> Account {
    Account::new("dana", TYPE)
}

impl Fixture {
    fn install(&self, package: &str, by: usize, types: &[&str]) {
        self.install_version(package, by, types, 1);
    }

    fn install_version(&self, package: &str, by: usize, types: &[&str], version: u32) {
        let mut spec = ApkSpec::new(package);
        spec.version_code = version;
        spec.services = types
            .iter()
            .map(|t| ServiceSpec::authenticator(".Auth", t))
            .collect();
        let path = self.dir.join(format!("{package}-{version}.apk"));
        std::fs::write(&path, spec.build(key(by))).unwrap();
        self.store.install(&[path]).unwrap();
    }

    fn uninstall(&self, package: &str) {
        self.store.uninstall(package, false).unwrap();
        self.accounts.forget_uninstalled();
    }

    fn caller(&self, package: &str) -> Caller {
        let uid = match package {
            SYSTEM_PACKAGE => SYSTEM_UID,
            p => self.store.get(p).map_or(99_999, |r| r.uid),
        };
        Caller {
            uid,
            package: package.into(),
            pid: 0,
        }
    }

    fn ask(&self, package: &str, r: Request) -> Result<Response, ErrorCode> {
        self.ask_as(&self.caller(package), r)
    }

    fn ask_as(&self, c: &Caller, r: Request) -> Result<Response, ErrorCode> {
        match self.accounts.call(c, &r.encode()) {
            Reply::Account(b) => Ok(Response::decode(b.expose()).unwrap()),
            Reply::Error { code, .. } => Err(code),
            other => panic!("unexpected {other:?}"),
        }
    }

    fn add(&self, by: &str, name: &str) -> Result<Response, ErrorCode> {
        self.ask(
            by,
            Request::Add {
                account: Account::new(name, TYPE),
                password: PASSWORD.into(),
                user_data: vec![("id".into(), "7".into())],
            },
        )
    }

    fn list(&self, package: &str) -> Vec<String> {
        match self.ask(package, Request::List) {
            Ok(Response::Accounts(v)) => v.into_iter().map(|a| a.name).collect(),
            other => panic!("unexpected {other:?}"),
        }
    }

    fn password(&self, by: &str) -> Result<Response, ErrorCode> {
        self.ask(
            by,
            Request::Get {
                account: dana(),
                key: String::new(),
            },
        )
    }

    fn set_token(&self, by: &str, package: &str, token: &str) -> Result<Response, ErrorCode> {
        self.ask(
            by,
            Request::SetToken {
                account: dana(),
                token_type: "read".into(),
                package: package.into(),
                token: Some(token.into()),
            },
        )
    }

    fn token(&self, by: &str) -> Result<Response, ErrorCode> {
        self.ask(
            by,
            Request::Token {
                account: dana(),
                token_type: "read".into(),
                package: by.into(),
            },
        )
    }

    fn show(&self, by: &str, package: &str, visibility: u32) -> Result<Response, ErrorCode> {
        self.ask(
            by,
            Request::SetVisibility {
                account: dana(),
                package: package.into(),
                visibility,
            },
        )
    }

    fn begin(&self, by: &str, action: Action) -> Result<Response, ErrorCode> {
        self.ask(
            by,
            Request::Begin {
                action,
                account_type: TYPE.into(),
                account_name: Some("dana".into()),
                token_type: "read".into(),
            },
        )
    }

    fn removed(&self) -> Vec<String> {
        match self.ask(SYSTEM_PACKAGE, Request::TakeRemoved) {
            Ok(Response::Removed(v)) => v
                .into_iter()
                .map(|(a, p)| format!("{} {p}", a.name))
                .collect(),
            other => panic!("unexpected {other:?}"),
        }
    }
}

fn text(s: &str) -> Result<Response, ErrorCode> {
    Ok(Response::Value(Some(s.into())))
}

const DENIED: Result<Response, ErrorCode> = Err(ErrorCode::Denied);

#[test]
fn the_authenticator_and_its_sisters_manage_the_accounts_and_nobody_else() {
    let f = fixture("manage");
    assert_eq!(f.list(AUTH), [""; 0]);
    // The stranger declares the type too: it came second.
    assert_eq!(f.add(STRANGER, "dana"), DENIED);
    for name in ["dana", "noa", "avi"] {
        assert_eq!(f.add(AUTH, name), Ok(Response::Done));
    }
    for app in [AUTH, SISTER] {
        assert_eq!(f.list(app), ["avi", "dana", "noa"]);
        assert_eq!(f.password(app), text(PASSWORD));
    }
    assert_eq!(f.list(STRANGER), [""; 0]);
    assert_eq!(f.password(STRANGER), DENIED);
    let everything = [
        Request::Remove { account: dana() },
        Request::Set {
            account: dana(),
            key: "id".into(),
            value: Some("8".into()),
        },
        Request::Rename {
            account: dana(),
            name: "x".into(),
        },
        Request::SetVisibility {
            account: dana(),
            package: STRANGER.into(),
            visibility: visibility::VISIBLE,
        },
        Request::Visibility {
            account: dana(),
            package: STRANGER.into(),
        },
        Request::Packages { account: dana() },
        Request::AccountsFor {
            package: STRANGER.into(),
            account_type: Some(TYPE.into()),
        },
        Request::AccountsFor {
            package: STRANGER.into(),
            account_type: None,
        },
        Request::SetToken {
            account: dana(),
            token_type: "read".into(),
            package: STRANGER.into(),
            token: Some("x".into()),
        },
        Request::Token {
            account: dana(),
            token_type: "read".into(),
            package: STRANGER.into(),
        },
        Request::TakeRemoved,
        Request::SyncState,
        Request::SetSyncState { state: "x".into() },
        Request::SyncAdapters,
    ];
    let before = f.accounts.entries.read(Entries::clone);
    for r in everything {
        assert_eq!(f.ask(STRANGER, r.clone()), DENIED, "{r:?}");
    }
    // It does not even learn that the account exists.
    let none = Request::PreviousName {
        account: Account::new("nobody", TYPE),
    };
    let there = Request::PreviousName { account: dana() };
    assert_eq!(f.ask(STRANGER, there), f.ask(STRANGER, none));
    assert!(f.accounts.entries.read(|a| *a == before));
    assert_eq!(f.removed(), [""; 0]);
}

#[test]
fn the_caller_is_who_sysd_says() {
    let f = fixture("caller");
    f.add(AUTH, "dana").unwrap();
    // The authenticator's name with another app's uid, and the other way.
    let uid = f.caller(STRANGER).uid;
    for package in [AUTH, SYSTEM_PACKAGE, "org.example.missing"] {
        let c = Caller {
            uid,
            package: package.into(),
            pid: 0,
        };
        for r in [
            Request::List,
            Request::Get {
                account: dana(),
                key: String::new(),
            },
            Request::Remove { account: dana() },
        ] {
            assert_eq!(f.ask_as(&c, r), DENIED, "{package}");
        }
    }
    // The system server itself has no use for a password.
    assert_eq!(f.password(SYSTEM_PACKAGE), DENIED);
    assert_eq!(f.list(SYSTEM_PACKAGE), ["dana"]);
}

#[test]
fn a_call_sent_twice_or_at_once_creates_one_account() {
    let f = fixture("twice");
    let made = std::thread::scope(|s| {
        let all: Vec<_> = (0..8).map(|_| s.spawn(|| f.add(AUTH, "dana"))).collect();
        all.into_iter()
            .map(|t| t.join().unwrap())
            .filter(Result::is_ok)
            .count()
    });
    assert_eq!(made, 1);
    assert_eq!(f.add(SISTER, "dana"), Err(ErrorCode::Invalid));
    assert_eq!(f.list(AUTH), ["dana"]);
    for bad in ["", &"x".repeat(201)] {
        assert_eq!(f.add(AUTH, bad), Err(ErrorCode::Invalid));
    }
    for n in 1..MAX_ACCOUNTS {
        f.add(AUTH, &format!("n{n}")).unwrap();
    }
    assert_eq!(f.add(AUTH, "one more"), Err(ErrorCode::Invalid));
}

#[test]
fn what_is_kept_for_an_account_is_bounded() {
    let f = fixture("bounded");
    f.add(AUTH, "dana").unwrap();
    let set = |n: usize| {
        f.ask(
            AUTH,
            Request::Set {
                account: dana(),
                key: format!("k{n}"),
                value: Some(Secret::new(vec![b'x'; 60 * 1024])),
            },
        )
    };
    let kept = (0..40).take_while(|n| set(*n).is_ok()).count();
    assert!((10..20).contains(&kept), "{kept}");
    assert_eq!(f.password(AUTH), text(PASSWORD));
}

#[test]
fn uninstalling_the_authenticator_takes_its_accounts() {
    let f = fixture("uninstall");
    f.add(AUTH, "dana").unwrap();
    f.set_token(AUTH, AUTH, "made-up-token").unwrap();
    f.show(AUTH, STRANGER, visibility::VISIBLE).unwrap();
    // Another app going changes nothing of them.
    f.uninstall(SISTER);
    assert_eq!(f.list(AUTH), ["dana"]);
    assert_eq!(f.changed.load(Ordering::SeqCst), 0);

    f.store.uninstall(AUTH, false).unwrap();
    // At once, before anything is forgotten: the stranger owns the type
    // now, and has none of its accounts.
    assert_eq!(f.list(STRANGER), [""; 0]);
    assert_eq!(f.password(STRANGER), Err(ErrorCode::NotFound));
    f.accounts.forget_uninstalled();
    assert_eq!(f.changed.load(Ordering::SeqCst), 1);
    assert_eq!(f.removed(), [format!("dana {STRANGER}")]);
    assert_eq!(f.removed(), [""; 0]);
    assert!(f.accounts.entries.read(Entries::is_empty));

    // A reinstall by another signer, and by the same one, has none.
    f.uninstall(STRANGER);
    f.install(AUTH, 1, &[TYPE]);
    assert_eq!(f.list(AUTH), [""; 0]);
    f.uninstall(AUTH);
    f.install(AUTH, 0, &[TYPE]);
    assert_eq!(f.list(AUTH), [""; 0]);
}

#[test]
fn accounts_that_an_uninstall_left_are_out_of_reach_and_go_at_the_start() {
    let f = fixture("left");
    f.add(AUTH, "dana").unwrap();
    f.store.uninstall(AUTH, false).unwrap();
    // sysd ended there. The same name again, signed by someone else.
    f.uninstall_only(STRANGER);
    f.install(AUTH, 1, &[TYPE]);
    let again = service(&f.store, &f.dir, &f.user);
    let c = f.caller(AUTH);
    let list = again.call(&c, &Request::List.encode());
    assert_eq!(list, Reply::Account(Response::Accounts(vec![]).encode()));
    // An account of the same name is a new one.
    f.add(AUTH, "dana").unwrap();
    let entry = f.accounts.entries.read(|a| a[&dana()].uid);
    assert_eq!(entry, c.uid);
    let again = service(&f.store, &f.dir, &f.user);
    again.forget_uninstalled();
    assert_eq!(again.entries.read(Entries::len), 1);
}

impl Fixture {
    fn uninstall_only(&self, package: &str) {
        self.store.uninstall(package, false).unwrap();
    }
}

#[test]
fn an_update_that_drops_or_takes_a_type_gives_nobody_the_accounts() {
    let f = fixture("update");
    f.add(AUTH, "dana").unwrap();
    f.install_version(AUTH, 0, &[], 2);
    assert_eq!(f.list(AUTH), [""; 0]);
    assert_eq!(f.list(STRANGER), [""; 0]);
    assert_eq!(f.password(STRANGER), Err(ErrorCode::NotFound));
    // The user still sees that it is there, and can remove it.
    let l = f.accounts.listed();
    assert_eq!((l.len(), l[0].package.as_str()), (1, AUTH));
    assert_eq!(l[0].seen_by, [""; 0]);
    f.accounts.remove(&dana()).unwrap();
    assert!(f.accounts.remove(&dana()).is_err());
    assert_eq!(f.accounts.listed(), []);
}

#[test]
fn an_app_sees_an_account_as_its_visibility_says() {
    let f = fixture("visibility");
    let of = |package: &str| {
        let r = Request::Visibility {
            account: dana(),
            package: package.into(),
        };
        match f.ask(AUTH, r) {
            Ok(Response::Number(n)) => n,
            other => panic!("unexpected {other:?}"),
        }
    };
    let add = Request::AddVisible {
        account: dana(),
        password: Secret::default(),
        user_data: vec![],
        visibility: vec![
            (STRANGER.into(), visibility::VISIBLE),
            ("org.example.missing".into(), visibility::VISIBLE),
        ],
    };
    assert_eq!(f.ask(AUTH, add), Ok(Response::Done));
    assert_eq!(f.list(STRANGER), ["dana"]);
    assert_eq!(of(AUTH), visibility::VISIBLE);
    assert_eq!(of(SISTER), visibility::USER_MANAGED_VISIBLE);
    assert_eq!(of("org.example.missing"), visibility::NOT_VISIBLE);
    // Seeing it is not managing it.
    assert_eq!(f.password(STRANGER), DENIED);
    assert_eq!(f.show(STRANGER, SISTER, visibility::VISIBLE), DENIED);

    let packages = f.ask(AUTH, Request::Packages { account: dana() });
    let want = vec![(STRANGER.to_string(), visibility::VISIBLE)];
    assert_eq!(packages, Ok(Response::Packages(want)));

    let no = Ok(Response::Number(0));
    let yes = Ok(Response::Number(1));
    assert_eq!(f.show(AUTH, "org.example.missing", 1), no);
    assert_eq!(f.show(AUTH, STRANGER, 5), Err(ErrorCode::Invalid));
    assert_eq!(f.show(AUTH, STRANGER, visibility::NOT_VISIBLE), yes);
    assert_eq!(f.list(STRANGER), [""; 0]);
    assert_eq!(f.show(AUTH, STRANGER, visibility::UNDEFINED), yes);
    assert_eq!(of(STRANGER), visibility::USER_MANAGED_NOT_VISIBLE);
    // For every app nothing was set for.
    assert_eq!(f.show(AUTH, LEGACY_NOT_VISIBLE, visibility::VISIBLE), yes);
    assert_eq!(f.list(STRANGER), ["dana"]);
    let all = Request::AccountsFor {
        package: STRANGER.into(),
        account_type: Some(TYPE.into()),
    };
    let want = vec![(dana(), visibility::VISIBLE)];
    assert_eq!(f.ask(AUTH, all), Ok(Response::Visibilities(want)));

    // What was shown to an app is not for the next one of its name.
    f.show(AUTH, LEGACY_NOT_VISIBLE, visibility::UNDEFINED)
        .unwrap();
    f.show(AUTH, STRANGER, visibility::VISIBLE).unwrap();
    f.uninstall_only(STRANGER);
    f.install(STRANGER, 1, &[]);
    assert_eq!(f.list(STRANGER), [""; 0]);
}

#[test]
fn a_token_needs_the_users_word_and_stays_out_of_reach_without() {
    let f = fixture("tokens");
    f.add(AUTH, "dana").unwrap();
    // What the authenticator answered, kept by the system server; not with
    // another package as the one that answered.
    assert_eq!(f.set_token(SYSTEM_PACKAGE, STRANGER, "x"), DENIED);
    f.set_token(SYSTEM_PACKAGE, AUTH, "made-up-token").unwrap();
    assert_eq!(f.token(AUTH), text("made-up-token"));
    assert_eq!(f.token(SISTER), text("made-up-token"));
    assert_eq!(f.token(STRANGER), DENIED);
    let grant = || {
        f.ask(
            STRANGER,
            Request::Grant {
                account: dana(),
                token_type: "read".into(),
            },
        )
    };
    let granted = |r: Result<Response, ErrorCode>| match r {
        Ok(Response::Session(s)) => s.granted,
        other => panic!("unexpected {other:?}"),
    };
    // It does not see the account: no question, no session.
    assert_eq!(grant(), Err(ErrorCode::NotFound));
    let begin = || f.begin(STRANGER, Action::GetAuthToken);
    assert_eq!(begin(), Err(ErrorCode::NotFound));
    assert!(f.user.asked.lock().unwrap().is_empty());
    f.show(AUTH, STRANGER, visibility::VISIBLE).unwrap();
    assert!(!granted(begin()));
    assert_eq!(grant(), Ok(Response::Number(0)));
    assert_eq!(f.token(STRANGER), DENIED);
    *f.user.grants.lock().unwrap() = true;
    assert_eq!(grant(), Ok(Response::Number(1)));
    assert_eq!(grant(), Ok(Response::Number(1)));
    let question = format!("{STRANGER}: dana of App {AUTH}");
    assert_eq!(*f.user.asked.lock().unwrap(), [question.clone(), question]);
    assert!(granted(begin()));
    assert_eq!(f.token(STRANGER), text("made-up-token"));
    // For that type of token alone, and never to keep one.
    let other = Request::Token {
        account: dana(),
        token_type: "write".into(),
        package: STRANGER.into(),
    };
    assert_eq!(f.ask(STRANGER, other), DENIED);
    assert_eq!(f.set_token(STRANGER, STRANGER, "x"), DENIED);
    // An app says when a token does not work any more.
    let invalidate = Request::Invalidate {
        account_type: TYPE.into(),
        token: "made-up-token".into(),
    };
    f.ask(STRANGER, invalidate).unwrap();
    assert_eq!(f.token(AUTH), Ok(Response::Value(None)));
    // Hidden again: what the user allowed is gone too.
    f.accounts.hide(&dana(), STRANGER).unwrap();
    f.show(AUTH, STRANGER, visibility::VISIBLE).unwrap();
    assert!(!granted(begin()));
}

#[test]
fn a_new_password_or_name_ends_the_tokens() {
    let f = fixture("rename");
    for name in ["dana", "noa"] {
        f.add(AUTH, name).unwrap();
    }
    f.show(AUTH, STRANGER, visibility::VISIBLE).unwrap();
    let set = |value| Request::Set {
        account: dana(),
        key: String::new(),
        value,
    };
    f.set_token(AUTH, AUTH, "made-up").unwrap();
    f.ask(AUTH, set(Some("new".into()))).unwrap();
    assert_eq!(f.token(AUTH), Ok(Response::Value(None)));
    assert_eq!(f.password(AUTH), text("new"));
    f.ask(AUTH, set(None)).unwrap();
    assert_eq!(f.password(AUTH), Ok(Response::Value(None)));

    f.set_token(AUTH, AUTH, "made-up").unwrap();
    let rename = |from: &str, to: &str| {
        f.ask(
            AUTH,
            Request::Rename {
                account: Account::new(from, TYPE),
                name: to.into(),
            },
        )
    };
    assert_eq!(rename("dana", "noa"), Err(ErrorCode::Invalid));
    assert_eq!(rename("nobody", "x"), Err(ErrorCode::NotFound));
    assert_eq!(rename("dana", ""), Err(ErrorCode::Invalid));
    assert_eq!(rename("dana", "dana"), Ok(Response::Done));
    assert_eq!(rename("dana", "dana2"), Ok(Response::Done));
    assert_eq!(f.list(AUTH), ["dana2", "noa"]);
    assert_eq!(f.list(STRANGER), ["dana2"]);
    let previous = Request::PreviousName {
        account: Account::new("dana2", TYPE),
    };
    assert_eq!(f.ask(STRANGER, previous), text("dana"));
    let renamed = f.accounts.entries.read(|a| {
        let e = &a[&Account::new("dana2", TYPE)];
        (e.tokens.len(), e.user_data.len())
    });
    assert_eq!(renamed, (0, 1));
    let mut told = f.removed();
    told.sort();
    let want = [AUTH, SISTER, STRANGER].map(|p| format!("dana {p}"));
    assert_eq!(told, want);
}

#[test]
fn the_user_chooses_among_every_kind_of_account() {
    let f = fixture("choose");
    let choose = |accounts, types| match f.ask(STRANGER, Request::Choose { accounts, types }) {
        Ok(Response::Accounts(v)) => v,
        other => panic!("unexpected {other:?}"),
    };
    // None at all: as before (here without a sign-in page).
    assert_eq!(choose(None, None), []);
    f.add(AUTH, "dana").unwrap();
    f.add(AUTH, "noa").unwrap();
    f.show(AUTH, STRANGER, visibility::NOT_VISIBLE).unwrap();
    // Its app hides the first one for good.
    assert_eq!(choose(None, Some(vec![TYPE.into()])), []);
    assert_eq!(
        f.user.asked.lock().unwrap().pop().unwrap(),
        format!("{STRANGER}: noa | App {AUTH}")
    );
    assert_eq!(f.list(STRANGER), [""; 0]);
    *f.user.choice.lock().unwrap() = Some(0);
    // Of another type, or another account: nothing is offered.
    assert_eq!(choose(None, Some(vec!["org.example.b".into()])), []);
    assert_eq!(choose(Some(vec![dana()]), None), []);
    assert!(f.user.asked.lock().unwrap().is_empty());

    // With a Google account.
    let microg = Caller {
        uid: 10_999,
        package: crate::gms::MICROG_PACKAGE.into(),
        pid: 0,
    };
    let google = Account::new("user@example.org", GOOGLE);
    let add = Request::Add {
        account: google.clone(),
        password: "made-up".into(),
        user_data: vec![],
    };
    f.accounts.google.call(&microg, &add.encode());
    let noa = Account::new("noa", TYPE);
    assert_eq!(choose(None, None), std::slice::from_ref(&google));
    assert_eq!(
        f.user.asked.lock().unwrap().pop().unwrap(),
        format!("{STRANGER}: user@example.org,noa | ,App {AUTH}")
    );
    *f.user.choice.lock().unwrap() = Some(1);
    assert_eq!(choose(None, None), [noa]);
    assert_eq!(f.list(STRANGER), ["user@example.org", "noa"]);

    // The user takes both back; each is there for the others.
    let l = f.accounts.listed();
    let seen: Vec<_> = l.iter().map(|l| l.seen_by.len()).collect();
    assert_eq!(seen, [1, 0, 1]);
    for l in &l {
        f.accounts.hide(&l.account, STRANGER).unwrap();
    }
    assert_eq!(f.list(STRANGER), [""; 0]);
    assert_eq!(f.list(SISTER), ["dana", "noa"]);
    assert!(f.changed.load(Ordering::SeqCst) >= 3);
    f.accounts.remove(&google).unwrap();
    assert_eq!(f.accounts.listed().len(), 2);
}

#[test]
fn a_session_is_with_the_authenticator_of_the_type() {
    let f = fixture("session");
    f.add(AUTH, "dana").unwrap();
    let session = match f.begin(AUTH, Action::GetAuthToken) {
        Ok(Response::Session(s)) => s,
        other => panic!("unexpected {other:?}"),
    };
    assert_eq!(session.package, AUTH);
    assert_eq!(session.uid, f.caller(AUTH).uid);
    assert_eq!(session.service, format!("{AUTH}.Auth"));
    assert!(session.granted && !session.custom_tokens);
    // Any app may ask for a new account to be added.
    assert!(f.begin(STRANGER, Action::AddAccount).is_ok());
    for a in [Action::RemoveAccount, Action::EditProperties] {
        assert!(f.begin(SISTER, a).is_ok());
        assert_eq!(f.begin(STRANGER, a), DENIED);
    }
    for a in [
        Action::ConfirmCredentials,
        Action::UpdateCredentials,
        Action::HasFeatures,
    ] {
        assert!(f.begin(SISTER, a).is_ok());
        assert_eq!(f.begin(STRANGER, a), Err(ErrorCode::NotFound));
    }
    let other = Request::Begin {
        action: Action::AddAccount,
        account_type: "org.example.none".into(),
        account_name: None,
        token_type: String::new(),
    };
    assert_eq!(f.ask(AUTH, other), Err(ErrorCode::NotFound));
    match f.ask(STRANGER, Request::Authenticators) {
        Ok(Response::Authenticators(v)) => {
            let v: Vec<_> = v.iter().map(|a| (&*a.account_type, &*a.package)).collect();
            assert_eq!(v, [(TYPE, AUTH)]);
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn a_write_that_fails_loses_nothing() {
    use std::os::windows::fs::OpenOptionsExt;
    let f = fixture("write");
    f.add(AUTH, "dana").unwrap();
    // Shared for reading only: nobody replaces it.
    let open = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(f.accounts.entries.path())
        .unwrap();
    assert_eq!(f.add(AUTH, "noa"), Err(ErrorCode::Io));
    assert_eq!(f.list(AUTH), ["dana"]);
    drop(open);
    f.add(AUTH, "noa").unwrap();
    let again = service(&f.store, &f.dir, &f.user);
    assert_eq!(again.entries.read(Entries::len), 2);
}

#[test]
fn the_sync_state_is_kept_for_the_system_server() {
    let f = fixture("sync");
    let get = || f.ask(SYSTEM_PACKAGE, Request::SyncState);
    assert_eq!(get(), Ok(Response::State(Secret::default())));
    let state = Secret::from("dana at org.example");
    let set = Request::SetSyncState {
        state: state.clone(),
    };
    assert_eq!(f.ask(SYSTEM_PACKAGE, set), Ok(Response::Done));
    assert_eq!(get(), Ok(Response::State(state)));
    let raw = std::fs::read(f.accounts.sync.path()).unwrap();
    assert!(!raw.windows(4).any(|w| w == b"dana"));
}

/// Holds `path` so that nobody reads it.
fn hold(path: &Path) -> std::fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    let mut open = std::fs::OpenOptions::new();
    open.read(true).share_mode(0).open(path).unwrap()
}

#[test]
fn files_that_cannot_be_read_are_not_taken_for_empty_ones() {
    let f = fixture("held");
    f.add(AUTH, "dana").unwrap();
    let state = Secret::from("the syncs");
    let set = Request::SetSyncState {
        state: state.clone(),
    };
    assert_eq!(f.ask(SYSTEM_PACKAGE, set), Ok(Response::Done));

    // A new sysd, while another program holds each file.
    let system = f.caller(SYSTEM_PACKAGE);
    let ask_of = |of: &Accounts, r: Request| match of.answer(&system, &Secret::default(), r) {
        Ok(r) => Ok(r),
        Err(Reply::Error { code, .. }) => Err(code),
        Err(other) => panic!("unexpected {other:?}"),
    };
    let again = service(&f.store, &f.dir, &f.user);
    let ask = |r: Request| ask_of(&again, r);
    let held = hold(again.sync.path());
    assert_eq!(ask(Request::SyncState), Err(ErrorCode::Io));
    drop(held);
    assert_eq!(ask(Request::SyncState), Ok(Response::State(state)));

    let held = hold(again.entries.path());
    assert_eq!(ask(Request::List), Err(ErrorCode::Io));
    drop(held);
    assert_eq!(ask(Request::List), Ok(Response::Accounts(vec![dana()])));

    let third = service(&f.store, &f.dir, &f.user);
    let google = f.dir.join("system").join("accounts.dat");
    std::fs::write(&google, b"held").unwrap();
    let held = hold(&google);
    assert_eq!(ask_of(&third, Request::List), Err(ErrorCode::Io));
    drop(held);
}

#[test]
fn a_stranger_does_not_take_the_place_of_the_owners_sync_adapter() {
    let f = fixture("adapters");
    let install = |package: &str, by: usize, version: u32| {
        let mut spec = ApkSpec::new(package);
        spec.version_code = version;
        spec.services = vec![ServiceSpec::sync_adapter(".Sync", TYPE, "org.example.data")];
        if package == AUTH {
            spec.services
                .push(ServiceSpec::authenticator(".Auth", TYPE));
        }
        let path = f.dir.join(format!("{package}-sync.apk"));
        std::fs::write(&path, spec.build(key(by))).unwrap();
        f.store.install(&[path]).unwrap();
    };
    let adapters = || match f.ask(SYSTEM_PACKAGE, Request::SyncAdapters) {
        Ok(Response::SyncAdapters(all)) => all.into_iter().map(|a| a.package).collect::<Vec<_>>(),
        other => panic!("unexpected {other:?}"),
    };
    // The stranger has the lower uid: the sister is installed again after it.
    f.uninstall(SISTER);
    install(STRANGER, 1, 2);
    install(SISTER, 0, 2);
    assert_eq!(adapters(), [SISTER, STRANGER]);
    install(AUTH, 0, 2);
    assert_eq!(adapters(), [AUTH, SISTER, STRANGER]);
}
