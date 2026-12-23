//! The service with the real store (DPAPI), dialog queue and keystore; the
//! user's answer to Windows Hello, the installed packages, the screen and
//! the clipboard are the test's. The whole path with apps is in
//! `tests/passwords.rs`.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::thread;

use super::*;
use crate::dialogs::Claimed;
use crate::hello::{Cancel, Verifier};
use crate::keystore::KeystoreService;

const APP: &str = "com.example.bank";
const OTHER: &str = "com.example.other";
const USER: &str = "made-up-user";
const PASSWORD: &str = "made-up-password";
const MANAGER: u32 = 77;

/// What the test decides.
struct World {
    availability: AtomicU8,
    answer: AtomicU8,
    /// How often Windows Hello was asked.
    asked: AtomicU32,
    /// What every package calls itself, with its package name after it.
    label: Mutex<String>,
    /// Packages: uid and signers.
    installed: Mutex<HashMap<String, (u32, Vec<String>)>>,
    /// (package, the certificate it was rotated from).
    lineage: Mutex<Vec<(String, String)>>,
    in_front: AtomicBool,
    clipboard: Mutex<(u32, Option<String>)>,
    notices: Mutex<Vec<String>>,
}

struct Hello(Arc<World>);

impl Verifier for Hello {
    fn availability(&self) -> u8 {
        self.0.availability.load(Ordering::SeqCst)
    }
    fn biometrics(&self) -> (u8, u8) {
        (0, 0)
    }
    fn verify(&self, _: isize, message: &str, _: &Cancel) -> u8 {
        assert!(!message.contains(USER) && !message.contains("password_verify"));
        self.0.asked.fetch_add(1, Ordering::SeqCst);
        self.0.answer.load(Ordering::SeqCst)
    }
    fn credential_set_up(&self) -> Option<bool> {
        None
    }
}

struct Bench {
    w: Arc<World>,
    dialogs: Arc<Dialogs>,
    s: Arc<PasswordService>,
    dir: std::path::PathBuf,
}

