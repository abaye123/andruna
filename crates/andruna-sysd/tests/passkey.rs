//! Passkeys for the apps (ADR 0177) through sysd's passkey service, with
//! a scripted authenticator and a test relying party's asset links in
//! place of Windows' dialog and the network: the relying party rules, the
//! origin and client data written for the app, the WebAuthn JSON the app
//! gets, cancellation and one request at a time. Windows' own WebAuthn
//! API is exercised by `passkey_app.rs` and, with a person, on the main
//! PC.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use andruna_ipc::broker::{Caller, Reply, passkey as err};
use andruna_sysd::hello::Cancel;
use andruna_sysd::passkey::{
    Assertion, AssetLinks, Authenticator, CreateRequest, GetRequest, PasskeyService, Registration,
    b64url,
};
use serde_json::Value;

const PKG: &str = "org.andruna.passkey";
const RP: &str = "passkeys.andruna.test";

fn signer() -> String {
    "5a".repeat(32)
}

fn links_for(package: &str, signer: &str) -> String {
    let fp: Vec<String> = (0..32)
        .map(|i| signer[2 * i..2 * i + 2].to_ascii_uppercase())
        .collect();
    format!(
        r#"[{{"relation":["delegate_permission/common.get_login_creds"],
             "target":{{"namespace":"android_app","package_name":"{package}",
             "sha256_cert_fingerprints":["{}"]}}}}]"#,
        fp.join(":")
    )
}

struct Links {
    body: Mutex<Result<String, String>>,
    fetches: AtomicUsize,
}

impl AssetLinks for Links {
    fn fetch(&self, rp_id: &str) -> Result<String, String> {
        assert_eq!(rp_id, RP, "only the test relying party is asked");
        self.fetches.fetch_add(1, Ordering::SeqCst);
        self.body.lock().unwrap().clone()
    }
}

#[derive(Default)]
struct Seen {
    client_data: Vec<Vec<u8>>,
    hwnd: Vec<isize>,
}

struct Scripted {
    seen: Arc<Mutex<Seen>>,
    /// Waits for a cancel instead of answering.
    wait: bool,
}

fn auth_data(cred: &[u8]) -> Vec<u8> {
    let mut d = vec![1u8; 32];
    d.push(0x45);
    d.extend_from_slice(&[0, 0, 0, 0]);
    d.extend_from_slice(&[0u8; 16]);
    d.extend_from_slice(&(cred.len() as u16).to_be_bytes());
    d.extend_from_slice(cred);
    d.extend_from_slice(&[0xa5, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01, 0x21, 0x58, 0x20]);
    d.extend_from_slice(&[3; 32]);
    d.extend_from_slice(&[0x22, 0x58, 0x20]);
    d.extend_from_slice(&[4; 32]);
    d
}

impl Scripted {
    fn note(&self, hwnd: isize, client_data: &[u8], cancel: &Arc<Cancel>) -> Result<(), String> {
        let mut s = self.seen.lock().unwrap();
        s.client_data.push(client_data.to_vec());
        s.hwnd.push(hwnd);
        drop(s);
        if self.wait {
            for _ in 0..500 {
                if cancel.is_canceled() {
                    return Err(err::ABORT.into());
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            return Err(err::TIMEOUT.into());
        }
        Ok(())
    }
}

impl Authenticator for Scripted {
    fn create(
        &self,
        hwnd: isize,
        r: &CreateRequest,
        client_data: &[u8],
        cancel: &Arc<Cancel>,
    ) -> Result<Registration, String> {
        self.note(hwnd, client_data, cancel)?;
        assert_eq!(r.rp_id, RP);
        Ok(Registration {
            credential_id: vec![7, 7, 7],
            authenticator_data: auth_data(&[7, 7, 7]),
            attestation_object: vec![0xa0],
            transport: 0x10,
        })
    }

    fn get(
        &self,
        hwnd: isize,
        r: &GetRequest,
        client_data: &[u8],
        cancel: &Arc<Cancel>,
    ) -> Result<Assertion, String> {
        self.note(hwnd, client_data, cancel)?;
        if r.allow.iter().any(|d| d.id == [9]) {
            return Err(err::NO_CREDENTIAL.into());
        }
        Ok(Assertion {
            credential_id: vec![7, 7, 7],
            authenticator_data: vec![1; 37],
            signature: vec![5; 71],
            user_handle: b"user-1".to_vec(),
            transport: 0x10,
        })
    }
}

fn caller(package: &str) -> Caller {
    Caller {
        uid: 10_077,
        package: package.into(),
        pid: 0,
    }
}

fn create_json(rp: &str) -> String {
    format!(
        r#"{{"challenge":"{}","rp":{{"id":"{rp}","name":"Andruna test"}},
            "user":{{"id":"{}","name":"tester","displayName":"Tester"}},
            "pubKeyCredParams":[{{"type":"public-key","alg":-7}}],
            "authenticatorSelection":{{"residentKey":"required","userVerification":"required"}}}}"#,
        b64url(&[1, 2, 3, 4]),
        b64url(b"user-1")
    )
}

