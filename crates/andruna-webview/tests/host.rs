//! The host on the real WebView2 runtime, driven as the Java provider
//! drives it: a view loads an app document with a script, a stylesheet
//! from the app's assets and a JavaScript interface; the test answers
//! the resource and interface requests as `HostBridge`'s Java side does
//! and checks the events (page started and finished, title, console,
//! interface call, evaluation result, history, cookies, an error page).
//!
//! The view's window stays a top-level window (no compositor here).

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use andruna_webview::progress::{self, Progress};
use andruna_webview::proto::{self, Bounds, Command, Settings};
use andruna_webview::{Config, Host, Parent, configure};
use serde_json::Value;

const PAGE: &str = r#"<!doctype html><html><head><title>Andruna page</title>
<link rel="stylesheet" href="style.css"></head>
<body><h1 id="h">Hello</h1>
<script>
console.log("ready", 42);
document.getElementById("h").textContent = Android.greet("WebView", 2);
</script></body></html>"#;

/// What the process's observer heard (one observer per process).
static STEPS: Mutex<Vec<Progress>> = Mutex::new(Vec::new());

fn steps() -> Vec<Progress> {
    std::mem::take(&mut *STEPS.lock().unwrap())
}

struct Driver {
    host: &'static Host,
    seen: VecDeque<Value>,
    resources: Vec<String>,
    calls: Vec<(String, String, String)>,
}

impl Driver {
    fn send(&self, json: &str, data: &[u8]) {
        let c = proto::parse(json.as_bytes()).unwrap();
        self.host.send(c, data.to_vec());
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
            eprintln!("event {e}");
            match e["ev"].as_str().unwrap_or("") {
                "resource" => {
                    let path = e["path"].as_str().unwrap().to_string();
                    let (status, mime, body): (u16, &str, &[u8]) = match path.as_str() {
                        "/android_asset/index.html" => (200, "text/html", PAGE.as_bytes()),
                        "/android_asset/style.css" => {
                            (200, "text/css", b"h1 { color: rgb(1, 2, 3); }")
                        }
                        _ => (404, "text/plain", b""),
                    };
                    self.resources.push(path);
                    let c = serde_json::json!({"op": "resource", "token": e["token"],
                        "status": status, "mime": mime, "cors": true});
                    self.send(&c.to_string(), body);
                }
                "jsCall" => {
                    let args = e["args"].as_str().unwrap().to_string();
                    let a: Vec<Value> = serde_json::from_str(&args).unwrap();
                    let result = format!(
                        "{{\"value\":{}}}",
                        Value::String(format!("{} x{}", a[0].as_str().unwrap(), a[1]))
                    );
                    self.calls.push((
                        e["object"].as_str().unwrap().into(),
                        e["method"].as_str().unwrap().into(),
                        args,
                    ));
                    self.host.send(
                        Command::JsReply {
                            token: e["token"].as_u64().unwrap(),
                            result,
                        },
                        Vec::new(),
                    );
                }
                _ => {}
            }
            if f(&e) {
                return e;
            }
            self.seen.push_back(e);
        }
        panic!("no {what} within 60 s; seen {:?}", self.seen);
    }
}

