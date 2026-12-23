//! The WebViews' way out for an app with a proxy or an adapter of its own
//! (ADR 0250).
//!
//! The browser's processes are not the app's: they cannot ask sysd for a
//! connection. So this process, which is in the same container, listens on
//! the loopback, and each connection to it goes on over one that sysd makes.
//! Windows keeps other containers from this address, and the browser gets no
//! other proxy when a connection fails.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The most connections at a time, as sysd's limit for an app.
const MAX_OPEN: usize = 256;

/// Makes sysd's end of a connection.
pub type Connect = Arc<dyn Fn() -> Option<TcpStream> + Send + Sync>;

/// Listens for the process's life; the port.
pub fn start(connect: Connect) -> io::Result<u16> {
    let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = l.local_addr()?.port();
    let open = Arc::new(AtomicUsize::new(0));
    std::thread::Builder::new()
        .name("web-way".into())
        .spawn(move || {
            for s in l.incoming() {
                let Ok(s) = s else { continue };
                if open.fetch_add(1, Ordering::SeqCst) >= MAX_OPEN {
                    open.fetch_sub(1, Ordering::SeqCst);
                    continue;
                }
                let (connect, count) = (connect.clone(), open.clone());
                let started = std::thread::Builder::new()
                    .name("web-way".into())
                    .spawn(move || {
                        if let Some(up) = connect() {
                            relay(s, up);
                        }
                        count.fetch_sub(1, Ordering::SeqCst);
                    });
                if started.is_err() {
                    open.fetch_sub(1, Ordering::SeqCst);
                }
            }
        })?;
    Ok(port)
}

fn relay(a: TcpStream, b: TcpStream) {
    let (Ok(a2), Ok(b2)) = (a.try_clone(), b.try_clone()) else {
        return;
    };
    let back = std::thread::Builder::new()
        .name("web-way-back".into())
        .spawn(move || pass(&b2, &a2));
    if let Ok(t) = back {
        pass(&a, &b);
        let _ = t.join();
    }
}

fn pass(mut from: &TcpStream, mut to: &TcpStream) {
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match from.read(&mut buf) {
            Ok(0) => {
                let _ = to.shutdown(Shutdown::Write);
                return;
            }
            Ok(n) if to.write_all(&buf[..n]).is_ok() => {}
            _ => {
                let _ = from.shutdown(Shutdown::Both);
                let _ = to.shutdown(Shutdown::Both);
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connections_go_over_sysds_or_nowhere() {
        // sysd's end: an echo.
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = l.local_addr().unwrap();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let s = s.unwrap();
                std::thread::spawn(move || pass(&s, &s));
            }
        });
        let port = start(Arc::new(move || TcpStream::connect(at).ok())).unwrap();
        let ts: Vec<_> = (0..4)
            .map(|i| {
                std::thread::spawn(move || {
                    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
                    let text = format!("connection {i}");
                    s.write_all(text.as_bytes()).unwrap();
                    s.shutdown(Shutdown::Write).unwrap();
                    let mut out = String::new();
                    s.read_to_string(&mut out).unwrap();
                    assert_eq!(out, text);
                })
            })
            .collect();
        for t in ts {
            t.join().unwrap();
        }
        let refused = start(Arc::new(|| None)).unwrap();
        let mut s = TcpStream::connect(("127.0.0.1", refused)).unwrap();
        let mut out = Vec::new();
        assert!(matches!(s.read_to_end(&mut out), Ok(0) | Err(_)));
        assert!(out.is_empty());
    }
}
