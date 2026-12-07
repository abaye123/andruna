//! The tier 1 gate (issue 20): does Google's check-in server issue an
//! Android ID to Andruna's honest identity (this PC's manufacturer and
//! model, Andruna's own brand, product, device and fingerprint)?
//!
//! It sends one first check-in, the request microG's check-in client
//! makes, built from [`DeviceIdentity::of_this_pc`], to Google's server,
//! and reports the answer. It contacts Google, so it is ignored in CI and
//! run by hand on the maintainer's PC:
//!
//! ```text
//! cargo test -p andruna-sysd --test microg_checkin -- --ignored --nocapture
//! ```
//!
//! It passes when an Android ID is issued and fails, with the server's
//! answer, when it is not.

use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use andruna_sysd::checkin::{self, Request, Response};
use andruna_sysd::identity::DeviceIdentity;

mod common;

/// The guard: once a test has its private root, the user's real data
/// cannot be resolved in this process.
#[test]
fn a_test_cannot_reach_the_users_data() {
    let root = common::private_root("guard");
    assert!(root.starts_with(std::env::temp_dir()), "{}", root.display());
    let err = andruna_sysd::Layout::for_current_user().unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
    let _ = std::fs::remove_dir_all(&root);
}

/// A random-looking 64-bit value from the clock and the process.
fn random() -> u64 {
    let t = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64;
    let mut x = t ^ (u64::from(std::process::id()) << 32) ^ 0x9e37_79b9_7f4a_7c15;
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^ (x >> 33)
}

/// The user's first language as Android writes a locale (`en_US`).
fn locale() -> String {
    let tags = andruna_sysd::locales::current();
    let tag = tags.first().map_or("en-US", String::as_str);
    let parts: Vec<&str> = tag.split('-').collect();
    match parts.last() {
        Some(r) if parts.len() > 1 && r.len() == 2 => format!("{}_{}", parts[0], r),
        _ => parts[0].to_string(),
    }
}

#[test]
#[ignore = "contacts Google's check-in server; run by hand (issue 20 gate)"]
fn google_issues_an_android_id_to_andrunas_identity() {
    let id = DeviceIdentity::of_this_pc();
    let pin = andruna_sysd::microg::pin();
    let gms = pin
        .packages
        .iter()
        .find(|p| p.name == andruna_sysd::microg::GMS)
        .unwrap();
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    // A locally administered Wi-Fi address, as microG makes one.
    let mac = format!("{:012x}", (random() & 0xfcff_ffff_ffff) | 0x0200_0000_0000);
    // A serial made the way sysd makes an installation's, in a private
    // root: the test never touches the user's Andruna data.
    let root = common::private_root("checkin");
    let serial = andruna_sysd::serial::get_or_create(&root).unwrap();
    let _ = std::fs::remove_dir_all(&root);
    let req = Request {
        identity: &id,
        gms_version: gms.version_code,
        locale: locale(),
        time_zone: "UTC".into(),
        now_ms,
        logging_id: random() >> 1,
        mac,
        serial,
    };
    println!("identity: {id:#?}");
    println!(
        "serial {}, locale {}, time zone {}",
        req.serial, req.locale, req.time_zone
    );

    let dir = std::env::temp_dir().join(format!("andruna-checkin-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let body = dir.join("request.bin");
    let answer = dir.join("response.bin");
    std::fs::write(&body, req.encode()).unwrap();
    let out = Command::new("curl.exe")
        .args(["-sS", "--max-time", "60", "-X", "POST"])
        .args(["-H", &format!("Content-Type: {}", checkin::CONTENT_TYPE)])
        .args(["-A", &checkin::user_agent(&id)])
        .arg("--data-binary")
        .arg(format!("@{}", body.display()))
        .arg("-o")
        .arg(&answer)
        .args(["-w", "%{http_code}"])
        .arg(checkin::URL)
        .output()
        .expect("curl.exe runs");
    let status = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let data = std::fs::read(&answer).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&dir);
    println!(
        "HTTP {status}, {} bytes; curl: {}",
        data.len(),
        String::from_utf8_lossy(&out.stderr).trim()
    );
    let decoded = Response::decode(&data);
    println!("response: {decoded:#?}");
    match decoded.as_ref().and_then(Response::issued) {
        Some(android_id) => println!("GATE: Android ID issued: {android_id:x}"),
        None => panic!(
            "GATE: no Android ID issued to Andruna's identity (HTTP {status}, body {:?})",
            String::from_utf8_lossy(&data[..data.len().min(300)])
        ),
    }
}
