//! sysd's Windows Hello service (ADR 0169) with the real keystore: what a
//! verification's outcome does to keys bound to the user's
//! authentication, cancellation by the app, one dialog at a time, and an
//! app without a window. Windows' dialog itself needs a person (see
//! `hello::tests::windows_hello_dialog_with_a_person`); here a scripted
//! verifier stands in for the user's answer, in this test only.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use andruna_ipc::broker::{Caller, hello};
use andruna_keystore::keystore::authenticator;
use andruna_keystore::params::{algorithm, block_mode, error, padding, purpose, tag};
use andruna_keystore::{Choice, KeyParam, KeyRef};
use andruna_sysd::Layout;
use andruna_sysd::hello::{Cancel, HelloService, Verifier};
use andruna_sysd::keystore::{KeystoreService, OPEN_WAIT};

const APP: &str = "org.example.notes";
const OTHER: &str = "org.example.other";

/// The user's answer, chosen by the test; `WAIT` waits for a cancel.
struct Scripted {
    availability: AtomicU8,
    answer: AtomicU8,
    /// Whether a Windows Hello credential exists: `NO`, `YES` or `UNSURE`.
    credential: AtomicU8,
    shown: Mutex<Vec<(isize, String)>>,
}

const WAIT: u8 = 255;
const NO: u8 = 0;
const YES: u8 = 1;
const UNSURE: u8 = 2;

struct Shared(Arc<Scripted>);

impl Verifier for Shared {
    fn availability(&self) -> u8 {
        self.0.availability.load(Ordering::SeqCst)
    }

    fn biometrics(&self) -> (u8, u8) {
        (hello::FACE, hello::FACE)
    }

    fn verify(&self, hwnd: isize, message: &str, cancel: &Cancel) -> u8 {
        self.0
            .shown
            .lock()
            .unwrap()
            .push((hwnd, message.to_string()));
        let a = self.0.answer.load(Ordering::SeqCst);
        if a != WAIT {
            return a;
        }
        while !cancel.is_canceled() {
            std::thread::sleep(Duration::from_millis(10));
        }
        hello::CANCELED
    }

    fn credential_set_up(&self) -> Option<bool> {
        match self.0.credential.load(Ordering::SeqCst) {
            NO => Some(false),
            YES => Some(true),
            _ => None,
        }
    }
}

fn caller(package: &str) -> Caller {
    Caller {
        uid: 10_077,
        package: package.into(),
        pid: 0,
    }
}

fn key(sid: u64, timeout: Option<i32>) -> Vec<KeyParam> {
    let mut p = vec![
        KeyParam::int(tag::ALGORITHM, algorithm::AES),
        KeyParam::int(tag::KEY_SIZE, 128),
        KeyParam::int(tag::PURPOSE, purpose::ENCRYPT),
        KeyParam::int(tag::BLOCK_MODE, block_mode::CBC),
        KeyParam::int(tag::PADDING, padding::PKCS7),
        KeyParam::long(tag::USER_SECURE_ID, sid as i64),
        KeyParam::int(
            tag::USER_AUTH_TYPE,
            authenticator::PASSWORD | authenticator::FINGERPRINT,
        ),
    ];
    if let Some(t) = timeout {
        p.push(KeyParam::int(tag::AUTH_TIMEOUT, t));
    }
    p
}

fn enc() -> Vec<KeyParam> {
    vec![
        KeyParam::int(tag::PURPOSE, purpose::ENCRYPT),
        KeyParam::int(tag::BLOCK_MODE, block_mode::CBC),
        KeyParam::int(tag::PADDING, padding::PKCS7),
    ]
}

