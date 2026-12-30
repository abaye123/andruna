//! A view driven as the Java provider drives it (through
//! [`andruna_webview::jni::call`], the natives' own path) and a small HTTP
//! server that records what it is asked.
#![allow(dead_code)]

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use andruna_webview::{Config, Host, Parent, Proxy, configure, jni};
use serde_json::{Value, json};

/// A request as the server got it.
#[derive(Clone, Debug)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub content_type: Option<String>,
    pub authorization: Option<String>,
    pub body: Vec<u8>,
}

pub struct Server {
    pub origin: String,
    pub requests: Arc<Mutex<Vec<Request>>>,
}

/// Status, further header lines and body for a request.
pub type Serve = fn(&Request) -> (&'static str, String, String);

impl Server {
    pub fn start(serve: Serve) -> Server {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                let seen = seen.clone();
                std::thread::spawn(move || {
                    let _ = one_request(s, serve, &seen);
                });
            }
        });
        Server { origin, requests }
    }

    pub fn seen(&self, path: &str) -> Vec<Request> {
        let r = self.requests.lock().unwrap();
        r.iter().filter(|r| r.path == path).cloned().collect()
    }
}

fn one_request(s: TcpStream, serve: Serve, seen: &Mutex<Vec<Request>>) -> std::io::Result<()> {
    let mut r = BufReader::new(s.try_clone()?);
    let mut line = String::new();
    r.read_line(&mut line)?;
    let mut words = line.split(' ').map(str::to_string);
    let (Some(method), Some(path)) = (words.next(), words.next()) else {
        return Ok(());
    };
    let (mut length, mut content_type, mut authorization) = (0usize, None, None);
    loop {
        let mut h = String::new();
        if r.read_line(&mut h)? == 0 || h == "\r\n" {
            break;
        }
        let Some((k, v)) = h.split_once(':') else {
            continue;
        };
        match k.to_ascii_lowercase().as_str() {
            "content-length" => length = v.trim().parse().unwrap_or(0),
            "content-type" => content_type = Some(v.trim().to_string()),
            "authorization" => authorization = Some(v.trim().to_string()),
            _ => {}
        }
    }
    let mut body = vec![0u8; length];
    r.read_exact(&mut body)?;
    let q = Request {
        method,
        path,
        content_type,
        authorization,
        body,
    };
    seen.lock().unwrap().push(q.clone());
    let (status, headers, body) = serve(&q);
    let mut w = s;
    write!(
        w,
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nConnection: close\r\n{headers}\r\n{body}",
        body.len()
    )
}

/// View 1 of a host with a profile of its own.
pub struct View {
    host: &'static Host,
    pub seen: VecDeque<Value>,
    root: PathBuf,
}

pub fn call(c: Value, data: &[u8]) {
    let r = jni::call(c.to_string().as_bytes(), data.to_vec());
    assert_eq!(r.map(|r| String::from_utf8(r).unwrap()), None, "{c}");
}

impl View {
    pub fn create(name: &str) -> View {
        Self::with_proxy(name, Proxy::Windows)
    }

    pub fn with_proxy(name: &str, proxy: Proxy) -> View {
        let root = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("andruna-webview-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        assert!(configure(Config {
            user_data: root.join("app_webview"),
            suffixes: true,
            parent: Parent::None,
            proxy,
        }));
        let mut v = View {
            host: Host::get(),
            seen: VecDeque::new(),
            root,
        };
        v.send(
            json!({"op": "create", "id": 1, "settings": {"javascript": true},
                   "bounds": {"x": 60, "y": 60, "width": 480, "height": 360, "visible": true}}),
        );
        let created = v.wait("created", |e| e["ev"] == "created");
        assert_eq!(created["ok"], true, "{created}");
        v
    }

    pub fn send(&self, c: Value) {
        call(c, &[]);
    }

    /// The first event that matches, of those not taken yet.
    pub fn wait(&mut self, what: &str, f: impl Fn(&Value) -> bool) -> Value {
        self.wait_for(Duration::from_secs(60), f)
            .unwrap_or_else(|| panic!("no {what} within 60 s; seen {:?}", self.seen))
    }

    pub fn wait_for(&mut self, time: Duration, f: impl Fn(&Value) -> bool) -> Option<Value> {
        if let Some(i) = self.seen.iter().position(&f) {
            return self.seen.remove(i);
        }
        let end = Instant::now() + time;
        while Instant::now() < end {
            match self.host.next_event(Duration::from_millis(50)) {
                Some(e) if f(&e) => return Some(e),
                Some(e) => self.seen.push_back(e),
                None => {}
            }
        }
        None
    }

    pub fn finished(&mut self, url: &str) {
        self.wait(&format!("pageFinished {url}"), |e| {
            e["ev"] == "pageFinished" && e["url"] == url
        });
    }

    pub fn load(&mut self, url: &str) {
        self.send(json!({"op": "load", "id": 1, "url": url}));
        self.finished(url);
    }

    /// The JSON value of a script.
    pub fn eval(&mut self, script: &str) -> Value {
        static TOKEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1000);
        let t = TOKEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.send(json!({"op": "eval", "id": 1, "token": t, "script": script}));
        let r = self.wait("evalResult", |e| e["ev"] == "evalResult" && e["token"] == t);
        serde_json::from_str(r["result"].as_str().unwrap()).unwrap()
    }

    /// Forgets the console messages so far.
    pub fn console_clear(&mut self) {
        self.seen.retain(|e| e["ev"] != "console");
    }

    /// A console message that starts with `prefix`; the rest of it.
    pub fn console(&mut self, prefix: &str) -> String {
        let e = self.wait(prefix, |e| {
            e["ev"] == "console" && e["message"].as_str().unwrap_or("").starts_with(prefix)
        });
        e["message"].as_str().unwrap()[prefix.len()..].to_string()
    }
}

impl Drop for View {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            self.send(json!({"op": "destroy", "id": 1}));
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
