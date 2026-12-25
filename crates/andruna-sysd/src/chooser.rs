//! Which app takes what an app opens or shares (ADR 0187, stage 4): the
//! system server finds the activities that handle an intent, sysd asks the
//! user with a dialog of the manager ([`andruna_ipc::ChooserDialog`]) and
//! keeps an "Always".
//!
//! An answer that is kept is a line in `system\open-by-default\<package>.txt`,
//! the file of the app that was chosen: what it is about (the intent's
//! action and its scheme or type), the activity, and the activities that
//! were offered, separated by tabs. The manager deletes the file when the
//! user clears the app's defaults, sysd when the app is uninstalled. When
//! an activity that was not offered then handles the same, the user is
//! asked again, as on Android.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use andruna_ipc::broker::ChooseTarget;
use andruna_ipc::{ChooserDialog, ChooserTarget, DialogBody, choice};

use crate::dialogs::{Dialogs, RequestError};
use crate::{info, warn};

/// The most activities one question offers.
pub const MAX_TARGETS: usize = 200;

const DIR: &str = "open-by-default";

/// The activity the system server offers for the camera window (ADR 0240;
/// java/services `PictureCapture.ACTIVITY`).
pub const CAMERA: &str = "com.android.camera.CameraActivity";
/// The one for Windows' file dialog (`Pickers.ACTIVITY`).
pub const FILES: &str = "com.android.documentsui.picker.PickActivity";
/// The one for Windows' passkey dialog, beside what credential providers
/// offer (ADR 0282; `CredentialSession.PASSKEY`).
pub const PASSKEY: &str = "org.andruna.credentials.Passkey";

/// The name (`l10n`) of a target that is no app's; `None` for one that has
/// its own (Windows' handler of a URI).
fn own_name(activity: &str) -> Option<&'static str> {
    match activity {
        crate::share::ACTIVITY => Some("share_with_windows"),
        CAMERA => Some("chooser_camera"),
        FILES => Some("chooser_files"),
        PASSKEY => Some("chooser_passkey"),
        _ => None,
    }
}

/// The kept answers.
pub struct Defaults {
    dir: PathBuf,
    /// Held while files are changed.
    writing: Mutex<()>,
}

fn name(t: &ChooseTarget) -> String {
    format!("{}/{}", t.package, t.activity)
}

/// A field of a line: no separators in it.
fn field(s: &str) -> bool {
    !s.is_empty() && !s.contains(['\t', '\n', '\r'])
}

impl Defaults {
    /// `system` is Andruna's `system` directory.
    pub fn new(system: &Path) -> Self {
        Self {
            dir: system.join(DIR),
            writing: Mutex::new(()),
        }
    }

    fn file(&self, package: &str) -> Option<PathBuf> {
        andruna_ipc::is_valid_package_name(package).then(|| self.dir.join(format!("{package}.txt")))
    }

    fn lines(&self, package: &str) -> Vec<String> {
        self.file(package)
            .and_then(|f| std::fs::read_to_string(f).ok())
            .map(|t| t.lines().map(str::to_string).collect())
            .unwrap_or_default()
    }

    /// The target of `targets` the user always wants for `key`.
    pub fn find(&self, key: &str, targets: &[ChooseTarget]) -> Option<usize> {
        targets.iter().position(|t| {
            self.lines(&t.package).iter().any(|l| {
                let mut f = l.split('\t');
                f.next() == Some(key) && f.next() == Some(t.activity.as_str()) && {
                    let offered: Vec<&str> = f.collect();
                    targets.iter().all(|t| offered.contains(&name(t).as_str()))
                }
            })
        })
    }

