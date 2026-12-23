//! Downloads of DownloadManager that are tried again and resumed, through
//! the real guest (ADR 0220). `tests/download-app` (org.andruna.downloads,
//! its `Resume` class) downloads from this test's HTTP server on 127.0.0.1:
//!
//! - "cut": the connection ends in the middle; the rest is asked with
//!   `Range` and `If-Match`;
//! - "changed": cut too, but the file is another one by then (412):
//!   `ERROR_CANNOT_RESUME`;
//! - "busy": a 503 with `Retry-After`, then the file;
//! - "noetag": cut without an `ETag`: `ERROR_CANNOT_RESUME` at once;
//! - "gone": a 503; the app removes the download while it waits;
//! - "bad": a file name Windows does not take: it fails, and is not
//!   asked for again and again;
//! - "slow": still being downloaded when the system server ends.
//!
//! The app sees `STATUS_PAUSED` with `PAUSED_WAITING_TO_RETRY`. Then the
//! supervisor shuts down and another one starts over the same data: each
//! download ends as Android ends it, whole, with one
//! `ACTION_DOWNLOAD_COMPLETE`. Android's delays are real here (30 to 45 s).
//!
//! Needs what crates/andruna-sysd/tests/headless.rs needs; skipped without
//! it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

mod common;

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::common::app_world::World;

const PACKAGE: &str = "org.andruna.downloads";
const TAG: &str = "downloads";
const LEN: usize = 300_000;
/// Two minutes at the server's pace: not over when the system server ends.
const SLOW_LEN: usize = 2 * 1024 * 1024;
const CUT_AT: usize = 100_000;

fn body(name: &str) -> Vec<u8> {
    let len = if name == "/slow" { SLOW_LEN } else { LEN };
    let seed = name.len() * 7;
    (0..len).map(|i| ((i * 31 + seed) % 253) as u8).collect()
}

fn crc32(b: &[u8]) -> u32 {
    !b.iter().fold(!0u32, |c, x| {
        (0..8).fold(c ^ u32::from(*x), |c, _| {
            (c >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(c & 1))
        })
    })
}

/// One request: its path, the byte it asks from and its `If-Match`.
#[derive(Clone, Debug, PartialEq)]
struct Asked {
    path: String,
    from: Option<usize>,
    if_match: Option<String>,
}

fn read_request(c: &TcpStream) -> Option<Asked> {
    let mut r = BufReader::new(c.try_clone().ok()?);
    let mut first = String::new();
    r.read_line(&mut first).ok()?;
    let mut a = Asked {
        path: first.split(' ').nth(1)?.to_string(),
        from: None,
        if_match: None,
    };
    loop {
        let mut h = String::new();
        if r.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
            return Some(a);
        }
        if let Some((n, v)) = h.trim_end().split_once(": ") {
            match n.to_ascii_lowercase().as_str() {
                "range" => a.from = v.strip_prefix("bytes=")?.strip_suffix('-')?.parse().ok(),
                "if-match" => a.if_match = Some(v.to_string()),
                _ => {}
            }
        }
    }
}

fn answer(c: &mut TcpStream, a: &Asked, earlier: usize) -> std::io::Result<()> {
    let whole = body(&a.path);
    let etag = if a.path == "/noetag" {
        ""
    } else {
        "ETag: \"v1\"\r\n"
    };
    let busy = a.path == "/gone" || (a.path == "/busy" && earlier == 0);
    if busy {
        return c.write_all(
            b"HTTP/1.1 503 Busy\r\nRetry-After: 30\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
    }
    let Some(from) = a.from else {
        c.write_all(
            format!(
                "HTTP/1.1 200 OK\r\n{etag}Content-Type: application/octet-stream\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n",
                whole.len()
            )
            .as_bytes(),
        )?;
        return match a.path.as_str() {
            "/busy" => c.write_all(&whole),
            "/slow" => {
                for p in whole.chunks(4096) {
                    c.write_all(p)?;
                    std::thread::sleep(Duration::from_millis(250));
                }
                Ok(())
            }
            _ => c.write_all(&whole[..CUT_AT]),
        };
    };
    if a.path == "/changed" || a.if_match.as_deref() != Some("\"v1\"") || from >= whole.len() {
        return c.write_all(
            b"HTTP/1.1 412 Precondition Failed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
    }
    c.write_all(
        format!(
            "HTTP/1.1 206 Partial Content\r\n{etag}Content-Length: {}\r\n\
             Content-Range: bytes {from}-{}/{}\r\nConnection: close\r\n\r\n",
            whole.len() - from,
            whole.len() - 1,
            whole.len()
        )
        .as_bytes(),
    )?;
    c.write_all(&whole[from..])
}

fn serve() -> (u16, Arc<Mutex<Vec<Asked>>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let Ok(mut c) = c else { break };
            let log = log.clone();
            std::thread::spawn(move || {
                let Some(a) = read_request(&c) else { return };
                let earlier = {
                    let mut l: std::sync::MutexGuard<'_, Vec<Asked>> = log.lock().unwrap();
                    let n = l.iter().filter(|e| e.path == a.path).count();
                    l.push(a.clone());
                    n
                };
                // The client may be gone.
                let _ = answer(&mut c, &a, earlier);
            });
        }
    });
    (port, seen)
}

