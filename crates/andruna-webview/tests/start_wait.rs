//! Browser processes that hang as they start (ADR 0288), with stand-ins in
//! an AppContainer: one whose first thread waits for a busy pipe without
//! end goes on, and all others are left alone. The probe starts them
//! (`andruna-webview-probe start-wait`); no browser, window or guest.

use std::path::Path;
use std::time::Duration;

use andruna_sysd::Layout;
use andruna_sysd::appcontainer::{self, Capability, Launch, Salt};
use std::io::Read;
use std::os::windows::io::AsHandle;

#[test]
fn only_a_browser_process_stuck_at_its_start_is_let_go_on() {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("andruna-start-wait-{}", std::process::id()));
    let install = root.join("install");
    std::fs::create_dir_all(&install).unwrap();
    let exe = install.join("andruna-webview-probe.exe");
    let browser = install.join("msedgewebview2.exe");
    for to in [&exe, &browser] {
        std::fs::copy(env!("CARGO_BIN_EXE_andruna-webview-probe"), to).unwrap();
    }
    let loader =
        Path::new(env!("CARGO_BIN_EXE_andruna-webview-probe")).with_file_name("WebView2Loader.dll");
    if loader.is_file() {
        std::fs::copy(&loader, install.join("WebView2Loader.dll")).unwrap();
    }
    appcontainer::grant_runtime(&install).unwrap();
    let layout = Layout::new(root.clone());
    let name = format!("org.andruna.test.startwait.p{}", std::process::id());
    let salt = Salt::generate().unwrap();
    let sandbox = appcontainer::install(&layout, &name, &salt).unwrap();
    let data = appcontainer::data_dir(&layout, &name);
    let temp = data.join("tmp");
    std::fs::create_dir_all(&temp).unwrap();

    let (mut out_r, out_w) = std::io::pipe().unwrap();
    let p = appcontainer::launch(&Launch {
        sandbox: &sandbox,
        capabilities: &[Capability::Runtime],
        exe: &exe,
        args: &["start-wait".into(), browser.display().to_string()],
        stdio: [None, Some(out_w.as_handle()), Some(out_w.as_handle())],
        inherit: &[],
        job: None,
        environment: Some(&appcontainer::container_environment(&temp)),
        handle_env: None,
        current_dir: Some(&data),
        suspended: false,
        less_privileged: None,
    })
    .unwrap();
    drop(out_w);
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out_r.read_to_string(&mut s);
        s
    });
    let exit = p.wait(Duration::from_secs(40)).unwrap();
    p.kill();
    let out = reader.join().unwrap();
    let _ = appcontainer::uninstall(&layout, &name, &salt);
    let _ = std::fs::remove_dir_all(&root);

    println!("{out}");
    assert_eq!(exit, Some(0), "{out}");
    let (said, results): (Vec<_>, Vec<_>) = out
        .lines()
        .partition(|l| l.starts_with("[andruna-webview] "));
    assert_eq!(
        results,
        [
            "before waits",
            "stuck freed",
            "stuck too freed",
            "reading waits",
            "other file waits",
            "done",
        ]
    );
    // One line for each, without a path, a name or an id.
    assert_eq!(said.len(), 2, "{said:?}");
    assert!(
        said.iter()
            .all(|l| l.contains("its wait was ended (try 1 of 3): ok") && !l.contains('\\'))
    );
}