impl Drop for Bench {
    fn drop(&mut self) {
        self.dialogs.stop();
        self.s.shutdown();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn bench(name: &str, availability: u8) -> Bench {
    let dir = std::env::temp_dir().join(format!(
        "andruna-password-service-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let w = Arc::new(World {
        availability: AtomicU8::new(availability),
        answer: AtomicU8::new(hello::VERIFIED),
        asked: AtomicU32::new(0),
        label: Mutex::new("Label of ".into()),
        installed: Mutex::new(HashMap::from([
            (APP.to_string(), (10_001, vec!["a".to_string()])),
            (OTHER.to_string(), (10_002, vec!["a".to_string()])),
        ])),
        lineage: Mutex::default(),
        in_front: AtomicBool::new(true),
        clipboard: Mutex::new((1, None)),
        notices: Mutex::default(),
    });
    let dialogs = Arc::new(Dialogs::new(Box::new(|_| true)));
    let keystore = KeystoreService::with_choice(
        crate::Layout::new(dir.clone()),
        andruna_keystore::Choice::Software,
    );
    keystore.start();
    let hello = HelloService::new(
        Box::new(Hello(w.clone())),
        keystore,
        Box::new(|_| Some(0x1234)),
    );
    let (w1, w2, w3, w4, w5, w6, w7) = (
        w.clone(),
        w.clone(),
        w.clone(),
        w.clone(),
        w.clone(),
        w.clone(),
        w.clone(),
    );
    let hooks = Hooks {
        identity: Box::new(move |p| {
            let i = w1.installed.lock().unwrap();
            let (uid, signers) = i.get(p)?.clone();
            Some(Identity { uid, signers })
        }),
        rotated_from: Box::new(move |p, old| {
            w2.lineage
                .lock()
                .unwrap()
                .iter()
                .any(|(q, s)| q == p && [s.clone()] == old)
        }),
        label: Box::new(move |p| format!("{}{p}", w7.label.lock().unwrap())),
        place: Box::new(move |_, at, _| {
            w3.in_front
                .load(Ordering::SeqCst)
                .then_some(Rect::new(at.left, at.top, at.right, at.bottom))
        }),
        copy: Box::new(move |p| {
            let mut c = w4.clipboard.lock().unwrap();
            *c = (c.0 + 1, Some(text_of(p)));
            Ok(c.0)
        }),
        clear_copy: Box::new(move |seq| {
            let mut c = w5.clipboard.lock().unwrap();
            if c.0 == seq {
                *c = (seq + 1, None);
            }
        }),
        notice: Box::new(move |_, key| w6.notices.lock().unwrap().push(key.into())),
    };
    let s = PasswordService::new(&dir, dialogs.clone(), hello, hooks);
    Bench { w, dialogs, s, dir }
}

fn at() -> passwords::Rect {
    passwords::Rect {
        left: 10,
        top: 20,
        right: 310,
        bottom: 80,
    }
}

impl Bench {
    fn call(&self, uid: u32, package: &str, r: &Request) -> Result<Response, BrokerError> {
        let caller = Caller {
            uid,
            package: package.into(),
            pid: 0,
        };
        match self.s.call(&caller, &r.encode()) {
            Reply::Passwords(b) => Ok(Response::decode(b.expose()).unwrap()),
            Reply::Error { code, .. } => Err(code),
            r => panic!("{r:?}"),
        }
    }

    fn app(&self, r: &Request) -> Response {
        self.call(10_001, APP, r).unwrap()
    }

    fn count(&self) -> u32 {
        match self.app(&Request::State) {
            Response::State { count, .. } => count,
            r => panic!("{r:?}"),
        }
    }

    fn submit(&self, user: &str, password: &str) {
        let r = Request::Save {
            user: Secret::from(user),
            password: Secret::from(password),
        };
        assert_eq!(self.app(&r), Response::Done);
    }

    fn next(&self) -> Option<Claimed> {
        self.dialogs.wait(MANAGER, Duration::from_secs(10)).1
    }

    fn no_dialog(&self) {
        let d = self.dialogs.wait(MANAGER, Duration::from_millis(400));
        assert_eq!(d.1, None);
    }

    /// The form ends and the user answers the question.
    fn save(&self, user: &str, password: &str, answer: u16) -> SavePasswordDialog {
        self.submit(user, password);
        let d = self.next().expect("a question");
        let DialogBody::SavePassword(b) = d.body else {
            panic!("{:?}", d.body)
        };
        self.dialogs.finish(MANAGER, d.id, answer).unwrap();
        self.settled();
        b
    }

    /// Waits until no question is open and its answer is written.
    fn settled(&self) {
        let end = Instant::now() + Duration::from_secs(10);
        while !self.s.state().asking.is_empty() || Arc::strong_count(&self.s) > 1 {
            assert!(Instant::now() < end, "the answer is not handled");
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn offer(&self, request: u32) -> thread::JoinHandle<Reply> {
        self.offer_to(10_001, APP, request)
    }

    fn offer_to(&self, uid: u32, package: &str, request: u32) -> thread::JoinHandle<Reply> {
        let s = self.s.clone();
        let caller = Caller {
            uid,
            package: package.into(),
            pid: 0,
        };
        let r = Request::Offer {
            request,
            at: at(),
            rtl: false,
        };
        thread::spawn(move || s.call(&caller, &r.encode()))
    }

    fn list(&self) -> (bool, Vec<SavedSignIn>, Vec<PasswordOwner>) {
        let r = PasswordsRequest::List {
            locale: String::new(),
        };
        match self.manage(r).unwrap() {
            PasswordsResponse::List {
                enabled,
                entries,
                never,
                ..
            } => (enabled, entries, never),
            r => panic!("{r:?}"),
        }
    }

    fn manage(&self, r: PasswordsRequest) -> Result<PasswordsResponse, ErrorCode> {
        self.s
            .manage(Some(std::process::id()), r, &|p, _| {
                (format!("Named {p}"), "icon.png".into())
            })
            .map_err(|(c, _)| c)
    }
}

fn filled(r: thread::JoinHandle<Reply>) -> Response {
    match r.join().unwrap() {
        Reply::Passwords(b) => Response::decode(b.expose()).unwrap(),
        r => panic!("{r:?}"),
    }
}

fn the_password() -> Response {
    Response::Filled {
        user: Secret::from(USER),
        password: Secret::from(PASSWORD),
    }
}

#[test]
fn saving_is_asked_and_nothing_is_kept_before_the_answer() {
    let b = bench("save", hello::NOT_CONFIGURED);
    b.submit(USER, PASSWORD);
    let d = b.next().unwrap();
    assert_eq!(b.count(), 0);
    assert!(!b.s.store.path().exists());
    b.dialogs.finish(MANAGER, d.id, choice::DISMISSED).unwrap();
    b.settled();
    assert_eq!(b.count(), 0);
    // Not now: asked again the next time. Spaces around a name are not it.
    let q = b.save(&format!(" {USER} "), PASSWORD, choice::PASSWORD_SAVE);
    assert_eq!((q.user.as_str(), q.update), (USER, false));
    assert_eq!(b.count(), 1);
    // Nothing new.
    b.submit(USER, PASSWORD);
    b.submit("", PASSWORD);
    b.submit(USER, "");
    b.submit(USER, &"x".repeat(MAX_PASSWORD + 1));
    b.no_dialog();
    // Another password of the same user replaces it once the user says so.
    let q = b.save(USER, "other", choice::PASSWORD_SAVE);
    assert!(q.update);
    assert_eq!(b.count(), 1);
    let kept = b.s.store.read(|p| p.sign_ins[0].password.clone());
    assert_eq!(kept.expose(), b"other");
}

#[test]
fn a_newer_form_replaces_the_question() {
    let b = bench("newer", hello::NOT_CONFIGURED);
    b.submit(USER, "wrong");
    let first = b.next().unwrap();
    b.submit(USER, PASSWORD);
    let (cancelled, second) = b.dialogs.wait(MANAGER, Duration::from_secs(10));
    let second = match second {
        Some(d) => d,
        None => b.next().unwrap(),
    };
    if cancelled.is_empty() {
        let (cancelled, _) = b.dialogs.wait(MANAGER, Duration::from_secs(10));
        assert_eq!(cancelled, vec![first.id]);
    }
    b.dialogs
        .finish(MANAGER, second.id, choice::PASSWORD_SAVE)
        .unwrap();
    b.settled();
    let kept = b.s.store.read(|p| p.sign_ins.clone());
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].password.expose(), PASSWORD.as_bytes());
}

#[test]
fn never_for_this_app() {
    let b = bench("never", hello::NOT_CONFIGURED);
    b.save(USER, PASSWORD, choice::PASSWORD_NEVER);
    assert_eq!(b.count(), 0);
    b.submit(USER, PASSWORD);
    b.no_dialog();
    let (_, _, never) = b.list();
    assert_eq!(never.len(), 1);
    assert_eq!(never[0].package, APP);
    let id = never[0].id;
    b.manage(PasswordsRequest::AllowSaving { id }).unwrap();
    assert_eq!(
        b.manage(PasswordsRequest::AllowSaving { id }),
        Err(ErrorCode::Malformed)
    );
    b.save(USER, PASSWORD, choice::PASSWORD_SAVE);
    assert_eq!(b.count(), 1);
}

/// The list has user names only; the app gets the password after the
/// choice and Windows Hello, which holds for a while.
#[test]
fn a_choice_and_windows_hello_fill() {
    let b = bench("fill", hello::AVAILABLE);
    // Nothing to offer, nothing to see.
    assert_eq!(filled(b.offer(1)), Response::Closed { by_user: false });
    b.save(USER, PASSWORD, choice::PASSWORD_SAVE);
    assert_eq!(b.w.asked.load(Ordering::SeqCst), 0);

    // The user closes Windows Hello: nothing is filled.
    b.w.answer.store(hello::CANCELED, Ordering::SeqCst);
    let o = b.offer(2);
    let d = b.next().unwrap();
    let DialogBody::SignInOffer(body) = &d.body else {
        panic!("{:?}", d.body)
    };
    assert_eq!(body.users, [USER]);
    assert_eq!(
        (body.left, body.top, body.width, body.height),
        (10, 20, 300, 60)
    );
    assert!(!format!("{:?}", d.body.clone()).contains(USER));
    b.dialogs.finish(MANAGER, d.id, choice::sign_in(0)).unwrap();
    assert_eq!(filled(o), Response::Closed { by_user: true });
    assert_eq!(b.w.asked.load(Ordering::SeqCst), 1);

    // Verified once, and not again for the same app.
    b.w.answer.store(hello::VERIFIED, Ordering::SeqCst);
    for request in [3, 4] {
        let o = b.offer(request);
        let d = b.next().unwrap();
        b.dialogs.finish(MANAGER, d.id, choice::sign_in(0)).unwrap();
        assert_eq!(filled(o), the_password());
        assert_eq!(b.w.asked.load(Ordering::SeqCst), 2);
    }
    // After five minutes, again.
    {
        let mut s = b.s.state();
        let v = s.verified.get_mut(APP).unwrap();
        v.1 = v.1.checked_sub(VERIFIED_FOR).unwrap();
    }
    let o = b.offer(5);
    let d = b.next().unwrap();
    b.dialogs.finish(MANAGER, d.id, choice::sign_in(0)).unwrap();
    assert_eq!(filled(o), the_password());
    assert_eq!(b.w.asked.load(Ordering::SeqCst), 3);

    // Closing the list is the user's answer too.
    let o = b.offer(6);
    let d = b.next().unwrap();
    b.dialogs.finish(MANAGER, d.id, choice::DISMISSED).unwrap();
    assert_eq!(filled(o), Response::Closed { by_user: true });
}

#[test]
fn without_windows_hello_the_choice_fills() {
    for a in [
        hello::NOT_CONFIGURED,
        hello::DEVICE_NOT_PRESENT,
        hello::DISABLED_BY_POLICY,
    ] {
        let b = bench(&format!("choice{a}"), a);
        b.save(USER, PASSWORD, choice::PASSWORD_SAVE);
        let o = b.offer(1);
        let d = b.next().unwrap();
        b.dialogs.finish(MANAGER, d.id, choice::sign_in(0)).unwrap();
        assert_eq!(filled(o), the_password());
        assert_eq!(b.w.asked.load(Ordering::SeqCst), 0);
    }
    // Windows gives no answer: that is not "not set up".
    let b = bench("unknown", hello::UNKNOWN);
    b.w.answer.store(hello::FAILED, Ordering::SeqCst);
    b.save(USER, PASSWORD, choice::PASSWORD_SAVE);
    let o = b.offer(1);
    let d = b.next().unwrap();
    b.dialogs.finish(MANAGER, d.id, choice::sign_in(0)).unwrap();
    assert_eq!(filled(o), Response::Closed { by_user: true });
}

/// Another app, another uid that names the app, and the same package
/// signed by someone else are answered as if there were nothing.
#[test]
fn a_sign_in_belongs_to_one_app() {
    let b = bench("owner", hello::NOT_CONFIGURED);
    b.save(USER, PASSWORD, choice::PASSWORD_SAVE);
    assert_eq!(b.count(), 1);
    let nothing = Response::State {
        enabled: true,
        may_save: true,
        count: 0,
    };
    let closed = Response::Closed { by_user: false };
    assert_eq!(b.call(10_002, OTHER, &Request::State), Ok(nothing.clone()));
    assert_eq!(filled(b.offer_to(10_002, OTHER, 1)), closed);
    assert_eq!(
        b.call(10_002, APP, &Request::State),
        Err(BrokerError::Denied)
    );
    assert_eq!(
        b.call(10_003, "com.example.none", &Request::State),
        Err(BrokerError::Denied)
    );

    let sign = |s: &str| {
        b.w.installed
            .lock()
            .unwrap()
            .insert(APP.into(), (10_001, vec![s.into()]));
    };
    sign("b");
    assert_eq!(b.app(&Request::State), nothing);
    assert_eq!(filled(b.offer(2)), closed);
    let entry = || b.list().1.remove(0).owner;
    let o = entry();
    assert_eq!(o.app, PasswordApp::OtherSigner);
    assert_eq!(o.label, format!("Label of {APP}"));
    assert!(o.icon_png.is_empty());
    // Its own sign-in is another one.
    b.save(USER, "theirs", choice::PASSWORD_SAVE);
    assert_eq!(b.list().1.len(), 2);

    // A signing key rotated from the first one, with the proof.
    sign("c");
    assert_eq!(b.count(), 0);
    b.w.lineage.lock().unwrap().push((APP.into(), "a".into()));
    assert_eq!(b.count(), 1);

    b.w.installed.lock().unwrap().remove(APP);
    assert_eq!(entry().app, PasswordApp::NotInstalled);
    sign("a");
    let o = entry();
    assert_eq!(o.app, PasswordApp::Installed);
    assert_eq!(o.label, format!("Named {APP}"));
}

/// An app writes its own name, in any length: what is kept of it does not
/// make the file unreadable, and what is shown does not turn the text.
#[test]
fn an_app_with_a_huge_name_costs_no_sign_in() {
    let b = bench("label", hello::NOT_CONFIGURED);
    b.save(USER, PASSWORD, choice::PASSWORD_SAVE);
    *b.w.label.lock().unwrap() = format!("\u{202E}a\n{}", "\u{05D0}".repeat(200_000));
    b.save("second", PASSWORD, choice::PASSWORD_SAVE);
    let r = Request::Save {
        user: Secret::from(USER),
        password: Secret::from(PASSWORD),
    };
    assert_eq!(b.call(10_002, OTHER, &r), Ok(Response::Done));
    let d = b.next().unwrap();
    b.dialogs
        .finish(MANAGER, d.id, choice::PASSWORD_NEVER)
        .unwrap();
    let t = Instant::now();
    while b.s.store.read(|p| p.never.is_empty()) {
        assert!(t.elapsed() < Duration::from_secs(10));
        thread::sleep(Duration::from_millis(10));
    }
    // As the next start reads it.
    let p = PasswordStore::new(&b.dir).read(Passwords::clone);
    assert_eq!((p.sign_ins.len(), p.never.len()), (2, 1));
    for l in [&p.sign_ins[1].app.label, &p.never[0].1.label] {
        assert!(l.starts_with("a \u{05D0}"), "{l}");
        assert!(l.chars().count() <= MAX_LABEL);
    }
    assert_eq!(
        clean_label("\u{202E}\u{2066} \n", "com.example"),
        "com.example"
    );
    assert_eq!(clean_label("Bank", "com.example"), "Bank");
}

/// The choice is one of the names in the list, or the manager is refused.
#[test]
fn a_choice_beyond_the_list_is_refused() {
    let b = bench("beyond", hello::NOT_CONFIGURED);
    b.save(USER, PASSWORD, choice::PASSWORD_SAVE);
    let o = b.offer(1);
    let d = b.next().unwrap();
    for i in [1, 2, 500] {
        assert!(b.dialogs.finish(MANAGER, d.id, choice::sign_in(i)).is_err());
    }
    assert!(b.dialogs.finish(MANAGER, d.id, u16::MAX).is_err());
    b.dialogs.finish(MANAGER, d.id, choice::sign_in(0)).unwrap();
    assert_eq!(filled(o), the_password());
}

#[test]
fn the_list_follows_the_field_and_the_window() {
    let b = bench("place", hello::NOT_CONFIGURED);
    b.save(USER, PASSWORD, choice::PASSWORD_SAVE);
    b.w.in_front.store(false, Ordering::SeqCst);
    let o = b.offer(1);
    b.no_dialog();
    b.w.in_front.store(true, Ordering::SeqCst);
    let first = b.next().unwrap();
    // The form scrolls: the list goes and comes back in the new place.
    let moved = passwords::Rect {
        top: 120,
        bottom: 180,
        ..at()
    };
    b.app(&Request::Place {
        request: 1,
        at: moved,
    });
    let (cancelled, d) = b.dialogs.wait(MANAGER, Duration::from_secs(10));
    assert_eq!(cancelled, vec![first.id]);
    let d = d.or_else(|| b.next()).unwrap();
    let DialogBody::SignInOffer(body) = &d.body else {
        panic!("{:?}", d.body)
    };
    assert_eq!(body.top, 120);
    // Another request's name changes nothing; its own takes it away.
    assert_eq!(b.app(&Request::Withdraw { request: 9 }), Response::Done);
    assert_eq!(b.app(&Request::Withdraw { request: 1 }), Response::Done);
    assert_eq!(filled(o), Response::Closed { by_user: false });
    assert_eq!(
        b.dialogs.wait(MANAGER, Duration::from_secs(10)).0,
        vec![d.id]
    );

    // A withdrawal that overtakes its offer.
    b.app(&Request::Withdraw { request: 7 });
    assert_eq!(filled(b.offer(7)), Response::Closed { by_user: false });

    // The click that brings the app to the front withdraws a list the user
    // never saw: the system server is told, and offers it again.
    b.w.in_front.store(false, Ordering::SeqCst);
    let o = b.offer(8);
    b.no_dialog();
    assert_eq!(b.app(&Request::Withdraw { request: 8 }), Response::NotShown);
    assert_eq!(filled(o), Response::Closed { by_user: false });
    // The same when it was shown, and the app went behind another window.
    b.w.in_front.store(true, Ordering::SeqCst);
    let o = b.offer(10);
    let d = b.next().unwrap();
    b.w.in_front.store(false, Ordering::SeqCst);
    assert_eq!(
        b.dialogs.wait(MANAGER, Duration::from_secs(10)).0,
        vec![d.id]
    );
    b.no_dialog();
    assert_eq!(
        b.app(&Request::Withdraw { request: 10 }),
        Response::NotShown
    );
    assert_eq!(filled(o), Response::Closed { by_user: false });

    // It ends with the app's process, also while it is not shown.
    b.w.in_front.store(false, Ordering::SeqCst);
    let before = Instant::now();
    let o = b.offer(2);
    b.no_dialog();
    let last = |t| crate::dialogs::AskerEnded {
        pid: 1,
        all_before: Some(t),
    };
    b.s.process_ended(APP, last(before));
    b.no_dialog();
    assert!(!o.is_finished());
    b.s.process_ended(APP, last(Instant::now()));
    assert_eq!(filled(o), Response::Closed { by_user: false });
}

#[test]
fn the_switch_turns_everything_off() {
    let b = bench("switch", hello::NOT_CONFIGURED);
    b.save(USER, PASSWORD, choice::PASSWORD_SAVE);
    let told = Arc::new(AtomicU32::new(0));
    let t = told.clone();
    b.s.set_changed_sink(Box::new(move || {
        t.fetch_add(1, Ordering::SeqCst);
    }));
    let o = b.offer(1);
    b.next().unwrap();
    let set = |enabled| b.manage(PasswordsRequest::SetEnabled { enabled }).unwrap();
    set(false);
    set(false);
    assert_eq!(told.load(Ordering::SeqCst), 1);
    assert_eq!(filled(o), Response::Closed { by_user: false });
    assert_eq!(filled(b.offer(2)), Response::Closed { by_user: false });
    b.submit(USER, "other");
    assert_eq!(b.dialogs.wait(MANAGER, Duration::from_millis(400)).1, None);
    // The page still has them.
    let (enabled, entries, _) = b.list();
    assert!(!enabled);
    assert_eq!(entries.len(), 1);
    set(true);
    assert_eq!(told.load(Ordering::SeqCst), 2);
}

#[test]
fn the_page_edits_and_deletes() {
    let b = bench("edit", hello::NOT_CONFIGURED);
    b.save(USER, PASSWORD, choice::PASSWORD_SAVE);
    b.save("second", PASSWORD, choice::PASSWORD_SAVE);
    let (_, entries, _) = b.list();
    assert_eq!(entries.len(), 2);
    let id = entries[0].owner.id;
    assert!(!format!("{entries:?}").contains(USER));
    let edit = |user: &str, password: Option<&str>| {
        b.manage(PasswordsRequest::Edit {
            id,
            user: Secret::from(user),
            password: password.map(Secret::from),
        })
    };
    assert_eq!(edit("second", None), Err(ErrorCode::InvalidChoice));
    assert_eq!(edit("third", Some("")), Err(ErrorCode::Malformed));
    edit("third", None).unwrap();
    edit("third", Some("changed")).unwrap();
    let kept = b.s.store.read(|p| p.sign_ins[0].clone());
    assert_eq!(kept.user.expose(), b"third");
    assert_eq!(kept.password.expose(), b"changed");
    let ids = entries.iter().map(|e| e.owner.id).collect();
    b.manage(PasswordsRequest::Delete { ids }).unwrap();
    assert_eq!(b.count(), 0);
    assert_eq!(edit("x", None), Err(ErrorCode::Malformed));
}

/// Showing and copying: never without Windows Hello, and only over a
/// window of the process that asks.
#[test]
fn showing_needs_windows_hello_and_the_callers_window() {
    let b = bench("reveal", hello::NOT_CONFIGURED);
    b.save(USER, PASSWORD, choice::PASSWORD_SAVE);
    let id = b.list().1[0].owner.id;
    for r in [
        PasswordsRequest::Reveal { id, window: 0 },
        PasswordsRequest::Copy { id, window: 0 },
    ] {
        assert_eq!(b.manage(r), Err(ErrorCode::NotPermitted));
    }
    let ours = message_window();
    let reveal = PasswordsRequest::Reveal { id, window: ours };
    let copy = PasswordsRequest::Copy { id, window: ours };
    for r in [&reveal, &copy] {
        assert_eq!(
            b.manage(r.clone()),
            Ok(PasswordsResponse::NotVerified {
                outcome: hello::NOT_CONFIGURED
            })
        );
    }
    assert_eq!(b.w.asked.load(Ordering::SeqCst), 0);
    assert_eq!(b.w.clipboard.lock().unwrap().1, None);
    // With it: each time.
    let b = bench("reveal2", hello::AVAILABLE);
    b.save(USER, PASSWORD, choice::PASSWORD_SAVE);
    b.w.answer.store(hello::CANCELED, Ordering::SeqCst);
    assert_eq!(
        b.manage(reveal.clone()),
        Ok(PasswordsResponse::NotVerified {
            outcome: hello::CANCELED
        })
    );
    b.w.answer.store(hello::VERIFIED, Ordering::SeqCst);
    for _ in 0..2 {
        assert_eq!(
            b.manage(reveal.clone()),
            Ok(PasswordsResponse::Revealed {
                password: Secret::from(PASSWORD)
            })
        );
    }
    b.manage(copy).unwrap();
    assert_eq!(b.w.asked.load(Ordering::SeqCst), 4);
    assert_eq!(b.w.clipboard.lock().unwrap().1.as_deref(), Some(PASSWORD));
    // Cleared at sysd's end, unless something else was copied.
    b.s.shutdown();
    assert_eq!(b.w.clipboard.lock().unwrap().1, None);
    b.s.copy(&Secret::from(PASSWORD)).unwrap();
    *b.w.clipboard.lock().unwrap() = (99, Some("the user's".into()));
    b.s.shutdown();
    assert_eq!(
        b.w.clipboard.lock().unwrap().1.as_deref(),
        Some("the user's")
    );
}

/// A message-only window of this process: never on the screen.
fn message_window() -> u64 {
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
    };
    use windows::core::w;
    // SAFETY: the predefined STATIC class; the window ends with the test's
    // thread.
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!("Andruna password test"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            None,
            None,
        )
    }
    .unwrap();
    hwnd.0 as u64
}

/// The user learns that a password could not be kept.
#[test]
fn a_failed_write_is_told() {
    use std::os::windows::fs::OpenOptionsExt;
    let b = bench("write", hello::NOT_CONFIGURED);
    b.save(USER, PASSWORD, choice::PASSWORD_SAVE);
    let open = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(b.s.store.path())
        .unwrap();
    b.save(USER, "other", choice::PASSWORD_SAVE);
    assert_eq!(*b.w.notices.lock().unwrap(), ["password_not_saved"]);
    let kept = b.s.store.read(|p| p.sign_ins[0].password.clone());
    assert_eq!(kept.expose(), PASSWORD.as_bytes());
    drop(open);
}
