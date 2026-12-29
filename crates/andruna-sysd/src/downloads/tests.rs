use super::*;

use std::io::{BufRead, BufReader};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{Receiver, channel};
use std::time::SystemTime;

use crate::backup::NotNow;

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
    for u in [
        "http://h:8080/dir/file?q",
        "https://h/",
        "http://[::1]:81/x",
        "https://h:80/x",
    ] {
        assert_eq!(Url::parse(u).unwrap().to_string(), u);
    }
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
    for waiting in [194, 195, 196] {
        assert!(status::is_waiting(waiting) && !status::is_final(waiting));
    }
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
    /// These bytes, then the connection is closed.
    Raw(Vec<u8>),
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
        Answer::Raw(b) => c.write_all(&b),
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

type Busy = Arc<Mutex<Option<SystemTime>>>;

fn hold_data(busy: &Busy) -> HoldData {
    let busy = busy.clone();
    Box::new(move |_| match *lock(&busy) {
        None => Ok(Box::new(())),
        Some(since) => Err(NotNow {
            why: "in use".into(),
            since,
        }),
    })
}

struct Fixture {
    dir: PathBuf,
    downloads: Arc<Downloads>,
    events: Receiver<DownloadEvent>,
    shown: Receiver<Change>,
    /// Since when the app's data is being saved or restored.
    busy: Busy,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn fixture(name: &str) -> Fixture {
    fixture_with(name, Box::new(|_| Ok(Via::Windows)))
}

fn fixture_with(name: &str, way: DownloadWay) -> Fixture {
    let dir = std::env::temp_dir().join(format!("andruna-downloads-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let shared = dir.join("apps");
    let (ntx, shown) = channel();
    let ntx = Mutex::new(ntx);
    let busy = Busy::default();
    let downloads = Downloads::new(
        Box::new(move |p, path| Ok(Place::new(shared.join(p).join("sdcard"), path))),
        dir.join("cache"),
        Box::new(move |c| {
            let _ = lock(&ntx).send(c);
        }),
        Box::new(|_| false),
        way,
        hold_data(&busy),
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
        busy,
    }
}

fn caller() -> Caller {
    Caller {
        uid: 10_042,
        package: "com.example.store".into(),
        pid: 0,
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
        part: DownloadPart::default(),
    }
}

/// The events of download `id` until its attempt ended.
fn until_end(f: &Fixture, id: u64) -> Vec<DownloadEvent> {
    let mut out = Vec::new();
    loop {
        let e = f
            .events
            .recv_timeout(Duration::from_secs(30))
            .expect("the download did not end");
        assert_eq!(e.id, id);
        let done = status::is_final(e.status) || status::is_waiting(e.status);
        out.push(e);
        if done {
            return out;
        }
    }
}

/// While the app's data is saved or restored (ADR 0263) nothing of a
/// download is written there; it goes on after that, or is stopped.
#[test]
fn a_download_waits_while_the_apps_data_is_claimed() {
    let f = fixture("claimed");
    let port = serve(|_, _| Answer::Body("text/plain", b"abc".to_vec()));
    let url = format!("http://127.0.0.1:{port}/a");
    *lock(&f.busy) = Some(SystemTime::now());
    let r = request(1, url.clone(), DownloadArea::Shared, "Download/a.txt");
    assert_eq!(f.downloads.start(&caller(), r), Reply::Done);
    let r = request(2, url.clone(), DownloadArea::Shared, "Download/b.txt");
    assert_eq!(f.downloads.start(&caller(), r), Reply::Done);
    assert!(f.events.recv_timeout(Duration::from_millis(700)).is_err());
    assert!(!f.dir.join("apps").exists());
    // The provider's cache is not in the app's data.
    let r = request(3, url, DownloadArea::Cache, "");
    assert_eq!(f.downloads.start(&caller(), r), Reply::Done);
    assert_eq!(until_end(&f, 3).pop().unwrap().status, status::SUCCESS);
    assert_eq!(f.downloads.cancel(&caller(), 2, 0), Reply::Done);
    *lock(&f.busy) = None;
    assert_eq!(until_end(&f, 1).pop().unwrap().status, status::SUCCESS);
    let at = f.dir.join("apps").join("com.example.store").join("sdcard");
    assert_eq!(
        std::fs::read(at.join("Download").join("a.txt")).unwrap(),
        b"abc"
    );
    assert!(!at.join("Download").join("b.txt").exists());
}

/// The provider forgets a download that is removed while the app's data is
/// saved or restored; its file goes after that, also when sysd ended before.
#[test]
fn a_file_removed_while_the_data_is_claimed_goes_after_it() {
    let f = fixture("removed-late");
    let dir = sdcard(&f).join("Download");
    let put = |n: &str| {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(n), b"old").unwrap();
    };
    let gone = |n: &str| {
        let until = Instant::now() + Duration::from_secs(20);
        while dir.join(n).exists() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        !dir.join(n).exists()
    };
    let delete = |d: &Arc<Downloads>, n: &str| {
        let r = d.delete(&caller(), DownloadArea::Shared, &format!("Download/{n}"));
        assert_eq!(r, Reply::Done);
    };
    for n in ["a", "b", "c", "other"] {
        put(n);
    }
    std::thread::sleep(Duration::from_millis(50));
    *lock(&f.busy) = Some(SystemTime::now());
    delete(&f.downloads, "a");
    delete(&f.downloads, "a");
    delete(&f.downloads, "b");
    std::thread::sleep(Duration::from_millis(700));
    assert_eq!(files(&f), ["a", "b", "c", "other"]);
    *lock(&f.busy) = None;
    assert!(gone("a") && gone("b"));
    assert_eq!(files(&f), ["c", "other"]);

    // A restore put other data in place meanwhile: what came with it is not
    // the removed file.
    *lock(&f.busy) = Some(SystemTime::now());
    delete(&f.downloads, "c");
    std::thread::sleep(Duration::from_millis(50));
    std::fs::rename(sdcard(&f), sdcard(&f).with_file_name("old")).unwrap();
    put("c");
    *lock(&f.busy) = None;
    // Any later removal does what is due.
    delete(&f.downloads, "none");
    assert!(f.downloads.removals.list().files.is_empty());
    assert_eq!(files(&f), ["c"]);

    // The next sysd does it.
    std::thread::sleep(Duration::from_millis(50));
    let forever = Busy::new(Mutex::new(Some(SystemTime::now())));
    let shared = f.dir.join("apps");
    let another = |busy: &Busy| {
        let shared = shared.clone();
        Downloads::new(
            Box::new(move |p, path| Ok(Place::new(shared.join(p).join("sdcard"), path))),
            f.dir.join("next").join("cache"),
            Box::new(|_| {}),
            Box::new(|_| false),
            Box::new(|_| Ok(Via::Windows)),
            hold_data(busy),
        )
    };
    let first = another(&forever);
    delete(&first, "c");
    drop(first);
    assert_eq!(files(&f), ["c"]);
    let _next = another(&Busy::default());
    assert!(gone("c"));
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
        pid: 0,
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
        // Nothing to check the rest against.
        "/short" => Answer::Short(1000, vec![1; 10]),
        "/endless" => Answer::Raw(b"HTTP/1.1 200 OK\r\n\r\nabc".to_vec()),
        "/part" => Answer::Raw(part_of(b"0123456789", 4, "\"v1\"", 10)),
        "/weird" => Answer::Status(204),
        _ => Answer::Status(500),
    });
    let cases = [
        ("/missing", 404),
        ("/loop", status::TOO_MANY_REDIRECTS),
        ("/short", status::CANNOT_RESUME),
        ("/endless", status::CANNOT_RESUME),
        ("/part", status::CANNOT_RESUME),
        ("/weird", status::UNHANDLED_HTTP_CODE),
        ("/broken", status::WAITING_TO_RETRY),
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
    let last = until_end(&f, 30).pop().unwrap();
    assert_eq!((last.status, last.failed), (status::WAITING_TO_RETRY, 1));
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
    assert_eq!(f.downloads.cancel(&caller(), 5, 0), Reply::Done);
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

// --- retry and resume ---------------------------------------------------------

/// A 206 with `body` from `from` on, which says the file is `total` long.
fn part_of(body: &[u8], from: usize, etag: &str, total: usize) -> Vec<u8> {
    let rest = &body[from.min(body.len())..];
    let mut r = format!(
        "HTTP/1.1 206 Partial Content\r\nETag: {etag}\r\nContent-Length: {}\r\n\
         Content-Range: bytes {from}-{}/{total}\r\n\r\n",
        rest.len(),
        (from + rest.len()).saturating_sub(1),
    )
    .into_bytes();
    r.extend_from_slice(rest);
    r
}

/// A 200 that announces all of `body` and closes after `sent` bytes.
fn cut(body: &[u8], sent: usize, etag: &str) -> Vec<u8> {
    let mut r = format!(
        "HTTP/1.1 200 OK\r\n{etag}Content-Type: text/plain\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    r.extend_from_slice(&body[..sent]);
    r
}

fn body(seed: u32, len: u32) -> Vec<u8> {
    (0..len)
        .map(|i| (i.wrapping_mul(31).wrapping_add(seed) % 253) as u8)
        .collect()
}

fn value(headers: &[String], name: &str) -> Option<String> {
    headers.iter().find_map(|h| {
        let (n, v) = h.split_once(':')?;
        n.eq_ignore_ascii_case(name).then(|| v.trim().to_string())
    })
}

/// The next attempt after `e`, as the system server asks for it.
fn next(mut r: DownloadRequest, e: &DownloadEvent) -> DownloadRequest {
    if !e.url.is_empty() {
        r.url = e.url.clone();
    }
    r.part = DownloadPart {
        path: e.path.clone(),
        bytes: e.bytes,
        total: e.total,
        etag: e.etag.clone(),
        failed: e.failed,
    };
    r
}

fn attempt(f: &Fixture, r: &DownloadRequest) -> DownloadEvent {
    assert_eq!(f.downloads.start(&caller(), r.clone()), Reply::Done);
    until_end(f, r.id).pop().unwrap()
}

fn sdcard(f: &Fixture) -> PathBuf {
    f.dir.join("apps").join("com.example.store").join("sdcard")
}

fn files(f: &Fixture) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(sdcard(f).join("Download"))
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

#[test]
fn a_cut_download_goes_on_where_it_ended() {
    let f = fixture("resume");
    let whole = body(1, 300_000);
    let sent = whole.clone();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s2 = seen.clone();
    let port = serve(move |path, headers| {
        let range = value(headers, "Range");
        lock(&s2).push((path.to_string(), range.clone(), value(headers, "If-Match")));
        match (path, range) {
            // Moved for good: later attempts go there at once.
            ("/old", _) => Answer::Raw(
                b"HTTP/1.1 301 Moved\r\nLocation: /new\r\nContent-Length: 0\r\n\r\n".to_vec(),
            ),
            (_, None) => Answer::Raw(cut(&sent, 100_000, "ETag: \"v1\"\r\n")),
            (_, Some(r)) => {
                let from: usize = r["bytes=".len()..r.len() - 1].parse().unwrap();
                let mut a = part_of(&sent, from, "\"v1\"", sent.len());
                // Cut once more.
                if from < 200_000 {
                    a.truncate(a.len() - 50_000);
                }
                Answer::Raw(a)
            }
        }
    });
    let mut r = request(
        40,
        format!("http://127.0.0.1:{port}/old"),
        DownloadArea::Shared,
        "Download/a.bin",
    );
    let one = attempt(&f, &r);
    assert_eq!(one.status, status::WAITING_TO_RETRY);
    assert_eq!((one.bytes, one.total, one.failed), (100_000, 300_000, 1));
    assert_eq!(
        (one.path.as_str(), one.etag.as_str()),
        ("Download/a.bin", "\"v1\"")
    );
    assert_eq!(one.url, format!("http://127.0.0.1:{port}/new"));
    // Bytes that came after the last ones told are not trusted.
    let file = sdcard(&f).join("Download").join("a.bin");
    std::fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap()
        .write_all(b"left over")
        .unwrap();
    r = next(r, &one);
    let two = attempt(&f, &r);
    assert_eq!(
        (two.status, two.bytes, two.failed),
        (status::WAITING_TO_RETRY, 250_000, 1)
    );
    r = next(r, &two);
    let three = attempt(&f, &r);
    assert_eq!(three.status, status::SUCCESS);
    assert_eq!((three.bytes, three.total), (300_000, 300_000));
    assert!(std::fs::read(&file).unwrap() == whole, "another content");
    assert_eq!(files(&f), ["a.bin"]);
    let v1 = Some("\"v1\"".to_string());
    assert_eq!(
        *lock(&seen),
        [
            ("/old".to_string(), None, None),
            ("/new".to_string(), None, None),
            ("/new".to_string(), Some("bytes=100000-".into()), v1.clone()),
            ("/new".to_string(), Some("bytes=250000-".into()), v1),
        ]
    );
}

#[test]
fn versions_are_never_joined() {
    let f = fixture("versions");
    let old = body(2, 50_000);
    let new = body(3, 50_000);
    let port = serve(move |path, headers| {
        if value(headers, "Range").is_none() {
            return Answer::Raw(cut(&old, 20_000, "ETag: \"v1\"\r\n"));
        }
        Answer::Raw(match path {
            "/whole" => cut(&new, new.len(), "ETag: \"v2\"\r\n"),
            "/changed" => b"HTTP/1.1 412 X\r\nContent-Length: 0\r\n\r\n".to_vec(),
            "/range" => b"HTTP/1.1 416 X\r\nContent-Length: 0\r\n\r\n".to_vec(),
            // Servers that do not look at If-Match.
            "/etag" => part_of(&new, 20_000, "\"v2\"", new.len()),
            "/size" => part_of(&new, 20_000, "\"v1\"", new.len() + 1),
            "/place" => part_of(&new, 10_000, "\"v1\"", new.len()),
            _ => b"HTTP/1.1 206 X\r\nContent-Length: 3\r\n\r\nabc".to_vec(),
        })
    });
    for (i, path) in [
        "/whole", "/changed", "/range", "/etag", "/size", "/place", "/none",
    ]
    .iter()
    .enumerate()
    {
        let r = request(
            50 + i as u64,
            format!("http://127.0.0.1:{port}{path}"),
            DownloadArea::Shared,
            "Download/v.bin",
        );
        let one = attempt(&f, &r);
        assert_eq!(one.status, status::WAITING_TO_RETRY, "{path}");
        let two = attempt(&f, &next(r, &one));
        assert_eq!(two.status, status::CANNOT_RESUME, "{path}");
        assert!(two.path.is_empty(), "{path}");
        assert!(files(&f).is_empty(), "{path}");
    }
}

#[test]
fn a_download_that_cannot_be_checked_starts_over() {
    let f = fixture("over");
    let whole = body(4, 40_000);
    let sent = whole.clone();
    let ranges = Arc::new(Mutex::new(0));
    let r2 = ranges.clone();
    let port = serve(move |_, headers| {
        *lock(&r2) += u32::from(value(headers, "Range").is_some());
        Answer::Body("text/plain", sent.clone())
    });
    let dir = sdcard(&f).join("Download");
    std::fs::create_dir_all(&dir).unwrap();
    let mut r = request(
        60,
        format!("http://127.0.0.1:{port}/x"),
        DownloadArea::Shared,
        "Download/o.bin",
    );
    // The system server ended while the download ran, without an ETag: the
    // same file, from the beginning.
    std::fs::write(dir.join("o.bin"), vec![9u8; 30_000]).unwrap();
    r.part = DownloadPart {
        path: "Download/o.bin".into(),
        bytes: 30_000,
        total: 40_000,
        etag: String::new(),
        failed: 2,
    };
    let e = attempt(&f, &r);
    assert_eq!(
        (e.status, e.path.as_str(), e.bytes),
        (status::SUCCESS, "Download/o.bin", 40_000)
    );
    assert!(std::fs::read(dir.join("o.bin")).unwrap() == whole);
    // The partial file is gone.
    std::fs::remove_file(dir.join("o.bin")).unwrap();
    r.part.etag = "\"v1\"".into();
    let e = attempt(&f, &r);
    assert_eq!(e.status, status::SUCCESS);
    assert!(std::fs::read(dir.join("o.bin")).unwrap() == whole);
    // A shorter file of that name is somebody else's.
    std::fs::write(dir.join("o.bin"), b"mine").unwrap();
    let e = attempt(&f, &r);
    assert_eq!(
        (e.status, e.path.as_str()),
        (status::SUCCESS, "Download/o-1.bin")
    );
    assert_eq!(std::fs::read(dir.join("o.bin")).unwrap(), b"mine");
    assert_eq!(*lock(&ranges), 0);
}

#[test]
fn a_download_whose_end_was_not_told_needs_no_request() {
    let f = fixture("whole");
    let dir = sdcard(&f).join("Download");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("w.bin"), b"0123456789").unwrap();
    let mut r = request(
        61,
        "http://site.invalid/none".into(),
        DownloadArea::Shared,
        "Download/w.bin",
    );
    r.part = DownloadPart {
        path: "Download/w.bin".into(),
        bytes: 10,
        total: 10,
        etag: String::new(),
        failed: 0,
    };
    let e = attempt(&f, &r);
    assert_eq!((e.status, e.bytes, e.total), (status::SUCCESS, 10, 10));
    assert_eq!(std::fs::read(dir.join("w.bin")).unwrap(), b"0123456789");
}

#[test]
fn an_unavailable_server_is_asked_five_times() {
    let f = fixture("busy");
    let port = serve(|path, headers| match path {
        "/cut" if value(headers, "Range").is_none() => {
            Answer::Raw(cut(&body(5, 9_000), 4_000, "ETag: \"v1\"\r\n"))
        }
        _ => {
            Answer::Raw(b"HTTP/1.1 503 X\r\nRetry-After: 77\r\nContent-Length: 0\r\n\r\n".to_vec())
        }
    });
    for (id, path, start) in [(70, "/busy", 0), (71, "/cut", 1)] {
        let mut r = request(
            id,
            format!("http://127.0.0.1:{port}{path}"),
            DownloadArea::Shared,
            "Download/b.bin",
        );
        if start == 1 {
            let e = attempt(&f, &r);
            assert_eq!((e.status, e.failed), (status::WAITING_TO_RETRY, 1));
            r = next(r, &e);
        }
        for n in start + 1..5 {
            let e = attempt(&f, &r);
            assert_eq!(
                (e.status, e.failed, e.retry_after),
                (status::WAITING_TO_RETRY, n, 77)
            );
            // What there is of the file stays.
            assert_eq!(files(&f).len() as u32, start);
            r = next(r, &e);
        }
        let e = attempt(&f, &r);
        assert_eq!((e.status, e.failed, e.path.as_str()), (503, 5, ""));
        assert!(files(&f).is_empty());
    }
}

/// A chunked body: `data` in chunks of 1000, with its end when `ended`.
fn chunked(data: &[u8], ended: bool) -> Vec<u8> {
    let mut r = b"HTTP/1.1 200 OK\r\nETag: \"v1\"\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
    for c in data.chunks(1000) {
        r.extend_from_slice(format!("{:x}\r\n", c.len()).as_bytes());
        r.extend_from_slice(c);
        r.extend_from_slice(b"\r\n");
    }
    if ended {
        r.extend_from_slice(b"0\r\n\r\n");
    }
    r
}

#[test]
fn a_chunked_download_without_its_end_is_not_whole() {
    let f = fixture("chunked");
    let whole = body(6, 5_000);
    let sent = whole.clone();
    let port = serve(move |path, headers| {
        Answer::Raw(match (path, value(headers, "Range")) {
            ("/whole", _) => chunked(&sent, true),
            (_, None) => chunked(&sent[..3_000], false),
            (_, Some(r)) => {
                assert_eq!(r, "bytes=3000-");
                part_of(&sent, 3_000, "\"v1\"", sent.len())
            }
        })
    });
    for (id, path) in [(80, "/whole"), (81, "/cut")] {
        let r = request(
            id,
            format!("http://127.0.0.1:{port}{path}"),
            DownloadArea::Shared,
            &format!("Download/{id}.bin"),
        );
        let mut e = attempt(&f, &r);
        if id == 81 {
            assert_eq!(
                (e.status, e.bytes, e.total),
                (status::WAITING_TO_RETRY, 3_000, -1)
            );
            e = attempt(&f, &next(r, &e));
        }
        assert_eq!(
            (e.status, e.bytes, e.total),
            (status::SUCCESS, 5_000, 5_000),
            "{path}"
        );
        assert!(std::fs::read(sdcard(&f).join(&e.path)).unwrap() == whole);
    }
}

/// Waits for an event of `id` that has got data.
fn running(f: &Fixture, id: u64) -> DownloadEvent {
    loop {
        let e = f.events.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(!status::is_final(e.status), "{e:?}");
        if e.id == id && e.bytes > 0 {
            return e;
        }
    }
}

/// Serves `whole` in 1 KiB pieces, every 20 ms, from any byte on.
fn slow_server(whole: Vec<u8>) -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let Ok(mut c) = c else { break };
            let whole = whole.clone();
            std::thread::spawn(move || {
                let mut r = BufReader::new(c.try_clone().unwrap());
                let mut from = None;
                loop {
                    let mut h = String::new();
                    if r.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                        break;
                    }
                    if let Some(v) = h.trim_end().strip_prefix("Range: bytes=") {
                        from = v.trim_end_matches('-').parse::<usize>().ok();
                    }
                }
                let answer = match from {
                    None => cut(&whole, whole.len(), "ETag: \"v1\"\r\n"),
                    Some(n) => part_of(&whole, n, "\"v1\"", whole.len()),
                };
                for p in answer.chunks(1024) {
                    if c.write_all(p).is_err() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
            });
        }
    });
    port
}

