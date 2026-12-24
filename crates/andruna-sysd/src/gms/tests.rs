//! The account store's rules, sign-in and sign-out, with packages and a
//! sign-in page made up for the test (the real page is Google's, shown by
//! microG: ADR 0180).

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Condvar, Mutex};

use andruna_ipc::host::SignInStep as Step;

use crate::backup::{Held, NotNow};

use super::*;

const MICROG_CERT: &str = "aa11aa11aa11aa11aa11aa11aa11aa11aa11aa11aa11aa11aa11aa11aa11aa11";
const OTHER_CERT: &str = "bb22bb22bb22bb22bb22bb22bb22bb22bb22bb22bb22bb22bb22bb22bb22bb22";
const MASTER: &str = "aas_et/MADE-UP-MASTER-TOKEN-FOR-TESTS";
const APP_A: &str = "com.example.alpha";
const APP_B: &str = "com.example.beta";

struct Fixture {
    dir: PathBuf,
    google: Arc<GoogleServices>,
    stops: Arc<AtomicU32>,
    microg: Arc<Mutex<Vec<bool>>>,
    changed: Arc<AtomicU32>,
    /// microG's data is being saved or restored.
    busy: Arc<AtomicBool>,
}

fn hold_data(busy: &Arc<AtomicBool>) -> Result<Held, NotNow> {
    match busy.load(Ordering::SeqCst) {
        false => Ok(Box::new(())),
        true => Err(NotNow {
            why: "in use".into(),
            since: std::time::SystemTime::now(),
        }),
    }
}

fn identity(package: &str) -> Option<Identity> {
    let (uid, cert) = match package {
        MICROG_PACKAGE => (10_010, MICROG_CERT),
        APP_A => (10_100, OTHER_CERT),
        APP_B => (10_101, OTHER_CERT),
        _ => return None,
    };
    Some(Identity {
        uid: Some(uid),
        signers: vec![cert.into()],
    })
}

