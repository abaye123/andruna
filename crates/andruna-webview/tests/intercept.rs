//! `shouldInterceptRequest` on the real WebView2 runtime, driven as the
//! Java provider drives it: answers go through [`andruna_webview::jni::call`]
//! (the natives' own path), large bodies in chunks.
//!
//! A page at `https://localhost/` that the "app" serves (as hybrid app
//! frameworks serve their bundled files) loads a stylesheet and a script,
//! fetches generated responses (custom headers, a reason phrase, a 404, a
//! POST with a request header, a 3 MB body) and uses the origin's cookies,
//! storage and a service worker; nothing reaches the PC's port 443. A page
//! at `https://appassets.androidplatform.net/` is served the same way.
//! Requests the app does not answer load from the network as before. Last,
//! the cost of offering every request is measured on a page with 50
//! subresources from a local HTTP server.
//!
//! The view's window stays a top-level window (no compositor here).

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use andruna_webview::proto::{Bounds, Command, Settings};
use andruna_webview::{Config, Host, Parent, configure, jni};
use serde_json::{Value, json};

const LOCAL_PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8">
<title>Local</title><link rel="stylesheet" href="/style.css"></head>
<body><h1 id="h">waiting</h1><script src="/app.js"></script></body></html>"#;

const APP_JS: &str = r#"
(async function () {
  var r = {};
  try {
    r.h = document.getElementById('h').textContent;
    r.color = getComputedStyle(document.getElementById('h')).color;
    r.secure = window.isSecureContext;
    r.origin = location.origin;
    var f = await fetch('/api/data');
    r.fetchStatus = f.status;
    r.fetchText = f.statusText;
    r.fetchHeader = f.headers.get('X-Andruna');
    r.fetchType = f.headers.get('Content-Type');
    r.fetchBody = await f.json();
    r.xhr = await new Promise(function (ok) {
      var x = new XMLHttpRequest();
      x.open('GET', '/missing');
      x.onloadend = function () { ok(x.status + ' ' + x.responseText); };
      x.send();
    });
    var p = await fetch('/api/echo', {method: 'POST', headers: {'X-Req': 'r1'}, body: 'payload'});
    r.post = p.status;
    var big = await (await fetch('/big.bin')).arrayBuffer();
    var b = new Uint8Array(big);
    r.big = b.length + ' ' + b[0] + ' ' + b[b.length - 1];
    document.cookie = 'k=v1; Secure; SameSite=Strict';
    r.cookie = document.cookie;
    localStorage.setItem('ls', 'v2');
    r.storage = localStorage.getItem('ls');
    var reg = await navigator.serviceWorker.register('/sw.js');
    await navigator.serviceWorker.ready;
    r.sw = reg.scope;
  } catch (e) {
    r.error = String(e);
  }
  console.log('R ' + JSON.stringify(r));
})();
"#;

const SW_JS: &str = r#"
self.addEventListener('install', function (e) {
  e.waitUntil(fetch('/sw-probe').then(function (r) { return r.text(); }));
  self.skipWaiting();
});
"#;

const ASSETS_PAGE: &str = r#"<!doctype html><html><head><title>Assets</title></head>
<body><script>fetch('/assets/data.txt').then(function (r) { return r.text(); })
.then(function (t) { console.log('A ' + t + ' ' + location.origin); });</script></body></html>"#;

/// The body of `/big.bin`: 3 MB, more than the host buffers at once.
const BIG: usize = 3 << 20;

/// The bench page's subresources.
const BENCH_RESOURCES: usize = 50;

fn bench_page(run: usize) -> String {
    let mut s = String::from("<!doctype html><html><head><title>Bench</title>");
    for i in 0..BENCH_RESOURCES / 2 {
        s.push_str(&format!(
            "<link rel=\"stylesheet\" href=\"/r/{i}.css?run={run}\">"
        ));
    }
    s.push_str("</head><body>");
    for i in BENCH_RESOURCES / 2..BENCH_RESOURCES {
        s.push_str(&format!("<script src=\"/r/{i}.js?run={run}\"></script>"));
    }
    s.push_str("</body></html>");
    s
}

