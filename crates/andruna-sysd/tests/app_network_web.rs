//! All of an app's connections through its proxy (ADR 0289), for an app with
//! a web page open: tests/webview-activity in a process of the test's own,
//! as sysd's log, which has the app's reports, is one per process.
//!
//! Needs what crates/andruna-sysd/tests/webview_activity.rs needs; skipped
//! without it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::net::TcpListener;
use std::time::{Duration, Instant};

use andruna_ipc::{ProxyKind, ProxyMode};
use andruna_sysd::app_network::{Chosen, Password};

mod common;
use common::app_world::World;

/// A page's browser is not the app's process: it ends with the change too,
/// and the app has pages after it (ADR 0289).
#[test]
fn the_browser_of_a_page_ends_when_all_goes_through_the_proxy() {
    const WEB: &str = "org.andruna.webview";
    let Some(world) = World::new("app-network-web") else {
        return;
    };
    assert_eq!(world.install("webview-activity/webview.apk"), WEB);
    let sup = world.supervisor();
    // A proxy that is down: the pages are the app's own files.
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let page = |after: usize| {
        let end = Instant::now() + Duration::from_secs(90);
        while !world.reports(WEB, "webview")[after..]
            .iter()
            .any(|l| l.starts_with("finished "))
        {
            assert!(
                Instant::now() < end,
                "no page: {:#?}",
                &world.reports(WEB, "webview")[after..]
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    sup.start(WEB).expect("start");
    page(0);
    let jobs = sup.jobs_of(WEB);
    let running: u32 = jobs.iter().map(|j| j.active().unwrap()).sum();
    assert!(running > 1, "the app and its browser: {running}");
    sup.set_app_proxy(
        WEB,
        &Chosen {
            mode: ProxyMode::Own,
            kind: ProxyKind::Http,
            all: true,
            host: "127.0.0.1",
            port,
            user: "me",
            password: Password::Set("s3cret".into()),
        },
    )
    .unwrap();
    for j in &jobs {
        assert_eq!(j.active().unwrap(), 0, "something of before runs on");
    }
    // Its next browser starts with other arguments in the same folder.
    let before = world.reports(WEB, "webview").len();
    sup.start(WEB).expect("start again at once");
    page(before);
    sup.stop(WEB).unwrap();
}