#[test]
fn a_new_system_server_goes_on_with_a_running_download() {
    let f = fixture("restart");
    let whole = body(7, 200_000);
    let port = slow_server(whole.clone());
    let r = request(
        90,
        format!("http://127.0.0.1:{port}/x"),
        DownloadArea::Shared,
        "Download/r.bin",
    );
    assert_eq!(f.downloads.start(&caller(), r.clone()), Reply::Done);
    // Asked again: the same download, once.
    assert_eq!(f.downloads.start(&caller(), r.clone()), Reply::Done);
    let told = running(&f, 90);
    // Its channel closed; the next one asks while the old attempt may
    // still be in a read.
    f.downloads.reset();
    let r = next(r, &told);
    assert_eq!(f.downloads.start(&caller(), r), Reply::Done);
    let e = until_end(&f, 90).pop().unwrap();
    assert_eq!((e.status, e.bytes), (status::SUCCESS, 200_000));
    assert!(std::fs::read(sdcard(&f).join("Download/r.bin")).unwrap() == whole);
    assert_eq!(files(&f), ["r.bin"]);
    // One end only.
    std::thread::sleep(Duration::from_millis(300));
    assert!(f.events.try_iter().next().is_none());
    assert!(lock(&f.downloads.state).jobs.is_empty());
}