fn bench_body(path: &str) -> (&'static str, String) {
    if path.ends_with(".css") {
        ("text/css", format!("/* {path} */ .x{{color:red}}\n"))
    } else {
        (
            "text/javascript",
            format!("window.n = (window.n || 0) + 1; // {path}\n"),
        )
    }
}

/// A small HTTP/1.1 server on the loopback with keep-alive: the bench page
/// and its subresources, never cached.
fn http_server() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            std::thread::spawn(move || serve_http(s));
        }
    });
    port
}

fn serve_http(s: TcpStream) {
    let mut r = BufReader::new(s.try_clone().unwrap());
    let mut w = s;
    loop {
        let mut line = String::new();
        if r.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let path = line.split(' ').nth(1).unwrap_or("/").to_string();
        loop {
            let mut h = String::new();
            if r.read_line(&mut h).unwrap_or(0) == 0 {
                return;
            }
            if h == "\r\n" {
                break;
            }
        }
        let p = path.split('?').next().unwrap_or("/");
        let (mime, body) = if p.starts_with("/r/") {
            bench_body(p)
        } else if p.starts_with("/bench") {
            let run = path
                .split("run=")
                .nth(1)
                .and_then(|x| x.parse().ok())
                .unwrap_or(0);
            ("text/html", bench_page(run))
        } else {
            ("text/html", "<title>Plain</title><p>plain".into())
        };
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\n\
             Cache-Control: no-store\r\nConnection: keep-alive\r\n\r\n",
            body.len()
        );
        if w.write_all(head.as_bytes()).is_err() || w.write_all(body.as_bytes()).is_err() {
            return;
        }
    }
}

