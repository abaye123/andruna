//! The capture guard (ADR 0254) with a real second process: `andruna-audio
//! capture --open-only` opens the default input and never starts it, so
//! nothing is recorded. Needs an input; skipped without one unless
//! `ANDRUNA_REQUIRE_AUDIO=1`.

use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

struct KillOnDrop(Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn run(args: &[&str]) -> KillOnDrop {
    KillOnDrop(
        Command::new(env!("CARGO_BIN_EXE_andruna-audio"))
            .args(args)
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    )
}

/// Waits until all of `pids` were reported.
fn wait_for(rx: &Receiver<u32>, pids: &[u32]) {
    let end = Instant::now() + Duration::from_secs(10);
    let mut left = pids.to_vec();
    while !left.is_empty() {
        let p = rx
            .recv_timeout(end.saturating_duration_since(Instant::now()))
            .unwrap_or_else(|_| panic!("not reported: {left:?}"));
        left.retain(|&l| l != p);
    }
}

#[test]
fn a_process_that_opens_the_microphone_is_reported() {
    if andruna_media::devices::default_device(true).is_none() {
        assert!(
            std::env::var_os("ANDRUNA_REQUIRE_AUDIO").is_none(),
            "no audio input"
        );
        eprintln!("skipped: no audio input on this machine");
        return;
    }
    const HOLD: &[&str] = &["capture", "--open-only", "--ms", "20000"];
    let (tx, rx) = channel();
    // One that is there before the guard, and two at once after it.
    let before = run(HOLD);
    std::thread::sleep(Duration::from_secs(2));
    let guard = andruna_media::capture_guard::watch(move |pid| {
        let _ = tx.send(pid);
    })
    .unwrap();
    wait_for(&rx, &[before.0.id()]);
    let t = Instant::now();
    let (one, two) = (run(HOLD), run(HOLD));
    wait_for(&rx, &[one.0.id(), two.0.id()]);
    println!("two more reported after {} ms", t.elapsed().as_millis());
    // Playing is not capturing: opens the output, silent.
    let play = run(&["tone", "--ms", "300", "--amp", "0"]);
    let end = Instant::now() + Duration::from_secs(2);
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        if let Ok(p) = rx.recv_timeout(left) {
            assert_ne!(p, play.0.id(), "a player was reported");
        }
    }
    drop(guard);
    let _ended = run(HOLD);
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(2)),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected),
        "nothing after the guard"
    );
}