#[test]
fn a_paused_download_keeps_its_file_and_goes_on() {
    let f = fixture("pause");
    let whole = body(8, 200_000);
    let port = slow_server(whole.clone());
    let r = request(
        91,
        format!("http://127.0.0.1:{port}/x"),
        DownloadArea::Shared,
        "Download/p.bin",
    );
    assert!(matches!(
        f.downloads.cancel(&caller(), 91, 200),
        Reply::Error { .. }
    ));
    f.downloads.start(&caller(), r.clone());
    running(&f, 91);
    let wifi = status::QUEUED_FOR_WIFI;
    assert_eq!(f.downloads.cancel(&caller(), 91, wifi), Reply::Done);
    let e = until_end(&f, 91).pop().unwrap();
    assert_eq!((e.status, e.failed), (wifi, 0));
    assert_eq!(
        std::fs::metadata(sdcard(&f).join("Download/p.bin"))
            .unwrap()
            .len(),
        e.bytes
    );
    let Some(Change::Posted(p)) = f.shown.try_iter().last() else {
        panic!("no notification");
    };
    assert_eq!(p.notification.progress, None);
    let e = attempt(&f, &next(r, &e));
    assert_eq!(e.status, status::SUCCESS);
    assert!(std::fs::read(sdcard(&f).join("Download/p.bin")).unwrap() == whole);
}