    /// Keeps `targets[chosen]` for `key`, in place of what was kept.
    pub fn keep(&self, key: &str, targets: &[ChooseTarget], chosen: usize) -> io::Result<()> {
        let t = &targets[chosen];
        let names: Vec<String> = targets.iter().map(name).collect();
        if !field(key) || !names.iter().all(|n| field(n)) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let file = self.file(&t.package).ok_or(io::ErrorKind::InvalidInput)?;
        let _writing = self.writing.lock().unwrap_or_else(|e| e.into_inner());
        std::fs::create_dir_all(&self.dir)?;
        for e in std::fs::read_dir(&self.dir)? {
            let path = e?.path();
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            let rest: Vec<&str> = text
                .lines()
                .filter(|l| l.split('\t').next() != Some(key))
                .collect();
            if rest.len() == text.lines().count() {
                continue;
            }
            if rest.is_empty() {
                std::fs::remove_file(&path)?;
            } else {
                write(&path, &rest.join("\n"))?;
            }
        }
        let mut lines = self.lines(&t.package);
        lines.push(format!("{key}\t{}\t{}", t.activity, names.join("\t")));
        write(&file, &lines.join("\n"))
    }

    /// Nothing opens with `package` by itself any more.
    pub fn forget(&self, package: &str) -> io::Result<()> {
        let Some(file) = self.file(package) else {
            return Ok(());
        };
        let _writing = self.writing.lock().unwrap_or_else(|e| e.into_inner());
        match std::fs::remove_file(file) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

/// Replaces `path` in one step: the manager and other calls read it.
fn write(path: &Path, text: &str) -> io::Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, format!("{text}\n"))?;
    std::fs::rename(&tmp, path)
}

/// Asks the user which of `targets` takes what `package` starts, or
/// answers with what is kept for `key` (empty: nothing is kept and "Always"
/// is not offered). `None` when the dialog was closed.
pub fn choose(
    defaults: &Defaults,
    dialogs: &Dialogs,
    package: &str,
    title: &str,
    key: &str,
    targets: &[ChooseTarget],
    timeout: Duration,
) -> Result<Option<usize>, RequestError> {
    let offer_always = field(key) && !targets.is_empty();
    if offer_always && let Some(i) = defaults.find(key, targets) {
        info!(
            "chooser_default",
            package = package,
            about = key,
            target = name(&targets[i])
        );
        return Ok(Some(i));
    }
    let dialog = ChooserDialog {
        title: title.to_string(),
        targets: targets
            .iter()
            .map(|t| ChooserTarget {
                package: t.package.clone(),
                activity: t.activity.clone(),
                label: t.label.clone(),
                ..Default::default()
            })
            .collect(),
        offer_always,
    };
    let outcome = dialogs.request(package, DialogBody::Chooser(dialog.clone()), timeout)?;
    let chosen = match outcome.choice {
        choice::DISMISSED => None,
        c => dialog.chosen(c),
    };
    info!(
        "chooser_answered",
        package = package,
        about = key,
        targets = targets.len(),
        target = chosen.map_or_else(|| "-".into(), |(i, _)| name(&targets[i])),
        always = chosen.is_some_and(|(_, always)| always)
    );
    if let Some((i, true)) = chosen
        && let Err(e) = defaults.keep(key, targets, i)
    {
        warn!("chooser_default_not_kept", package = package, error = e);
    }
    Ok(chosen.map(|(i, _)| i))
}

