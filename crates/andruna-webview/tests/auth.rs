//! Downloads and HTTP authentication on the real WebView2 runtime, driven
//! as the Java provider drives it, against a local HTTP server:
//!
//! - a navigation whose response is an attachment becomes a download
//!   (the app's `DownloadListener`, with the content disposition) and
//!   ends without an error, as on Android;
//! - a page behind HTTP Basic authentication asks the app
//!   (`onReceivedHttpAuthRequest` with host and realm) and never shows
//!   WebView2's dialog: canceled, the server's 401 page loads (an HTTP
//!   error); refused credentials ask again (not the first attempt);
//!   accepted credentials load the page, also when the view's darkening
//!   changes while the app is asked.
//!
//! Certificate errors and client certificates need a TLS server; the
//! guest WebView test covers them with the app's own server.
//!
//! The view's window stays a top-level window (no compositor here).

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

use andruna_webview::proto::{Bounds, Command, Settings};
use andruna_webview::{Config, Host, Parent, configure};
use serde_json::{Value, json};

const USER: &str = "andruna";
const PASSWORD: &str = "s3cret pass";
const REALM: &str = "Andruna \"Basic\" Realm";

fn base64(b: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                out.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The test's server: a page, an attachment and a page behind Basic
/// authentication. Every request's path and Authorization header are
/// sent to `seen`.
fn http_server(seen: std::sync::mpsc::Sender<(String, String)>) -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let seen = seen.clone();
            std::thread::spawn(move || serve(s, seen));
        }
    });
    port
}

fn serve(s: TcpStream, seen: std::sync::mpsc::Sender<(String, String)>) {
    let mut r = BufReader::new(s.try_clone().unwrap());
    let mut w = s;
    loop {
        let mut line = String::new();
        if r.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let path = line.split(' ').nth(1).unwrap_or("/").to_string();
        let mut authorization = String::new();
        loop {
            let mut h = String::new();
            if r.read_line(&mut h).unwrap_or(0) == 0 {
                return;
            }
            if h == "\r\n" {
                break;
            }
            if let Some((k, v)) = h.split_once(':')
                && k.eq_ignore_ascii_case("authorization")
            {
                authorization = v.trim().to_string();
            }
        }
        let _ = seen.send((path.clone(), authorization.clone()));
        let p = path.split('?').next().unwrap_or("/");
        let expected = format!("Basic {}", base64(format!("{USER}:{PASSWORD}").as_bytes()));
        let (status, headers, body): (&str, String, Vec<u8>) = match p {
            "/report.bin" => (
                "200 OK",
                "Content-Type: application/octet-stream\r\n\
                 Content-Disposition: attachment; filename=\"report.bin\"\r\n"
                    .into(),
                vec![7u8; 4096],
            ),
            "/basic" if authorization == expected => (
                "200 OK",
                "Content-Type: text/html\r\n".into(),
                b"<title>Signed in</title><p>welcome".to_vec(),
            ),
            "/basic" => (
                "401 Unauthorized",
                format!(
                    "Content-Type: text/html\r\nWWW-Authenticate: Basic realm=\"{}\"\r\n",
                    REALM.replace('"', "\\\"")
                ),
                b"<title>Refused</title><p>sign in first".to_vec(),
            ),
            _ => (
                "200 OK",
                "Content-Type: text/html\r\n".into(),
                b"<title>Start</title><p>start".to_vec(),
            ),
        };
        let head = format!(
            "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nCache-Control: no-store\r\n\
             Connection: keep-alive\r\n\r\n",
            body.len()
        );
        if w.write_all(head.as_bytes()).is_err() || w.write_all(&body).is_err() {
            return;
        }
    }
}

struct Driver {
    host: &'static Host,
    seen: VecDeque<Value>,
    /// Every event, in order.
    all: Vec<Value>,
}

impl Driver {
    fn send(&self, v: Value) {
        let c = andruna_webview::proto::parse(v.to_string().as_bytes()).unwrap();
        self.host.send(c, Vec::new());
    }

    fn wait(&mut self, what: &str, f: impl Fn(&Value) -> bool) -> Value {
        if let Some(i) = self.seen.iter().position(&f) {
            return self.seen.remove(i).unwrap();
        }
        let end = Instant::now() + Duration::from_secs(60);
        while Instant::now() < end {
            let Some(e) = self.host.next_event(Duration::from_millis(200)) else {
                continue;
            };
            eprintln!("event {e}");
            self.all.push(e.clone());
            if f(&e) {
                return e;
            }
            self.seen.push_back(e);
        }
        panic!("no {what} within 60 s; seen {:?}", self.seen);
    }

    /// Loads `url` (the app's loadUrl).
    fn load(&self, url: &str) {
        self.send(json!({"op": "load", "id": 1, "url": url}));
    }

    /// The events since the last `pageStarted` of `url`.
    fn since_start(&self, url: &str) -> Vec<Value> {
        let i = self
            .all
            .iter()
            .rposition(|e| e["ev"] == "pageStarted" && e["url"] == url)
            .expect("the page started");
        self.all[i..].to_vec()
    }
}

