//! Window settings (ADR 0109, ADR 0166): what size a task window opens
//! at, the size and position the user left each app's window at, and
//! whether its title bar takes the app's color.
//!
//! Two kinds of files under `system\`:
//!
//! - `window-settings.txt`, written by the manager (Settings and the app
//!   page), read by sysd at each window it opens. UTF-8 `key=value` lines:
//!
//!   ```text
//!   default=phone_portrait        the preset of every app without its own
//!   remember=yes|no               open where the user left the window (yes)
//!   titlebar=app|windows          the title bar in the app's color (app) or
//!                                 in the Windows style (ADR 0166)
//!   app.<package>=tablet_landscape   one app's preset
//!   window_owner=app|sysd         who creates task windows: the app
//!                                 process, with sysd as its broker (app,
//!                                 the default; ADR 0172), or sysd's
//!                                 compositor (sysd, the fallback)
//!   ```
//!
//!   Presets: `phone_portrait`, `phone_landscape`, `tablet_portrait`,
//!   `tablet_landscape`, `large`. A missing or unreadable file, an unknown
//!   key or value gives the defaults: phone portrait, remembered, the
//!   app's color, windows owned by the apps. sysd reads `titlebar` again when
//!   the file changes, so it applies to open windows (ADR 0166);
//!   `window_owner` applies to the next window opened. The environment
//!   variable `ANDRUNA_WINDOW_OWNER` (`sysd` or `app`) overrides the file.
//! - `window-sizes\<package>.txt`, written by sysd when the user moves or
//!   resizes the app's window (while remembering is on), deleted by the
//!   manager to reset it ("Reset saved size", or another preset for the
//!   app):
//!
//!   ```text
//!   left=<x>          the outer window's top left corner, screen pixels
//!   top=<y>
//!   width=<dip>       the client size in Windows effective pixels
//!   height=<dip>
//!   ```

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use andruna_compositor::config::{Placement, SizePreset};
use andruna_ipc::is_valid_package_name;

/// Who creates and owns a task window's Windows window (ADR 0172).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WindowOwner {
    /// sysd's compositor (ADR 0055): the fallback.
    Sysd,
    /// The app process; sysd brokers ([`crate::wm::broker`]). The
    /// default (ADR 0172 amendment of 2026-12-07).
    #[default]
    App,
}

impl WindowOwner {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "sysd" => Some(Self::Sysd),
            "app" => Some(Self::App),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Sysd => "sysd",
            Self::App => "app",
        }
    }

    /// `ANDRUNA_WINDOW_OWNER`, when set to a known value.
    pub fn from_env() -> Option<Self> {
        std::env::var("ANDRUNA_WINDOW_OWNER")
            .ok()
            .and_then(|v| Self::parse(&v))
    }
}

/// The manager's window size choices.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowSizeChoices {
    pub default: SizePreset,
    pub remember: bool,
    /// The title bar takes the app's color (ADR 0166); else the Windows
    /// style.
    pub app_title_bar: bool,
    /// Per-package presets.
    pub apps: HashMap<String, SizePreset>,
    /// Who owns task windows (ADR 0172).
    pub window_owner: WindowOwner,
}

impl Default for WindowSizeChoices {
    fn default() -> Self {
        Self {
            default: SizePreset::PhonePortrait,
            remember: true,
            app_title_bar: true,
            apps: HashMap::new(),
            window_owner: WindowOwner::App,
        }
    }
}

impl WindowSizeChoices {
    /// Reads `window-settings.txt` text; what it does not say keeps the
    /// default.
    pub fn parse(text: &str) -> Self {
        let mut c = Self::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let (k, v) = (k.trim(), v.trim());
            match k {
                "default" => {
                    if let Some(p) = SizePreset::parse(v) {
                        c.default = p;
                    }
                }
                "remember" => match v {
                    "yes" => c.remember = true,
                    "no" => c.remember = false,
                    _ => {}
                },
                "titlebar" => match v {
                    "app" => c.app_title_bar = true,
                    "windows" => c.app_title_bar = false,
                    _ => {}
                },
                "window_owner" => {
                    if let Some(o) = WindowOwner::parse(v) {
                        c.window_owner = o;
                    }
                }
                _ => {
                    if let (Some(pkg), Some(p)) = (k.strip_prefix("app."), SizePreset::parse(v))
                        && is_valid_package_name(pkg)
                    {
                        c.apps.insert(pkg.to_string(), p);
                    }
                }
            }
        }
        c
    }

    /// The preset of `package`'s windows.
    pub fn preset_for(&self, package: &str) -> SizePreset {
        self.apps.get(package).copied().unwrap_or(self.default)
    }
}

