//! DownloadManager through the real guest (ADR 0220): `tests/download-app`
//! (org.andruna.downloads) downloads from this test's HTTP server on
//! 127.0.0.1, which sysd fetches outside the app:
//!
//! - a request with `VISIBILITY_HIDDEN` and without
//!   `DOWNLOAD_WITHOUT_NOTIFICATION` is refused;
//! - "files": a redirect to target-2.apk (tests/install-requests-app) into
//!   the app's external files directory, with a header this server checks;
//! - "missing": a 404, `STATUS_FAILED` with the HTTP status as reason;
//! - "cache": target-2.apk into the provider's own cache;
//! - each `ACTION_DOWNLOAD_COMPLETE` is checked with `query()`, the file
//!   with `openDownloadedFile` and `getMimeTypeForDownloadedFile`;
//! - `remove()` of "missing";
//! - `ACTION_INSTALL_PACKAGE` of "cache" with `getUriForDownloadedFile`
//!   (`content://downloads/all_downloads/<id>`): the user allows the app
//!   to install apps and installs, answered here as the manager answers.
//!
//! No internet is used: the server is this test's own.
//!
//! Needs what crates/andruna-sysd/tests/headless.rs needs; skipped without
//! it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

mod common;

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use andruna_ipc::{DialogBody, choice};
use andruna_pkg::permissions::REQUEST_INSTALL_PACKAGES;
use andruna_sysd::Supervisor;
use andruna_sysd::app_installs::{AppInstalls, SupervisorHost};

use crate::common::app_world::World;

const PACKAGE: &str = "org.andruna.downloads";
const TARGET: &str = "org.andruna.installtarget";

/// Serves target-2.apk, a redirect to it and a 404; the request lines and
/// headers it saw.
fn serve(apk: Vec<u8>) -> (u16, Arc<Mutex<Vec<String>>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s2 = seen.clone();
    let apk = Arc::new(apk);
    std::thread::spawn(move || {
        for c in l.incoming() {
            let Ok(mut c) = c else { break };
            let seen = s2.clone();
            let apk = apk.clone();
            std::thread::spawn(move || {
                let mut r = BufReader::new(c.try_clone().unwrap());
                let mut first = String::new();
                if r.read_line(&mut first).is_err() {
                    return;
                }
                let path = first.split(' ').nth(1).unwrap_or("/").to_string();
                let mut lines = vec![first.trim_end().to_string()];
                loop {
                    let mut h = String::new();
                    if r.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                        break;
                    }
                    lines.push(h.trim_end().to_string());
                }
                seen.lock().unwrap().extend(lines);
                let _ = match path.as_str() {
                    "/target-2.apk" => c
                        .write_all(
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: \
                                 application/vnd.android.package-archive\r\n\
                                 Content-Length: {}\r\n\r\n",
                                apk.len()
                            )
                            .as_bytes(),
                        )
                        .and_then(|()| c.write_all(&apk)),
                    "/redirect" => c.write_all(
                        b"HTTP/1.1 302 Found\r\nLocation: /target-2.apk\r\nContent-Length: 0\r\n\r\n",
                    ),
                    _ => c.write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Type: text/html\r\nContent-Length: 0\r\n\r\n",
                    ),
                };
                let _ = c.flush();
            });
        }
    });
    (port, seen)
}

/// The next dialog for the app; it is reported shown.
fn next_dialog(sup: &Supervisor) -> (u64, DialogBody) {
    let me = std::process::id();
    let t = Instant::now();
    loop {
        if let (_, Some(c)) = sup.dialogs().wait(me, Duration::from_millis(500)) {
            assert_eq!(c.package, PACKAGE, "{:?}", c.body);
            sup.dialogs().shown(me, c.id).unwrap();
            return (c.id, c.body);
        }
        assert!(t.elapsed() < Duration::from_secs(150), "no dialog came");
    }
}