/// Waits until the app reported `line`; all its reports.
fn wait_report(world: &World, line: &str) -> Vec<String> {
    let end = Instant::now() + Duration::from_secs(150);
    loop {
        let all = world.reports(PACKAGE, TAG);
        if let Some(f) = all.iter().find(|l| l.starts_with("failed")) {
            panic!("{f} (reports: {all:#?})");
        }
        if all.iter().any(|l| l == line) {
            return all;
        }
        assert!(Instant::now() < end, "no {line:?} in {all:#?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn downloads_are_tried_again_and_go_on_after_a_restart() {
    let Some(world) = World::new("download-resume") else {
        return;
    };
    assert_eq!(world.install("download-app/download.apk"), PACKAGE);
    let (port, seen) = serve();
    let files = world
        .root
        .join("data")
        .join(PACKAGE)
        .join("sdcard")
        .join("Android")
        .join("data")
        .join(PACKAGE)
        .join("files");
    std::fs::create_dir_all(&files).unwrap();
    std::fs::write(
        files.join("server.txt"),
        format!("http://127.0.0.1:{port}\nresume"),
    )
    .unwrap();

    let supervisor = world.supervisor();
    supervisor.start(PACKAGE).expect("start");
    let first = wait_report(&world, "waiting");
    eprintln!("{first:#?}");
    for want in [
        // STATUS_PAUSED, PAUSED_WAITING_TO_RETRY.
        "state cut 4 1",
        "state changed 4 1",
        "state busy 4 1",
        "state gone 4 1",
        "removed 1 left=0",
        // STATUS_FAILED, ERROR_CANNOT_RESUME.
        "state noetag 16 1008",
        // ERROR_UNKNOWN.
        "state bad 16 1000",
        // STATUS_RUNNING.
        "state slow 2 0",
    ] {
        assert!(first.iter().any(|l| l == want), "{want:?} in {first:#?}");
    }
    // Progress is kept every 2 seconds.
    std::thread::sleep(Duration::from_secs(4));
    supervisor.shutdown();
    drop(supervisor);

    let supervisor = world.supervisor();
    supervisor.start(PACKAGE).expect("start again");
    let all = world.wait_ready(PACKAGE, TAG, first.len());
    eprintln!("{all:#?}");
    let whole = |name: &str| {
        let b = body(&format!("/{name}"));
        format!("end {name} 8 0 {n} {n} {:x}", crc32(&b), n = b.len())
    };
    let mut want = vec![
        whole("cut"),
        whole("busy"),
        whole("slow"),
        "end gone none".into(),
    ];
    want.push("broadcasts gone 0".into());
    for name in ["cut", "changed", "busy", "noetag", "slow", "bad"] {
        want.push(format!("broadcasts {name} 1"));
    }
    for w in &want {
        assert!(all.contains(w), "{w:?} missing in {all:#?}");
    }
    for name in ["changed", "noetag"] {
        let start = format!("end {name} 16 1008 ");
        assert!(all.iter().any(|l| l.starts_with(&start)), "{all:#?}");
    }
    supervisor.shutdown();

    let seen = seen.lock().unwrap().clone();
    let asked = |path: &str| -> Vec<(Option<usize>, Option<String>)> {
        seen.iter()
            .filter(|a| a.path == path)
            .map(|a| (a.from, a.if_match.clone()))
            .collect()
    };
    let v1 = Some("\"v1\"".to_string());
    assert_eq!(asked("/cut"), [(None, None), (Some(CUT_AT), v1.clone())]);
    assert_eq!(
        asked("/changed"),
        [(None, None), (Some(CUT_AT), v1.clone())]
    );
    assert_eq!(asked("/busy"), [(None, None), (None, None)]);
    assert_eq!(asked("/noetag"), [(None, None)]);
    assert_eq!(asked("/gone"), [(None, None)]);
    assert!(asked("/bad").is_empty());
    let slow = asked("/slow");
    assert_eq!(slow.len(), 2, "{slow:?}");
    assert!(
        slow[1].0.is_some_and(|n| n > 0) && slow[1].1 == v1,
        "{slow:?}"
    );
    // The files of what failed or was removed are gone.
    let left = std::fs::read_dir(world.root.join("system").join("downloads").join(PACKAGE))
        .unwrap()
        .count();
    assert_eq!(left, 3);
}