#[test]
fn downloads_and_http_authentication_go_to_the_app() {
    let root = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("andruna-webview-auth-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    assert!(configure(Config {
        user_data: root.join("app_webview"),
        suffixes: true,
        parent: Parent::None,
        proxy: Default::default(),
    }));
    let (tx, requests) = std::sync::mpsc::channel();
    let port = http_server(tx);
    let base = format!("http://127.0.0.1:{port}");
    let mut d = Driver {
        host: Host::get(),
        seen: VecDeque::new(),
        all: Vec::new(),
    };
    d.host.send(
        Command::Create {
            id: 1,
            bounds: Bounds {
                x: 70,
                y: 70,
                width: 480,
                height: 360,
                visible: true,
                clip: None,
                main: true,
                holes: Vec::new(),
                window: 0,
                surface: 0,
            },
            settings: Settings {
                javascript: true,
                scale: 1.0,
                ..Default::default()
            },
            language: None,
        },
        Vec::new(),
    );
    let created = d.wait("created", |e| e["ev"] == "created");
    assert_eq!(created["ok"], true, "{created}");
    let start = format!("{base}/start");
    d.load(&start);
    d.wait("the start page", |e| {
        e["ev"] == "pageFinished" && e["url"] == start.as_str()
    });

    // A navigation to an attachment: a download for the app, no error, and
    // the page it was on stays.
    let file = format!("{base}/report.bin");
    d.load(&file);
    let dl = d.wait("the download", |e| e["ev"] == "download");
    assert_eq!(dl["url"], file.as_str(), "{dl}");
    assert_eq!(dl["mime"], "application/octet-stream", "{dl}");
    assert_eq!(
        dl["disposition"], "attachment; filename=\"report.bin\"",
        "{dl}"
    );
    d.wait("the navigation's end", |e| e["ev"] == "pageFinished");
    let events = d.since_start(&file);
    assert!(
        !events.iter().any(|e| e["ev"] == "error"),
        "a download is not an error: {events:?}"
    );

    // HTTP Basic authentication: the app is asked; canceled, the server's
    // own 401 page loads.
    let basic = format!("{base}/basic");
    d.load(&basic);
    let a = d.wait("the authentication request", |e| e["ev"] == "httpAuth");
    assert_eq!(a["host"], "127.0.0.1", "{a}");
    assert_eq!(a["realm"], REALM, "{a}");
    assert_eq!(a["first"], true, "{a}");
    assert_eq!(a["url"], basic.as_str(), "{a}");
    d.send(json!({"op": "httpAuth", "token": a["token"]}));
    let h = d.wait("the 401 page", |e| e["ev"] == "httpError");
    assert_eq!(h["status"], 401, "{h}");
    d.wait("the 401 page's title", |e| {
        e["ev"] == "title" && e["title"] == "Refused"
    });
    d.wait("the 401 page finished", |e| {
        e["ev"] == "pageFinished" && e["url"] == basic.as_str()
    });

    // Credentials the server refuses: asked again, no longer the first
    // attempt; then the right ones load the page.
    d.load(&basic);
    let a = d.wait("the second request", |e| e["ev"] == "httpAuth");
    assert_eq!(a["first"], true, "a new navigation starts over: {a}");
    // The app's theme turns dark while the request waits (ADR 0227): the
    // darkening waits for the navigation, which goes on.
    d.host.send(
        Command::Settings {
            id: 1,
            settings: Settings {
                javascript: true,
                scale: 1.0,
                dark_scheme: true,
                auto_dark: true,
                ..Default::default()
            },
        },
        Vec::new(),
    );
    d.send(json!({"op": "httpAuth", "token": a["token"], "user": USER, "password": "wrong"}));
    let a = d.wait("the request after refused credentials", |e| {
        e["ev"] == "httpAuth"
    });
    assert_eq!(a["first"], false, "{a}");
    assert_eq!(a["realm"], REALM, "{a}");
    d.send(json!({"op": "httpAuth", "token": a["token"], "user": USER, "password": PASSWORD}));
    d.wait("the signed-in page", |e| {
        e["ev"] == "title" && e["title"] == "Signed in"
    });
    d.wait("the signed-in page finished", |e| {
        e["ev"] == "pageFinished" && e["url"] == basic.as_str()
    });
    let events = d.since_start(&basic);
    assert!(
        !events
            .iter()
            .any(|e| e["ev"] == "httpError" || e["ev"] == "error"),
        "{events:?}"
    );
    // The darkening reached the page after its navigation.
    d.send(json!({"op": "eval", "id": 1, "token": 5,
        "script": "matchMedia('(prefers-color-scheme: dark)').matches"}));
    let r = d.wait("the page's color scheme", |e| {
        e["ev"] == "evalResult" && e["token"] == 5
    });
    assert_eq!(r["result"], "true", "{r}");
    // The server saw the app's credentials.
    let sent: Vec<(String, String)> = requests.try_iter().collect();
    let good = format!("Basic {}", base64(format!("{USER}:{PASSWORD}").as_bytes()));
    assert!(
        sent.iter().any(|(p, a)| p == "/basic" && *a == good),
        "{sent:?}"
    );

    d.send(json!({"op": "destroy", "id": 1}));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn base64_of_credentials() {
    assert_eq!(base64(b"user:pass"), "dXNlcjpwYXNz");
    assert_eq!(base64(b"a"), "YQ==");
    assert_eq!(base64(b"ab"), "YWI=");
}