fn fixture(name: &str) -> Fixture {
    let dir = std::env::temp_dir().join(format!("andruna-gms-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let stops = Arc::new(AtomicU32::new(0));
    let data = dir.join("data");
    let s2 = stops.clone();
    let busy = Arc::new(AtomicBool::new(false));
    let busy2 = busy.clone();
    let google = GoogleServices::new(
        &dir.join("system"),
        Authenticator {
            package: MICROG_PACKAGE.into(),
            signers: vec![MICROG_CERT.to_uppercase()],
        },
        Hooks {
            identity: Box::new(identity),
            data_dir: Box::new(move |p: &str| data.join(p)),
            hold_data: Box::new(move |_| hold_data(&busy2)),
            stop: Box::new(move |_: &str| {
                s2.fetch_add(1, Ordering::SeqCst);
            }),
        },
    );
    let microg = Arc::new(Mutex::new(Vec::new()));
    let m2 = microg.clone();
    google.set_microg_listener(Box::new(move |on| m2.lock().unwrap().push(on)));
    let changed = Arc::new(AtomicU32::new(0));
    let c2 = changed.clone();
    google.set_accounts_changed_sink(Box::new(move || {
        c2.fetch_add(1, Ordering::SeqCst);
    }));
    Fixture {
        dir,
        google,
        stops,
        microg,
        changed,
        busy,
    }
}

/// A fixture where the user turned microG off on the Google page.
fn fixture_off(name: &str) -> Fixture {
    let f = fixture(name);
    let s = f.google.set_tier(tiers::NONE).unwrap();
    assert_eq!(s.tier, tiers::NONE);
    f.microg.lock().unwrap().clear();
    f
}

fn caller(package: &str) -> Caller {
    Caller {
        uid: identity(package).and_then(|i| i.uid).unwrap_or(99_999),
        package: package.into(),
        pid: 0,
    }
}

fn account() -> Account {
    Account::new("user@example.org", GOOGLE_ACCOUNT_TYPE)
}

fn call(
    g: &GoogleServices,
    c: &Caller,
    r: account::Request,
) -> Result<account::Response, ErrorCode> {
    match g.call(c, &r.encode()) {
        Reply::Account(b) => Ok(account::Response::decode(b.expose()).unwrap()),
        Reply::Error { code, .. } => Err(code),
        other => panic!("unexpected {other:?}"),
    }
}

fn add(g: &GoogleServices) -> Result<account::Response, ErrorCode> {
    call(
        g,
        &caller(MICROG_PACKAGE),
        account::Request::Add {
            account: account(),
            password: Secret::from(MASTER),
            user_data: vec![("GoogleUserId".into(), Secret::from("made-up-id"))],
        },
    )
}

fn value(r: Result<account::Response, ErrorCode>) -> Option<Vec<u8>> {
    match r {
        Ok(account::Response::Value(v)) => v.map(|s| s.expose().to_vec()),
        other => panic!("expected a value, got {other:?}"),
    }
}

fn set_token(g: &GoogleServices, c: &Caller, package: &str, token: &str) -> Result<(), ErrorCode> {
    call(
        g,
        c,
        account::Request::SetToken {
            account: account(),
            token_type: "oauth2:email".into(),
            package: package.into(),
            token: Some(Secret::from(token)),
        },
    )
    .map(|_| ())
}

fn token(g: &GoogleServices, c: &Caller, package: &str) -> Result<account::Response, ErrorCode> {
    call(
        g,
        c,
        account::Request::Token {
            account: account(),
            token_type: "oauth2:email".into(),
            package: package.into(),
        },
    )
}

#[test]
fn the_master_token_is_stored_encrypted_and_read_back_by_microg_only() {
    let f = fixture("roundtrip");
    assert_eq!(add(&f.google), Ok(account::Response::Done));
    assert_eq!(f.google.tier(), tiers::MICROG);
    assert_eq!(f.google.state().email, "user@example.org");
    // On disk only as a DPAPI blob.
    let raw = std::fs::read(f.dir.join("system").join("accounts.dat")).unwrap();
    assert!(!raw.windows(MASTER.len()).any(|w| w == MASTER.as_bytes()));
    // sysd starts again: the account and its token are there.
    let again = GoogleServices::new(
        &f.dir.join("system"),
        Authenticator {
            package: MICROG_PACKAGE.into(),
            signers: vec![MICROG_CERT.into()],
        },
        Hooks {
            identity: Box::new(identity),
            data_dir: Box::new(|p: &str| PathBuf::from(p)),
            hold_data: Box::new(|_| Ok(Box::new(()))),
            stop: Box::new(|_: &str| {}),
        },
    );
    let get = |c: &Caller| {
        call(
            &again,
            c,
            account::Request::Get {
                account: account(),
                key: String::new(),
            },
        )
    };
    assert_eq!(
        value(get(&caller(MICROG_PACKAGE))),
        Some(MASTER.as_bytes().to_vec())
    );
    // No app reads it, nor the user data.
    assert_eq!(get(&caller(APP_A)), Err(ErrorCode::Denied));
    let user_data = call(
        &again,
        &caller(APP_A),
        account::Request::Get {
            account: account(),
            key: "GoogleUserId".into(),
        },
    );
    assert_eq!(user_data, Err(ErrorCode::Denied));
    // An app sees it once the user chose it; only Google accounts are
    // kept.
    assert_eq!(list(&again, APP_A), vec![]);
    assert_eq!(list(&again, MICROG_PACKAGE), vec![account()]);
    let other = call(
        &again,
        &caller(MICROG_PACKAGE),
        account::Request::Add {
            account: Account::new("x", "com.example.account"),
            password: Secret::default(),
            user_data: vec![],
        },
    );
    assert_eq!(other, Err(ErrorCode::Unsupported));
    let _ = std::fs::remove_dir_all(&f.dir);
}

#[test]
fn a_package_is_the_authenticator_by_name_and_certificate() {
    let f = fixture("authenticator");
    // An app may not add the account.
    let by_app = call(
        &f.google,
        &caller(APP_A),
        account::Request::Add {
            account: account(),
            password: Secret::from(MASTER),
            user_data: vec![],
        },
    );
    assert_eq!(by_app, Err(ErrorCode::Denied));
    // microG's name with a uid that is not microG's: not identified.
    let spoofed = Caller {
        uid: 10_100,
        package: MICROG_PACKAGE.into(),
        pid: 0,
    };
    let r = call(
        &f.google,
        &spoofed,
        account::Request::Add {
            account: account(),
            password: Secret::from(MASTER),
            user_data: vec![],
        },
    );
    assert_eq!(r, Err(ErrorCode::Denied));
    // An unknown package, and the system server's name with another uid.
    assert_eq!(
        call(
            &f.google,
            &caller("com.example.missing"),
            account::Request::List
        ),
        Err(ErrorCode::Denied)
    );
    let fake_system = Caller {
        uid: 10_100,
        package: "android".into(),
        pid: 0,
    };
    assert_eq!(
        call(&f.google, &fake_system, account::Request::List),
        Err(ErrorCode::Denied)
    );
    // microG signed by another key is an ordinary app.
    let g2 = GoogleServices::new(
        &f.dir.join("system2"),
        Authenticator {
            package: MICROG_PACKAGE.into(),
            signers: vec![OTHER_CERT.replace('b', "c")],
        },
        Hooks {
            identity: Box::new(identity),
            data_dir: Box::new(|p: &str| PathBuf::from(p)),
            hold_data: Box::new(|_| Ok(Box::new(()))),
            stop: Box::new(|_: &str| {}),
        },
    );
    assert_eq!(add(&g2), Err(ErrorCode::Denied));
    // One Google account.
    assert_eq!(add(&f.google), Ok(account::Response::Done));
    let second = call(
        &f.google,
        &caller(MICROG_PACKAGE),
        account::Request::Add {
            account: Account::new("other@example.org", GOOGLE_ACCOUNT_TYPE),
            password: Secret::from(MASTER),
            user_data: vec![],
        },
    );
    assert_eq!(second, Err(ErrorCode::Invalid));
    let _ = std::fs::remove_dir_all(&f.dir);
}

#[test]
fn an_app_reads_only_the_tokens_issued_for_it() {
    let f = fixture("isolation");
    add(&f.google).unwrap();
    let (a, b) = (caller(APP_A), caller(APP_B));
    set_token(&f.google, &a, APP_A, "ya29.MADE-UP-FOR-ALPHA").unwrap();
    // The authenticator keeps one for B (a token it issued for B).
    set_token(
        &f.google,
        &caller(MICROG_PACKAGE),
        APP_B,
        "ya29.MADE-UP-FOR-BETA",
    )
    .unwrap();
    assert_eq!(
        value(token(&f.google, &a, APP_A)),
        Some(b"ya29.MADE-UP-FOR-ALPHA".to_vec())
    );
    assert_eq!(
        value(token(&f.google, &b, APP_B)),
        Some(b"ya29.MADE-UP-FOR-BETA".to_vec())
    );
    // Neither reads nor writes the other's.
    assert_eq!(token(&f.google, &b, APP_A), Err(ErrorCode::Denied));
    assert_eq!(token(&f.google, &a, APP_B), Err(ErrorCode::Denied));
    assert_eq!(
        set_token(&f.google, &b, APP_A, "ya29.MADE-UP-OVERWRITE"),
        Err(ErrorCode::Denied)
    );
    // B claiming to be A (A's name, B's uid) is not identified.
    let claimed = Caller {
        uid: 10_101,
        package: APP_A.into(),
        pid: 0,
    };
    assert_eq!(token(&f.google, &claimed, APP_A), Err(ErrorCode::Denied));
    // B invalidating A's token (it knows the string) changes nothing.
    call(
        &f.google,
        &b,
        account::Request::Invalidate {
            account_type: GOOGLE_ACCOUNT_TYPE.into(),
            token: Secret::from("ya29.MADE-UP-FOR-ALPHA"),
        },
    )
    .unwrap();
    assert!(value(token(&f.google, &a, APP_A)).is_some());
    // A invalidates its own.
    call(
        &f.google,
        &a,
        account::Request::Invalidate {
            account_type: GOOGLE_ACCOUNT_TYPE.into(),
            token: Secret::from("ya29.MADE-UP-FOR-ALPHA"),
        },
    )
    .unwrap();
    assert_eq!(value(token(&f.google, &a, APP_A)), None);
    assert!(value(token(&f.google, &b, APP_B)).is_some());
    let _ = std::fs::remove_dir_all(&f.dir);
}

#[test]
fn a_token_that_ended_is_dropped_also_from_the_file() {
    let f = fixture("expiry");
    add(&f.google).unwrap();
    let (a, microg) = (caller(APP_A), caller(MICROG_PACKAGE));
    let kept = |package: &str| {
        f.google
            .store
            .with(|m| {
                let n = m
                    .values()
                    .flat_map(|e| e.tokens.keys())
                    .filter(|(p, _)| p == package)
                    .count();
                (n, false)
            })
            .unwrap()
    };
    // microG keeps a token, then its end as user data of the account.
    let ends = |at: String| {
        call(
            &f.google,
            &microg,
            account::Request::Set {
                account: account(),
                key: "EXP.oauth2:email".into(),
                value: Some(Secret::from(at.as_str())),
            },
        )
        .unwrap();
    };
    set_token(&f.google, &microg, APP_A, "ya29.MADE-UP-1").unwrap();
    ends((now_s() + 3600).to_string());
    assert!(value(token(&f.google, &a, APP_A)).is_some());
    ends((now_s() - 1).to_string());
    assert_eq!(value(token(&f.google, &a, APP_A)), None);
    assert_eq!(kept(APP_A), 0);
    // The next token is not judged by the end of the last one.
    set_token(&f.google, &microg, APP_A, "ya29.MADE-UP-2").unwrap();
    assert_eq!(
        value(token(&f.google, &a, APP_A)),
        Some(b"ya29.MADE-UP-2".to_vec())
    );
    // An end that is not a number is none.
    ends("soon".into());
    assert!(value(token(&f.google, &a, APP_A)).is_some());
    // Keeping another token drops the ones that ended.
    ends("1".into());
    call(
        &f.google,
        &microg,
        account::Request::SetToken {
            account: account(),
            token_type: "another type".into(),
            package: APP_B.into(),
            token: Some(Secret::from("ya29.MADE-UP-3")),
        },
    )
    .unwrap();
    assert_eq!((kept(APP_A), kept(APP_B)), (0, 1));
    let _ = std::fs::remove_dir_all(&f.dir);
}

/// While microG's data is saved or restored, as when the user installed it
/// as an app: nothing half done.
#[test]
fn microgs_data_is_left_alone_while_it_is_claimed() {
    let f = fixture("claimed");
    add(&f.google).unwrap();
    let (fake, s) = screen(&f, true);
    let cookie = cookie(&fake.profile);
    let state = checkin_files(&f.dir.join("data").join(MICROG_PACKAGE)).remove(0);
    std::fs::create_dir_all(state.parent().unwrap()).unwrap();
    std::fs::write(&state, "<map />").unwrap();
    f.busy.store(true, Ordering::SeqCst);
    assert!(f.google.sign_out().is_err());
    assert!(!f.google.state().email.is_empty());
    let d = signin::MicrogSignIn::new(s, Arc::downgrade(&f.google));
    assert!(d.start().is_err());
    d.clear_left_over(&f.dir.join("none"), &f.dir.join("done"));
    std::thread::sleep(Duration::from_millis(300));
    assert!(state.exists() && cookie.exists() && !f.dir.join("done").exists());
    assert_eq!(fake.starts.load(Ordering::SeqCst), 0);
    f.busy.store(false, Ordering::SeqCst);
    assert!(f.google.sign_out().is_ok());
    assert!(!state.exists());
    let _ = std::fs::remove_dir_all(&f.dir);
}

#[test]
fn signing_out_removes_the_account_tokens_and_check_in_state() {
    let f = fixture("signout");
    add(&f.google).unwrap();
    set_token(&f.google, &caller(APP_A), APP_A, "ya29.MADE-UP").unwrap();
    let data = f.dir.join("data").join(MICROG_PACKAGE);
    for c in checkin_files(&data) {
        std::fs::create_dir_all(c.parent().unwrap()).unwrap();
        std::fs::write(&c, "<map><long name=\"androidId\" value=\"1\" /></map>").unwrap();
    }
    let kept = data
        .join("data")
        .join("user")
        .join("0")
        .join(MICROG_PACKAGE)
        .join("shared_prefs")
        .join("other.xml");
    std::fs::write(&kept, "<map />").unwrap();
    assert_eq!(f.google.tier(), tiers::MICROG);

    let s = f.google.sign_out().unwrap();
    // microG stays on, without an account (ADR 0182).
    assert_eq!(s.tier, tiers::MICROG);
    assert!(s.email.is_empty());
    assert_eq!(f.google.tier(), tiers::MICROG);
    assert!(!f.dir.join("system").join("accounts.dat").exists());
    for c in checkin_files(&data) {
        assert!(!c.exists(), "{} is left", c.display());
    }
    assert!(kept.exists(), "only the check-in state goes");
    assert_eq!(f.stops.load(Ordering::SeqCst), 1);
    assert_eq!(f.changed.load(Ordering::SeqCst), 1);
    assert_eq!(f.microg.lock().unwrap().last(), Some(&true));
    // Nothing of the account is left to anyone.
    assert_eq!(
        call(&f.google, &caller(MICROG_PACKAGE), account::Request::List),
        Ok(account::Response::Accounts(vec![]))
    );
    assert_eq!(
        token(&f.google, &caller(APP_A), APP_A),
        Err(ErrorCode::NotFound)
    );
    // Signing out again is harmless.
    assert!(f.google.sign_out().is_ok());
    let _ = std::fs::remove_dir_all(&f.dir);
}

/// A sign-in page that records what it was asked.
#[derive(Default)]
struct Page {
    starts: AtomicU32,
    cancels: AtomicU32,
    fail: bool,
}

impl SignInDriver for Page {
    fn start(&self) -> Result<(), String> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        if self.fail {
            Err("the sign-in screen did not start".into())
        } else {
            Ok(())
        }
    }
    fn cancel(&self) {
        self.cancels.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn microg_is_on_by_default_without_an_account() {
    let f = fixture("default");
    assert_eq!(f.google.tier(), tiers::MICROG);
    assert!(f.google.microg_enabled());
    let s = f.google.state();
    assert_eq!(s.tier, tiers::MICROG);
    assert!(s.email.is_empty());
    assert_eq!(s.sign_in, SignInState::Idle);
    // Nothing was written: the default is not a choice of the user.
    assert!(!f.dir.join("system").join("google-tier.txt").exists());
    let _ = std::fs::remove_dir_all(&f.dir);
}

#[test]
fn the_user_turns_microg_off_and_on_and_the_listener_hears_it() {
    let f = fixture("choice");
    let s = f.google.set_tier(tiers::NONE).unwrap();
    assert_eq!(s.tier, tiers::NONE);
    assert!(!f.google.microg_enabled());
    assert_eq!(f.microg.lock().unwrap().last(), Some(&false));
    // Kept: sysd starts again with microG off.
    assert_eq!(tier::get(&f.dir.join("system")), tiers::NONE);
    let s = f.google.set_tier(tiers::MICROG).unwrap();
    assert_eq!(s.tier, tiers::MICROG);
    assert!(f.google.microg_enabled());
    assert_eq!(f.microg.lock().unwrap().last(), Some(&true));
    assert!(f.google.set_tier(2).is_err());
    assert_eq!(f.google.tier(), tiers::MICROG);

    // Turning microG off while a sign-in runs cancels it.
    let page = Arc::new(Page::default());
    f.google.set_driver(page.clone());
    assert_eq!(f.google.begin_sign_in().sign_in, SignInState::Running);
    let s = f.google.set_tier(tiers::NONE).unwrap();
    assert_eq!(s.sign_in, SignInState::Idle);
    assert_eq!(s.outcome, SignInOutcome::Cancelled);
    assert_eq!(page.cancels.load(Ordering::SeqCst), 1);
    assert!(!f.google.microg_enabled());
    assert_eq!(f.microg.lock().unwrap().last(), Some(&false));
    let _ = std::fs::remove_dir_all(&f.dir);
}

#[test]
fn turning_microg_off_keeps_the_account_and_signing_out_keeps_microg_on() {
    let f = fixture("off-signed-in");
    add(&f.google).unwrap();
    let s = f.google.set_tier(tiers::NONE).unwrap();
    assert_eq!(s.email, "user@example.org");
    assert_eq!(s.tier, tiers::NONE);
    // Signing in again is not needed when the user turns microG back on.
    let s = f.google.set_tier(tiers::MICROG).unwrap();
    assert_eq!(s.email, "user@example.org");
    let s = f.google.sign_out().unwrap();
    assert!(s.email.is_empty());
    assert_eq!(s.tier, tiers::MICROG);
    let _ = std::fs::remove_dir_all(&f.dir);
}

#[test]
fn the_shipped_authenticator_is_microg_signed_by_the_pinned_key() {
    let a = Authenticator::microg();
    assert_eq!(a.package, MICROG_PACKAGE);
    assert_eq!(a.signers, [crate::microg::pin().signer]);
    assert!(!a.signers[0].is_empty());
}

fn list(g: &GoogleServices, package: &str) -> Vec<Account> {
    match call(g, &caller(package), account::Request::List) {
        Ok(account::Response::Accounts(v)) => v,
        other => panic!("{other:?}"),
    }
}

fn choose(
    g: &GoogleServices,
    package: &str,
    accounts: Option<Vec<Account>>,
    types: Option<&[&str]>,
) -> Vec<Account> {
    let types = types.map(|t| t.iter().map(|t| t.to_string()).collect());
    match call(
        g,
        &caller(package),
        account::Request::Choose { accounts, types },
    ) {
        Ok(account::Response::Accounts(v)) => v,
        other => panic!("{other:?}"),
    }
}

#[test]
fn an_app_sees_the_account_the_user_chose_for_it() {
    let f = fixture("choose");
    add(&f.google).unwrap();
    // Nobody to ask: no account.
    assert_eq!(choose(&f.google, APP_A, None, None), vec![]);
    let answer = Arc::new(Mutex::new(None::<usize>));
    let asked = Arc::new(Mutex::new(Vec::<(String, Vec<String>)>::new()));
    let (a, q) = (answer.clone(), asked.clone());
    f.google.set_chooser(Box::new(move |p, names| {
        q.lock().unwrap().push((p.into(), names.to_vec()));
        *a.lock().unwrap()
    }));
    let one = vec![account()];
    // Closed without a choice.
    assert_eq!(
        choose(&f.google, APP_A, None, Some(&["com.google"])),
        vec![]
    );
    assert_eq!(list(&f.google, APP_A), vec![]);
    // An answer that is none.
    *answer.lock().unwrap() = Some(3);
    assert_eq!(choose(&f.google, APP_A, None, None), vec![]);
    // Chosen, twice: seen by that app alone, also by the next sysd.
    *answer.lock().unwrap() = Some(0);
    assert_eq!(choose(&f.google, APP_A, None, None), one);
    assert_eq!(choose(&f.google, APP_A, Some(one.clone()), None), one);
    assert_eq!(list(&f.google, APP_A), one);
    assert_eq!(list(&f.google, APP_B), vec![]);
    let kept = store::AccountStore::new(&f.dir.join("system"));
    assert!(kept.read(|a| a[&account()].visible_to(APP_A) && !a[&account()].visible_to(APP_B)));
    assert_eq!(asked.lock().unwrap().len(), 4);
    assert!(
        asked
            .lock()
            .unwrap()
            .iter()
            .all(|(p, n)| p == APP_A && n == &[account().name])
    );
    asked.lock().unwrap().clear();
    // What is no Google account is not asked for.
    assert_eq!(
        choose(&f.google, APP_B, None, Some(&["com.example"])),
        vec![]
    );
    assert_eq!(choose(&f.google, APP_B, Some(vec![]), None), vec![]);
    assert_eq!(asked.lock().unwrap().len(), 0);
    // Another account than the one there is: said, not offered.
    let other = Account::new("other@example.org", GOOGLE_ACCOUNT_TYPE);
    assert_eq!(choose(&f.google, APP_B, Some(vec![other]), None), vec![]);
    assert_eq!(asked.lock().unwrap()[..], [(APP_B.to_string(), vec![])]);
    assert_eq!(list(&f.google, APP_B), vec![]);
    // An app cannot make itself see the account, or forget by a guess.
    let c = caller(APP_B);
    let own = account::Request::SetToken {
        account: account(),
        token_type: store::VISIBLE.into(),
        package: APP_B.into(),
        token: Some("1".into()),
    };
    assert_eq!(call(&f.google, &c, own), Err(ErrorCode::Invalid));
    let read = account::Request::Token {
        account: account(),
        token_type: store::VISIBLE.into(),
        package: APP_A.into(),
    };
    assert_eq!(value(call(&f.google, &caller(APP_A), read)), None);
    call(
        &f.google,
        &caller(MICROG_PACKAGE),
        account::Request::Invalidate {
            account_type: GOOGLE_ACCOUNT_TYPE.into(),
            token: "1".into(),
        },
    )
    .unwrap();
    assert_eq!(list(&f.google, APP_A), one);
    // Uninstalled: the next app of this name does not see it.
    f.google.forget_package(APP_A).unwrap();
    assert_eq!(list(&f.google, APP_A), vec![]);
    // No Google services: not offered.
    asked.lock().unwrap().clear();
    f.google.set_tier(tiers::NONE).unwrap();
    assert_eq!(choose(&f.google, APP_A, None, None), vec![]);
    assert_eq!(asked.lock().unwrap().len(), 0);
    let _ = std::fs::remove_dir_all(&f.dir);
}

#[test]
fn without_an_account_the_choice_is_the_sign_in() {
    let f = fixture("choose-sign-in");
    f.google
        .set_chooser(Box::new(|_, _| panic!("there is nothing to choose")));
    f.google.set_driver(Arc::new(Page::default()));
    let waits = |end: &(dyn Fn() + Sync)| {
        std::thread::scope(|s| {
            let t = s.spawn(|| choose(&f.google, APP_A, None, None));
            let until = Instant::now() + Duration::from_secs(10);
            while f.google.state().sign_in != SignInState::Running {
                assert!(Instant::now() < until, "no sign-in started");
                std::thread::sleep(Duration::from_millis(5));
            }
            end();
            t.join().unwrap()
        })
    };
    assert_eq!(waits(&|| f.google.sign_in_closed(None)), vec![]);
    let added = waits(&|| {
        add(&f.google).unwrap();
    });
    assert_eq!(added, vec![account()]);
    assert_eq!(list(&f.google, APP_A), vec![account()]);
    assert_eq!(list(&f.google, APP_B), vec![]);
    let _ = std::fs::remove_dir_all(&f.dir);
}

#[test]
fn a_sign_in_for_something_else_gives_an_app_no_account_unasked() {
    let f = fixture("choose-joined");
    let asked = Arc::new(Mutex::new(Vec::<String>::new()));
    let q = asked.clone();
    // The user picks the account for APP_A alone.
    f.google.set_chooser(Box::new(move |p, names| {
        assert_eq!(names.len(), 1);
        q.lock().unwrap().push(p.into());
        (p == APP_A).then_some(0)
    }));
    f.google.set_driver(Arc::new(Page::default()));
    // The user signs in on the manager's page.
    f.google.begin_sign_in();
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| choose(&f.google, APP_A, None, None));
        let b = s.spawn(|| choose(&f.google, APP_B, None, None));
        std::thread::sleep(Duration::from_millis(200));
        assert!(!a.is_finished() && !b.is_finished());
        add(&f.google).unwrap();
        (a.join().unwrap(), b.join().unwrap())
    });
    assert_eq!((a, b), (vec![account()], vec![]));
    asked.lock().unwrap().sort();
    assert_eq!(asked.lock().unwrap()[..], [APP_A, APP_B]);
    assert_eq!(list(&f.google, APP_B), vec![]);
    // Without Google services an app sees none; it does again with them.
    f.google.set_tier(tiers::NONE).unwrap();
    assert_eq!(list(&f.google, APP_A), vec![]);
    f.google.set_tier(tiers::MICROG).unwrap();
    assert_eq!(list(&f.google, APP_A), vec![account()]);
    let _ = std::fs::remove_dir_all(&f.dir);
}

