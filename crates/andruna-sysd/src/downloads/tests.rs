use super::*;

use std::io::{BufRead, BufReader};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{Receiver, channel};

#[test]
fn urls_parse_as_android_takes_them() {
    let u = Url::parse("https://example.org/a/b.apk?x=1#frag").unwrap();
    assert_eq!(
        u,
        Url {
            secure: true,
            host: "example.org".into(),
            port: 443,
            path: "/a/b.apk?x=1".into(),
        }
    );
    let u = Url::parse("http://user:pw@127.0.0.1:8080").unwrap();
    assert_eq!(
        (u.host.as_str(), u.port, u.path.as_str()),
        ("127.0.0.1", 8080, "/")
    );
    let u = Url::parse("HTTP://[::1]:81/x").unwrap();
    assert_eq!((u.host.as_str(), u.port, u.secure), ("[::1]", 81, false));
    for bad in [
        "ftp://example.org/a",
        "file:///sdcard/a",
        "https://",
        "https://example.org:0/",
        "https://example.org:99999/",
        "https://exa mple.org/",
        "content://downloads/1",
    ] {
        assert_eq!(Url::parse(bad), None, "{bad}");
    }
}

#[test]
fn redirects_resolve_against_the_url() {
    let base = Url::parse("http://h:8080/dir/file?q").unwrap();
    let j = |l: &str| {
        base.join(l)
            .map(|u| format!("{}:{}{}", u.host, u.port, u.path))
    };
    assert_eq!(j("/abs").as_deref(), Some("h:8080/abs"));
    assert_eq!(j("rel.apk").as_deref(), Some("h:8080/dir/rel.apk"));
    assert_eq!(j("../up?a=1").as_deref(), Some("h:8080/up?a=1"));
    assert_eq!(j("//other/x").as_deref(), Some("other:80/x"));
    assert_eq!(j("https://s.example/y").as_deref(), Some("s.example:443/y"));
    assert_eq!(j("ftp://x/y"), None);
}

#[test]
fn names_are_chosen_as_android_chooses_them() {
    let u = Url::parse("https://example.org/files/My%20App.apk?token=1").unwrap();
    assert_eq!(cache_name(&u, None, None, ""), "My App.apk");
    assert_eq!(
        cache_name(&u, Some("attachment; filename=\"../store.apk\""), None, ""),
        "store.apk"
    );
    assert_eq!(
        cache_name(&u, None, Some("/x/located.bin?y"), ""),
        "located.bin"
    );
    let dir = Url::parse("https://example.org/get/").unwrap();
    assert_eq!(
        cache_name(&dir, None, None, "application/vnd.android.package-archive"),
        "downloadfile.apk"
    );
    assert_eq!(
        cache_name(&dir, None, None, "text/html"),
        "downloadfile.html"
    );
    assert_eq!(cache_name(&dir, None, None, "text/csv"), "downloadfile.txt");
    assert_eq!(cache_name(&dir, None, None, ""), "downloadfile.bin");
    assert_eq!(valid_name("a:b*c?.apk"), "a_b_c_.apk");
    assert_eq!(valid_name("..hidden"), "hidden");
    assert_eq!(valid_name("CON.txt"), "downloadfileCON.txt");
    assert_eq!(numbered("Download/a.apk", 0), "Download/a.apk");
    assert_eq!(numbered("Download/a.apk", 2), "Download/a-2.apk");
    assert_eq!(numbered("Download/noext", 1), "Download/noext-1");
    assert_eq!(numbered(".x", 1), ".x-1");
    assert_eq!(
        normalize_mime("Application/Vnd.Android.Package-Archive; charset=x"),
        "application/vnd.android.package-archive"
    );
}

#[test]
fn destinations_stay_in_the_apps_own_places() {
    let p = "com.example.store";
    assert!(shared_path_ok(p, "Download/a.apk"));
    assert!(shared_path_ok(
        p,
        "Android/data/com.example.store/files/a.apk"
    ));
    assert!(!shared_path_ok(p, "Android/data/com.other/files/a.apk"));
    assert!(!shared_path_ok(p, "Android/obb/com.other/a.obb"));
    assert!(!shared_path_ok(p, "Android/data/com.example.store"));
    assert!(!shared_path_ok(p, "../x.apk"));
    assert!(!shared_path_ok(p, "/sdcard/x.apk"));
    assert!(!shared_path_ok(p, ""));
}