#[test]
fn a_view_loads_an_app_document_with_scripts_assets_and_an_interface() {
    let root = std::env::temp_dir().join(format!("andruna-webview-host-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    assert!(configure(Config {
        user_data: root.join("app_webview"),
        parent: Parent::None,
    }));
    assert!(progress::observe(Box::new(|p| {
        STEPS.lock().unwrap().push(p)
    })));
    let mut d = Driver {
        host: Host::get(),
        seen: VecDeque::new(),
        resources: Vec::new(),
        calls: Vec::new(),
    };
    let settings = Settings {
        javascript: true,
        user_agent: Some("AndrunaTest/1.0".into()),
        scale: 1.0,
        ..Default::default()
    };
    d.host.send(
        Command::Create {
            id: 1,
            bounds: Bounds {
                x: 50,
                y: 50,
                width: 480,
                height: 360,
                visible: true,
                clip: None,
                main: true,
                holes: Vec::new(),
            },
            settings,
            language: Some("he-IL".into()),
        },
        Vec::new(),
    );
    d.send(
        r#"{"op":"addInterface","id":1,"name":"Android","methods":["greet"]}"#,
        b"",
    );
    d.send(r#"{"op":"override","id":1,"ask":true}"#, b"");
    d.send(
        r#"{"op":"load","id":1,"url":"file:///android_asset/index.html"}"#,
        b"",
    );
    let created = d.wait("created", |e| e["ev"] == "created");
    assert_eq!(created["ok"], true, "{created}");
    d.wait("pageStarted", |e| {
        e["ev"] == "pageStarted" && e["url"] == "file:///android_asset/index.html"
    });
    d.wait("title", |e| {
        e["ev"] == "title" && e["title"] == "Andruna page"
    });
    let c = d.wait("console", |e| {
        e["ev"] == "console" && e["message"] == "ready 42"
    });
    assert_eq!(c["level"], "LOG");
    assert_eq!(c["source"], "file:///android_asset/index.html");
    d.wait("pageFinished", |e| {
        e["ev"] == "pageFinished" && e["url"] == "file:///android_asset/index.html"
    });
    assert!(
        d.resources
            .contains(&"/android_asset/style.css".to_string())
    );
    // A program outside the app hears the same without any address.
    let s = steps();
    for p in [Progress::Shown, Progress::Requested, Progress::Loaded(200)] {
        assert!(s.contains(&p), "{p:?} not in {s:?}");
    }
    assert_eq!(d.calls.len(), 1);
    assert_eq!(d.calls[0].0, "Android");
    assert_eq!(d.calls[0].1, "greet");
    assert_eq!(d.calls[0].2, r#"["WebView",2]"#);

    // The interface's answer reached the page; the asset's style applied;
    // the user agent is the app's.
    d.send(
        r#"{"op":"eval","id":1,"token":7,"script":"[document.getElementById('h').textContent, getComputedStyle(document.getElementById('h')).color, navigator.userAgent, location.protocol]"}"#,
        b"",
    );
    let r = d.wait("evalResult", |e| e["ev"] == "evalResult" && e["token"] == 7);
    let v: Value = serde_json::from_str(r["result"].as_str().unwrap()).unwrap();
    assert_eq!(v[0], "WebView x2");
    assert_eq!(v[1], "rgb(1, 2, 3)");
    assert_eq!(v[2], "AndrunaTest/1.0");
    assert_eq!(v[3], "https:");

    // An uncaught exception is a console error.
    d.send(
        r#"{"op":"eval","id":1,"token":8,"script":"setTimeout(function(){ undefinedFunction(); }, 0); 1"}"#,
        b"",
    );
    let e = d.wait("console error", |e| {
        e["ev"] == "console" && e["level"] == "ERROR"
    });
    assert!(
        e["message"]
            .as_str()
            .unwrap()
            .contains("undefinedFunction is not defined"),
        "{e}"
    );

    // A link the page follows is offered to shouldOverrideUrlLoading
    // first; the answer `navigate` loads it.
    d.send(
        r#"{"op":"eval","id":1,"token":9,"script":"location.href = 'second.html'; 1"}"#,
        b"",
    );
    let o = d.wait("override", |e| e["ev"] == "override");
    assert_eq!(o["url"], "file:///android_asset/second.html");
    d.send(
        r#"{"op":"navigate","id":1,"url":"file:///android_asset/second.html"}"#,
        b"",
    );
    d.wait("pageStarted second", |e| {
        e["ev"] == "pageStarted" && e["url"] == "file:///android_asset/second.html"
    });
    // second.html is missing: a 404 is still a finished page (Android
    // reports HTTP errors separately), with history to go back to.
    d.wait("pageFinished second", |e| {
        e["ev"] == "pageFinished" && e["url"] == "file:///android_asset/second.html"
    });
    let h = d.wait("httpError", |e| e["ev"] == "httpError");
    assert_eq!(h["status"], 404);
    assert_eq!(h["url"], "file:///android_asset/second.html");
    d.wait("history", |e| e["ev"] == "history" && e["back"] == true);
    d.send(r#"{"op":"back","id":1}"#, b"");
    d.wait("back to the first page", |e| {
        e["ev"] == "pageFinished" && e["url"] == "file:///android_asset/index.html"
    });

    // loadDataWithBaseURL: the document is served as the base URL.
    d.send(
        r#"{"op":"loadData","id":1,"baseUrl":"https://example.invalid/app/","mime":"text/html"}"#,
        b"<title>data doc</title><p>data",
    );
    d.wait("data title", |e| {
        e["ev"] == "title" && e["title"] == "data doc"
    });
    d.wait("data finished", |e| {
        e["ev"] == "pageFinished" && e["url"] == "https://example.invalid/app/"
    });

    // Cookies.
    steps();
    d.send(
        r#"{"op":"cookieSet","token":20,"url":"https://example.invalid/","value":"k=v1; path=/"}"#,
        b"",
    );
    let s = d.wait("cookie set", |e| {
        e["ev"] == "cookieDone" && e["token"] == 20
    });
    assert_eq!(s["ok"], true);
    d.send(
        r#"{"op":"cookieGet","token":21,"url":"https://example.invalid/x"}"#,
        b"",
    );
    let g = d.wait("cookie get", |e| {
        e["ev"] == "cookieDone" && e["token"] == 21
    });
    assert_eq!(g["value"], "k=v1");
    d.send(
        r#"{"op":"cookieRemove","token":22,"sessionOnly":false}"#,
        b"",
    );
    d.wait("cookie remove", |e| {
        e["ev"] == "cookieDone" && e["token"] == 22
    });
    d.send(
        r#"{"op":"cookieGet","token":23,"url":"https://example.invalid/x"}"#,
        b"",
    );
    let g = d.wait("cookie gone", |e| {
        e["ev"] == "cookieDone" && e["token"] == 23
    });
    assert!(g["value"].is_null(), "{g}");
    assert_eq!(
        steps(),
        [
            Progress::CookiesRead,
            Progress::CookiesClearing,
            Progress::CookiesCleared,
            Progress::CookiesRead,
        ]
    );

    // A host that does not resolve: an error, then the finished page.
    d.send(
        r#"{"op":"load","id":1,"url":"https://no-such-host.andruna.invalid/"}"#,
        b"",
    );
    let err = d.wait("error", |e| e["ev"] == "error");
    assert_eq!(err["code"], -2, "{err}");
    let s = steps();
    assert!(
        matches!(s[..], [Progress::Requested, Progress::NotLoaded(e)] if e != 0),
        "{s:?}"
    );

    d.send(r#"{"op":"destroy","id":1}"#, b"");
    let _ = std::fs::remove_dir_all(&root);
}