#[test]
fn an_app_uninstalled_during_the_question_gets_no_account() {
    let dir = std::env::temp_dir().join(format!("andruna-gms-gone-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    // Another app of the same name and uid is there afterwards, or none.
    for signer in [None, Some(MICROG_CERT)] {
        let gone = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (g1, g2) = (gone.clone(), gone.clone());
        let google = GoogleServices::new(
            &dir.join("system"),
            Authenticator {
                package: MICROG_PACKAGE.into(),
                signers: vec![MICROG_CERT.to_uppercase()],
            },
            Hooks {
                identity: Box::new(move |p: &str| {
                    let mut i = identity(p)?;
                    if p == APP_A && g1.load(Ordering::SeqCst) {
                        i.signers = vec![signer?.to_string()];
                    }
                    Some(i)
                }),
                data_dir: Box::new(|_: &str| PathBuf::new()),
                hold_data: Box::new(|_| Ok(Box::new(()))),
                stop: Box::new(|_: &str| {}),
            },
        );
        google.set_chooser(Box::new(move |_, _| {
            g2.store(true, Ordering::SeqCst);
            Some(0)
        }));
        let _ = add(&google);
        assert_eq!(choose(&google, APP_A, None, None), vec![]);
        let kept = store::AccountStore::new(&dir.join("system"));
        assert!(!kept.read(|a| a[&account()].visible_to(APP_A)));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_apps_sign_in_waits_for_its_end() {
    let f = fixture_off("app-waits");
    assert!(!f.google.can_sign_in());
    assert_eq!(f.google.sign_in_and_wait(), SignInOutcome::Unavailable);
    let page = Arc::new(Page::default());
    f.google.set_driver(page.clone());
    assert!(f.google.can_sign_in());
    let waits = |end: &(dyn Fn() + Sync)| {
        std::thread::scope(|s| {
            let t = s.spawn(|| f.google.sign_in_and_wait());
            let until = Instant::now() + Duration::from_secs(10);
            while f.google.state().sign_in != SignInState::Running {
                assert!(Instant::now() < until, "no sign-in started");
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(!t.is_finished());
            end();
            t.join().unwrap()
        })
    };
    let outcome = waits(&|| f.google.sign_in_closed(None));
    assert_eq!(outcome, SignInOutcome::Cancelled);
    assert!(!f.google.has_account());
    let outcome = waits(&|| {
        add(&f.google).unwrap();
    });
    assert_eq!(outcome, SignInOutcome::SignedIn);
    assert!(f.google.has_account());
    let _ = std::fs::remove_dir_all(&f.dir);
}

#[test]
fn a_cancelled_sign_in_leaves_microg_off_when_the_user_turned_it_off() {
    let f = fixture_off("cancel");
    // No page: sign-in is unavailable, honestly.
    let s = f.google.begin_sign_in();
    assert_eq!(s.outcome, SignInOutcome::Unavailable);
    assert_eq!(s.sign_in, SignInState::Idle);

    let page = Arc::new(Page::default());
    f.google.set_driver(page.clone());
    let s = f.google.begin_sign_in();
    assert_eq!(s.sign_in, SignInState::Running);
    assert_eq!(page.starts.load(Ordering::SeqCst), 1);
    // microG is enabled for the sign-in (the listener shows it before
    // the screen starts), tier 0 is kept.
    assert_eq!(f.microg.lock().unwrap().last(), Some(&true));
    assert!(f.google.microg_enabled());
    assert_eq!(s.tier, tiers::NONE);
    // A second begin while it runs starts nothing.
    f.google.begin_sign_in();
    assert_eq!(page.starts.load(Ordering::SeqCst), 1);
    // The manager waits for the end.
    let g = f.google.clone();
    let waiter = std::thread::spawn(move || g.wait(s.seq, Duration::from_secs(20)));
    std::thread::sleep(Duration::from_millis(50));
    let s = f.google.cancel_sign_in();
    assert_eq!(s.outcome, SignInOutcome::Cancelled);
    assert_eq!(s.sign_in, SignInState::Idle);
    assert_eq!(s.tier, tiers::NONE);
    assert_eq!(page.cancels.load(Ordering::SeqCst), 1);
    assert!(!f.google.microg_enabled());
    assert_eq!(f.microg.lock().unwrap().last(), Some(&false));
    assert_eq!(waiter.join().unwrap().outcome, SignInOutcome::Cancelled);
    // The page closing afterwards changes nothing.
    f.google.sign_in_closed(None);
    assert_eq!(f.google.state().outcome, SignInOutcome::Cancelled);

    // The user closes the page.
    f.google.begin_sign_in();
    f.google.sign_in_closed(None);
    assert_eq!(f.google.state().outcome, SignInOutcome::Cancelled);
    // The page reports an error.
    f.google.begin_sign_in();
    f.google.sign_in_closed(Some((
        SignInOutcome::PageNotLoaded,
        "WebView2 web error 9".into(),
    )));
    let s = f.google.state();
    assert_eq!(s.outcome, SignInOutcome::PageNotLoaded);
    assert_eq!(s.message, "WebView2 web error 9");
    assert_eq!(f.google.tier(), tiers::NONE);

    // A sign-in that ends with the account: tier 1 (signing in turns
    // microG on).
    f.google.begin_sign_in();
    add(&f.google).unwrap();
    let s = f.google.state();
    assert_eq!(s.outcome, SignInOutcome::SignedIn);
    assert_eq!(s.sign_in, SignInState::Idle);
    assert_eq!(s.tier, tiers::MICROG);
    assert!(f.google.microg_enabled());
    // Signed in: a new sign-in is refused until sign-out.
    assert_eq!(f.google.begin_sign_in().outcome, SignInOutcome::Failed);
    let _ = std::fs::remove_dir_all(&f.dir);
}

#[test]
fn a_page_that_does_not_start_fails_the_sign_in() {
    let f = fixture_off("nostart");
    f.google.set_driver(Arc::new(Page {
        fail: true,
        ..Default::default()
    }));
    let s = f.google.begin_sign_in();
    assert_eq!(s.outcome, SignInOutcome::Failed);
    assert_eq!(s.sign_in, SignInState::Idle);
    assert_eq!(s.tier, tiers::NONE);
    assert!(!f.google.microg_enabled());
    let _ = std::fs::remove_dir_all(&f.dir);
}

/// microG's screen, made up: the windows that are open (a number each),
/// starts and stops counted.
#[derive(Default)]
struct FakeScreen {
    windows: Mutex<Vec<u64>>,
    closed: Condvar,
    starts: AtomicU32,
    stops: AtomicU32,
    minimized: AtomicBool,
    profile: PathBuf,
    /// One more for each time the data is held now.
    held: Arc<()>,
}

impl FakeScreen {
    /// The user closes the window, or microG does.
    fn close(&self) {
        self.windows.lock().unwrap().clear();
        self.closed.notify_all();
    }

    fn open(&self) -> bool {
        !self.windows.lock().unwrap().is_empty()
    }
}

/// A screen whose activity opens a window (`opens`) or ends before it has
/// one; `started` runs once the window is open, before sysd hears of it.
fn screen_with(
    f: &Fixture,
    opens: bool,
    started: impl Fn(&FakeScreen) + Send + Sync + 'static,
) -> (Arc<FakeScreen>, signin::Screen) {
    let fake = Arc::new(FakeScreen {
        profile: f
            .dir
            .join("data")
            .join(MICROG_PACKAGE)
            .join(andruna_ipc::host::SIGN_IN_WEBVIEW_PROFILE),
        ..Default::default()
    });
    let (a, b, c, d) = (fake.clone(), fake.clone(), fake.clone(), fake.clone());
    let (e, busy) = (fake.clone(), f.busy.clone());
    let s = signin::Screen {
        hold_data: Box::new(move || {
            hold_data(&busy)?;
            Ok(Box::new(e.held.clone()))
        }),
        start: Box::new(move || {
            let n = u64::from(a.starts.fetch_add(1, Ordering::SeqCst)) + 1;
            if opens {
                a.windows.lock().unwrap().push(n);
                started(&a);
            }
            Ok(opens.then_some(n))
        }),
        wait_closed: Box::new(move |w| {
            let g = b.windows.lock().unwrap();
            let _gone = b.closed.wait_while(g, |v| v.contains(&w)).unwrap();
        }),
        minimized: Box::new(move |_| d.minimized.load(Ordering::SeqCst)),
        stop: Box::new(move || {
            c.stops.fetch_add(1, Ordering::SeqCst);
            c.close();
        }),
        limits: signin::Limits::default(),
        profile: fake.profile.clone(),
    };
    (fake, s)
}

fn screen(f: &Fixture, opens: bool) -> (Arc<FakeScreen>, signin::Screen) {
    screen_with(f, opens, |_| {})
}

fn wait_gone(path: &Path) -> bool {
    let until = Instant::now() + Duration::from_secs(20);
    while path.exists() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
    !path.exists()
}

fn wait_for(f: &Fixture, what: impl Fn(&GoogleAccountState) -> bool) -> GoogleAccountState {
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        let s = f.google.state();
        if what(&s) || Instant::now() > until {
            return s;
        }
        f.google.wait(s.seq, Duration::from_millis(200));
    }
}

fn cookie(profile: &Path) -> PathBuf {
    let c = profile.join("EBWebView").join("Default").join("Cookies");
    std::fs::create_dir_all(c.parent().unwrap()).unwrap();
    std::fs::write(&c, "made-up cookie of a sign-in").unwrap();
    c
}

#[test]
fn closing_microgs_screen_cancels_and_throws_the_profile_away() {
    let f = fixture_off("screen-close");
    let (fake, s) = screen(&f, true);
    let old = cookie(&fake.profile);
    f.google.set_driver(Arc::new(signin::MicrogSignIn::new(
        s,
        Arc::downgrade(&f.google),
    )));
    let st = f.google.begin_sign_in();
    assert_eq!(st.sign_in, SignInState::Running);
    assert_eq!(fake.starts.load(Ordering::SeqCst), 1);
    // The profile of an earlier sign-in is gone before the screen opens.
    assert!(!old.exists());
    let during = cookie(&fake.profile);
    // No backup of microG's data begins until the profile is gone.
    assert_eq!(Arc::strong_count(&fake.held), 2);
    // The user closes the window.
    fake.close();
    let st = wait_for(&f, |s| s.sign_in == SignInState::Idle);
    assert_eq!(st.outcome, SignInOutcome::Cancelled);
    assert_eq!(st.tier, tiers::NONE);
    assert!(!during.exists(), "the sign-in's cookies are deleted");
    let until = Instant::now() + Duration::from_secs(20);
    while Arc::strong_count(&fake.held) > 1 && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(Arc::strong_count(&fake.held), 1);
    assert!(fake.stops.load(Ordering::SeqCst) >= 2);
    let _ = std::fs::remove_dir_all(&f.dir);
}

#[test]
fn a_sign_in_that_adds_the_account_stays_signed_in_when_the_screen_closes() {
    let f = fixture("screen-success");
    let (fake, s) = screen(&f, true);
    f.google.set_driver(Arc::new(signin::MicrogSignIn::new(
        s,
        Arc::downgrade(&f.google),
    )));
    f.google.begin_sign_in();
    let during = cookie(&fake.profile);
    // microG adds the account, then finishes its screen.
    add(&f.google).unwrap();
    fake.close();
    assert!(wait_gone(&during));
    let st = f.google.state();
    assert_eq!(st.outcome, SignInOutcome::SignedIn);
    assert_eq!(st.tier, tiers::MICROG);
    let _ = std::fs::remove_dir_all(&f.dir);
}

#[test]
fn a_screen_that_never_opens_fails_the_sign_in() {
    let f = fixture_off("screen-never");
    let (fake, s) = screen(&f, false);
    f.google.set_driver(Arc::new(signin::MicrogSignIn::new(
        s,
        Arc::downgrade(&f.google),
    )));
    // Known at once: no time limit passes first.
    let st = f.google.begin_sign_in();
    assert_eq!(st.sign_in, SignInState::Idle);
    assert_eq!(st.outcome, SignInOutcome::Failed);
    assert_eq!(st.message, "microG's sign-in screen did not open");
    assert_eq!(st.tier, tiers::NONE);
    assert!(!f.google.microg_enabled());
    assert!(fake.stops.load(Ordering::SeqCst) >= 2);
    let _ = std::fs::remove_dir_all(&f.dir);
}

#[test]
fn cancelling_from_the_manager_closes_microgs_screen() {
    let f = fixture("screen-cancel");
    let (fake, s) = screen(&f, true);
    f.google.set_driver(Arc::new(signin::MicrogSignIn::new(
        s,
        Arc::downgrade(&f.google),
    )));
    f.google.begin_sign_in();
    let during = cookie(&fake.profile);
    let st = f.google.cancel_sign_in();
    assert_eq!(st.outcome, SignInOutcome::Cancelled);
    assert!(wait_gone(&during));
    assert!(!fake.open(), "microG is stopped");
    // The watcher of the cancelled run reports nothing more.
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(f.google.state().outcome, SignInOutcome::Cancelled);
    let _ = std::fs::remove_dir_all(&f.dir);
}

/// The window may close before anything looks at it: the end is still seen
/// and the profile deleted.
#[test]
fn a_screen_that_closes_at_once_ends_the_sign_in() {
    let f = fixture_off("screen-blink");
    let (fake, s) = screen_with(&f, true, |fake| {
        cookie(&fake.profile);
        fake.close();
    });
    f.google.set_driver(Arc::new(signin::MicrogSignIn::new(
        s,
        Arc::downgrade(&f.google),
    )));
    f.google.begin_sign_in();
    let st = wait_for(&f, |s| s.sign_in == SignInState::Idle);
    assert_eq!(st.outcome, SignInOutcome::Cancelled);
    assert!(!fake.profile.exists(), "the sign-in's cookies are deleted");
    let _ = std::fs::remove_dir_all(&f.dir);
}

/// WebView2's browser process ends after microG's and holds its files
/// until then.
#[test]
fn a_profile_still_in_use_is_deleted_when_it_is_free() {
    use std::os::windows::fs::OpenOptionsExt;
    let f = fixture_off("screen-busy");
    let (fake, s) = screen(&f, true);
    f.google.set_driver(Arc::new(signin::MicrogSignIn::new(
        s,
        Arc::downgrade(&f.google),
    )));
    f.google.begin_sign_in();
    let during = cookie(&fake.profile);
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&during)
        .unwrap();
    let browser = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(700));
        drop(held);
    });
    fake.close();
    let st = wait_for(&f, |s| s.sign_in == SignInState::Idle);
    assert_eq!(st.outcome, SignInOutcome::Cancelled);
    assert!(!fake.profile.exists(), "the sign-in's cookies are deleted");
    browser.join().unwrap();
    let _ = std::fs::remove_dir_all(&f.dir);
}

