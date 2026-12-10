//! A process whose WebView2 cannot start: an app that waits for an answer
//! about its cookies (`CookieManager.removeAllCookies`) gets one, and the
//! process's observer hears the reason.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use andruna_webview::progress::{self, Progress};
use andruna_webview::{Host, proto};

static STEPS: Mutex<Vec<Progress>> = Mutex::new(Vec::new());

#[test]
fn cookie_calls_are_answered_without_a_webview() {
    // The host is not configured, so it has no user data folder.
    assert!(progress::observe(Box::new(|p| {
        STEPS.lock().unwrap().push(p)
    })));
    let host = Host::get();
    for token in [1, 2] {
        let c = format!(r#"{{"op":"cookieRemove","token":{token},"sessionOnly":false}}"#);
        host.send(proto::parse(c.as_bytes()).unwrap(), Vec::new());
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            assert!(Instant::now() < end, "no answer to call {token}");
            match host.next_event(Duration::from_millis(200)) {
                Some(e) if e["ev"] == "cookieDone" => {
                    assert_eq!(e["token"], token);
                    assert_eq!(e["ok"], false);
                    break;
                }
                _ => {}
            }
        }
    }
    let s = STEPS.lock().unwrap();
    assert_eq!(s[0], Progress::CookiesClearing);
    assert!(
        matches!(&s[1], Progress::Unavailable(why) if why.contains("not configured")),
        "{s:?}"
    );
}