/// Counts connections to the PC's port 443 on the loopback (IPv4 and
/// IPv6); `None` when the port cannot be watched (in use).
fn watch_443() -> Option<Arc<AtomicUsize>> {
    let n = Arc::new(AtomicUsize::new(0));
    let mut any = false;
    for addr in ["127.0.0.1:443", "[::1]:443"] {
        match TcpListener::bind(addr) {
            Ok(l) => {
                any = true;
                let n = n.clone();
                std::thread::spawn(move || {
                    for s in l.incoming() {
                        if s.is_ok() {
                            n.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                });
            }
            Err(e) => eprintln!("port 443 on {addr} not watched: {e}"),
        }
    }
    any.then_some(n)
}

/// How the "app" answers.
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    /// Serves https://localhost/ and the app assets host, passes the rest.
    Serve,
    /// Passes every request (shouldInterceptRequest returns null).
    PassAll,
}

struct Driver {
    host: &'static Host,
    seen: VecDeque<Value>,
    offered: Arc<Mutex<Vec<Value>>>,
    mode: Mode,
}

fn call(c: Value, data: Vec<u8>) -> Option<Value> {
    jni::call(c.to_string().as_bytes(), data).map(|r| serde_json::from_slice(&r).unwrap())
}

fn answer(
    token: &Value,
    status: u16,
    reason: Option<&str>,
    mime: &str,
    headers: Value,
    body: &[u8],
) {
    let mut c = json!({"op": "resource", "token": token, "status": status, "mime": mime,
                       "encoding": "utf-8", "headers": headers});
    if let Some(r) = reason {
        c["reason"] = json!(r);
    }
    assert_eq!(call(c, body.to_vec()), None);
}

/// Streams a body in 128 KB chunks, as `Responses.send` does.
fn answer_streamed(token: u64, mime: &str, body: Vec<u8>) {
    const CHUNK: usize = 128 * 1024;
    let first = body[..CHUNK].to_vec();
    let c = json!({"op": "resource", "token": token, "status": 200, "mime": mime, "more": true});
    assert_eq!(call(c, first), None);
    let mut at = CHUNK;
    while at < body.len() {
        let end = (at + CHUNK).min(body.len());
        let last = end == body.len();
        let r = call(
            json!({"op": "resourceData", "token": token, "end": last}),
            body[at..end].to_vec(),
        );
        assert_eq!(r, None, "WebView2 stopped reading the body");
        at = end;
    }
}

fn pass(token: &Value) {
    assert_eq!(
        call(
            json!({"op": "resource", "token": token, "pass": true}),
            Vec::new()
        ),
        None
    );
}

impl Driver {
    fn send(&self, c: Value) {
        assert_eq!(call(c, Vec::new()), None);
    }

    fn serve(&self, e: &Value) {
        let token = &e["token"];
        let url = e["url"].as_str().unwrap_or("");
        let (origin, path) = match url
            .find("://")
            .and_then(|i| url[i + 3..].find('/').map(|j| i + 3 + j))
        {
            Some(i) => (&url[..i], &url[i..]),
            None => (url, "/"),
        };
        let path = path.split(['?', '#']).next().unwrap_or("/");
        if self.mode == Mode::PassAll {
            return pass(token);
        }
        let no_headers = json!([]);
        match (origin, path) {
            ("https://localhost", "/") => answer(
                token,
                200,
                None,
                "text/html",
                no_headers,
                LOCAL_PAGE.as_bytes(),
            ),
            ("https://localhost", "/style.css") => answer(
                token,
                200,
                None,
                "text/css",
                no_headers,
                b"h1 { color: rgb(4, 5, 6); }",
            ),
            ("https://localhost", "/app.js") => answer(
                token,
                200,
                None,
                "text/javascript",
                no_headers,
                format!("document.getElementById('h').textContent = 'served';{APP_JS}").as_bytes(),
            ),
            ("https://localhost", "/api/data") => answer(
                token,
                200,
                Some("Fine"),
                "application/json",
                json!([["X-Andruna", "generated"], ["Cache-Control", "no-store"]]),
                br#"{"n":42}"#,
            ),
            ("https://localhost", "/api/echo") => {
                answer(token, 201, None, "text/plain", no_headers, b"created")
            }
            ("https://localhost", "/missing") => {
                answer(token, 404, None, "text/plain", no_headers, b"nothing here")
            }
            ("https://localhost", "/big.bin") => {
                let t = token.as_u64().unwrap();
                let mut body = vec![7u8; BIG];
                body[0] = 1;
                body[BIG - 1] = 9;
                // On its own thread, as the provider's IO threads stream.
                std::thread::spawn(move || answer_streamed(t, "application/octet-stream", body));
            }
            // Without a status, as WebResourceResponse(mime, encoding, data).
            ("https://localhost", "/sw.js") => answer(
                token,
                0,
                None,
                "text/javascript",
                no_headers,
                SW_JS.as_bytes(),
            ),
            ("https://localhost", "/sw-probe") => {
                answer(token, 200, None, "text/plain", no_headers, b"probe")
            }
            ("https://localhost", p) if p.starts_with("/bench/r/") => {
                let (mime, body) = bench_body(p);
                answer(token, 200, None, mime, no_headers, body.as_bytes())
            }
            ("https://localhost", "/bench/") => {
                let run = url
                    .split("run=")
                    .nth(1)
                    .and_then(|x| x.parse().ok())
                    .unwrap_or(0);
                let page = bench_page(run).replace("\"/r/", "\"/bench/r/");
                answer(token, 200, None, "text/html", no_headers, page.as_bytes())
            }
            ("https://appassets.androidplatform.net", "/assets/page.html") => answer(
                token,
                200,
                None,
                "text/html",
                no_headers,
                ASSETS_PAGE.as_bytes(),
            ),
            ("https://appassets.androidplatform.net", "/assets/data.txt") => {
                answer(token, 200, None, "text/plain", no_headers, b"asset-data")
            }
            ("https://localhost", _) | ("https://appassets.androidplatform.net", _) => {
                answer(token, 404, None, "text/plain", no_headers, b"")
            }
            _ => pass(token),
        }
    }

    /// Answers requests as the Java side would, until an event matches.
    fn wait(&mut self, what: &str, f: impl Fn(&Value) -> bool) -> Value {
        if let Some(i) = self.seen.iter().position(&f) {
            return self.seen.remove(i).unwrap();
        }
        let end = Instant::now() + Duration::from_secs(60);
        while Instant::now() < end {
            let Some(e) = self.host.next_event(Duration::from_millis(200)) else {
                continue;
            };
            if e["ev"] == "resource" {
                self.offered.lock().unwrap().push(e.clone());
                self.serve(&e);
                continue;
            }
            if f(&e) {
                return e;
            }
            self.seen.push_back(e);
        }
        panic!("no {what} within 60 s; seen {:?}", self.seen);
    }

    fn offered(&self, url: &str) -> Vec<Value> {
        self.offered
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e["url"] == url)
            .cloned()
            .collect()
    }

    /// Loads `url` and waits for its page to finish; the time from the
    /// command to the finished page.
    fn load(&mut self, url: &str) -> Duration {
        self.seen.clear();
        let t = Instant::now();
        self.send(json!({"op": "load", "id": 1, "url": url}));
        self.wait(&format!("pageFinished {url}"), |e| {
            e["ev"] == "pageFinished" && e["url"] == url
        });
        t.elapsed()
    }
}

