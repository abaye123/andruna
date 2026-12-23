//! A page's camera and microphone requests on the real WebView2 runtime
//! (ADR 0117), with the browser's own fake capture devices: no device of
//! the PC is opened.
//!
//! The view's window stays a top-level window (no compositor here).

use std::time::Duration;

use serde_json::{Value, json};

mod common;
use common::{Request, Server, View};

const PAGE: &str = r#"<!doctype html><title>Capture</title><script>
function ask(what, constraints) {
  navigator.mediaDevices.getUserMedia(constraints).then(function (s) {
    console.log('G ' + what + ' ' + s.getTracks().map(function (t) { return t.kind; }).sort());
    s.getTracks().forEach(function (t) { t.stop(); });
  }, function (e) { console.log('G ' + what + ' ' + e.name); });
}
</script>"#;

fn serve(_: &Request) -> (&'static str, String, String) {
    ("200 OK", String::new(), PAGE.into())
}

fn request(v: &mut View) -> Value {
    v.wait("permission", |e| e["ev"] == "permission")
}

#[test]
fn a_page_captures_only_what_the_app_grants() {
    // SAFETY: before any other thread of this test starts.
    unsafe {
        std::env::set_var(
            "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS",
            "--use-fake-device-for-media-stream",
        );
    }
    let a = Server::start(serve);
    let mut v = View::create("permission");
    let url = format!("{}/", a.origin);
    v.load(&url);

    let answer = |v: &View, e: &Value, grant: bool| {
        v.send(json!({"op": "permission", "token": e["token"], "video": grant, "audio": grant}));
    };
    // One request for both devices; granted, the page gets both tracks.
    v.eval("ask('both', {audio: true, video: true}), 0");
    let e = request(&mut v);
    assert_eq!(e["origin"], url);
    assert_eq!((&e["video"], &e["audio"]), (&json!(true), &json!(true)));
    assert!(
        v.wait_for(Duration::from_millis(500), |e| e["ev"] == "console")
            .is_none(),
        "the page waits for the app"
    );
    answer(&v, &e, true);
    assert_eq!(v.console("G "), "both audio,video");

    // Nothing is remembered: the next request asks again, and is denied.
    v.eval("ask('camera', {video: true}), 0");
    let e = request(&mut v);
    assert_eq!((&e["video"], &e["audio"]), (&json!(true), &json!(false)));
    answer(&v, &e, false);
    assert_eq!(v.console("G "), "camera NotAllowedError");
    v.eval("ask('microphone', {audio: true}), 0");
    let e = request(&mut v);
    assert_eq!((&e["video"], &e["audio"]), (&json!(false), &json!(true)));
    answer(&v, &e, true);
    assert_eq!(v.console("G "), "microphone audio");

    // One device of the two: a call for both gets nothing, separate calls
    // get their own answers.
    let audio = |v: &View, e: &Value| {
        v.send(json!({"op": "permission", "token": e["token"], "audio": true}));
    };
    v.eval("ask('part', {audio: true, video: true}), 0");
    let e = request(&mut v);
    audio(&v, &e);
    assert_eq!(v.console("G "), "part NotAllowedError");
    v.eval("ask('sound', {audio: true}), ask('picture', {video: true}), 0");
    let e = request(&mut v);
    audio(&v, &e);
    if e["video"] != true || e["audio"] != true {
        let e = request(&mut v);
        audio(&v, &e);
    }
    assert_eq!(v.console("G sound "), "audio");
    assert_eq!(v.console("G picture "), "NotAllowedError");

    // The page goes away while the app decides: canceled; a late grant
    // gives the next page nothing.
    v.eval("ask('gone', {video: true}), 0");
    let e = request(&mut v);
    v.load(&format!("{url}?next"));
    let c = v.wait("permissionCanceled", |e| e["ev"] == "permissionCanceled");
    assert_eq!(c["request"], e["token"]);
    answer(&v, &e, true);
    v.eval("ask('next', {video: true}), 0");
    let e = request(&mut v);
    answer(&v, &e, false);
    assert_eq!(v.console("G "), "next NotAllowedError");

    // Other permissions are denied without the app.
    v.eval("Notification.requestPermission().then(function (r) { console.log('N ' + r); }), 0");
    assert_eq!(v.console("N "), "denied");
    assert!(!v.seen.iter().any(|e| e["ev"] == "permission"));
}