#[test]
fn a_removed_download_leaves_the_name_to_the_next() {
    let f = fixture("name");
    let whole = body(9, 100_000);
    let port = slow_server(whole.clone());
    let url = format!("http://127.0.0.1:{port}/x");
    let r = request(92, url.clone(), DownloadArea::Shared, "Download/n.bin");
    f.downloads.start(&caller(), r);
    running(&f, 92);
    assert_eq!(f.downloads.cancel(&caller(), 92, 0), Reply::Done);
    // Deleted at once, not when the transfer notices.
    assert!(files(&f).is_empty());
    let r = request(93, url, DownloadArea::Shared, "Download/n.bin");
    f.downloads.start(&caller(), r);
    let e = loop {
        let e = f.events.recv_timeout(Duration::from_secs(30)).unwrap();
        if status::is_final(e.status) {
            break e;
        }
    };
    assert_eq!(
        (e.id, e.status, e.path.as_str()),
        (93, status::SUCCESS, "Download/n.bin")
    );
    assert!(std::fs::read(sdcard(&f).join("Download/n.bin")).unwrap() == whole);
}

#[test]
fn downloads_at_once_do_not_mix() {
    let f = fixture("many");
    let port = serve(|path, headers| {
        let n: u32 = path[1..].parse().unwrap();
        let b = body(n, 60_000 + n);
        let etag = format!("\"{n}\"");
        Answer::Raw(match value(headers, "Range") {
            None => cut(&b, 10_000 + n as usize, &format!("ETag: {etag}\r\n")),
            Some(r) => {
                assert_eq!(value(headers, "If-Match").as_deref(), Some(etag.as_str()));
                let from = r["bytes=".len()..r.len() - 1].parse().unwrap();
                part_of(&b, from, &etag, b.len())
            }
        })
    });
    // More than run at once, all with one name.
    let mut left: HashMap<u64, DownloadRequest> = (100..108)
        .map(|id| {
            let r = request(
                id,
                format!("http://127.0.0.1:{port}/{id}"),
                DownloadArea::Shared,
                "Download/m.bin",
            );
            (id, r)
        })
        .collect();
    for r in left.values() {
        assert_eq!(f.downloads.start(&caller(), r.clone()), Reply::Done);
    }
    let mut paths = std::collections::HashSet::new();
    while !left.is_empty() {
        let e = f.events.recv_timeout(Duration::from_secs(30)).unwrap();
        if status::is_waiting(e.status) {
            let r = next(left[&e.id].clone(), &e);
            assert_eq!(f.downloads.start(&caller(), r), Reply::Done);
        } else if status::is_final(e.status) {
            assert_eq!(e.status, status::SUCCESS);
            assert!(left.remove(&e.id).is_some(), "two ends of {}", e.id);
            let got = std::fs::read(sdcard(&f).join(&e.path)).unwrap();
            assert!(got == body(e.id as u32, 60_000 + e.id as u32), "{}", e.id);
            assert!(paths.insert(e.path));
        }
    }
    assert_eq!(files(&f).len(), 8);
}

