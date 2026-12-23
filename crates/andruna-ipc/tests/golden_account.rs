//! Golden bytes of the account requests (`andruna_ipc::account`, ADR
//! 0181), in `tests/golden/v1-account.txt`. The system server's Java codec
//! (`java/services/src/org/andruna/server/AccountWire.java`) is tested
//! against the same file (`python java/services/build.py --test`).
//! `ANDRUNA_BLESS=1 cargo test -p andruna-ipc --test golden_account`
//! rewrites it after an intended change. The tokens are made up.

use andruna_ipc::account::{
    Account, Action, AuthenticatorInfo, Request, Response, Secret, Session, SyncAdapterInfo,
};

const PATH: &str = "tests/golden/v1-account.txt";

fn account() -> Account {
    Account::new("user@example.org", "com.google")
}

fn app_account() -> Account {
    Account::new("dana", "org.example.account")
}

fn requests() -> Vec<(&'static str, Request)> {
    let token = || "oauth2:email".to_string();
    let pkg = || "com.example.notes".to_string();
    vec![
        ("request.list", Request::List),
        (
            "request.add",
            Request::Add {
                account: account(),
                password: Secret::from("aas_et/MADE-UP"),
                user_data: vec![("GoogleUserId".into(), Secret::from("made-up-id"))],
            },
        ),
        ("request.remove", Request::Remove { account: account() }),
        (
            "request.get",
            Request::Get {
                account: account(),
                key: String::new(),
            },
        ),
        (
            "request.set",
            Request::Set {
                account: account(),
                key: "services".into(),
                value: Some(Secret::from("made-up")),
            },
        ),
        (
            "request.set_none",
            Request::Set {
                account: account(),
                key: "services".into(),
                value: None,
            },
        ),
        (
            "request.token",
            Request::Token {
                account: account(),
                token_type: token(),
                package: pkg(),
            },
        ),
        (
            "request.set_token",
            Request::SetToken {
                account: account(),
                token_type: token(),
                package: pkg(),
                token: Some(Secret::from("ya29.MADE-UP")),
            },
        ),
        (
            "request.invalidate",
            Request::Invalidate {
                account_type: "com.google".into(),
                token: Secret::from("ya29.MADE-UP"),
            },
        ),
        (
            "request.choose",
            Request::Choose {
                accounts: Some(vec![account()]),
                types: Some(vec!["com.google".into(), "com.example".into()]),
            },
        ),
        (
            "request.choose_any",
            Request::Choose {
                accounts: None,
                types: None,
            },
        ),
        ("request.authenticators", Request::Authenticators),
        (
            "request.begin",
            Request::Begin {
                action: Action::GetAuthToken,
                account_type: "org.example.account".into(),
                account_name: Some("dana".into()),
                token_type: "read".into(),
            },
        ),
        (
            "request.begin_add",
            Request::Begin {
                action: Action::AddAccount,
                account_type: "org.example.account".into(),
                account_name: None,
                token_type: String::new(),
            },
        ),
        (
            "request.visibility",
            Request::Visibility {
                account: app_account(),
                package: pkg(),
            },
        ),
        (
            "request.set_visibility",
            Request::SetVisibility {
                account: app_account(),
                package: pkg(),
                visibility: 2,
            },
        ),
        (
            "request.packages",
            Request::Packages {
                account: app_account(),
            },
        ),
        (
            "request.accounts_for",
            Request::AccountsFor {
                package: pkg(),
                account_type: Some("org.example.account".into()),
            },
        ),
        (
            "request.accounts_for_all",
            Request::AccountsFor {
                package: pkg(),
                account_type: None,
            },
        ),
        (
            "request.add_visible",
            Request::AddVisible {
                account: app_account(),
                password: Secret::from("made-up"),
                user_data: vec![("id".into(), Secret::from("7"))],
                visibility: vec![(pkg(), 1), ("com.example.other".into(), 3)],
            },
        ),
        (
            "request.rename",
            Request::Rename {
                account: app_account(),
                name: "noa".into(),
            },
        ),
        (
            "request.previous_name",
            Request::PreviousName {
                account: app_account(),
            },
        ),
        (
            "request.grant",
            Request::Grant {
                account: app_account(),
                token_type: "read".into(),
            },
        ),
        ("request.take_removed", Request::TakeRemoved),
        ("request.sync_state", Request::SyncState),
        (
            "request.set_sync_state",
            Request::SetSyncState {
                state: Secret::from("state"),
            },
        ),
        ("request.sync_adapters", Request::SyncAdapters),
    ]
}

fn responses() -> Vec<(&'static str, Response)> {
    vec![
        ("response.done", Response::Done),
        ("response.accounts", Response::Accounts(vec![account()])),
        (
            "response.value",
            Response::Value(Some(Secret::from("ya29.MADE-UP"))),
        ),
        ("response.value_none", Response::Value(None)),
        (
            "response.authenticators",
            Response::Authenticators(vec![AuthenticatorInfo {
                account_type: "org.example.account".into(),
                package: "com.example.notes".into(),
                label: 0x7f01_0001,
                icon: 0x7f02_0002,
                small_icon: 3,
                preferences: 4,
                custom_tokens: true,
            }]),
        ),
        (
            "response.session",
            Response::Session(Session {
                package: "com.example.notes".into(),
                uid: 10_123,
                service: "com.example.notes.Auth".into(),
                custom_tokens: false,
                granted: true,
            }),
        ),
        ("response.number", Response::Number(4)),
        (
            "response.packages",
            Response::Packages(vec![("com.example.notes".into(), 1), ("a.b".into(), 3)]),
        ),
        (
            "response.visibilities",
            Response::Visibilities(vec![(app_account(), 2)]),
        ),
        (
            "response.removed",
            Response::Removed(vec![(app_account(), "com.example.notes".into())]),
        ),
        ("response.state", Response::State(Secret::from("state"))),
        (
            "response.sync_adapters",
            Response::SyncAdapters(vec![SyncAdapterInfo {
                package: "com.example.notes".into(),
                uid: 10_123,
                service: "com.example.notes.Sync".into(),
                account_type: "org.example.account".into(),
                authority: "com.example.data".into(),
                user_visible: true,
                supports_uploading: false,
                allow_parallel: true,
                always_syncable: false,
                settings_activity: Some("com.example.Settings".into()),
            }]),
        ),
    ]
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn render() -> String {
    let mut s = String::from(
        "# Golden account requests and responses, version 1 (crates/andruna-ipc/src/account.rs).\n\
         # <name> <hex>\n\
         # Generated by crates/andruna-ipc/tests/golden_account.rs; do not edit by hand.\n",
    );
    for (name, r) in requests() {
        let b = r.encode();
        assert_eq!(Request::decode(b.expose()), Ok(r), "{name}");
        s.push_str(&format!("{name} {}\n", hex(b.expose())));
    }
    for (name, r) in responses() {
        let b = r.encode();
        assert_eq!(Response::decode(b.expose()), Ok(r), "{name}");
        s.push_str(&format!("{name} {}\n", hex(b.expose())));
    }
    s
}

#[test]
fn golden_account_bytes() {
    let want = render();
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(PATH);
    if std::env::var_os("ANDRUNA_BLESS").is_some() {
        std::fs::write(&path, &want).unwrap();
        return;
    }
    let have = std::fs::read_to_string(&path)
        .unwrap_or_default()
        .replace("\r\n", "\n");
    assert_eq!(
        have, want,
        "{PATH} differs; ANDRUNA_BLESS=1 rewrites it after an intended change"
    );
}
