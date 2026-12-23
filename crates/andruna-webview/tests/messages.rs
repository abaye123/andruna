//! `postUrl`, `postWebMessage` and the page's side of `WebMessagePort` on
//! the real WebView2 runtime (ADR 0117), against two servers on the
//! loopback (two origins).
//!
//! The view's window stays a top-level window (no compositor here).

use std::time::Duration;

use serde_json::{Value, json};

mod common;
use common::{Request, Server, View, call};

/// Reports every message it gets, and answers on the port it gets.
const PAGE: &str = r#"<!doctype html><title>Page</title><script>
window.got = [];
// What pages do to the names the host could use.
window.chrome = {};
onmessage = function (e) {
  got.push(e.data);
  console.log('M ' + JSON.stringify([e.data, e.origin, e.source === null, e.ports.length]));
  if (!e.ports.length) return;
  window.port = e.ports[0];
  port.onmessage = function (m) {
    got.push(m.data);
    if (m.data === 'channel') {
      var c = new MessageChannel();
      c.port1.onmessage = function (x) { c.port1.postMessage('page heard ' + x.data); };
      port.postMessage('take', [c.port2]);
    } else if (m.ports.length) {
      m.ports[0].postMessage('through the new port');
    } else if (m.data === 'object') {
      port.postMessage({not: 'a string'});
      port.postMessage('after the object');
    } else {
      port.postMessage('echo ' + m.data);
    }
  };
};
</script>"#;

fn serve(r: &Request) -> (&'static str, String, String) {
    match r.path.as_str() {
        "/see-other" => ("302 Found", "Location: /landed\r\n".into(), String::new()),
        "/again" => (
            "307 Temporary Redirect",
            "Location: /kept\r\n".into(),
            String::new(),
        ),
        "/slow" => {
            std::thread::sleep(Duration::from_millis(400));
            ("200 OK", String::new(), PAGE.into())
        }
        "/private" | "/private?page" if r.authorization.is_none() => (
            "401 Unauthorized",
            "WWW-Authenticate: Basic realm=\"ports\"\r\n".into(),
            String::new(),
        ),
        "/form" => (
            "200 OK",
            String::new(),
            "<form id=f method=post action=/submit><input name=a value='1 2'></form>".into(),
        ),
        _ => ("200 OK", String::new(), PAGE.into()),
    }
}

fn post(origin: &str, text: &str, ports: &[&str]) {
    call(
        json!({"op": "postMessage", "id": 1, "origin": origin, "ports": ports}),
        json!(text).to_string().as_bytes(),
    );
}

fn to_port(port: &str, text: &str, ports: &[&str]) {
    call(
        json!({"op": "portMessage", "id": 1, "port": port, "ports": ports}),
        json!(text).to_string().as_bytes(),
    );
}

fn from_port(v: &mut View, port: &str) -> Value {
    let mut e = v.wait(&format!("a message on {port}"), |e| {
        e["ev"] == "portMessage" && e["port"] == port
    });
    // The data is JSON text.
    if let Some(d) = e["data"].as_str() {
        e["data"] = serde_json::from_str(d).unwrap();
    }
    e
}

