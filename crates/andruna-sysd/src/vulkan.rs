//! Whether apps see Vulkan on this PC, and the features that say so
//! (ADR 0265).
//!
//! andruna-app measures it (`--vulkan-probe`) in a process of its own, so
//! sysd never loads the graphics driver. The answer holds until sysd ends.
//!
//! The user may turn Vulkan off for all apps, for a PC whose driver
//! misbehaves with it (the manager's settings page), in `system` of sysd's
//! data folder:
//!
//! ```text
//! graphics-settings.txt
//! vulkan=yes|no   apps see Vulkan where the driver has it (yes: the default)
//! ```
//!
//! It is read at each start of an app: the app's process then has no
//! Vulkan library, and the system server no longer declares the features.

use std::collections::HashMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Tells an app's process that it has Vulkan (andruna-app's `VULKAN_VAR`).
pub const ENV: &str = "ANDRUNA_VULKAN=1";

const SETTINGS_FILE: &str = "graphics-settings.txt";

/// Only an explicit `no` turns Vulkan off; the last line decides.
fn parse_allowed(text: &str) -> bool {
    let mut on = true;
    for line in text.lines() {
        if let Some((k, v)) = line.split_once('=')
            && k.trim() == "vulkan"
        {
            on = v.trim() != "no";
        }
    }
    on
}

/// [`features`], or none when the user turned Vulkan off in `system`
/// (`%LOCALAPPDATA%\Andruna\system`): what an app that starts now gets.
pub fn for_apps(app_exe: &Path, system: &Path) -> Vec<String> {
    if std::fs::read_to_string(system.join(SETTINGS_FILE)).is_ok_and(|t| !parse_allowed(&t)) {
        return vec![];
    }
    features(app_exe)
}

/// A driver that takes longer to start is not one apps can use. Measured:
/// 45 ms for the driver itself.
const TIMEOUT: Duration = Duration::from_secs(10);

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// The Vulkan features of the PC, `name=version` each, as `app_exe`
/// (andruna-app) finds them; empty when apps get no Vulkan: no usable
/// driver, or no `libvulkan.so` installed.
pub fn features(app_exe: &Path) -> Vec<String> {
    static KNOWN: Mutex<Option<HashMap<PathBuf, Vec<String>>>> = Mutex::new(None);
    // Held while measuring: a second caller wants the same answer.
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    let known = known.get_or_insert_default();
    if let Some(v) = known.get(app_exe) {
        return v.clone();
    }
    let v = match probe(app_exe) {
        Ok(v) => v,
        Err(e) => {
            crate::warn!("vulkan_probe_failed", error = e);
            vec![]
        }
    };
    crate::info!("vulkan", features = v.join(","));
    known.insert(app_exe.to_path_buf(), v.clone());
    v
}

fn probe(app_exe: &Path) -> std::io::Result<Vec<String>> {
    use std::os::windows::process::CommandExt as _;
    let lib = app_exe.with_file_name("gles").join("vulkan/libvulkan.so");
    if !lib.is_file() || !app_exe.is_file() {
        return Ok(vec![]);
    }
    let mut child = Command::new(app_exe)
        .arg("--vulkan-probe")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()?;
    let end = Instant::now() + TIMEOUT;
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if Instant::now() > end {
            let _ = child.kill();
            let _ = child.wait();
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    if !status.success() {
        return Err(std::io::Error::other(format!("ended with {status}")));
    }
    // A few short lines, which fit the pipe while nobody reads.
    let mut out = String::new();
    if let Some(mut o) = child.stdout.take() {
        o.read_to_string(&mut out)?;
    }
    Ok(parse(&out))
}

/// The lines that are features; anything else a driver prints is not.
fn parse(out: &str) -> Vec<String> {
    out.lines()
        .map(str::trim)
        .filter(|l| {
            l.split_once('=').is_some_and(|(n, v)| {
                n.starts_with("android.hardware.vulkan.")
                    && !n.contains([',', ' '])
                    && v.parse::<i32>().is_ok()
            })
        })
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_feature_lines_count() {
        assert_eq!(
            parse(
                "driver says hello\r\nandroid.hardware.vulkan.level=0\r\nandroid.hardware.vulkan.version=4194307\nx=1\n"
            ),
            [
                "android.hardware.vulkan.level=0",
                "android.hardware.vulkan.version=4194307"
            ]
        );
        assert!(parse("").is_empty());
    }

    #[test]
    fn only_no_turns_it_off() {
        for on in [
            "",
            "vulkan=yes\n",
            "vulkan=maybe",
            "other=no",
            "vulkan=no\nvulkan=yes",
        ] {
            assert!(parse_allowed(on), "{on}");
        }
        for off in [
            "vulkan=no",
            "x=1\r\n vulkan = no \r\n",
            "vulkan=yes\nvulkan=no\n",
        ] {
            assert!(!parse_allowed(off), "{off}");
        }
    }

    #[test]
    fn without_the_library_there_is_no_vulkan() {
        let exe = std::env::current_exe().unwrap();
        assert!(features(&exe).is_empty());
    }
}
