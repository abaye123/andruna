//! Spike S9 task T1 (docs/plan/spike-results/S9-app-owned-window.md,
//! section 2): the automatic checks of the `aow_security_probe` example,
//! which lets a process in one package's AppContainer act on a window of
//! a process in another package's AppContainer, plainly, less privileged
//! and under each job UI limit.
//!
//! The example prints every check; this test only requires that it ran
//! to its end and that every check answered in every configuration. What
//! each check found is the spike's result, read from the output.

use std::path::{Path, PathBuf};
use std::process::Command;

const CONFIGS: [&str; 10] = [
    "base",
    "lpac",
    "handles",
    "readclipboard",
    "writeclipboard",
    "globalatoms",
    "systemparameters",
    "desktop",
    "displaysettings",
    "exitwindows",
];

const CHECKS: [&str; 23] = [
    "job",
    "find_window",
    "post_keydown",
    "post_char",
    "post_close",
    "send_message",
    "set_window_pos",
    "get_window_text",
    "attach_thread_input",
    "ll_keyboard_hook",
    "raw_input_sink",
    "async_key_state",
    "clipboard_read",
    "clipboard_write",
    "global_atom",
    "system_parameters",
    "create_desktop",
    "display_settings",
    "exit_windows",
    "ime_context",
    "tsf",
    "char_from_launcher",
    "drop_target",
];

const TODAY: [&str; 5] = [
    "attach_before_adopt",
    "adopt",
    "gui_thread_info",
    "shared_focus",
    "shared_key_state",
];

/// The example's executable: Cargo builds the examples with the tests,
/// into `examples` beside the tests' `deps` directory.
fn example() -> PathBuf {
    let test = std::env::current_exe().unwrap();
    test.parent()
        .and_then(Path::parent)
        .unwrap()
        .join("examples")
        .join("aow_security_probe.exe")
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
fn every_check_answers_in_every_configuration() {
    if !may_use_the_clipboard() {
        return;
    }
    let out = Path::new(env!("CARGO_TARGET_TMPDIR")).join("aow-security-probe");
    let _ = std::fs::remove_dir_all(&out);
    let status = Command::new(example())
        .arg("auto")
        .arg("--out")
        .arg(&out)
        .status()
        .expect("the aow_security_probe example");
    let results = std::fs::read_to_string(out.join("results.txt")).unwrap_or_default();
    assert!(status.success(), "the probe did not finish:\n{results}");
    let mut wanted: Vec<String> = Vec::new();
    for config in CONFIGS {
        wanted.extend(CHECKS.iter().map(|c| format!("R {config}.{c} ")));
    }
    wanted.push("R base.webview2 ".into());
    wanted.push("R handles.webview2 ".into());
    wanted.extend(TODAY.iter().map(|c| format!("R today.{c} ")));
    let missing: Vec<&String> = wanted
        .iter()
        .filter(|w| !results.lines().any(|l| l.starts_with(w.as_str())))
        .collect();
    assert!(missing.is_empty(), "no result for {missing:?}:\n{results}");
    // A check that could not run says so; that is not an answer.
    let skipped: Vec<&str> = results
        .lines()
        .filter(|l| l.contains("not exercised: a window is missing"))
        .collect();
    assert!(
        skipped.is_empty(),
        "a configuration did not start:\n{results}"
    );
}
