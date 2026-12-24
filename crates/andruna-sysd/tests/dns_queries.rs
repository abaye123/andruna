//! An app's raw DNS queries, end to end (ADR 0065): `tests/dns-app` asks
//! through `android.net.DnsResolver`, whose answers come through a
//! descriptor in a message queue, and through the NDK's `android_res_*`.
//! The names need no network. What a server answers is checked only when
//! this PC reaches one, unless `ANDRUNA_REQUIRE_NETWORK=1`.
//!
//! Needs what crates/andruna-sysd/tests/window_activity.rs needs; skipped
//! without it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::time::Duration;

mod common;
use common::app_world::World;

const PACKAGE: &str = "org.andruna.dns";

#[test]
fn an_app_makes_raw_dns_queries() {
    let Some(world) = World::new("dns-queries") else {
        return;
    };
    assert_eq!(world.install("dns-app/dns.apk"), PACKAGE);
    let online = std::net::TcpStream::connect_timeout(
        &"1.1.1.1:443".parse().unwrap(),
        Duration::from_secs(5),
    )
    .is_ok();
    let supervisor = world.supervisor();
    supervisor.start(PACKAGE).expect("start");
    let r = world.wait_ready(PACKAGE, "dns", 0);
    println!("{r:#?}");
    let (net, local): (Vec<&str>, Vec<&str>) = r
        .iter()
        .map(String::as_str)
        .filter(|l| *l != "ready" && !l.starts_with("active "))
        .partition(|l| l.starts_with("online "));
    assert_eq!(
        local,
        [
            "two rcode 0 [192.0.2.7] and rcode 0 [192.0.2.8]",
            "raw rcode 0 message 1 end 127.0.0.1",
            "raw six rcode 0 message 1 end 0.0.0.1",
            "unsupported rcode 4 message 0",
            "absent error 1 ENONET",
            "broken error 1 EINVAL",
            "canceled told 0 descriptors left 0",
            "ndk sent ready 1 rcode 0 length 43 id 258 end 127.0.0.1 closed 1",
            // EMSGSIZE, EINVAL.
            "ndk small ready 1 error 90 closed 1",
            "ndk broken ready 1 error 22 closed 1",
            "ndk first ready 1 rcode 0 length 43 id 0 end 192.0.2.7 closed 1",
            "ndk second ready 1 rcode 0 length 43 id 0 end 192.0.2.8 closed 1",
            "ndk canceled 1 closed 1",
            "ndk absent 1 handle 1 name 1",
        ]
    );
    // The PC's network, when it has one.
    assert!(
        r.iter()
            .any(|l| l == "active none" || l == "active rcode 0 [192.0.2.9]"),
        "{r:?}"
    );
    if online {
        assert_eq!(
            net,
            [
                "online rcode 0 as getaddrinfo true",
                "online missing rcode 3 message 0",
                "online alias rcode 0 message 1",
            ]
        );
    } else {
        assert!(
            std::env::var_os("ANDRUNA_REQUIRE_NETWORK").is_none(),
            "this PC cannot reach 1.1.1.1:443"
        );
        eprintln!("skipped: this PC cannot reach 1.1.1.1:443");
    }
    supervisor.shutdown();
    let root = world.root.clone();
    drop(world);
    let _ = std::fs::remove_dir_all(&root);
}
