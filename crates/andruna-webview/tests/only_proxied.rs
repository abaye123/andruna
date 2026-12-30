//! ADR 0289 for web pages: with all of an app's connections through its
//! proxy, WebRTC finds no way past it, no name is looked up here, and pages
//! this PC serves are reached as ever. The browser's settings are for a
//! process's life, so the control, a proxy for web requests alone, is a
//! process of its own.

mod common;

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::Command;
use std::sync::{Arc, Mutex};

use andruna_webview::Proxy;
use common::{Server, View};

const CONTROL: &str = "ANDRUNA_TEST_WEBVIEW_CONTROL";

const PAGE: &str = r#"<title>rtc</title><script>(async () => {
  const c = new RTCPeerConnection({iceServers: [{urls: 'stun:192.0.2.1:9'}]});
  const found = [];
  c.onicecandidate = e => { if (e.candidate) found.push(e.candidate.candidate); };
  c.createDataChannel('x');
  await c.setLocalDescription(await c.createOffer());
  const end = Date.now() + 20000;
  while (c.iceGatheringState !== 'complete' && Date.now() < end
         && !found.some(f => / udp /i.test(f))) {
    await new Promise(r => setTimeout(r, 50));
  }
  console.log('FOUND ' + JSON.stringify(found));
})();</script>"#;

/// An HTTP proxy that plays every site; the first lines it got.
fn proxy() -> (u16, Arc<Mutex<Vec<String>>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let told = asked.clone();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let told = told.clone();
            std::thread::spawn(move || -> std::io::Result<()> {
                let mut r = BufReader::new(s.try_clone()?);
                let mut line = String::new();
                r.read_line(&mut line)?;
                told.lock().unwrap().push(line.trim().to_string());
                let mut h = String::new();
                while r.read_line(&mut h)? > 2 {
                    h.clear();
                }
                let n = PAGE.len();
                let mut s = s;
                write!(
                    s,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {n}\r\n\
                     Connection: close\r\n\r\n{PAGE}"
                )
            });
        }
    });
    (port, asked)
}

/// The ways out WebRTC finds for a page of a site behind the proxy.
fn ways(v: &mut View) -> Vec<String> {
    v.load("http://site.invalid/");
    serde_json::from_str(&v.console("FOUND ")).unwrap()
}

fn udp(found: &[String]) -> bool {
    found.iter().any(|f| f.to_lowercase().contains(" udp "))
}

#[test]
fn a_page_finds_no_way_past_the_proxy() {
    let (port, asked) = proxy();
    if std::env::var_os(CONTROL).is_some() {
        let mut v = View::with_proxy("only-control", Proxy::Loopback(port));
        println!("\ncontrol udp={}", udp(&ways(&mut v)));
        return;
    }
    // Without the switch the page has a way out over UDP; so this test can
    // tell the two apart.
    let out = Command::new(std::env::current_exe().unwrap())
        .args([
            "a_page_finds_no_way_past_the_proxy",
            "--exact",
            "--nocapture",
        ])
        .env(CONTROL, "1")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(said.contains("control udp="), "{said}");
    if !said.contains("control udp=true") {
        eprintln!("this PC has no network: WebRTC finds no way out with or without the switch");
    }

    let mut v = View::with_proxy("only", Proxy::Only(Some(port)));
    let found = ways(&mut v);
    assert!(!udp(&found), "{found:?}");
    // The page came through the proxy, by its name.
    let asked = asked.lock().unwrap().clone();
    assert!(
        asked.contains(&"GET http://site.invalid/ HTTP/1.1".to_string()),
        "{asked:?}"
    );

    // The app's own server, by address and by name, not over the proxy.
    let here = Server::start(|_| ("200 OK", String::new(), "<title>here</title>".into()));
    let named = here.origin.replace("127.0.0.1", "localhost");
    for origin in [&here.origin, &named] {
        v.load(&format!("{origin}/page"));
        assert_eq!(v.eval("document.title"), "here", "{origin}");
    }
    assert_eq!(here.seen("/page").len(), 2);
}