fn get_json(rp: &str, allow: &str) -> String {
    format!(
        r#"{{"challenge":"{}","rpId":"{rp}","allowCredentials":[{allow}],
            "userVerification":"required"}}"#,
        b64url(&[5, 6, 7, 8])
    )
}

struct Fixture {
    service: Arc<PasskeyService>,
    links: Arc<Links>,
    seen: Arc<Mutex<Seen>>,
}

fn fixture(wait: bool) -> Fixture {
    let seen = Arc::new(Mutex::new(Seen::default()));
    let links = Arc::new(Links {
        body: Mutex::new(Ok(links_for(PKG, &signer()))),
        fetches: AtomicUsize::new(0),
    });
    let service = PasskeyService::new(
        Box::new(Scripted {
            seen: seen.clone(),
            wait,
        }),
        links.clone(),
        Box::new(|package| {
            if package == PKG || package == "org.andruna.other" {
                vec![signer()]
            } else {
                Vec::new()
            }
        }),
        Box::new(|package| (package != "org.andruna.nowindow").then_some(0x1234)),
    );
    Fixture {
        service,
        links,
        seen,
    }
}

fn ok(r: Reply) -> Value {
    match r {
        Reply::Passkey { error, json } => {
            assert_eq!(error, "", "an error: {error}");
            serde_json::from_str(&json).unwrap()
        }
        other => panic!("{other:?}"),
    }
}