#[test]
fn an_app_downloads_with_download_manager_and_installs_the_apk() {
    let Some(world) = World::new("download-app") else {
        return;
    };
    assert_eq!(world.install("download-app/download.apk"), PACKAGE);
    let apk = std::fs::read(
        common::repo()
            .join("tests")
            .join("install-requests-app")
            .join("target-2.apk"),
    )
    .unwrap();
    let (port, seen) = serve(apk.clone());
    // The server's address, in the app's external files directory.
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
    std::fs::write(files.join("server.txt"), format!("http://127.0.0.1:{port}")).unwrap();

    let supervisor = world.supervisor();
    supervisor.set_app_installs(Arc::new(AppInstalls::new(
        world.root.join("system").join("app-installs"),
        world.store.clone(),
        supervisor.dialogs().clone(),
        Box::new(SupervisorHost {
            supervisor: Arc::downgrade(&supervisor),
            store: world.store.clone(),
            root: world.root.clone(),
        }),
    )));
    supervisor.start(PACKAGE).expect("start");

    // The install of the downloaded APK: first the access to install
    // apps, then the install.
    let (id, body) = next_dialog(&supervisor);
    let DialogBody::Permission(p) = &body else {
        panic!("not the access question: {body:?}");
    };
    assert_eq!(p.group, REQUEST_INSTALL_PACKAGES);
    supervisor
        .dialogs()
        .finish(std::process::id(), id, choice::ALLOW)
        .unwrap();
    let (id, body) = next_dialog(&supervisor);
    let DialogBody::Install(d) = &body else {
        panic!("not an install question: {body:?}");
    };
    assert_eq!((d.package.as_str(), d.version_code), (TARGET, 2));
    supervisor
        .dialogs()
        .finish(std::process::id(), id, choice::INSTALL)
        .unwrap();

    let all = world.wait_ready(PACKAGE, "downloads", 0);
    eprintln!("{all:#?}");
    let len = apk.len();
    let complete_files = format!(
        "complete files status=8 reason=0 bytes={len} total={len} \
         mime=application/vnd.android.package-archive title=Target"
    );
    let complete_cache = format!(
        "complete cache status=8 reason=0 bytes={len} total={len} \
         mime=application/vnd.android.package-archive title=null"
    );
    let opened =
        format!("opened files {len} file={len} type=application/vnd.android.package-archive");
    for want in [
        "hidden refused",
        "enqueued 3",
        // STATUS_SUCCESSFUL.
        complete_files.as_str(),
        "local files file:///sdcard/Android/data/org.andruna.downloads/files/Download/target.apk",
        opened.as_str(),
        // STATUS_FAILED with the HTTP status.
        "complete missing status=16 reason=404 bytes=0 total=-1 mime=null title=null",
        complete_cache.as_str(),
        "removed 1 left=0",
        // RESULT_OK with INSTALL_SUCCEEDED.
        "result 1 -1 1 2",
    ] {
        assert!(
            all.iter().any(|l| l == want),
            "{want:?} missing in {all:#?}"
        );
    }
    assert!(
        all.iter()
            .any(|l| l.starts_with("local cache content://downloads/all_downloads/")),
        "{all:#?}"
    );
    assert!(
        all.iter()
            .any(|l| l.starts_with("uri content://downloads/all_downloads/")),
        "{all:#?}"
    );
    assert_eq!(world.store.get(TARGET).map(|r| r.version_code), Some(2));
    let seen = seen.lock().unwrap().clone();
    for want in [
        "GET /redirect HTTP/1.1",
        "X-Andruna-Test: files",
        "Accept-Encoding: identity",
        "GET /missing HTTP/1.1",
    ] {
        assert!(seen.iter().any(|l| l == want), "{want} not in {seen:#?}");
    }
    assert!(
        seen.iter()
            .any(|l| l.starts_with("User-Agent: AndroidDownloadManager/")),
        "{seen:#?}"
    );
    // The files: the app's, and the provider's cache in sysd's data.
    let downloaded = std::fs::read(files.join("Download").join("target.apk")).unwrap();
    assert_eq!(downloaded.len(), len);
    let cached: Vec<_> =
        std::fs::read_dir(world.root.join("system").join("downloads").join(PACKAGE))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
    assert_eq!(cached, vec!["target-2.apk".to_string()]);
}