/// How a package's next window opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowOpening {
    pub preset: SizePreset,
    /// Where the user left it (when remembering is on and it was saved).
    pub placement: Option<Placement>,
}

/// The placements on their way to the disk, by file: the last one of each
/// window. A slow disk delays them and nothing else; the threads that read
/// the windows' messages never write files.
#[derive(Default)]
struct Saves {
    waiting: Option<HashMap<PathBuf, Save>>,
    writing: Option<(PathBuf, Placement)>,
    /// The writer thread runs; it ends when nothing waits.
    running: bool,
}

struct Save {
    settings: WindowSettings,
    package: String,
    placement: Placement,
}

static SAVES: Mutex<Saves> = Mutex::new(Saves {
    waiting: None,
    writing: None,
    running: false,
});
static SAVED: Condvar = Condvar::new();

fn saves() -> MutexGuard<'static, Saves> {
    SAVES.lock().unwrap_or_else(|e| e.into_inner())
}

impl Saves {
    /// The newest placement of `path` that is not on the disk yet.
    fn pending(&self, path: &Path) -> Option<Placement> {
        let waiting = self.waiting.as_ref().and_then(|w| w.get(path));
        waiting.map(|s| s.placement).or_else(|| {
            self.writing
                .as_ref()
                .filter(|(p, _)| p == path)
                .map(|(_, p)| *p)
        })
    }

    fn next(&mut self) -> Option<(PathBuf, Save)> {
        let w = self.waiting.as_mut()?;
        let path = w.keys().next()?.clone();
        w.remove_entry(&path)
    }
}

fn write_saves() {
    let mut g = saves();
    while let Some((path, s)) = g.next() {
        g.writing = Some((path, s.placement));
        drop(g);
        let p = s.placement;
        match s.settings.remember(&s.package, &p) {
            Ok(true) => crate::info!(
                "window_placement_saved",
                package = s.package,
                left = p.left,
                top = p.top,
                width_dip = p.width_dip,
                height_dip = p.height_dip
            ),
            Ok(false) => {}
            Err(e) => crate::warn!("window_placement_failed", package = s.package, error = e),
        }
        g = saves();
        g.writing = None;
        SAVED.notify_all();
    }
    g.running = false;
    SAVED.notify_all();
}

