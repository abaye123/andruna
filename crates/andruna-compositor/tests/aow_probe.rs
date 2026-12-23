//! Spike S9 part D (docs/plan/spike-app-owned-window.md): the automatic
//! checks of the `aow_probe` example, which creates a top-level window of
//! the compositor's kind in a process inside a package's AppContainer.
//!
//! The example prints every check; this test only requires that the probe
//! ran to its end and answered for every item of the plan. What each
//! check found is the spike's result, read from the output.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The example's executable: Cargo builds the examples with the tests,
/// into `examples` beside the tests' `deps` directory.
fn example() -> PathBuf {
    let test = std::env::current_exe().unwrap();
    test.parent()
        .and_then(Path::parent)
        .unwrap()
        .join("examples")
        .join("aow_probe.exe")
}

/// Runs the example's `auto` mode; its results file.
fn run(name: &str, extra: &[&str]) -> (bool, String) {
    let out = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("aow-probe-{name}"));
    let _ = std::fs::remove_dir_all(&out);
    let mut cmd = Command::new(example());
    cmd.arg("auto").arg("--out").arg(&out).args(extra);
    // Real input only where nobody uses the desktop.
    if std::env::var_os("GITHUB_ACTIONS").is_some() {
        cmd.arg("--inject");
    }
    let status = cmd.status().expect("the aow_probe example");
    let results = std::fs::read_to_string(out.join("results.txt")).unwrap_or_default();
    (status.success(), results)
}

/// Whether a test may replace the text the user copied: on GitHub, or when
/// asked for with `ANDRUNA_TEST_CLIPBOARD=1`. Putting it back afterwards is
/// not enough: a test that fails loses it, and so do images and long texts.
fn may_use_the_clipboard() -> bool {
    let may = std::env::var_os("GITHUB_ACTIONS").is_some()
        || std::env::var_os("ANDRUNA_TEST_CLIPBOARD").is_some_and(|v| v == "1");
    if !may {
        eprintln!("skipped: replaces the user's clipboard (ANDRUNA_TEST_CLIPBOARD=1 runs it)");
    }
    may
}

#[test]
fn the_probe_answers_for_every_item_inside_an_app_container() {
    if !may_use_the_clipboard() {
        return;
    }
    let (ok, results) = run("appcontainer", &[]);
    assert!(ok, "the probe did not finish:\n{results}");
    for item in 1..=11 {
        let prefix = format!("R {item} ");
        assert!(
            results.lines().any(|l| l.starts_with(&prefix)),
            "no result for item {item}:\n{results}"
        );
    }

    // The same in a less privileged AppContainer (ADR 0114), for the
    // record only: what stops working there is a result, not a failure.
    let (ok, results) = run("lpac", &["--lpac"]);
    eprintln!("less privileged: finished={ok}\n{results}");
}