/// The end of a cancelled sign-in does not stop the next one's screen or
/// empty its profile.
#[test]
fn a_sign_in_right_after_a_cancelled_one_keeps_its_screen() {
    let f = fixture_off("screen-again");
    let (fake, s) = screen(&f, true);
    f.google.set_driver(Arc::new(signin::MicrogSignIn::new(
        s,
        Arc::downgrade(&f.google),
    )));
    for _ in 0..20 {
        f.google.begin_sign_in();
        f.google.cancel_sign_in();
    }
    f.google.begin_sign_in();
    let during = cookie(&fake.profile);
    std::thread::sleep(Duration::from_millis(300));
    assert!(fake.open(), "the last sign-in's screen stays open");
    assert!(during.exists());
    assert_eq!(f.google.state().sign_in, SignInState::Running);
    fake.close();
    let st = wait_for(&f, |s| s.sign_in == SignInState::Idle);
    assert_eq!(st.outcome, SignInOutcome::Cancelled);
    assert!(!during.exists());
    let _ = std::fs::remove_dir_all(&f.dir);
}

/// sysd ended while the screen was open: its next start deletes the
/// profile.
#[test]
fn a_profile_left_by_an_earlier_sysd_is_deleted_at_the_start() {
    let f = fixture("screen-left");
    let (fake, s) = screen(&f, true);
    cookie(&fake.profile);
    // Up to 0.1.0-alpha.3 the sign-in shared microG's common profile.
    let shared = f.dir.join("webview2");
    cookie(&shared);
    let done = f.dir.join("system").join("done");
    let d = signin::MicrogSignIn::new(s, Arc::downgrade(&f.google));
    d.clear_left_over(&shared, &done);
    assert!(wait_gone(&fake.profile));
    assert!(wait_gone(&shared));
    // Only once: from now on it is the profile of microG's other WebViews.
    let until = Instant::now() + Duration::from_secs(20);
    while !done.exists() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
    cookie(&shared);
    cookie(&fake.profile);
    d.clear_left_over(&shared, &done);
    assert!(wait_gone(&fake.profile));
    assert!(shared.exists());
    let _ = std::fs::remove_dir_all(&f.dir);
}

