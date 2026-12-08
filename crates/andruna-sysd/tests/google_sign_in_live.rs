//! The Google sign-in and sign-out on the user's running Andruna, for the
//! main PC (ADR 0180, ADR 0181). Ignored in CI: they need Andruna running,
//! microG installed and a person who types into Google's page. They speak
//! the management app's requests on sysd's pipe and print only the e-mail
//! address, the tier and the outcome; never a token.
//!
//! ```text
//! cargo test -p andruna-sysd --test google_sign_in_live -- --ignored --nocapture sign_in
//! cargo test -p andruna-sysd --test google_sign_in_live -- --ignored --nocapture sign_out
//! ```

use std::time::{Duration, Instant};

use andruna_ipc::proto::google::tier;
use andruna_ipc::proto::{GoogleAccountState, SignInOutcome, SignInState};
use andruna_ipc::{Client, DEFAULT_INSTANCE, Endpoint, Request, Response};

fn client() -> Client {
    let e = Endpoint::for_current_user(DEFAULT_INSTANCE).expect("the pipe's name");
    Client::connect(&e, Duration::from_secs(20)).expect("Andruna runs (sysd's pipe)")
}

fn state(c: &mut Client, r: Request) -> GoogleAccountState {
    match c.request(&r).expect("sysd answers") {
        Response::GoogleAccount(s) => s,
        other => panic!("sysd answered {other:?}"),
    }
}

fn show(s: &GoogleAccountState) {
    println!(
        "tier {}, sign-in {:?}, last outcome {:?}, account {:?}, picture {} bytes, message {:?}",
        s.tier,
        s.sign_in,
        s.outcome,
        s.email,
        s.avatar_png.len(),
        s.message
    );
}

/// Opens microG's sign-in screen and waits (10 minutes at most) until the
/// user signed in or closed it.
#[test]
#[ignore = "needs the main PC: Andruna running, microG installed, a person"]
fn sign_in() {
    let mut c = client();
    let mut s = state(&mut c, Request::BeginGoogleSignIn);
    show(&s);
    let until = Instant::now() + Duration::from_secs(600);
    while s.sign_in == SignInState::Running && Instant::now() < until {
        s = state(
            &mut c,
            Request::WaitGoogleAccount {
                after: s.seq,
                timeout_ms: 30_000,
            },
        );
    }
    show(&s);
    assert_eq!(s.outcome, SignInOutcome::SignedIn, "{}", s.message);
    assert_eq!(s.tier, tier::MICROG);
    assert!(!s.email.is_empty());
}

/// Signs out and checks that no account is left; microG stays on unless
/// the user turned it off (ADR 0182).
#[test]
#[ignore = "needs the main PC: Andruna running"]
fn sign_out() {
    let mut c = client();
    let s = state(&mut c, Request::GoogleSignOut);
    show(&s);
    assert!(s.email.is_empty());
    let root = std::path::PathBuf::from(std::env::var("LOCALAPPDATA").unwrap()).join("Andruna");
    assert!(!root.join("system").join("accounts.dat").exists());
    for f in
        andruna_sysd::gms::checkin_files(&root.join("data").join(andruna_sysd::gms::MICROG_PACKAGE))
    {
        assert!(!f.exists(), "{} is left", f.display());
    }
    println!(
        "signed out: no account, no stored token, no check-in state, tier {}",
        s.tier
    );
}
