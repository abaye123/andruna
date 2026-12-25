//! Whether `WaitNamedPipeW` ends when a busy pipe gets free, inside an
//! AppContainer and outside, by each name of the pipe. WebView2's processes
//! wait like that, without a limit, for their crash handler as they start.

#![cfg(windows)]

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, HANDLE};
use windows::Win32::Security::Isolation::GetAppContainerNamedObjectPath;
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_TYPE_MESSAGE, WaitNamedPipeW,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::core::{HSTRING, Owned};

#[path = "common/contained.rs"]
mod contained;

const VAR: &str = "ANDRUNA_TEST_PIPE_WAIT";
const LIMIT_MS: u32 = 5000;

fn open(name: &str) -> windows::core::Result<Owned<HANDLE>> {
    // SAFETY: a NUL-terminated name; the new handle is owned at once.
    unsafe {
        CreateFileW(
            &HSTRING::from(name),
            (GENERIC_READ | GENERIC_WRITE).0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
        .map(|h| Owned::new(h))
    }
}

/// The pipe is made as `server`, taken, waited for as `client`, and gets
/// free half a second later. What the wait gave and how long it took.
fn wait(server: &str, client: &str) -> String {
    // SAFETY: a NUL-terminated name; the handle is owned at once.
    let pipe = unsafe {
        let h = CreateNamedPipeW(
            &HSTRING::from(server),
            PIPE_ACCESS_DUPLEX,
            PIPE_TYPE_MESSAGE,
            1,
            512,
            512,
            0,
            None,
        );
        if h.is_invalid() {
            return format!("no pipe: {}", windows::core::Error::from_thread());
        }
        Owned::new(h)
    };
    let first = match open(client) {
        Ok(h) => h,
        Err(e) => return format!("not opened: {e}"),
    };
    let name = client.to_string();
    let waiter = std::thread::spawn(move || {
        let at = Instant::now();
        // SAFETY: a NUL-terminated name.
        let ok = unsafe { WaitNamedPipeW(&HSTRING::from(&name), LIMIT_MS) }.as_bool();
        // Whether an instance was free all the same.
        format!(
            "{ok} after {} ms, then open {}",
            at.elapsed().as_millis(),
            open(&name).is_ok()
        )
    });
    std::thread::sleep(Duration::from_millis(500));
    drop(first);
    let raw = pipe.0 as isize;
    std::thread::spawn(move || {
        // SAFETY: the pipe lives until the waiter, which takes it, is done.
        unsafe {
            let _ = DisconnectNamedPipe(HANDLE(raw as *mut _));
            let _ = ConnectNamedPipe(HANDLE(raw as *mut _), None);
        }
    });
    waiter.join().unwrap()
}

#[test]
fn contained_role() {
    if std::env::var(VAR).is_err() {
        return;
    }
    let mut buffer = [0u16; 512];
    let (mut len, mut session) = (0u32, 0u32);
    // SAFETY: a buffer with its length and out pointers.
    unsafe {
        GetAppContainerNamedObjectPath(None, None, Some(&mut buffer), &mut len).unwrap();
        ProcessIdToSessionId(std::process::id(), &mut session).unwrap();
    }
    let path = String::from_utf16_lossy(&buffer);
    let path = path.trim_end_matches('\0');
    let full = format!(r"\\.\pipe\Sessions\{session}\{path}\");
    let local = r"\\.\pipe\LOCAL\".to_string();
    for (i, (s, c)) in [
        (&local, &local),
        (&local, &full),
        (&full, &local),
        (&full, &full),
    ]
    .into_iter()
    .enumerate()
    {
        let kind = |n: &String| if *n == local { "LOCAL" } else { "full" };
        println!(
            "\n#wait made as {} waited as {}: {}",
            kind(s),
            kind(c),
            wait(&format!("{s}wait{i}"), &format!("{c}wait{i}"))
        );
    }
    println!("\n#done");
}

#[test]
fn a_wait_for_a_busy_pipe_ends_when_it_gets_free() {
    if std::env::var(VAR).is_ok() {
        return;
    }
    let plain = format!(r"\\.\pipe\andruna-wait-{}", std::process::id());
    println!("PIPEWAIT outside: {}", wait(&plain, &plain));
    let pkg = contained::Pkg::new();
    let args = ["--exact", "contained_role", "--nocapture"].map(str::to_string);
    let child = pkg.start(&args, &[format!("{VAR}=1")]);
    while let Ok(l) = child.lines.recv_timeout(Duration::from_secs(60)) {
        if l.starts_with("#done") {
            return;
        }
        if let Some(l) = l.strip_prefix('#') {
            println!("PIPEWAIT {l}");
        }
    }
    panic!("the contained process did not finish");
}