/// A sign-in with every limit at `ms`, its screen open.
fn bounded(name: &str, ms: u64) -> (Fixture, Arc<FakeScreen>) {
    let f = fixture(name);
    let (fake, mut s) = screen(&f, true);
    let l = Duration::from_millis(ms);
    s.limits = signin::Limits {
        webview: l,
        check_in: l,
        page: l,
        show: l,
        token: l,
    };
    f.google.set_driver(Arc::new(signin::MicrogSignIn::new(
        s,
        Arc::downgrade(&f.google),
    )));
    // No process is a sign-in's before one starts.
    assert!(f.google.sign_in_steps().is_none());
    let st = f.google.begin_sign_in();
    assert_eq!(st.sign_in, SignInState::Running);
    (f, fake)
}

const LONG: u64 = 600_000;

#[test]
fn a_sign_in_that_gets_no_answer_ends_and_says_where() {
    use SignInOutcome as O;
    let checked_in = [Step::CookiesClearing, Step::CookiesCleared];
    let shown = [Step::PageRequested, Step::PageLoaded(200), Step::Shown];
    let cases: [(&str, Vec<Step>, O); 5] = [
        ("webview", vec![Step::CookiesClearing], O::NoWebView),
        ("check-in", checked_in.to_vec(), O::NoAnswer),
        (
            "page",
            [&checked_in[..], &[Step::PageRequested]].concat(),
            O::PageNotLoaded,
        ),
        (
            "show",
            [
                &checked_in[..],
                &[Step::PageRequested, Step::PageLoaded(403)],
            ]
            .concat(),
            O::PageNotShown,
        ),
        (
            "token",
            [&checked_in[..], &shown[..], &[Step::CookiesRead]].concat(),
            O::NoAnswer,
        ),
    ];
    for (name, steps, outcome) in cases {
        let (f, fake) = bounded(&format!("no-answer-{name}"), 100);
        let cookies = cookie(&fake.profile);
        let hear = f.google.sign_in_steps().expect("the sign-in's process");
        steps.into_iter().for_each(|s| hear(s));
        let st = wait_for(&f, |s| s.sign_in == SignInState::Idle);
        assert_eq!(st.outcome, outcome, "{name}: {}", st.message);
        assert!(!st.message.is_empty(), "{name}");
        assert!(!fake.open(), "{name}: microG is stopped");
        assert!(!cookies.exists(), "{name}: the cookies are deleted");
        // The retry is a new sign-in.
        assert_eq!(f.google.begin_sign_in().sign_in, SignInState::Running);
        assert_eq!(fake.starts.load(Ordering::SeqCst), 2);
        let _ = std::fs::remove_dir_all(&f.dir);
    }
}