/// Waits until every placement is on the disk, at most `limit`; false when
/// some are not. sysd calls it before it exits.
pub fn finish_saves(limit: Duration) -> bool {
    let end = Instant::now() + limit;
    let mut g = saves();
    while g.running {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        g = SAVED
            .wait_timeout(g, left)
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
    true
}

/// The window size settings in a `system\` directory.
#[derive(Clone, Debug)]
pub struct WindowSettings {
    system: PathBuf,
}

impl WindowSettings {
    /// The settings in `system` (`%LOCALAPPDATA%\Andruna\system`).
    pub fn new(system: PathBuf) -> Self {
        Self { system }
    }

    pub fn settings_file(&self) -> PathBuf {
        self.system.join("window-settings.txt")
    }

    /// The saved placement file of `package` (`None` for a name that is
    /// not a package name).
    pub fn placement_file(&self, package: &str) -> Option<PathBuf> {
        is_valid_package_name(package).then(|| {
            self.system
                .join("window-sizes")
                .join(format!("{package}.txt"))
        })
    }

    /// The manager's current choices (read each time: the manager changes
    /// them while sysd runs).
    pub fn choices(&self) -> WindowSizeChoices {
        fs::read_to_string(self.settings_file())
            .map(|t| WindowSizeChoices::parse(&t))
            .unwrap_or_default()
    }

    /// Whether title bars take the app's color (ADR 0166).
    pub fn app_title_bar(&self) -> bool {
        self.choices().app_title_bar
    }

    /// Who owns the next task window: `ANDRUNA_WINDOW_OWNER`, else the
    /// file's `window_owner`, else the app.
    pub fn window_owner(&self) -> WindowOwner {
        WindowOwner::from_env().unwrap_or_else(|| self.choices().window_owner)
    }

    /// When the manager last wrote its file (`None`: there is none).
    pub fn modified(&self) -> Option<std::time::SystemTime> {
        fs::metadata(self.settings_file()).ok()?.modified().ok()
    }

    /// How `package`'s next window opens.
    pub fn opening(&self, package: &str) -> WindowOpening {
        let c = self.choices();
        WindowOpening {
            preset: c.preset_for(package),
            placement: c.remember.then(|| self.saved(package)).flatten(),
        }
    }

    /// The placement saved for `package`, or on its way to the disk.
    pub fn saved(&self, package: &str) -> Option<Placement> {
        let path = self.placement_file(package)?;
        if let Some(p) = saves().pending(&path) {
            return Some(p);
        }
        let text = fs::read_to_string(path).ok()?;
        parse_placement(&text)
    }

    /// [`Self::remember`] on the writer thread, logged there. Only the last
    /// placement of a window that waits is written.
    pub fn remember_later(&self, package: &str, p: &Placement) {
        let Some(path) = self.placement_file(package) else {
            return;
        };
        let mut g = saves();
        g.waiting.get_or_insert_default().insert(
            path,
            Save {
                settings: self.clone(),
                package: package.to_string(),
                placement: *p,
            },
        );
        if g.running {
            return;
        }
        g.running = true;
        if let Err(e) = std::thread::Builder::new()
            .name("window-placements".into())
            .spawn(write_saves)
        {
            g.running = false;
            crate::warn!("window_placement_failed", package = package, error = e);
        }
    }

    /// Saves where the user left `package`'s window, when remembering is
    /// on; `Ok(false)` when it is off.
    pub fn remember(&self, package: &str, p: &Placement) -> io::Result<bool> {
        if !self.choices().remember {
            return Ok(false);
        }
        let path = self
            .placement_file(package)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "not a package name"))?;
        let text = format!(
            "left={}\ntop={}\nwidth={}\nheight={}\n",
            p.left, p.top, p.width_dip, p.height_dip
        );
        write_replacing(&path, text.as_bytes())?;
        Ok(true)
    }

    /// Forgets `package`'s window: its saved placement and its preset
    /// line in the manager's file (the other lines stay as they are).
    /// Called when the app is uninstalled with its data, so a later
    /// install opens at the default.
    pub fn forget(&self, package: &str) -> io::Result<()> {
        let Some(placement) = self.placement_file(package) else {
            return Ok(());
        };
        // A placement still on its way would bring the file back.
        {
            let mut g = saves();
            if let Some(w) = g.waiting.as_mut() {
                w.remove(&placement);
            }
            while g.writing.as_ref().is_some_and(|(p, _)| *p == placement) {
                g = SAVED.wait(g).unwrap_or_else(|e| e.into_inner());
            }
        }
        match fs::remove_file(&placement) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let file = self.settings_file();
        let Ok(text) = fs::read_to_string(&file) else {
            return Ok(());
        };
        let key = format!("app.{package}");
        let kept: Vec<&str> = text
            .lines()
            .filter(|l| l.split_once('=').is_none_or(|(k, _)| k.trim() != key))
            .collect();
        if kept.len() == text.lines().count() {
            return Ok(());
        }
        let mut out = kept.join("\n");
        out.push('\n');
        write_replacing(&file, out.as_bytes())
    }
}

fn parse_placement(text: &str) -> Option<Placement> {
    let mut v = HashMap::new();
    for line in text.lines() {
        if let Some((k, x)) = line.split_once('=') {
            v.insert(k.trim(), x.trim().parse::<i32>().ok()?);
        }
    }
    let p = Placement {
        left: *v.get("left")?,
        top: *v.get("top")?,
        width_dip: *v.get("width")?,
        height_dip: *v.get("height")?,
    };
    (p.width_dip > 0 && p.height_dip > 0).then_some(p)
}