#[test]
fn messages_reach_only_their_page_and_post_sends_its_body() {
    let a = Server::start(serve);
    let b = Server::start(serve);
    let mut v = View::create("messages");

    // --- postUrl ---
    let form = b"a=1&b=%D7%A9&raw=\x00\xff".to_vec();
    let url = format!("{}/post", a.origin);
    call(json!({"op": "post", "id": 1, "url": url}), &form);
    v.finished(&url);
    let r = a.seen("/post");
    assert_eq!(r.len(), 1, "{r:?}");
    assert_eq!(r[0].method, "POST");
    assert_eq!(r[0].body, form);
    assert_eq!(
        r[0].content_type.as_deref(),
        Some("application/x-www-form-urlencoded")
    );
    // An empty body, and one larger than a stream's buffers.
    for (path, size) in [("/empty", 0usize), ("/large", 3 << 20)] {
        let url = format!("{}{path}", a.origin);
        let body = vec![b'x'; size];
        call(json!({"op": "post", "id": 1, "url": url}), &body);
        v.finished(&url);
        let r = a.seen(path);
        assert_eq!((r.len(), r[0].method.as_str()), (1, "POST"));
        assert!(r[0].body == body, "{path}: {} bytes", r[0].body.len());
    }
    // With a client that overrides shouldInterceptRequest and lets the
    // request pass, the body arrives as well.
    v.send(json!({"op": "intercept", "id": 1, "on": true}));
    let url = format!("{}/offered", a.origin);
    call(json!({"op": "post", "id": 1, "url": url}), &form);
    let e = v.wait("resource", |e| e["ev"] == "resource" && e["url"] == url);
    assert_eq!(e["method"], "POST", "{e}");
    v.send(json!({"op": "resource", "token": e["token"], "pass": true}));
    v.finished(&url);
    assert_eq!(a.seen("/offered")[0].body, form);
    v.send(json!({"op": "intercept", "id": 1, "on": false}));
    // A redirect that keeps the method keeps the body.
    let url = format!("{}/again", a.origin);
    call(json!({"op": "post", "id": 1, "url": url}), &form);
    v.finished(&format!("{}/kept", a.origin));
    let r = a.seen("/kept");
    assert_eq!((r[0].method.as_str(), &r[0].body), ("POST", &form));
    // With a client that overrides shouldOverrideUrlLoading: a redirect to
    // a GET is offered, a page's own POST is not (it would lose its body).
    v.send(json!({"op": "override", "id": 1, "ask": true}));
    let url = format!("{}/see-other", a.origin);
    call(json!({"op": "post", "id": 1, "url": url}), &form);
    let o = v.wait("override", |e| e["ev"] == "override");
    assert_eq!(o["url"], format!("{}/landed", a.origin));
    // The canceled navigation ends first: WebView2 drops one started before
    // that (as it does for a GET).
    v.seen.clear();
    v.wait("the end of the canceled navigation", |e| {
        e["ev"] == "historyList"
    });
    v.send(json!({"op": "navigate", "id": 1, "url": o["url"]}));
    v.finished(&format!("{}/landed", a.origin));
    assert_eq!(a.seen("/landed")[0].method, "GET");
    v.load(&format!("{}/form", a.origin));
    v.eval("document.getElementById('f').submit()");
    v.finished(&format!("{}/submit", a.origin));
    let r = a.seen("/submit");
    assert_eq!(
        (r[0].method.as_str(), &r[0].body[..]),
        ("POST", &b"a=1+2"[..])
    );
    assert!(
        !v.seen.iter().any(|e| e["ev"] == "override"),
        "{:?}",
        v.seen
    );
    v.send(json!({"op": "override", "id": 1, "ask": false}));

    // A POST to the URL of a loadDataWithBaseURL document reaches the
    // server, not that document.
    let url = format!("{}/data", a.origin);
    call(
        json!({"op": "loadData", "id": 1, "baseUrl": url, "mime": "text/html"}),
        b"<title>Data</title>",
    );
    v.finished(&url);
    assert!(a.seen("/data").is_empty());
    call(json!({"op": "post", "id": 1, "url": url}), &form);
    v.finished(&url);
    assert_eq!(a.seen("/data")[0].body, form);

    // --- the target origin ---
    let page_a = format!("{}/page", a.origin);
    v.load(&page_a);
    post(&b.origin, "for b", &["lost"]);
    let lost = v.wait("portsClosed", |e| e["ev"] == "portsClosed");
    assert_eq!(lost["ports"], json!(["lost"]));
    post("127.0.0.1", "for nobody", &[]);
    post(&page_a, "for \"a\" \u{2028}\u{5e9}</script>", &[]);
    assert_eq!(
        v.console("M "),
        "[\"for \\\"a\\\" \u{2028}\u{5e9}</script>\",\"\",true,0]"
    );
    post("*", "for any", &[]);
    assert_eq!(v.console("M "), r#"["for any","",true,0]"#);
    post("", "no target is any", &[]);
    assert_eq!(v.console("M "), r#"["no target is any","",true,0]"#);

    // --- ports ---
    // Messages sent before the page has the port keep their order.
    post(&a.origin, "a port", &["p1"]);
    to_port("p1", "one", &[]);
    to_port("p1", "two", &[]);
    assert_eq!(v.console("M "), r#"["a port","",true,1]"#);
    assert_eq!(from_port(&mut v, "p1")["data"], "echo one");
    assert_eq!(from_port(&mut v, "p1")["data"], "echo two");
    // Not a string: told apart, never made into one.
    to_port("p1", "object", &[]);
    assert_eq!(from_port(&mut v, "p1")["data"], Value::Null);
    assert_eq!(from_port(&mut v, "p1")["data"], "after the object");
    // Half of a surrogate pair survives both ways.
    call(
        json!({"op": "portMessage", "id": 1, "port": "p1", "ports": []}),
        br#""half \ud83d""#,
    );
    let e = v.wait("the half", |e| e["ev"] == "portMessage");
    assert_eq!(e["data"], r#""echo half \ud83d""#);
    // The page sends a port; it works both ways.
    to_port("p1", "channel", &[]);
    let e = from_port(&mut v, "p1");
    assert_eq!(e["data"], "take");
    let child = e["ports"][0].as_str().unwrap().to_string();
    assert_eq!(e["ports"].as_array().unwrap().len(), 1);
    to_port(&child, "hello", &[]);
    assert_eq!(from_port(&mut v, &child)["data"], "page heard hello");
    // The app sends a port on a port.
    to_port("p1", "a second port", &["p2"]);
    assert_eq!(from_port(&mut v, "p2")["data"], "through the new port");
    // A closed port takes nothing.
    call(json!({"op": "portClose", "id": 1, "port": "p2"}), &[]);
    to_port("p2", "closed", &[]);
    to_port("p1", "still open", &[]);
    assert_eq!(from_port(&mut v, "p1")["data"], "echo still open");

    // --- navigation in between ---
    // The next page of the same origin gets nothing of the old one's port,
    // and cannot speak for it.
    v.load(&format!("{page_a}?next"));
    let gone = v.wait("portsClosed", |e| e["ev"] == "portsClosed");
    let mut names: Vec<_> = gone["ports"].as_array().unwrap().clone();
    names.sort_by_key(|n| n.to_string());
    assert_eq!(names, vec![json!("p1"), json!(child)]);
    to_port("p1", "for the old page", &[]);
    v.eval("__andrunaPort(JSON.stringify({port: 'p1', data: 'forged', ports: []})), 0");
    assert_eq!(v.eval("window.got"), json!([]));
    // Messages for a while the view goes to b, before, during and after.
    v.load(&page_a);
    post(&a.origin, "a port", &["p3"]);
    v.send(json!({"op": "load", "id": 1, "url": format!("{}/slow", b.origin)}));
    for i in 0..120 {
        post(&a.origin, &format!("secret {i}"), &[]);
        to_port("p3", &format!("port secret {i}"), &[]);
        std::thread::sleep(Duration::from_millis(10));
    }
    v.finished(&format!("{}/slow", b.origin));
    post(&b.origin, "for b", &["p4"]);
    to_port("p4", "last", &[]);
    assert_eq!(from_port(&mut v, "p4")["data"], "echo last");
    assert_eq!(v.eval("window.got"), json!(["for b", "last"]));
    assert!(
        !v.seen.iter().any(|e| e["data"] == "forged"),
        "a page spoke for another page's port"
    );

    // Something the page loads asks for credentials: messages go on, and
    // the request still gets its answer.
    v.load(&page_a);
    v.eval(
        "fetch('/private').then(function (r) { console.log('F ' + r.status); }, \
         function (e) { console.log('F ' + e); }), 0",
    );
    let e = v.wait("httpAuth", |e| e["ev"] == "httpAuth");
    v.console_clear();
    post(&a.origin, "during the request", &["p5"]);
    to_port("p5", "one", &[]);
    assert_eq!(v.console("M "), r#"["during the request","",true,1]"#);
    assert_eq!(from_port(&mut v, "p5")["data"], "echo one");
    v.send(json!({"op": "httpAuth", "token": e["token"], "user": "u", "password": "p"}));
    to_port("p5", "two", &[]);
    assert_eq!(from_port(&mut v, "p5")["data"], "echo two");
    assert_eq!(v.console("F "), "200");

    // The next page asks for them: what is sent meanwhile was for the page
    // before it. The next page never gets it, and the request goes on.
    // (The other server: WebView2 remembers the credentials of this one.)
    let url = format!("{}/private?page", b.origin);
    v.send(json!({"op": "load", "id": 1, "url": url}));
    let e = v.wait("httpAuth", |e| e["ev"] == "httpAuth");
    post("*", "for the page before", &["p6"]);
    to_port("p5", "for the page before", &["p7"]);
    v.wait("portsClosed", |e| {
        e["ev"] == "portsClosed" && e["ports"] == json!(["p6"])
    });
    v.wait("portsClosed", |e| {
        e["ev"] == "portsClosed" && e["ports"] == json!(["p7"])
    });
    v.send(json!({"op": "httpAuth", "token": e["token"], "user": "u", "password": "p"}));
    v.finished(&url);
    assert_eq!(v.eval("window.got"), json!([]));
    // A port sent on a port whose page is gone is reported too.
    to_port("p5", "gone", &["p8"]);
    v.wait("portsClosed", |e| {
        e["ev"] == "portsClosed" && e["ports"] == json!(["p8"])
    });
}
