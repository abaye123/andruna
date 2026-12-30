//! A page printed to a PDF on the real WebView2 runtime (ADR 0242), driven
//! as the Java provider drives the host: the paper's size, the number of
//! pages, a range of them, and what has no PDF.

use std::time::{Duration, Instant};

use andruna_webview::proto::{self, Bounds, Command, Settings};
use andruna_webview::{Config, Host, Parent, configure, jni};
use serde_json::{Value, json};

/// Three pages, by page breaks.
const PAGE: &str = "<!doctype html><style>p{break-after:page}p:last-child{break-after:auto}</style>\
    <p>One</p><p>Two</p><p>Three</p>";

fn send(c: Value, data: &[u8]) {
    let c = proto::parse(c.to_string().as_bytes()).unwrap();
    Host::get().send(c, data.to_vec());
}

fn wait(what: &str, f: impl Fn(&Value) -> bool) -> Value {
    let end = Instant::now() + Duration::from_secs(60);
    while Instant::now() < end {
        if let Some(e) = Host::get().next_event(Duration::from_millis(200)) {
            eprintln!("event {e}");
            if f(&e) {
                return e;
            }
        }
    }
    panic!("no {what} within 60 s");
}

/// The PDF of view `id`, or `None` when the host has none.
fn pdf(id: u32, token: u64, pages: &str) -> Option<Vec<u8>> {
    send(
        json!({"op": "pdf", "id": id, "token": token, "width": 5.0, "height": 7.0,
            "margins": [0.5, 0.5, 0.5, 0.5], "pages": pages}),
        &[],
    );
    let e = wait("pdf", |e| e["ev"] == "pdf");
    assert_eq!(e["token"], token);
    let read = || {
        let c = json!({"op": "pdfRead", "token": token}).to_string();
        jni::call(c.as_bytes(), Vec::new())
    };
    if e["ok"] != true {
        assert_eq!(read(), None);
        return None;
    }
    let mut out = Vec::new();
    while let Some(piece) = read() {
        out.extend(piece);
    }
    Some(out)
}

/// How often `what` is in `pdf`.
fn count(pdf: &[u8], what: &str) -> usize {
    pdf.windows(what.len())
        .filter(|w| *w == what.as_bytes())
        .count()
}

#[test]
fn a_page_becomes_a_pdf_for_the_paper() {
    let root = std::env::temp_dir().join(format!("andruna-webview-print-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    assert!(configure(Config {
        user_data: root.join("app_webview"),
        suffixes: true,
        parent: Parent::None,
        proxy: Default::default(),
    }));
    Host::get().send(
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
    let created = wait("created", |e| e["ev"] == "created");
    assert_eq!(created["ok"], true, "{created}");
    send(
        json!({"op": "loadData", "id": 1, "mime": "text/html"}),
        PAGE.as_bytes(),
    );
    wait("the page", |e| e["ev"] == "pageFinished");

    let all = pdf(1, 7, "").expect("a PDF");
    assert!(all.starts_with(b"%PDF-"));
    // 5 x 7 inches in points, on each of three pages.
    assert_eq!(count(&all, "/MediaBox [0 0 360 504]"), 3);
    let some = pdf(1, 8, "2-").expect("a PDF");
    assert_eq!(count(&some, "/MediaBox [0 0 360 504]"), 2);
    let some = pdf(1, 9, "1-1,3-3").expect("a PDF");
    assert_eq!(count(&some, "/MediaBox [0 0 360 504]"), 2);
    // Pages the document does not have, and a view that is not there.
    assert_eq!(pdf(1, 10, "8-9"), None);
    assert_eq!(pdf(2, 11, ""), None);
    // The page still answers.
    assert_eq!(
        count(&pdf(1, 12, "").unwrap(), "/MediaBox [0 0 360 504]"),
        3
    );

    send(json!({"op": "destroy", "id": 1}), &[]);
}