fn error(r: Reply) -> String {
    match r {
        Reply::Passkey { error, json } => {
            assert!(json.is_empty());
            error
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_linked_app_registers_and_signs_in_with_its_own_origin() {
    let f = fixture(false);
    let c = caller(PKG);
    let reg = ok(f.service.call(&c, 1, true, &create_json(RP)));
    assert_eq!(reg["id"], "BwcH");
    assert_eq!(reg["type"], "public-key");
    assert_eq!(reg["authenticatorAttachment"], "platform");
    assert_eq!(reg["response"]["publicKeyAlgorithm"], -7);
    let cd = b64url(&f.seen.lock().unwrap().client_data[0]);
    assert_eq!(reg["response"]["clientDataJSON"], cd);
    // Windows' dialog is owned by the app's task window.
    assert_eq!(f.seen.lock().unwrap().hwnd, vec![0x1234]);

    let client: Value = serde_json::from_slice(&f.seen.lock().unwrap().client_data[0]).unwrap();
    assert_eq!(client["type"], "webauthn.create");
    assert_eq!(client["challenge"], b64url(&[1, 2, 3, 4]));
    assert_eq!(client["androidPackageName"], PKG);
    let digest: Vec<u8> = (0..32).map(|_| 0x5a).collect();
    assert_eq!(
        client["origin"],
        format!("android:apk-key-hash:{}", b64url(&digest))
    );

    let get = ok(f.service.call(
        &c,
        2,
        false,
        &get_json(RP, r#"{"type":"public-key","id":"BwcH"}"#),
    ));
    assert_eq!(get["response"]["userHandle"], b64url(b"user-1"));
    assert_eq!(get["response"]["signature"], b64url(&[5; 71]));
    let client: Value = serde_json::from_slice(&f.seen.lock().unwrap().client_data[1]).unwrap();
    assert_eq!(client["type"], "webauthn.get");

    // The asset links were read once for both.
    assert_eq!(f.links.fetches.load(Ordering::SeqCst), 1);
}

#[test]
fn relying_parties_that_do_not_name_the_app_are_refused_before_windows() {
    let f = fixture(false);
    // Another package with the same certificate: not in the links.
    assert_eq!(
        error(
            f.service
                .call(&caller("org.andruna.other"), 1, true, &create_json(RP))
        ),
        err::SECURITY
    );
    // Not a domain name.
    for rp in ["127.0.0.1", "localhost", "passkeys.andruna.test:8443"] {
        assert_eq!(
            error(f.service.call(&caller(PKG), 1, true, &create_json(rp))),
            err::SECURITY,
            "{rp}"
        );
    }
    // A package without a signing certificate.
    assert_eq!(
        error(
            f.service
                .call(&caller("org.andruna.unsigned"), 1, true, &create_json(RP))
        ),
        err::SECURITY
    );
    assert!(f.seen.lock().unwrap().client_data.is_empty());

    // The site cannot be read: refused, and the failure is remembered
    // for a while (no second fetch).
    let f = fixture(false);
    *f.links.body.lock().unwrap() = Err("HTTP status 404".into());
    for _ in 0..2 {
        assert_eq!(
            error(f.service.call(&caller(PKG), 1, true, &create_json(RP))),
            err::SECURITY
        );
    }
    assert_eq!(f.links.fetches.load(Ordering::SeqCst), 1);
    assert!(f.seen.lock().unwrap().client_data.is_empty());
}

#[test]
fn malformed_requests_and_windows_errors_reach_the_app_by_name() {
    let f = fixture(false);
    let c = caller(PKG);
    assert_eq!(error(f.service.call(&c, 1, true, "{")), err::DATA);
    assert_eq!(error(f.service.call(&c, 1, false, "{}")), err::DATA);
    let huge = "x".repeat(andruna_sysd::passkey::MAX_REQUEST + 1);
    assert_eq!(error(f.service.call(&c, 1, false, &huge)), err::DATA);
    assert_eq!(
        error(f.service.call(
            &c,
            1,
            false,
            &get_json(RP, r#"{"type":"public-key","id":"CQ"}"#)
        )),
        err::NO_CREDENTIAL
    );
    // An app the relying party does not name, without a window either:
    // refused before Windows.
    assert_eq!(
        error(
            f.service
                .call(&caller("org.andruna.nowindow"), 1, true, &create_json(RP))
        ),
        err::SECURITY
    );
}

#[test]
fn the_app_cancels_its_request_and_one_request_shows_at_a_time() {
    let f = fixture(true);
    let service = f.service.clone();
    let t = std::thread::spawn(move || service.call(&caller(PKG), 5, true, &create_json(RP)));
    while f.seen.lock().unwrap().client_data.is_empty() {
        std::thread::sleep(Duration::from_millis(5));
    }
    // Another request while Windows' dialog shows.
    assert_eq!(
        error(f.service.call(&caller(PKG), 6, false, &get_json(RP, ""))),
        err::NOT_ALLOWED
    );
    // Another app's cancel and another request id change nothing.
    f.service.cancel(&caller("org.andruna.other"), 5);
    f.service.cancel(&caller(PKG), 4);
    std::thread::sleep(Duration::from_millis(50));
    assert!(!t.is_finished());
    f.service.cancel(&caller(PKG), 5);
    assert_eq!(error(t.join().unwrap()), err::ABORT);
}