/// Writes `path` through a temporary file, so a reader never sees half.
fn write_replacing(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "andruna-window-settings-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn choices_parse_with_defaults() {
        assert_eq!(WindowSizeChoices::parse(""), WindowSizeChoices::default());
        let c = WindowSizeChoices::parse(
            "default=tablet_landscape\r\nremember=no\napp.com.example.game=large\n\
             app.not a package=large\napp.org.x=huge\nnonsense\n",
        );
        assert_eq!(c.default, SizePreset::TabletLandscape);
        assert!(!c.remember);
        assert_eq!(c.preset_for("com.example.game"), SizePreset::Large);
        assert_eq!(c.preset_for("org.x"), SizePreset::TabletLandscape);
        assert_eq!(c.apps.len(), 1);
        let bad = WindowSizeChoices::parse("default=huge\nremember=maybe\n");
        assert_eq!(bad, WindowSizeChoices::default());
    }

    /// What the manager writes (ui/tests checks its writer against the
    /// same file).
    #[test]
    fn reads_the_managers_file() {
        let c = WindowSizeChoices::parse(include_str!("../../tests/golden/window-settings.txt"));
        assert_eq!(c.default, SizePreset::TabletLandscape);
        assert!(!c.remember);
        assert_eq!(c.preset_for("com.example.game"), SizePreset::PhoneLandscape);
        assert_eq!(c.preset_for("org.example.notes"), SizePreset::Large);
        assert_eq!(c.apps.len(), 2);
        assert!(!c.app_title_bar);
    }

    #[test]
    fn title_bar_takes_the_app_color_by_default() {
        assert!(WindowSizeChoices::default().app_title_bar);
        assert!(WindowSizeChoices::parse("titlebar=app\n").app_title_bar);
        assert!(!WindowSizeChoices::parse("titlebar=windows\n").app_title_bar);
        assert!(WindowSizeChoices::parse("titlebar=purple\n").app_title_bar);
        let d = dir("titlebar");
        let s = WindowSettings::new(d.clone());
        assert!(s.app_title_bar());
        assert_eq!(s.modified(), None);
        fs::create_dir_all(&d).unwrap();
        fs::write(s.settings_file(), "titlebar=windows\n").unwrap();
        assert!(!s.app_title_bar());
        assert!(s.modified().is_some());
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn windows_are_owned_by_the_apps_by_default() {
        assert_eq!(WindowSizeChoices::default().window_owner, WindowOwner::App);
        assert_eq!(
            WindowSizeChoices::parse("window_owner=app\n").window_owner,
            WindowOwner::App
        );
        assert_eq!(
            WindowSizeChoices::parse("window_owner = sysd\n").window_owner,
            WindowOwner::Sysd
        );
        assert_eq!(
            WindowSizeChoices::parse("window_owner=both\n").window_owner,
            WindowOwner::App
        );
        // The manager's file today has no such line.
        let c = WindowSizeChoices::parse(include_str!("../../tests/golden/window-settings.txt"));
        assert_eq!(c.window_owner, WindowOwner::App);
        for o in [WindowOwner::Sysd, WindowOwner::App] {
            assert_eq!(WindowOwner::parse(o.name()), Some(o));
        }
        let d = dir("owner");
        let s = WindowSettings::new(d.clone());
        if WindowOwner::from_env().is_none() {
            assert_eq!(s.window_owner(), WindowOwner::App);
            fs::create_dir_all(&d).unwrap();
            fs::write(s.settings_file(), "window_owner=sysd\n").unwrap();
            assert_eq!(s.window_owner(), WindowOwner::Sysd);
            fs::write(s.settings_file(), "window_owner=app\n").unwrap();
            assert_eq!(s.window_owner(), WindowOwner::App);
        }
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn placements_are_remembered_per_package_until_deleted() {
        let d = dir("remember");
        let s = WindowSettings::new(d.clone());
        let p = Placement {
            left: -1200,
            top: 40,
            width_dip: 412,
            height_dip: 947,
        };
        // No file: phone portrait, nothing saved.
        assert_eq!(
            s.opening("com.example.app"),
            WindowOpening {
                preset: SizePreset::PhonePortrait,
                placement: None
            }
        );
        assert!(s.remember("com.example.app", &p).unwrap());
        assert_eq!(s.opening("com.example.app").placement, Some(p));
        assert_eq!(s.opening("com.example.other").placement, None);
        assert!(s.remember("..\\evil", &p).is_err());

        // The manager's choices: another preset for the app; remembering
        // off ignores and stops saving placements.
        fs::write(
            s.settings_file(),
            "default=phone_portrait\nremember=no\napp.com.example.app=tablet_portrait\n",
        )
        .unwrap();
        let o = s.opening("com.example.app");
        assert_eq!(o.preset, SizePreset::TabletPortrait);
        assert_eq!(o.placement, None);
        assert!(!s.remember("com.example.other", &p).unwrap());
        assert_eq!(s.saved("com.example.other"), None);

        // Reset: the manager deletes the file.
        fs::write(s.settings_file(), "remember=yes\n").unwrap();
        assert_eq!(s.opening("com.example.app").placement, Some(p));
        fs::remove_file(s.placement_file("com.example.app").unwrap()).unwrap();
        assert_eq!(s.opening("com.example.app").placement, None);

        // A damaged file is no placement.
        let f = s.placement_file("com.example.app").unwrap();
        fs::write(&f, "left=1\ntop=x\nwidth=3\nheight=4\n").unwrap();
        assert_eq!(s.saved("com.example.app"), None);
        fs::write(&f, "left=1\ntop=2\nwidth=0\nheight=4\n").unwrap();
        assert_eq!(s.saved("com.example.app"), None);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn placements_are_written_by_their_own_thread() {
        let d = dir("later");
        let s = WindowSettings::new(d.clone());
        let at = |left| Placement {
            left,
            top: 20,
            width_dip: 412,
            height_dip: 947,
        };
        for left in 0..50 {
            s.remember_later("com.example.app", &at(left));
            // Seen at once, written or not.
            assert_eq!(s.saved("com.example.app"), Some(at(left)));
        }
        s.remember_later("com.example.other", &at(7));
        s.remember_later("..\\evil", &at(8));
        // Forgotten while it may still be on its way: it does not come back.
        s.forget("com.example.other").unwrap();
        assert!(finish_saves(Duration::from_secs(60)));
        let file = s.placement_file("com.example.app").unwrap();
        let text = fs::read_to_string(file).unwrap();
        assert_eq!(parse_placement(&text), Some(at(49)));
        assert_eq!(s.saved("com.example.other"), None);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn forgetting_a_package_keeps_the_other_choices() {
        let d = dir("forget");
        let s = WindowSettings::new(d.clone());
        let p = Placement {
            left: 10,
            top: 20,
            width_dip: 412,
            height_dip: 947,
        };
        fs::create_dir_all(&d).unwrap();
        fs::write(
            s.settings_file(),
            "default=large\nremember=yes\napp.com.example.app=tablet_landscape\napp.com.example.other=phone_landscape\n",
        )
        .unwrap();
        assert!(s.remember("com.example.app", &p).unwrap());
        assert!(s.remember("com.example.other", &p).unwrap());

        s.forget("com.example.app").unwrap();

        assert_eq!(s.saved("com.example.app"), None);
        assert_eq!(s.saved("com.example.other"), Some(p));
        assert_eq!(
            fs::read_to_string(s.settings_file()).unwrap(),
            "default=large\nremember=yes\napp.com.example.other=phone_landscape\n"
        );
        // Nothing to forget, or no files at all: nothing changes.
        s.forget("com.example.app").unwrap();
        s.forget("..\\evil").unwrap();
        WindowSettings::new(d.join("none"))
            .forget("com.example.app")
            .unwrap();
        fs::remove_dir_all(&d).unwrap();
    }
}
