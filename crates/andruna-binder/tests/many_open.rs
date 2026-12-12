//! Many processes open the broker's pipe at once, as when sysd starts
//! servicemanager, the system server and apps together: the broker listens
//! on one instance at a time, so all but one find it taken and must wait for
//! the next one instead of failing (a guest then sees /dev/binder missing).

use std::sync::{Arc, Barrier};

use andruna_binder::host::Server;
use andruna_binder::sys;

#[test]
fn clients_that_open_the_pipe_together_all_get_in() {
    const CLIENTS: usize = 24;
    let name = format!(r"\\.\pipe\Andruna.binder.many-open.{}", std::process::id());
    let _server = Server::start(&name, Box::new(|_| Some(10_000))).expect("broker");
    let start = Arc::new(Barrier::new(CLIENTS));
    let clients: Vec<_> = (0..CLIENTS)
        .map(|_| {
            let name = sys::wide(&name);
            let start = start.clone();
            std::thread::spawn(move || {
                start.wait();
                sys::open_pipe(&name).map(|_| ())
            })
        })
        .collect();
    let failed: Vec<String> = clients
        .into_iter()
        .filter_map(|c| c.join().unwrap().err().map(|e| e.to_string()))
        .collect();
    assert!(
        failed.is_empty(),
        "{} of {CLIENTS} failed: {failed:?}",
        failed.len()
    );
}

#[test]
fn a_pipe_that_does_not_exist_fails_after_the_wait() {
    let name = sys::wide(&format!(
        r"\\.\pipe\Andruna.binder.nobody.{}",
        std::process::id()
    ));
    let t = std::time::Instant::now();
    assert!(sys::open_pipe(&name).is_err());
    assert!(
        t.elapsed() >= std::time::Duration::from_secs(4),
        "{:?}",
        t.elapsed()
    );
}