#[test]
fn a_sign_in_whose_page_fails_ends_at_once() {
    for (name, step, outcome) in [
        (
            "no-webview",
            Step::NoWebView("no runtime".into()),
            SignInOutcome::NoWebView,
        ),
        (
            "no-page",
            Step::PageNotLoaded(5),
            SignInOutcome::PageNotLoaded,
        ),
    ] {
        let (f, _fake) = bounded(name, LONG);
        let hear = f.google.sign_in_steps().unwrap();
        hear(Step::PageRequested);
        hear(step);
        let st = wait_for(&f, |s| s.sign_in == SignInState::Idle);
        assert_eq!(st.outcome, outcome, "{}", st.message);
        let _ = std::fs::remove_dir_all(&f.dir);
    }
}

#[test]
fn the_user_has_all_the_time() {
    let (f, fake) = bounded("no-hurry", 100);
    let hear = f.google.sign_in_steps().unwrap();
    let still = |what: &str| {
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(f.google.state().sign_in, SignInState::Running, "{what}");
    };
    still("before the user presses the button");
    // A minimized window: the page cannot show itself.
    fake.minimized.store(true, Ordering::SeqCst);
    hear(Step::PageRequested);
    hear(Step::PageLoaded(200));
    still("minimized");
    hear(Step::Shown);
    still("on Google's page");
    hear(Step::Hidden);
    still("minimized on Google's page");
    // A later page of the sign-in: its errors are on the screen.
    hear(Step::PageRequested);
    hear(Step::PageNotLoaded(9));
    still("a later page");
    fake.close();
    let st = wait_for(&f, |s| s.sign_in == SignInState::Idle);
    assert_eq!(st.outcome, SignInOutcome::Cancelled);
    assert!(f.google.sign_in_steps().is_none());
    let _ = std::fs::remove_dir_all(&f.dir);
}