#[test]
fn verifications_unlock_keys_bound_to_the_user() {
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("sysd-hello-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let keystore = KeystoreService::with_choice(Layout::new(root.clone()), Choice::Software);
    keystore.start();
    let ks = keystore.get(OPEN_WAIT).unwrap();
    let user = Arc::new(Scripted {
        availability: AtomicU8::new(hello::NOT_CONFIGURED),
        answer: AtomicU8::new(hello::VERIFIED),
        credential: AtomicU8::new(UNSURE),
        shown: Mutex::new(Vec::new()),
    });
    let service = HelloService::new(
        Box::new(Shared(user.clone())),
        keystore.clone(),
        Box::new(|p| (p == APP).then_some(0x1234)),
    );

    // Without a Windows Hello PIN there is no secure user id.
    let s = service.status();
    assert_eq!(s.availability, hello::NOT_CONFIGURED);
    assert_eq!(s.secure_user_id, 0);
    // (The state is reused briefly; a new service asks again.)
    user.availability.store(hello::AVAILABLE, Ordering::SeqCst);
    let service = HelloService::new(
        Box::new(Shared(user.clone())),
        keystore.clone(),
        Box::new(|p| (p == APP).then_some(0x1234)),
    );
    let s = service.status();
    assert_eq!(s.availability, hello::AVAILABLE);
    assert_eq!((s.sensors, s.enrolled), (hello::FACE, hello::FACE));
    let sid = s.secure_user_id;
    assert_eq!(sid, ks.user_secure_id());

    ks.generate(APP, "timed", &key(sid, Some(30)), false)
        .unwrap();
    ks.generate(APP, "each", &key(sid, None), false).unwrap();
    let timed = KeyRef::Alias("timed".into());
    let each = KeyRef::Alias("each".into());
    let refused = |r: &KeyRef| ks.begin(APP, r, &enc()).unwrap_err().code;
    assert_eq!(refused(&timed), error::KEY_USER_NOT_AUTHENTICATED);

    // An app without a window gets no dialog and no verification.
    assert_eq!(
        service.verify(&caller(OTHER), 1, "Sign in", 0),
        hello::NO_WINDOW
    );
    assert!(user.shown.lock().unwrap().is_empty());
    // The user closes the dialog: still refused.
    user.answer.store(hello::CANCELED, Ordering::SeqCst);
    assert_eq!(
        service.verify(&caller(APP), 2, "Sign in", 0),
        hello::CANCELED
    );
    assert_eq!(refused(&timed), error::KEY_USER_NOT_AUTHENTICATED);
    // Too many tries.
    user.answer
        .store(hello::RETRIES_EXHAUSTED, Ordering::SeqCst);
    assert_eq!(
        service.verify(&caller(APP), 3, "Sign in", 0),
        hello::RETRIES_EXHAUSTED
    );
    assert_eq!(refused(&timed), error::KEY_USER_NOT_AUTHENTICATED);
    // The dialog is over the app's window, with the prompt's text.
    assert_eq!(
        user.shown.lock().unwrap().last().unwrap(),
        &(0x1234, "Sign in".to_string())
    );

    // A per-use operation: its challenge goes with the verification.
    let op = ks.begin(APP, &each, &enc()).unwrap();
    let challenge = op.challenge.unwrap();
    user.answer.store(hello::VERIFIED, Ordering::SeqCst);
    assert_eq!(
        service.verify(&caller(APP), 4, "Unlock", challenge),
        hello::VERIFIED
    );
    ks.update(APP, op.op, b"0123456789abcdef").unwrap();
    ks.finish(APP, op.op, b"", None).unwrap();
    // ... and the verification unlocks the time-bound key.
    let s = ks.begin(APP, &timed, &enc()).unwrap();
    ks.abort(APP, s.op).unwrap();
    // Another package's verification does not authorize this app's
    // operation (its challenge is looked up in the caller's keys).
    let op = ks.begin(APP, &each, &enc()).unwrap();
    let service_other = HelloService::new(
        Box::new(Shared(user.clone())),
        keystore.clone(),
        Box::new(|_| Some(0x99)),
    );
    assert_eq!(
        service_other.verify(&caller(OTHER), 5, "x", op.challenge.unwrap()),
        hello::VERIFIED
    );
    assert_eq!(
        ks.update(APP, op.op, b"x").unwrap_err().code,
        error::KEY_USER_NOT_AUTHENTICATED
    );

    // The app cancels: one dialog at a time, and only the app that showed
    // it can close it.
    user.answer.store(WAIT, Ordering::SeqCst);
    let svc = service.clone();
    let waiting = std::thread::spawn(move || svc.verify(&caller(APP), 6, "Wait", 0));
    while user.shown.lock().unwrap().last().unwrap().1 != "Wait" {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(service.verify(&caller(APP), 7, "Second", 0), hello::BUSY);
    service.cancel(&caller(OTHER), 6);
    service.cancel(&caller(APP), 99);
    std::thread::sleep(Duration::from_millis(100));
    assert!(!waiting.is_finished());
    service.cancel(&caller(APP), 6);
    assert_eq!(waiting.join().unwrap(), hello::CANCELED);

    drop(ks);
    let _ = std::fs::remove_dir_all(&root);
}

/// The user removes the Windows Hello PIN: keys bound to the user's
/// authentication are invalidated for good (`KEY_PERMANENTLY_INVALIDATED`,
/// the app's `KeyPermanentlyInvalidatedException`), as Android does when
/// the lock screen credential is removed. Only when Windows confirms that
/// no Windows Hello credential is left; a busy, policy-disabled or silent
/// Windows Hello keeps the user's secure id and keys.
#[test]
fn removing_the_windows_hello_pin_invalidates_keys_bound_to_the_user() {
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("sysd-hello-removed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let keystore = KeystoreService::with_choice(Layout::new(root.clone()), Choice::Software);
    keystore.start();
    let ks = keystore.get(OPEN_WAIT).unwrap();
    let user = Arc::new(Scripted {
        availability: AtomicU8::new(hello::AVAILABLE),
        answer: AtomicU8::new(hello::VERIFIED),
        credential: AtomicU8::new(YES),
        shown: Mutex::new(Vec::new()),
    });
    // A new service for each state: a service reuses its answer briefly.
    let service = || {
        HelloService::new(
            Box::new(Shared(user.clone())),
            keystore.clone(),
            Box::new(|p| (p == APP).then_some(0x1234)),
        )
    };
    let sid = service().status().secure_user_id;
    assert_ne!(sid, 0);
    ks.generate(APP, "timed", &key(sid, Some(30)), false)
        .unwrap();
    let timed = KeyRef::Alias("timed".into());
    assert_eq!(
        service().verify(&caller(APP), 1, "Unlock", 0),
        hello::VERIFIED
    );
    let s = ks.begin(APP, &timed, &enc()).unwrap();
    ks.abort(APP, s.op).unwrap();

    // Busy, disabled by a policy or no answer: the secure id stays.
    for a in [
        hello::DEVICE_BUSY,
        hello::DISABLED_BY_POLICY,
        hello::UNKNOWN,
    ] {
        user.availability.store(a, Ordering::SeqCst);
        assert_eq!(service().status().secure_user_id, sid, "availability {a}");
    }
    // Not set up, but Windows still reports a credential or does not say:
    // no secure id for new keys, and nothing is invalidated.
    user.availability
        .store(hello::NOT_CONFIGURED, Ordering::SeqCst);
    for c in [YES, UNSURE] {
        user.credential.store(c, Ordering::SeqCst);
        assert_eq!(service().status().secure_user_id, 0);
        assert_eq!(ks.user_secure_id(), sid);
    }
    let s = ks.begin(APP, &timed, &enc()).unwrap();
    ks.abort(APP, s.op).unwrap();

    // The PIN is gone: the key can never be used again.
    user.credential.store(NO, Ordering::SeqCst);
    assert_eq!(service().status().secure_user_id, 0);
    assert_ne!(ks.user_secure_id(), sid);
    assert_eq!(
        ks.begin(APP, &timed, &enc()).unwrap_err().code,
        error::KEY_PERMANENTLY_INVALIDATED
    );

    // A new PIN: a new secure id, the old key stays invalid even after a
    // verification, a new key works.
    user.availability.store(hello::AVAILABLE, Ordering::SeqCst);
    user.credential.store(YES, Ordering::SeqCst);
    let svc = service();
    let new_sid = svc.status().secure_user_id;
    assert_ne!(new_sid, 0);
    assert_ne!(new_sid, sid);
    assert_eq!(new_sid, ks.user_secure_id());
    assert_eq!(svc.verify(&caller(APP), 2, "Unlock", 0), hello::VERIFIED);
    assert_eq!(
        ks.begin(APP, &timed, &enc()).unwrap_err().code,
        error::KEY_PERMANENTLY_INVALIDATED
    );
    ks.generate(APP, "new", &key(new_sid, Some(30)), false)
        .unwrap();
    let new = KeyRef::Alias("new".into());
    let s = ks.begin(APP, &new, &enc()).unwrap();
    ks.abort(APP, s.op).unwrap();

    drop(ks);
    let _ = std::fs::remove_dir_all(&root);
}
