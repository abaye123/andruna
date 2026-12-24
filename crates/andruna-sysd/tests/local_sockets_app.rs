//! Named local sockets between the processes of an app (ADR 0272), end to
//! end from an app (`tests/local-sockets-app`): `LocalServerSocket`, native
//! abstract and path sockets, descriptors and credentials, a program that
//! the app starts, an isolated service that must not reach the names, and
//! the end of the process that has them. A second package with the same
//! names runs after it, while the first still has one.
//!
//! Needs what crates/andruna-sysd/tests/window_activity.rs needs; skipped
//! without it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

mod common;
use common::app_world::World;

const PACKAGE: &str = "org.andruna.sockets";

/// What the app reports, whichever of the two it is.
fn want(package: &str) -> Vec<String> {
    let refused = "Connection refused";
    let mut w = vec![format!("before {refused}")];
    for kind in ["ABSTRACT", "FILESYSTEM"] {
        w.push(format!(
            "java {kind} {package} PEER heard hello and read a file from ME uid true"
        ));
    }
    w.push("second bind Address already in use".into());
    for (ty, told) in [(5, "yes"), (2, "yes")] {
        for name in ["abstract", "path"] {
            let end = format!("; knows me yes, told its pid {told}");
            w.push(format!("native {ty} {name} heard hi and read a file{end}"));
            w.push(format!("program {ty} {name} heard a program{end} exit 0"));
        }
    }
    w.push("stranger isolated true".into());
    w.push(format!("stranger abstract {refused}"));
    // It has none of the app's files.
    w.push("stranger path No such file or directory".into());
    w.push("stranger own bound".into());
    w.push(format!("to the stranger {refused}"));
    w.push("dies the end uid true".into());
    w.push(format!("after {refused}"));
    w.push(format!("path after {refused}"));
    w.push("path removed No such file or directory".into());
    w.push("taken again".into());
    w.push("ready".into());
    w
}

#[test]
fn the_processes_of_an_app_connect_by_name_and_those_of_two_apps_do_not() {
    let Some(world) = World::new("local-sockets") else {
        return;
    };
    let other = format!("{PACKAGE}.other");
    for (apk, package) in [("sockets", PACKAGE), ("sockets-other", &other)] {
        assert_eq!(
            world.install(&format!("local-sockets-app/{apk}.apk")),
            package
        );
    }
    let supervisor = world.supervisor();
    for package in [PACKAGE, &other] {
        supervisor.start(package).expect("start");
        let r = world.wait_ready(package, "sockets", 0);
        println!("{r:#?}");
        assert_eq!(r, want(package));
    }
    // The first one had its name all the time.
    assert!(!supervisor.process_ids(PACKAGE).is_empty());

    supervisor.shutdown();
    let root = world.root.clone();
    drop(world);
    let _ = std::fs::remove_dir_all(&root);
}
