//! An app's toasts through the real guest (ADR 0096, 0200): the test APK
//! (tests/toast-app) shows a toast with a view of its own, then a text
//! toast, then one it cancels. The view is a window of the app's task
//! window (its color is in the window's picture); each toast waits for the
//! one before, and the app is told when a text toast comes and goes. Last,
//! the picture of the window for a problem report (ADR 0261): taken of this
//! window, but not while the app has FLAG_SECURE on it.
//!
//! Needs what crates/andruna-sysd/tests/window_activity.rs needs; skipped
//! without it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::time::{Duration, Instant};

mod common;
use common::app_world::World;

const PACKAGE: &str = "org.andruna.toast";
/// MainActivity.TOAST.
const TOAST: (u8, u8, u8) = (0xff, 0x00, 0xff);

#[test]
fn toasts_wait_for_each_other_and_a_view_is_shown() {
    let Some(world) = World::new("toast") else {
        return;
    };
    assert_eq!(world.install("toast-app/toast.apk"), PACKAGE);
    let supervisor = world.supervisor();
    supervisor.start(PACKAGE).expect("start");
    let window = supervisor
        .windows()
        .window_of(PACKAGE)
        .expect("a task window for the package");
    supervisor
        .wait_resumed(PACKAGE, Duration::from_secs(120))
        .expect("resumed");

    // The share of the window's pixels in the toast's color.
    let share = || {
        let shot = supervisor.windows().screenshot(window).expect("screenshot");
        let hits = shot
            .bgra
            .chunks_exact(4)
            .filter(|p| p[2].abs_diff(TOAST.0) < 24 && p[1] < 24 && p[0].abs_diff(TOAST.2) < 24)
            .count();
        hits as f64 / (shot.bgra.len() / 4) as f64
    };
    let end = Instant::now() + Duration::from_secs(60);
    let mut seen = 0.0f64;
    while seen < 0.005 {
        assert!(
            Instant::now() < end,
            "the toast's view is not in the window (share {seen}); reports: {:?}",
            world.reports(PACKAGE, "toast")
        );
        std::thread::sleep(Duration::from_millis(50));
        seen = seen.max(share());
    }
    println!("toast view: {:.1}% of the window", seen * 100.0);
    // 200 px a side, in the middle of the window (its gravity).
    assert!(
        seen < 0.3,
        "the toast's view has not its size: {:.1}%",
        seen * 100.0
    );
    let shot = supervisor.windows().screenshot(window).expect("screenshot");
    let at = ((shot.height / 2) * shot.width + shot.width / 2) as usize * 4;
    let p = &shot.bgra[at..at + 4];
    assert!(
        p[2] > 230 && p[1] < 24 && p[0] > 230,
        "the toast's view is not in the middle: {p:?}"
    );

    let r = world.wait_ready(PACKAGE, "toast", 0);
    println!("{r:?}");
    let r: Vec<&str> = r.iter().map(String::as_str).collect();
    assert_eq!(
        r,
        [
            "queued",
            "view shown",
            "view hidden",
            "text shown",
            "text hidden",
            "cancelled early",
            "ready"
        ]
    );
    assert!(share() < 0.001, "the toast's view is still there");

    let captures = world.root.join("captures");
    let capture = || {
        supervisor
            .windows()
            .report_capture(PACKAGE, window, &captures)
    };
    let until = |what: &str, want: &dyn Fn(&str) -> bool| {
        let end = Instant::now() + Duration::from_secs(60);
        loop {
            let got = capture();
            if want(&got) {
                return got;
            }
            assert!(Instant::now() < end, "{what}: still {got:?}");
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    let files = || std::fs::read_dir(&captures).map_or(0, |d| d.count());
    until("FLAG_SECURE", &|c| c == "protected");
    let before = files();
    assert_eq!(capture(), "protected");
    assert_eq!(files(), before, "a picture of a protected window");
    // MainActivity clears the flag after 6 s.
    let id = until("without FLAG_SECURE", &|c| c.len() == 32);
    let png = std::fs::read(captures.join(format!("{id}.png"))).expect("the picture");
    let mut r = png::Decoder::new(std::io::Cursor::new(png))
        .read_info()
        .unwrap();
    let mut rgb = vec![0; r.output_buffer_size()];
    let (width, height) = (r.info().width, r.info().height);
    r.next_frame(&mut rgb).unwrap();
    let shot = supervisor.windows().screenshot(window).expect("screenshot");
    assert_eq!((width, height), (shot.width, shot.height));
    // MainActivity.BACKGROUND, in the middle.
    let at = ((height / 2) * width + width / 2) as usize * 3;
    assert_eq!(rgb[at..at + 3], [0x20; 3]);

    supervisor.shutdown();
    let root = world.root.clone();
    drop(world);
    let _ = std::fs::remove_dir_all(&root);
}