#[test]
fn http_errors_map_to_androids_statuses() {
    assert_eq!(status_of_http(404), 404);
    assert_eq!(status_of_http(503), 503);
    assert_eq!(status_of_http(304), status::UNHANDLED_REDIRECT);
    assert_eq!(status_of_http(204), status::UNHANDLED_HTTP_CODE);
    assert!(status::is_final(200) && status::is_final(404) && status::is_final(495));
    assert!(!status::is_final(190) && !status::is_final(192));
    assert!(status::is_final(198) && !status::is_completed(198));
}

// --- downloads over HTTP on 127.0.0.1 -------------------------------------

/// What the test server answers for a path.
#[derive(Clone)]
enum Answer {
    Body(&'static str, Vec<u8>),
    Redirect(String),
    Status(u32),
    /// Says it sends this many bytes and sends fewer.
    Short(u64, Vec<u8>),
    /// Sends the body slowly, 1 KiB every 50 ms.
    Slow(usize),
}

fn serve(answer: impl Fn(&str, &[String]) -> Answer + Send + Sync + 'static) -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let answer = Arc::new(answer);
    std::thread::spawn(move || {
        for c in l.incoming() {
            let Ok(c) = c else { break };
            let answer = answer.clone();
            std::thread::spawn(move || handle(c, &*answer));
        }
    });
    port
}

fn handle(mut c: TcpStream, answer: &(dyn Fn(&str, &[String]) -> Answer + Send + Sync)) {
    let mut r = BufReader::new(c.try_clone().unwrap());
    let mut line = String::new();
    if r.read_line(&mut line).is_err() {
        return;
    }
    let path = line.split(' ').nth(1).unwrap_or("/").to_string();
    let mut headers = Vec::new();
    loop {
        let mut h = String::new();
        if r.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
            break;
        }
        headers.push(h.trim_end().to_string());
    }
    let _ = match answer(&path, &headers) {
        Answer::Body(mime, b) => c
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\n\r\n",
                    b.len()
                )
                .as_bytes(),
            )
            .and_then(|()| c.write_all(&b)),
        Answer::Redirect(to) => c.write_all(
            format!("HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\n\r\n").as_bytes(),
        ),
        Answer::Status(s) => {
            c.write_all(format!("HTTP/1.1 {s} X\r\nContent-Length: 0\r\n\r\n").as_bytes())
        }
        Answer::Short(len, b) => c
            .write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {len}\r\n\r\n").as_bytes())
            .and_then(|()| c.write_all(&b)),
        Answer::Slow(n) => {
            let _ = c.write_all(
                format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", n * 1024).as_bytes(),
            );
            for _ in 0..n {
                if c.write_all(&[7u8; 1024]).is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Ok(())
        }
    };
    let _ = c.flush();
}