#[test]
fn the_attempt_before_lets_go_of_the_file_first() {
    let f = fixture("after");
    let whole = body(10, 600_000);
    let sent = whole.clone();
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for (n, c) in l.incoming().enumerate() {
            let Ok(mut c) = c else { break };
            let sent = sent.clone();
            std::thread::spawn(move || {
                let mut r = BufReader::new(c.try_clone().unwrap());
                let mut h = String::new();
                while r.read_line(&mut h).unwrap_or(0) != 0 && !h.ends_with("\r\n\r\n") {}
                if n > 0 {
                    let _ = c.write_all(&part_of(&sent, 300_000, "\"v1\"", sent.len()));
                    return;
                }
                // Wrong after what the next attempt starts from, so that
                // any late write of this one shows; hangs in the middle.
                let mut wrong = sent.clone();
                wrong[300_000..].fill(0xee);
                for p in cut(&wrong, 400_000, "ETag: \"v1\"\r\n").chunks(8192) {
                    let _ = c.write_all(p);
                    std::thread::sleep(Duration::from_millis(5));
                }
                std::thread::sleep(Duration::from_millis(1_500));
                let _ = c.write_all(&[0xee; 200_000]);
            });
        }
    });
    let r = request(
        94,
        format!("http://127.0.0.1:{port}/x"),
        DownloadArea::Shared,
        "Download/l.bin",
    );
    f.downloads.start(&caller(), r.clone());
    let file = sdcard(&f).join("Download/l.bin");
    let t = Instant::now();
    // Until it waits in a read: nothing more comes for a while.
    let mut len = 0;
    loop {
        std::thread::sleep(Duration::from_millis(400));
        let now = std::fs::metadata(&file).map_or(0, |m| m.len());
        if now == len && now >= 300_000 {
            break;
        }
        len = now;
        assert!(t.elapsed() < Duration::from_secs(10), "no data");
    }
    f.downloads.reset();
    let mut r = r;
    r.part = DownloadPart {
        path: "Download/l.bin".into(),
        bytes: 300_000,
        total: 600_000,
        etag: "\"v1\"".into(),
        failed: 0,
    };
    assert_eq!(attempt(&f, &r).status, status::SUCCESS);
    // The first attempt's read has returned by now in any case.
    std::thread::sleep(Duration::from_secs(2));
    assert!(std::fs::read(&file).unwrap() == whole, "both wrote");
}