fn median(mut v: Vec<Duration>) -> Duration {
    v.sort();
    v[v.len() / 2]
}

#[test]
fn requests_are_offered_to_the_app_and_its_responses_served() {
    let root = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("andruna-webview-intercept-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    assert!(configure(Config {
        user_data: root.join("app_webview"),
        suffixes: true,
        parent: Parent::None,
        proxy: Default::default(),
    }));
    let port443 = watch_443();
    let http = http_server();
    let mut d = Driver {
        host: Host::get(),
        seen: VecDeque::new(),
        offered: Arc::new(Mutex::new(Vec::new())),
        mode: Mode::Serve,
    };
    d.host.send(
        Command::Create {
            id: 1,
            bounds: Bounds {
                x: 60,
                y: 60,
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
    // Before anything loads, as setWebViewClient comes before loadUrl.
    d.send(json!({"op": "intercept", "id": 1, "on": true}));
    let created = d.wait("created", |e| e["ev"] == "created");
    assert_eq!(created["ok"], true, "{created}");

    // The app's origin: the document, its stylesheet and script, fetches.
    d.load("https://localhost/");
    let r = d.wait("the page's results", |e| {
        e["ev"] == "console" && e["message"].as_str().unwrap_or("").starts_with("R ")
    });
    let r: Value = serde_json::from_str(&r["message"].as_str().unwrap()[2..]).unwrap();
    eprintln!("page results: {r}");
    assert!(r["error"].is_null(), "{r}");
    assert_eq!(r["h"], "served");
    assert_eq!(r["color"], "rgb(4, 5, 6)");
    assert_eq!(r["secure"], true, "https://localhost is a secure origin");
    assert_eq!(r["origin"], "https://localhost");
    assert_eq!(r["fetchStatus"], 200);
    assert_eq!(r["fetchText"], "Fine");
    assert_eq!(r["fetchHeader"], "generated");
    assert_eq!(r["fetchType"], "application/json; charset=utf-8");
    assert_eq!(r["fetchBody"]["n"], 42);
    assert_eq!(r["xhr"], "404 nothing here");
    assert_eq!(r["post"], 201);
    assert_eq!(r["big"], format!("{BIG} 1 9"));
    assert_eq!(r["cookie"], "k=v1");
    assert_eq!(r["storage"], "v2");
    assert_eq!(r["sw"], "https://localhost/");

    // What the app was told about the requests.
    let doc = d.offered("https://localhost/");
    assert_eq!(doc.len(), 1, "{doc:?}");
    assert_eq!(doc[0]["mainFrame"], true, "{}", doc[0]);
    assert_eq!(doc[0]["method"], "GET");
    assert_eq!(doc[0]["worker"], false);
    assert!(
        doc[0]["headers"].as_object().is_some_and(|h| !h.is_empty()),
        "the document's request headers: {}",
        doc[0]
    );
    let css = d.offered("https://localhost/style.css");
    assert_eq!(css[0]["mainFrame"], false);
    let post = d.offered("https://localhost/api/echo");
    assert_eq!(post[0]["method"], "POST");
    assert_eq!(post[0]["headers"]["X-Req"], "r1", "{}", post[0]);
    // A service worker's own request is marked as one (its client is asked).
    let probe = d.offered("https://localhost/sw-probe");
    assert!(!probe.is_empty(), "the service worker's fetch was offered");
    assert_eq!(probe[0]["worker"], true, "{}", probe[0]);

    // androidx's asset loader host.
    d.load("https://appassets.androidplatform.net/assets/page.html");
    let a = d.wait("the asset page's fetch", |e| {
        e["ev"] == "console" && e["message"].as_str().unwrap_or("").starts_with("A ")
    });
    assert_eq!(
        a["message"],
        "A asset-data https://appassets.androidplatform.net"
    );

    // A request the app does not answer loads from the network.
    let plain = format!("http://127.0.0.1:{http}/plain");
    d.load(&plain);
    d.send(json!({"op": "eval", "id": 1, "token": 31, "script": "document.title"}));
    let t = d.wait("title", |e| e["ev"] == "evalResult" && e["token"] == 31);
    assert_eq!(t["result"], "\"Plain\"");
    assert_eq!(d.offered(&plain).len(), 1, "offered first, then loaded");
    // A real https site, when this machine is online.
    d.send(json!({"op": "load", "id": 1, "url": "https://example.com/"}));
    let done = d.wait("example.com", |e| {
        (e["ev"] == "pageFinished" && e["url"] == "https://example.com/") || e["ev"] == "error"
    });
    if done["ev"] == "error" {
        eprintln!("https://example.com/ not reached (offline?): {done}");
    } else {
        d.send(json!({"op": "eval", "id": 1, "token": 32, "script": "document.title"}));
        let t = d.wait("title", |e| e["ev"] == "evalResult" && e["token"] == 32);
        assert_eq!(t["result"], "\"Example Domain\"");
    }

    match &port443 {
        Some(n) => assert_eq!(
            n.load(Ordering::SeqCst),
            0,
            "nothing connected to the PC's port 443"
        ),
        None => eprintln!("port 443 was not watched"),
    }

    // The cost: a page with 50 subresources from the loopback server,
    // with the view's requests offered to the app (which passes them all)
    // and without; then the same page served by the app.
    let rounds = 10;
    let (mut off, mut on, mut served) = (Vec::new(), Vec::new(), Vec::new());
    let bench = |i: usize| format!("http://127.0.0.1:{http}/bench?run={i}");
    // Warm up the server's origin (its renderer process and connections).
    d.send(json!({"op": "intercept", "id": 1, "on": false}));
    d.load(&bench(1000));
    for i in 0..rounds * 2 {
        // In turn: off then on, on then off.
        let offered = (i % 2 == 0) == (i / 2 % 2 == 0);
        d.send(json!({"op": "intercept", "id": 1, "on": offered}));
        d.mode = Mode::PassAll;
        let t = d.load(&bench(i));
        if offered { on.push(t) } else { off.push(t) }
    }
    d.send(json!({"op": "intercept", "id": 1, "on": true}));
    d.mode = Mode::Serve;
    d.load("https://localhost/bench/?run=1000");
    for i in 0..rounds {
        served.push(d.load(&format!("https://localhost/bench/?run={i}")));
    }
    d.send(json!({"op": "eval", "id": 1, "token": 33, "script": "window.n"}));
    let n = d.wait("scripts ran", |e| {
        e["ev"] == "evalResult" && e["token"] == 33
    });
    assert_eq!(n["result"], json!((BENCH_RESOURCES / 2).to_string()));
    let (off_m, on_m, served_m) = (
        median(off.clone()),
        median(on.clone()),
        median(served.clone()),
    );
    eprintln!(
        "bench ({BENCH_RESOURCES} subresources, median of {rounds}): not offered {off_m:?}, \
         offered and passed {on_m:?} (+{:?}), served by the app {served_m:?}",
        on_m.saturating_sub(off_m)
    );
    eprintln!("bench samples: off {off:?}; offered {on:?}; served {served:?}");

    d.send(json!({"op": "destroy", "id": 1}));
    let _ = std::fs::remove_dir_all(&root);
}
