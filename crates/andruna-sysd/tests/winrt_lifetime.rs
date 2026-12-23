//! A thread that never joined COM may use Windows Runtime classes while the
//! last thread that did join leaves it (`winrt::keep`). Without `keep` COM
//! unloads the DLL whose code the first is running.
//!
//! The first use of a class decides for the whole process, so each try is a
//! process of its own: this test runs itself again, with the other thread
//! leaving a little later each time.

use std::process::Command;
use std::sync::mpsc::channel;
use std::time::Duration;

use andruna_sysd::winrt;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};

const DELAY: &str = "ANDRUNA_TEST_COM_DELAY_US";

#[test]
fn classes_stay_when_the_last_thread_leaves_com() {
    if let Ok(us) = std::env::var(DELAY) {
        return one_try(Duration::from_micros(us.parse().unwrap()));
    }
    let failed: Vec<u32> = (1..=12)
        .map(|ms| ms * 1000)
        .filter(|us| {
            let out = Command::new(std::env::current_exe().unwrap())
                .env(DELAY, us.to_string())
                .output()
                .unwrap();
            !out.status.success()
        })
        .collect();
    assert!(failed.is_empty(), "ended by delays (us) {failed:?}");
}

fn one_try(delay: Duration) {
    winrt::keep();
    let (joined, wait) = channel();
    let other = std::thread::spawn(move || {
        // SAFETY: a balanced pair on this thread, which holds nothing of
        // the runtime.
        unsafe {
            RoInitialize(RO_INIT_MULTITHREADED).unwrap();
            joined.send(()).unwrap();
            let t = std::time::Instant::now();
            while t.elapsed() < delay {
                std::hint::spin_loop();
            }
            RoUninitialize();
        }
    });
    wait.recv().unwrap();
    for _ in 0..3 {
        andruna_sensors::host::present();
    }
    other.join().unwrap();
}