#[test]
fn an_account_added_before_the_limit_stays_signed_in() {
    let (f, fake) = bounded("token-late", 200);
    let hear = f.google.sign_in_steps().unwrap();
    for s in [
        Step::PageRequested,
        Step::PageLoaded(200),
        Step::Shown,
        Step::CookiesRead,
    ] {
        hear(s);
    }
    add(&f.google).unwrap();
    // microG's last check-in hangs: its window goes, the account stays.
    let until = Instant::now() + Duration::from_secs(20);
    while fake.open() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!fake.open());
    assert!(wait_gone(&fake.profile));
    let st = f.google.state();
    assert_eq!(st.outcome, SignInOutcome::SignedIn);
    assert!(!st.email.is_empty());
    let _ = std::fs::remove_dir_all(&f.dir);
}

#[test]
fn steps_of_an_earlier_process_do_not_reach_the_next_sign_in() {
    let (f, fake) = bounded("old-steps", LONG);
    let old = f.google.sign_in_steps().unwrap();
    fake.close();
    wait_for(&f, |s| s.sign_in == SignInState::Idle);
    f.google.begin_sign_in();
    old(Step::NoWebView("the stopped process".into()));
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(f.google.state().sign_in, SignInState::Running);
    let _ = std::fs::remove_dir_all(&f.dir);
}
