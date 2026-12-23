//! Verified site links (ADR 0249) through the real guest. org.andruna.site
//! (tests/site-app/site) wants the links of four hosts with
//! `android:autoVerify` and of one without; org.andruna.sitecaller
//! (tests/site-app/caller) says which of its links that app would open, and
//! opens the first when it does. While no site could be read every link is
//! the browser's; when two confirmed the app theirs open it, and only
//! theirs; the user's switch ends it and gives it back.
//!
//! The sites are the test's: no network is used and no browser opened.
//!
//! Needs what crates/andruna-sysd/tests/headless.rs needs; skipped without
//! it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use andruna_sysd::passkey::fetch::Unread;
use andruna_sysd::site_links::Sites;

mod common;
use common::app_world::World;

const SITE: &str = "org.andruna.site";
const CALLER: &str = "org.andruna.sitecaller";
/// What the caller says of its links: to the shop, below the wildcard, to
/// the refusing site, to the unreachable one, to the one without
/// `autoVerify`, and to a host that only starts like the shop.
const NONE: &str = "app 0 0 0 0 0 0";
const CONFIRMED: &str = "app 1 1 0 0 0 0";

#[derive(Default)]
struct Web(Mutex<BTreeMap<String, Result<String, Unread>>>);

impl Sites for Web {
    fn read(&self, host: &str) -> Result<String, Unread> {
        let pages = self.0.lock().unwrap();
        pages
            .get(host)
            .cloned()
            .unwrap_or(Err(Unread::Failed("the test's offline site".into())))
    }
}

fn wait_for(world: &World, (package, tag): (&str, &str), from: usize, line: &str) -> usize {
    let t = Instant::now();
    loop {
        let all = world.reports(package, tag);
        if let Some(i) = all.iter().skip(from).position(|l| l == line) {
            println!("  {tag}: {line}");
            return from + i + 1;
        }
        let new = &all[from.min(all.len())..];
        assert!(!new.iter().any(|l| l.starts_with("failed")), "{new:#?}");
        assert!(
            t.elapsed() < Duration::from_secs(120),
            "not within 120 s: {line}; said {new:#?}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn state(allowed: bool, confirmed: u8) -> String {
    format!(
        "state allowed={allowed} {{*.wild.andruna.test={confirmed}, offline.andruna.test=0, \
         plain.andruna.test=0, refused.andruna.test=0, shop.andruna.test={confirmed}}}"
    )
}

#[test]
fn a_link_opens_the_app_its_site_named_and_no_other() {
    let Some(world) = World::new("site-links") else {
        return;
    };
    assert_eq!(world.install("site-app/site.apk"), SITE);
    assert_eq!(world.install("site-app/caller.apk"), CALLER);
    let sup = world.supervisor();
    let web = Arc::new(Web::default());
    let links = sup.set_up_site_links(
        world.root.join("system").join("site-links.json"),
        world.store.clone(),
        web.clone(),
    );
    let idle = Duration::from_secs(20);
    links.sync();
    assert!(links.wait_idle(idle));
    assert_eq!(links.verified(CALLER), None);

    println!("no site can be read:");
    sup.start(SITE).expect("start the site's app");
    let s = wait_for(&world, (SITE, "site"), 0, &state(true, 0));
    sup.start(CALLER).expect("start the caller");
    let c = wait_for(&world, (CALLER, "sitecaller"), 0, NONE);

    println!("two sites name the app:");
    let signer = sup.signers(SITE)[0].clone();
    let page = |package: &str| {
        Ok(format!(
            r#"[{{"relation":["delegate_permission/common.handle_all_urls"],"target":
            {{"namespace":"android_app","package_name":"{package}",
            "sha256_cert_fingerprints":["{signer}"]}}}}]"#
        ))
    };
    {
        let mut pages = web.0.lock().unwrap();
        pages.insert("shop.andruna.test".into(), page(SITE));
        pages.insert("wild.andruna.test".into(), page(SITE));
        pages.insert("refused.andruna.test".into(), page("org.andruna.other"));
        pages.insert("plain.andruna.test".into(), page(SITE));
    }
    links.check(SITE);
    let c = wait_for(&world, (CALLER, "sitecaller"), c, CONFIRMED);
    let opened = "opened https://shop.andruna.test/item?id=1";
    wait_for(&world, (SITE, "site"), s, opened);
    let s = wait_for(&world, (SITE, "site"), s, &state(true, 2));

    println!("the user turns them off:");
    links.set_on(SITE, false).unwrap();
    let c = wait_for(&world, (CALLER, "sitecaller"), c, NONE);
    let s = wait_for(&world, (SITE, "site"), s, &state(false, 2));

    println!("and on:");
    let before = world.reports(SITE, "site").len();
    links.set_on(SITE, true).unwrap();
    wait_for(&world, (CALLER, "sitecaller"), c, CONFIRMED);
    wait_for(&world, (SITE, "site"), s, &state(true, 2));
    wait_for(&world, (SITE, "site"), before, opened);
}