#[test]
fn a_removal_takes_only_the_downloads_own_file() {
    let f = fixture("own");
    let whole = body(11, 200_000);
    let port = slow_server(whole.clone());
    let r = |id| {
        request(
            id,
            format!("http://127.0.0.1:{port}/x"),
            DownloadArea::Shared,
            "Download/own.bin",
        )
    };
    f.downloads.start(&caller(), r(95));
    running(&f, 95);
    f.downloads.cancel(&caller(), 95, 0);
    f.downloads.start(&caller(), r(96));
    running(&f, 96);
    // The system server deletes by name what the removed one had, late.
    for path in ["Download/own.bin", "download/OWN.bin"] {
        let done = f.downloads.delete(&caller(), DownloadArea::Shared, path);
        assert_eq!(done, Reply::Done);
    }
    assert_eq!(files(&f), ["own.bin"]);
    // One that waits, and whose file the app deleted, does not go on in it.
    let mut old = r(97);
    old.part = DownloadPart {
        path: "Download/own.bin".into(),
        bytes: 1_000,
        total: 200_000,
        etag: "\"v1\"".into(),
        failed: 1,
    };
    f.downloads.start(&caller(), old);
    let mut ended = HashMap::new();
    while ended.len() < 2 {
        let e = f.events.recv_timeout(Duration::from_secs(30)).unwrap();
        if status::is_final(e.status) {
            assert_eq!(e.status, status::SUCCESS);
            assert!(std::fs::read(sdcard(&f).join(&e.path)).unwrap() == whole);
            ended.insert(e.id, e.path);
        }
    }
    assert_eq!(ended[&96], "Download/own.bin");
    assert_eq!(ended[&97], "Download/own-1.bin");
    let t = Instant::now();
    while !lock(&f.downloads.names).is_empty() {
        assert!(t.elapsed() < Duration::from_secs(5), "a name is kept");
        std::thread::sleep(Duration::from_millis(20));
    }
    // Written no more: deleted.
    f.downloads
        .delete(&caller(), DownloadArea::Shared, "Download/own.bin");
    assert_eq!(files(&f), ["own-1.bin"]);
}

