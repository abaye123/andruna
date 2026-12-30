//! What an app loads when it is asked about a navigation
//! (`shouldOverrideUrlLoading`), on the real WebView2 runtime. The app's
//! answer comes at once, before WebView2 has ended the navigation it was
//! asked about.
//!
//! The view's window stays a top-level window (no compositor here).

use serde_json::json;

mod common;
use common::{Request, Server, View};

fn serve(r: &Request) -> (&'static str, String, String) {
    let path = r.path.as_str();
    if let Some(n) = path.strip_prefix("/start") {
        return (
            "302 Found",
            format!("Location: /landed{n}\r\n"),
            String::new(),
        );
    }
    (
        "200 OK",
        String::new(),
        format!("<!doctype html><title>{path}</title><a id=a href='/link'>x</a>"),
    )
}

#[test]
fn what_the_app_loads_when_asked_is_loaded() {
    let s = Server::start(serve);
    let mut v = View::create("override");
    v.send(json!({"op": "override", "id": 1, "ask": true}));
    let at = |p: &str| format!("{}{p}", s.origin);

    // A redirect the app lets pass: the sign-in page of many services.
    // Several times, as the page's process and connection warm up.
    for i in 0..5 {
        v.send(json!({"op": "load", "id": 1, "url": at(&format!("/start{i}"))}));
        let o = v.wait("override", |e| e["ev"] == "override");
        assert_eq!(o["redirect"], true, "{o}");
        v.send(json!({"op": "navigate", "id": 1, "url": o["url"]}));
        v.finished(&at(&format!("/landed{i}")));
        assert_eq!(v.eval("document.title"), json!(format!("/landed{i}")));
    }

    // A link, for which the app loads another page itself
    // (`view.loadUrl(...); return true;`); its last load counts.
    for i in 0..5 {
        v.eval("document.getElementById('a').click()");
        let o = v.wait("override", |e| e["ev"] == "override");
        assert_eq!(o["url"], at("/link"));
        v.send(json!({"op": "load", "id": 1, "url": at(&format!("/first{i}"))}));
        v.send(json!({"op": "load", "id": 1, "url": at(&format!("/own{i}"))}));
        v.finished(&at(&format!("/own{i}")));
        assert_eq!(v.eval("document.title"), json!(format!("/own{i}")));
    }

    // The app takes the link and loads nothing: the page stays, and a later
    // load is not held back.
    v.eval("document.getElementById('a').click()");
    v.wait("override", |e| e["ev"] == "override");
    assert_eq!(v.eval("document.title"), json!("/own4"));
    v.load(&at("/later"));

    // Loads given up before they start.
    v.eval("document.getElementById('a').click()");
    v.wait("override", |e| e["ev"] == "override");
    v.send(json!({"op": "load", "id": 1, "url": at("/stopped")}));
    v.send(json!({"op": "stop", "id": 1}));
    v.load(&at("/after"));
    // None of it was an error, or the end of a page that was not loaded.
    v.wait_for(std::time::Duration::from_millis(1500), |_| false);
    let wrong: Vec<_> = v
        .seen
        .iter()
        .filter(|e| e["ev"] == "error" || (e["ev"] == "pageFinished" && e["url"] == at("/link")))
        .collect();
    assert!(wrong.is_empty(), "{wrong:?}");
}
