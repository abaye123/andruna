//! What an app hears of a navigation within the page it shows, on the real
//! WebView2 runtime. Android's WebView tells `onPageFinished` (and no
//! `onPageStarted`) when only the fragment changes, and neither for
//! `history.pushState`. Sign-in pages end that way: the page goes to
//! `#close`, and the app closes its screen when it hears it.
//!
//! The view's window stays a top-level window (no compositor here).

use std::time::Duration;

use serde_json::{Value, json};

mod common;
use common::{Request, Server, View};

fn serve(r: &Request) -> (&'static str, String, String) {
    (
        "200 OK",
        String::new(),
        format!(
            "<!doctype html><title>{}</title><a id=a href='#link'>x</a>",
            r.path
        ),
    )
}

/// The `pageStarted` and `pageFinished` events since `from`, as
/// `event url`, once nothing more came for a while.
fn page_events(v: &mut View, from: usize) -> Vec<String> {
    v.wait_for(Duration::from_millis(1500), |_| false);
    v.seen
        .iter()
        .skip(from)
        .filter(|e| e["ev"] == "pageStarted" || e["ev"] == "pageFinished")
        .map(|e: &Value| {
            format!(
                "{} {}",
                e["ev"].as_str().unwrap_or_default(),
                e["url"].as_str().unwrap_or_default()
            )
        })
        .collect()
}

#[test]
fn a_change_of_the_fragment_ends_a_page_load() {
    let s = Server::start(serve);
    let page = format!("{}/page", s.origin);
    let mut v = View::create("same-document");
    v.load(&page);

    for (what, script, want) in [
        (
            "the page's script",
            "location.hash = 'close'",
            vec![format!("pageFinished {page}#close")],
        ),
        (
            "a link in the page",
            "document.getElementById('a').click()",
            vec![format!("pageFinished {page}#link")],
        ),
        (
            "replace",
            "location.replace('#other')",
            vec![format!("pageFinished {page}#other")],
        ),
        (
            "pushState",
            "history.pushState(null, '', '/pushed')",
            vec![],
        ),
        (
            "replaceState",
            "history.replaceState(null, '', '/replaced')",
            vec![],
        ),
    ] {
        let from = v.seen.len();
        v.eval(script);
        assert_eq!(page_events(&mut v, from), want, "{what}");
    }

    // The app's own load of a fragment of the page.
    let from = v.seen.len();
    v.send(json!({"op": "load", "id": 1, "url": format!("{}/replaced#app", s.origin)}));
    assert_eq!(
        page_events(&mut v, from),
        [format!("pageFinished {}/replaced#app", s.origin)],
        "the app's load"
    );
    // A whole page still starts and ends once.
    let from = v.seen.len();
    v.send(json!({"op": "load", "id": 1, "url": page}));
    assert_eq!(
        page_events(&mut v, from),
        [
            format!("pageStarted {page}"),
            format!("pageFinished {page}")
        ],
        "another page"
    );
}