struct Fixture {
    dir: PathBuf,
    downloads: Arc<Downloads>,
    events: Receiver<DownloadEvent>,
    shown: Receiver<Change>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn fixture(name: &str) -> Fixture {
    let dir = std::env::temp_dir().join(format!("andruna-downloads-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let shared = dir.join("apps");
    let (ntx, shown) = channel();
    let ntx = Mutex::new(ntx);
    let downloads = Downloads::new(
        Box::new(move |p, path| Ok(Place::new(shared.join(p).join("sdcard"), path))),
        dir.join("cache"),
        Box::new(move |c| {
            let _ = lock(&ntx).send(c);
        }),
    );
    let (tx, events) = channel();
    let tx = Mutex::new(tx);
    downloads.set_sink(Some(Arc::new(move |e| {
        let _ = lock(&tx).send(e);
    })));
    Fixture {
        dir,
        downloads,
        events,
        shown,
    }
}

fn caller() -> Caller {
    Caller {
        uid: 10_042,
        package: "com.example.store".into(),
    }
}

fn request(id: u64, url: String, area: DownloadArea, path: &str) -> DownloadRequest {
    DownloadRequest {
        id,
        url,
        headers: vec!["X-Token: abc".into()],
        area,
        path: path.into(),
        title: String::new(),
        visibility: visibility::VISIBLE_NOTIFY_COMPLETED,
        mime_type: String::new(),
    }
}

/// The events of download `id` until it ended.
fn until_end(f: &Fixture, id: u64) -> Vec<DownloadEvent> {
    let mut out = Vec::new();
    loop {
        let e = f
            .events
            .recv_timeout(Duration::from_secs(30))
            .expect("the download did not end");
        assert_eq!(e.id, id);
        let done = status::is_final(e.status);
        out.push(e);
        if done {
            return out;
        }
    }
}

#[test]
fn a_download_lands_in_shared_storage_and_is_shown() {
    let f = fixture("shared");
    let apk: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
    let body = apk.clone();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s2 = seen.clone();
    let port = serve(move |path, headers| {
        lock(&s2).extend(headers.iter().cloned());
        match path {
            "/start" => Answer::Redirect("/files/app.apk".into()),
            _ => Answer::Body("application/vnd.android.package-archive", body.clone()),
        }
    });
    // A file of that name is there already: the download takes the next.
    let sdcard = f.dir.join("apps").join("com.example.store").join("sdcard");
    std::fs::create_dir_all(sdcard.join("Download")).unwrap();
    std::fs::write(sdcard.join("Download").join("app.apk"), b"old").unwrap();
    let r = f.downloads.start(
        &caller(),
        request(
            3,
            format!("http://127.0.0.1:{port}/start"),
            DownloadArea::Shared,
            "Download/app.apk",
        ),
    );
    assert_eq!(r, Reply::Done);
    let events = until_end(&f, 3);
    assert_eq!(events[0].status, status::RUNNING);
    let last = events.last().unwrap();
    assert_eq!(last.status, status::SUCCESS, "{events:?}");
    assert_eq!(last.path, "Download/app-1.apk");
    assert_eq!(last.bytes, apk.len() as u64);
    assert_eq!(last.total, apk.len() as i64);
    assert_eq!(last.mime_type, "application/vnd.android.package-archive");
    assert_eq!(
        std::fs::read(sdcard.join("Download").join("app-1.apk")).unwrap(),
        apk
    );
    let headers = lock(&seen).clone();
    for want in [
        "X-Token: abc",
        "Accept-Encoding: identity",
        "Connection: close",
    ] {
        assert!(
            headers.iter().any(|h| h == want),
            "{want} not in {headers:?}"
        );
    }
    // Opened again through the provider.
    let (_, size) = f
        .downloads
        .open(&caller(), DownloadArea::Shared, "Download/app-1.apk", "r")
        .unwrap();
    assert_eq!(size, apk.len() as u64);
    // The last notification says it is complete.
    let changes: Vec<Change> = f.shown.try_iter().collect();
    let Some(Change::Posted(p)) = changes.last() else {
        panic!("{changes:?}");
    };
    assert_eq!(p.notification.tag, NOTIFICATION_TAG);
    assert_eq!(p.notification.id, 3);
    assert_eq!(p.notification.progress, None);
    assert_eq!(p.notification.title, "app-1.apk");
    assert_eq!(
        f.downloads
            .delete(&caller(), DownloadArea::Shared, "Download/app-1.apk"),
        Reply::Done
    );
    assert!(!sdcard.join("Download").join("app-1.apk").exists());
}

#[test]
fn a_download_without_destination_goes_to_the_cache() {
    let f = fixture("cache");
    let port =
        serve(|_, _| Answer::Body("application/vnd.android.package-archive", b"PK..".to_vec()));
    let r = f.downloads.start(
        &caller(),
        request(
            4,
            format!("http://127.0.0.1:{port}/get/"),
            DownloadArea::Cache,
            "",
        ),
    );
    assert_eq!(r, Reply::Done);
    let last = until_end(&f, 4).pop().unwrap();
    assert_eq!(
        (last.status, last.path.as_str()),
        (status::SUCCESS, "downloadfile.apk")
    );
    assert!(
        f.dir
            .join("cache")
            .join("com.example.store")
            .join("downloadfile.apk")
            .is_file()
    );
    // Another app cannot name it.
    let other = Caller {
        uid: 10_043,
        package: "com.other".into(),
    };
    assert!(
        f.downloads
            .open(&other, DownloadArea::Cache, "downloadfile.apk", "r")
            .is_err()
    );
}

#[test]
fn failures_end_with_androids_statuses_and_no_file() {
    let f = fixture("failures");
    let port = serve(|path, _| match path {
        "/missing" => Answer::Status(404),
        "/loop" => Answer::Redirect("/loop".into()),
        "/short" => Answer::Short(1000, vec![1; 10]),
        "/weird" => Answer::Status(204),
        _ => Answer::Status(500),
    });
    let cases = [
        ("/missing", 404),
        ("/loop", status::TOO_MANY_REDIRECTS),
        ("/short", status::HTTP_DATA_ERROR),
        ("/weird", status::UNHANDLED_HTTP_CODE),
        ("/broken", 500),
    ];
    for (i, (path, want)) in cases.iter().enumerate() {
        let id = 10 + i as u64;
        let r = f.downloads.start(
            &caller(),
            request(
                id,
                format!("http://127.0.0.1:{port}{path}"),
                DownloadArea::Shared,
                &format!("Download/f{i}.bin"),
            ),
        );
        assert_eq!(r, Reply::Done);
        let last = until_end(&f, id).pop().unwrap();
        assert_eq!(last.status, *want, "{path}");
        assert!(last.path.is_empty());
        let sdcard = f.dir.join("apps").join("com.example.store").join("sdcard");
        assert!(
            !sdcard.join(format!("Download/f{i}.bin")).exists(),
            "{path}"
        );
    }
    // Nothing listens on the port any more: a connection error.
    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    let dead = closed.local_addr().unwrap().port();
    drop(closed);
    f.downloads.start(
        &caller(),
        request(
            30,
            format!("http://127.0.0.1:{dead}/x"),
            DownloadArea::Cache,
            "",
        ),
    );
    assert_eq!(
        until_end(&f, 30).pop().unwrap().status,
        status::HTTP_DATA_ERROR
    );
}

#[test]
fn bad_requests_are_refused() {
    let f = fixture("refused");
    let c = caller();
    let refused = |r: DownloadRequest| {
        matches!(
            f.downloads.start(&c, r),
            Reply::Error {
                code: ErrorCode::Invalid,
                ..
            }
        )
    };
    assert!(refused(request(
        1,
        "ftp://x/y".into(),
        DownloadArea::Cache,
        ""
    )));
    assert!(refused(request(
        1,
        "http://x/y".into(),
        DownloadArea::Shared,
        "Android/data/com.other/files/y"
    )));
    assert!(refused(request(
        1,
        "http://x/y".into(),
        DownloadArea::Cache,
        "named"
    )));
    let mut r = request(1, "http://x/y".into(), DownloadArea::Cache, "");
    r.headers = vec!["X: a\r\nInjected: b".into()];
    assert!(refused(r));
}

#[test]
fn a_cancelled_download_stops_and_leaves_nothing() {
    let f = fixture("cancel");
    let port = serve(|_, _| Answer::Slow(400));
    f.downloads.start(
        &caller(),
        request(
            5,
            format!("http://127.0.0.1:{port}/slow"),
            DownloadArea::Shared,
            "Download/slow.bin",
        ),
    );
    // Wait until it has its file.
    let t = Instant::now();
    loop {
        let e = f.events.recv_timeout(Duration::from_secs(10)).unwrap();
        if !e.path.is_empty() {
            break;
        }
        assert!(t.elapsed() < Duration::from_secs(10));
    }
    assert_eq!(f.downloads.cancel(&caller(), 5), Reply::Done);
    let file = f
        .dir
        .join("apps")
        .join("com.example.store")
        .join("sdcard")
        .join("Download")
        .join("slow.bin");
    let t = Instant::now();
    while file.exists() || !lock(&f.downloads.state).jobs.is_empty() {
        assert!(t.elapsed() < Duration::from_secs(10), "still running");
        std::thread::sleep(Duration::from_millis(50));
    }
    // A cancelled download tells nothing more: it is gone.
    assert!(f.events.try_iter().all(|e| !status::is_final(e.status)));
}