#[test]
fn a_download_removed_as_it_ends_leaves_no_file() {
    let f = fixture("end");
    let port = serve(|_, _| Answer::Body("text/plain", body(12, 10)));
    for id in 200..260 {
        let r = request(
            id,
            format!("http://127.0.0.1:{port}/x"),
            DownloadArea::Shared,
            "Download/e.bin",
        );
        f.downloads.start(&caller(), r);
        std::thread::sleep(Duration::from_micros((id - 200) * 500));
        f.downloads.cancel(&caller(), id, 0);
        // As the system server: what the events told before the answer.
        let told = f.events.try_iter().filter(|e| e.id == id).last();
        if let Some(e) = told.filter(|e| !e.path.is_empty()) {
            f.downloads.delete(&caller(), DownloadArea::Shared, &e.path);
        }
        let t = Instant::now();
        while !lock(&f.downloads.state).jobs.is_empty() {
            assert!(t.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(files(&f).is_empty(), "after {id}: {:?}", files(&f));
        assert!(f.events.try_iter().next().is_none(), "{id} told more");
    }
}

/// The fixture's app may not use the local network (ADR 0247).
#[test]
fn a_device_of_the_home_network_is_refused_also_behind_a_redirect() {
    let f = fixture("local");
    let port = serve(|_, _| Answer::Redirect("http://10.255.255.1/x".into()));
    let urls = [
        "http://10.255.255.1/x".to_string(),
        "http://[::ffff:10.255.255.1]/x".to_string(),
        format!("http://127.0.0.1:{port}/away"),
    ];
    for (i, url) in urls.into_iter().enumerate() {
        let id = 60 + i as u64;
        let t = std::time::Instant::now();
        let r = request(id, url.clone(), DownloadArea::Cache, "");
        assert_eq!(f.downloads.start(&caller(), r), Reply::Done);
        let last = until_end(&f, id).pop().unwrap();
        // As a connection that failed, and none was tried: nobody answers
        // at that address, so trying takes longer.
        assert_eq!(last.status, status::WAITING_TO_RETRY, "{url}");
        assert!(last.path.is_empty(), "{url}");
        assert!(t.elapsed() < Duration::from_secs(10), "{url}");
    }
}

/// The app's proxy (ADR 0250) makes its downloads too, and what cannot be
/// read makes none.
#[test]
fn a_download_takes_the_app_s_own_way() {
    use crate::app_network::{Own, Route};
    use crate::app_proxy::{Upstream, Way};
    // The proxy; the site has no address.
    let (tx, asked) = channel();
    let tx = Mutex::new(tx);
    let port = serve(move |target, head| {
        let _ = lock(&tx).send(format!("{target}\n{}", head.join("\n")));
        Answer::Redirect("http://site.invalid/last".into())
    });
    let own = Own {
        kind: crate::app_network::Kind::Http,
        all: false,
        host: "127.0.0.1".into(),
        port,
        login: Some(("me".into(), "s3cret".into())),
    };
    let way = Way {
        upstream: Upstream::Proxy(own),
        route: Route::Auto,
        local_network: false,
        this_pc: false,
        open: Default::default(),
    };
    let f = fixture_with("own-way", Box::new(move |_| Ok(Via::Way(way.clone()))));
    let r = request(
        70,
        "http://site.invalid/first".into(),
        DownloadArea::Cache,
        "",
    );
    assert_eq!(f.downloads.start(&caller(), r), Reply::Done);
    until_end(&f, 70);
    let heads: Vec<String> = asked.try_iter().collect();
    assert!(heads.len() > 1, "{heads:?}");
    assert!(
        heads[0].starts_with("http://site.invalid/first\n"),
        "{heads:?}"
    );
    for h in &heads {
        assert!(h.contains("Proxy-Authorization: Basic bWU6czNjcmV0"), "{h}");
    }
    let f = fixture_with("no-way", Box::new(|_| Err(111)));
    let url = format!("http://127.0.0.1:{port}/direct");
    let r = request(71, url, DownloadArea::Cache, "");
    assert_eq!(f.downloads.start(&caller(), r), Reply::Done);
    assert_eq!(
        until_end(&f, 71).pop().unwrap().status,
        status::WAITING_TO_RETRY
    );
    assert!(asked.try_iter().next().is_none());
}

/// What a name leads to is checked where it is connected to (ADR 0247),
/// whatever proxy Windows looks for: a name that turns to a device of the
/// home network between the two lookups, or that did not resolve at the
/// first, reaches nothing.
#[test]
fn a_name_that_turns_to_the_home_network_is_refused() {
    use crate::app_proxy::test_names;
    use crate::proxy::{Source, WinConfig, set_source};
    const HOME: &[&str] = &["10.255.255.1"];
    type Case = (&'static str, &'static [&'static str], fn() -> Via);
    let cases: [Case; 4] = [
        ("turns.invalid", &["203.0.113.9"], || Via::Windows),
        ("fails-first.invalid", &[], || Via::Windows),
        ("turns-direct.invalid", &["203.0.113.9"], || Via::Direct),
        ("fails-direct.invalid", &[], || Via::Direct),
    ];
    // Windows looks for a proxy and there is none: a direct connection.
    set_source(Source::Fixed(WinConfig {
        auto_detect: true,
        ..WinConfig::default()
    }));
    assert!(crate::proxy::current().pac.is_some());
    for (i, (host, first, via)) in cases.into_iter().enumerate() {
        let f = fixture_with(host, Box::new(move |_| Ok(via())));
        test_names::set(host, &[first, HOME]);
        let id = 80 + i as u64;
        let r = request(id, format!("http://{host}/x"), DownloadArea::Cache, "");
        assert_eq!(f.downloads.start(&caller(), r), Reply::Done);
        let last = until_end(&f, id).pop().unwrap();
        assert_eq!(last.status, status::WAITING_TO_RETRY, "{host}");
        assert!(last.path.is_empty(), "{host}");
        // The connection went by sysd's own lookup, not by one of WinHTTP.
        assert_eq!(test_names::left(host), 0, "{host}");
    }
    set_source(Source::Fixed(WinConfig::default()));
}

/// An app that was not asked for the home network downloads from everywhere
/// else, and a server that does not answer is no answer of a server.
#[test]
fn a_checked_download_arrives_or_waits() {
    use crate::app_proxy::test_names;
    let f = fixture_with("checked", Box::new(|_| Ok(Via::Direct)));
    let whole = body(7, 300_000);
    let sent = whole.clone();
    let port = serve(move |_, _| {
        let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", sent.len());
        Answer::Raw([head.into_bytes(), sent.clone()].concat())
    });
    test_names::set("checked.invalid", &[&["127.0.0.1"], &["127.0.0.1"]]);
    let url = format!("http://checked.invalid:{port}/f");
    let r = request(90, url, DownloadArea::Shared, "Download/f.bin");
    assert_eq!(f.downloads.start(&caller(), r), Reply::Done);
    assert_eq!(until_end(&f, 90).pop().unwrap().status, status::SUCCESS);
    assert_eq!(test_names::left("checked.invalid"), 0);
    let got = std::fs::read(sdcard(&f).join("Download").join("f.bin")).unwrap();
    assert!(got == whole);

    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    let dead = closed.local_addr().unwrap().port();
    drop(closed);
    test_names::set("dead.invalid", &[&["127.0.0.1"], &["127.0.0.1"]]);
    let url = format!("http://dead.invalid:{dead}/f");
    let r = request(91, url, DownloadArea::Cache, "");
    assert_eq!(f.downloads.start(&caller(), r), Reply::Done);
    assert_eq!(
        until_end(&f, 91).pop().unwrap().status,
        status::WAITING_TO_RETRY
    );
}