/// Fills in what the dialog shows of each app, in the manager's locale:
/// `app` gives a package's label and icon, `activity` an activity's own
/// label (asked only where an app is offered more than once), and `text`
/// is a text of `l10n`, for what is no app. A target of an app that came
/// with a label keeps it (an entry of a credential provider, ADR 0282): the
/// app's own is then the detail, so the user sees whose entry it is.
pub fn describe(
    dialog: &mut ChooserDialog,
    text: impl Fn(&str) -> String,
    app: impl Fn(&str) -> (String, String),
    activity: impl Fn(&str, &str) -> Option<String>,
) {
    let packages: Vec<String> = dialog.targets.iter().map(|t| t.package.clone()).collect();
    for t in &mut dialog.targets {
        if t.package.is_empty()
            && let Some(name) = own_name(&t.activity)
        {
            t.label = text(name);
        }
    }
    for t in dialog.targets.iter_mut().filter(|t| !t.package.is_empty()) {
        let (name, icon) = app(&t.package);
        t.icon_png = icon;
        if !t.label.is_empty() {
            t.detail = name;
            continue;
        }
        t.label = name;
        if packages.iter().filter(|p| **p == t.package).count() > 1 {
            t.detail = activity(&t.package, &t.activity)
                .filter(|l| *l != t.label)
                .unwrap_or_default();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(package: &str) -> ChooseTarget {
        ChooseTarget {
            package: package.into(),
            activity: format!("{package}.Share"),
            label: String::new(),
        }
    }

    fn defaults(name: &str) -> Defaults {
        let dir =
            std::env::temp_dir().join(format!("andruna-chooser-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Defaults::new(&dir)
    }

    #[test]
    fn an_answer_is_kept_until_another_app_comes() {
        let d = defaults("kept");
        let two = [target("com.example.a"), target("com.example.b")];
        assert_eq!(d.find("VIEW geo:", &two), None);
        d.keep("VIEW geo:", &two, 1).unwrap();
        assert_eq!(d.find("VIEW geo:", &two), Some(1));
        assert_eq!(d.find("VIEW tel:", &two), None);
        // One less is no reason to ask, one more is.
        assert_eq!(d.find("VIEW geo:", &two[1..]), Some(0));
        let three = [two[0].clone(), two[1].clone(), target("com.example.c")];
        assert_eq!(d.find("VIEW geo:", &three), None);
        d.keep("VIEW geo:", &three, 0).unwrap();
        assert_eq!(d.find("VIEW geo:", &three), Some(0));
        assert_eq!(d.find("VIEW geo:", &two), Some(0), "only the last answer");
    }

    #[test]
    fn a_forgotten_app_is_asked_about_again() {
        let d = defaults("forgotten");
        let two = [target("com.example.a"), target("com.example.b")];
        d.keep("VIEW geo:", &two, 0).unwrap();
        d.keep("SEND text/plain", &two, 1).unwrap();
        d.forget("com.example.a").unwrap();
        d.forget("com.example.never").unwrap();
        assert_eq!(d.find("VIEW geo:", &two), None);
        assert_eq!(d.find("SEND text/plain", &two), Some(1));
    }

    #[test]
    fn what_would_break_the_file_is_not_kept() {
        let d = defaults("broken");
        assert!(d.keep("VIEW\tgeo:", &[target("com.example.a")], 0).is_err());
        assert!(d.keep("VIEW geo:", &[target("..\\x")], 0).is_err());
        let windows = ChooseTarget {
            package: String::new(),
            ..target("w")
        };
        assert!(d.keep("VIEW geo:", &[windows], 0).is_err());
    }

    #[test]
    fn the_dialog_names_apps_and_tells_their_activities_apart() {
        let t = |package: &str, activity: &str, label: &str| ChooserTarget {
            package: package.into(),
            activity: activity.into(),
            label: label.into(),
            ..Default::default()
        };
        let mut d = ChooserDialog {
            title: String::new(),
            targets: vec![
                t("com.example.chat", "Message", ""),
                t("com.example.chat", "Status", ""),
                t("com.example.mail", "Compose", ""),
                t("", "WindowsHandler", "Outlook"),
                t("", crate::share::ACTIVITY, ""),
                t("", CAMERA, ""),
                t("", FILES, ""),
                t("com.example.keys", "Provider", "Noa"),
                t("com.example.keys", "Provider", "Dan"),
                t("", PASSKEY, ""),
            ],
            offer_always: false,
        };
        describe(
            &mut d,
            |name| format!("text {name}"),
            |p| (format!("label of {p}"), format!("{p}.png")),
            |_, a| Some(a.to_string()),
        );
        let shown: Vec<_> = d
            .targets
            .iter()
            .map(|t| (t.label.as_str(), t.detail.as_str(), t.icon_png.as_str()))
            .collect();
        assert_eq!(
            shown,
            [
                (
                    "label of com.example.chat",
                    "Message",
                    "com.example.chat.png"
                ),
                (
                    "label of com.example.chat",
                    "Status",
                    "com.example.chat.png"
                ),
                ("label of com.example.mail", "", "com.example.mail.png"),
                ("Outlook", "", ""),
                ("text share_with_windows", "", ""),
                ("text chooser_camera", "", ""),
                ("text chooser_files", "", ""),
                ("Noa", "label of com.example.keys", "com.example.keys.png"),
                ("Dan", "label of com.example.keys", "com.example.keys.png"),
                ("text chooser_passkey", "", ""),
            ]
        );
    }
}
