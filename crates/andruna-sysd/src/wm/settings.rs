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
//!   close_ends_app=yes|no         closing an app's last window ends the app
//!                                 (yes, ADR 0291) or keeps it for a while
//!                                 (no)
//!   app.<package>=tablet_landscape   one app's preset
//!   window_owner=app|sysd         who creates task windows: the app
//!                                 process, with sysd as its broker (app,
//!                                 the default; ADR 0172), or sysd's
//!                                 compositor (sysd, the fallback)
//!   joystick.<package>=arrows|arrows_wasd   the arrow keys (and W, A, S,
//!                                 D) as a touch joystick (ADR 0228); off
//!                                 without the line
//!   windows.<package>=one         the app's documents share its window; without
//!                                 the line each task has its own (ADR 0270)
//!   joystick_radius.<package>=12  the stick's radius in percent of the
//!                                 app window's shorter side (2 to 50)
//!   ```
//!
//!   Presets: `phone_portrait`, `phone_landscape`, `tablet_portrait`,
//!   `tablet_landscape`, `large`. A missing or unreadable file, an unknown
//!   key or value gives the defaults: phone portrait, remembered, the
//!   app's color, windows owned by the apps. sysd reads `titlebar` again when
//!   the file changes, so it applies to open windows (ADR 0166);
//!   `close_ends_app` applies to the next window closed;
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
//!
//!   `<package>@2.txt` and on are the places of the app's further windows
//!   (ADR 0270): the second one open at a time, the third.
//! - `joystick\<package>.txt`, written by sysd when the user chooses the
//!   app's stick center in its window ("Set stick position", ADR 0228),
//!   deleted by the manager ("Reset stick position"): `x=` and `y=`,
//!   fractions (0 to 1) of the app window's width and height.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use andruna_compositor::config::{Placement, SizePreset};
use andruna_compositor::input::joystick::JoystickConfig;
use andruna_compositor::input::pointer::SwipeBack;
use andruna_ipc::is_valid_package_name;
use andruna_ipc::window::MAX_FURTHER_WINDOWS;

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
    /// The two-finger touchpad swipe that goes back (ADR 0290).
    pub swipe_back: SwipeBack,
    /// Closing an app's last window ends the app (ADR 0291).
    pub close_ends_app: bool,
    /// Per-package presets.
    pub apps: HashMap<String, SizePreset>,
    /// Who owns task windows (ADR 0172).
    pub window_owner: WindowOwner,
    /// The apps with the arrow keys as a touch joystick (ADR 0228), and
    /// whether W, A, S and D steer too.
    pub joysticks: HashMap<String, bool>,
    /// The apps whose tasks share one window (ADR 0270).
    pub one_window: HashSet<String>,
    /// The stick radius chosen for an app, percent of its window's
    /// shorter side.
    pub joystick_radii: HashMap<String, u32>,
}

impl Default for WindowSizeChoices {
    fn default() -> Self {
        Self {
            default: SizePreset::PhonePortrait,
            remember: true,
            app_title_bar: true,
            swipe_back: SwipeBack::Off,
            close_ends_app: false,
            apps: HashMap::new(),
            window_owner: WindowOwner::App,
            joysticks: HashMap::new(),
            one_window: HashSet::new(),
            joystick_radii: HashMap::new(),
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
                "swipe_back" => match v {
                    "off" => c.swipe_back = SwipeBack::Off,
                    "left" => c.swipe_back = SwipeBack::Left,
                    "right" => c.swipe_back = SwipeBack::Right,
                    _ => {}
                },
                "close_ends_app" => match v {
                    "yes" => c.close_ends_app = true,
                    "no" => c.close_ends_app = false,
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
                    } else if let Some(pkg) = k.strip_prefix("joystick.")
                        && is_valid_package_name(pkg)
                    {
                        match v {
                            "arrows" => c.joysticks.insert(pkg.to_string(), false),
                            "arrows_wasd" => c.joysticks.insert(pkg.to_string(), true),
                            _ => None,
                        };
                    } else if let Some(pkg) = k.strip_prefix("windows.")
                        && is_valid_package_name(pkg)
                    {
                        match v {
                            "one" => c.one_window.insert(pkg.to_string()),
                            "several" => c.one_window.remove(pkg),
                            _ => false,
                        };
                    } else if let (Some(pkg), Ok(r)) =
                        (k.strip_prefix("joystick_radius."), v.parse::<u32>())
                        && is_valid_package_name(pkg)
                        && (2..=50).contains(&r)
                    {
                        c.joystick_radii.insert(pkg.to_string(), r);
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

    /// The saved placement file of `package`'s window in `slot`: 0 is the
    /// first one, 1 the second one open at a time.
    fn placement_file_at(&self, package: &str, slot: usize) -> Option<PathBuf> {
        let first = self.placement_file(package)?;
        Some(match slot {
            0 => first,
            _ => first.with_file_name(format!("{package}@{}.txt", slot + 1)),
        })
    }

    /// Whether `package`'s tasks get windows of their own (ADR 0270).
    pub fn several_windows(&self, package: &str) -> bool {
        !self.choices().one_window.contains(package)
    }

    /// The saved stick center file of `package` (ADR 0228).
    pub fn joystick_file(&self, package: &str) -> Option<PathBuf> {
        is_valid_package_name(package)
            .then(|| self.system.join("joystick").join(format!("{package}.txt")))
    }

    /// `package`'s joystick, when the manager turned it on (ADR 0228):
    /// its keys and radius, and the center the user chose (else the
    /// default). `menu_text` names the window menu's item.
    pub fn joystick(&self, package: &str, menu_text: &str) -> Option<JoystickConfig> {
        let c = self.choices();
        let wasd = *c.joysticks.get(package)?;
        let mut j = JoystickConfig {
            wasd,
            menu_text: menu_text.to_string(),
            ..Default::default()
        };
        if let Some(r) = c.joystick_radii.get(package) {
            j.radius = *r as f32 / 100.0;
        }
        if let Some(a) = self
            .joystick_file(package)
            .and_then(|f| fs::read_to_string(f).ok())
            .and_then(|t| parse_anchor(&t))
        {
            j.anchor = a;
        }
        Some(j.clamped())
    }

    /// Saves the stick center the user chose for `package` (fractions of
    /// its window; values out of range are refused).
    pub fn save_joystick_anchor(&self, package: &str, x: f32, y: f32) -> io::Result<()> {
        let unit = |v: f32| v.is_finite() && (0.0..=1.0).contains(&v);
        if !unit(x) || !unit(y) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a stick center outside the window",
            ));
        }
        let path = self
            .joystick_file(package)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "not a package name"))?;
        write_replacing(&path, format!("x={x}\ny={y}\n").as_bytes())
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
        self.opening_at(package, 0)
    }

    /// How the next one in `slot` opens.
    pub fn opening_at(&self, package: &str, slot: usize) -> WindowOpening {
        let c = self.choices();
        WindowOpening {
            preset: c.preset_for(package),
            placement: c.remember.then(|| self.saved_at(package, slot)).flatten(),
        }
    }

    /// The placement saved for `package`.
    pub fn saved(&self, package: &str) -> Option<Placement> {
        self.saved_at(package, 0)
    }

    fn saved_at(&self, package: &str, slot: usize) -> Option<Placement> {
        let text = fs::read_to_string(self.placement_file_at(package, slot)?).ok()?;
        parse_placement(&text)
    }

    /// Saves where the user left `package`'s window, when remembering is
    /// on; `Ok(false)` when it is off.
    pub fn remember(&self, package: &str, p: &Placement) -> io::Result<bool> {
        self.remember_at(package, 0, p)
    }

    /// [`WindowSettings::remember`] of the window in `slot`.
    pub fn remember_at(&self, package: &str, slot: usize, p: &Placement) -> io::Result<bool> {
        if !self.choices().remember {
            return Ok(false);
        }
        let path = self
            .placement_file_at(package, slot)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "not a package name"))?;
        let text = format!(
            "left={}\ntop={}\nwidth={}\nheight={}\n",
            p.left, p.top, p.width_dip, p.height_dip
        );
        write_replacing(&path, text.as_bytes())?;
        Ok(true)
    }

    /// Forgets `package`'s windows: their saved placements and its preset
    /// line in the manager's file (the other lines stay as they are).
    /// Called when the app is uninstalled with its data, so a later
    /// install opens at the default.
    pub fn forget(&self, package: &str) -> io::Result<()> {
        if !is_valid_package_name(package) {
            return Ok(());
        }
        let placements =
            (0..=MAX_FURTHER_WINDOWS).map(|slot| self.placement_file_at(package, slot));
        for f in placements.chain([self.joystick_file(package)]).flatten() {
            match fs::remove_file(&f) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        let file = self.settings_file();
        let Ok(text) = fs::read_to_string(&file) else {
            return Ok(());
        };
        let keys = [
            format!("app.{package}"),
            format!("joystick.{package}"),
            format!("joystick_radius.{package}"),
            format!("windows.{package}"),
        ];
        let kept: Vec<&str> = text
            .lines()
            .filter(|l| {
                l.split_once('=')
                    .is_none_or(|(k, _)| !keys.iter().any(|key| k.trim() == key))
            })
            .collect();
        if kept.len() == text.lines().count() {
            return Ok(());
        }
        let mut out = kept.join("\n");
        out.push('\n');
        write_replacing(&file, out.as_bytes())
    }
}

fn parse_anchor(text: &str) -> Option<(f32, f32)> {
    let (mut x, mut y) = (None, None);
    for line in text.lines() {
        match line.split_once('=') {
            Some((k, v)) if k.trim() == "x" => x = v.trim().parse::<f32>().ok(),
            Some((k, v)) if k.trim() == "y" => y = v.trim().parse::<f32>().ok(),
            _ => {}
        }
    }
    let unit = |v: f32| v.is_finite() && (0.0..=1.0).contains(&v);
    let (x, y) = (x?, y?);
    (unit(x) && unit(y)).then_some((x, y))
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
    fn joysticks_are_per_app_and_off_by_default() {
        let d = dir("joystick");
        let s = WindowSettings::new(d.clone());
        assert_eq!(s.joystick("com.example.game", "Set"), None);
        fs::create_dir_all(&d).unwrap();
        fs::write(
            s.settings_file(),
            "joystick.com.example.game=arrows_wasd\njoystick_radius.com.example.game=20\n\
             joystick.org.other=arrows\njoystick.org.bad=keys\n\
             joystick_radius.org.other=90\njoystick.not a package=arrows\n",
        )
        .unwrap();
        let j = s.joystick("com.example.game", "Set").unwrap();
        assert!(j.wasd);
        assert_eq!(j.radius, 0.2);
        assert_eq!(
            j.anchor,
            andruna_compositor::input::joystick::DEFAULT_ANCHOR
        );
        assert_eq!(j.menu_text, "Set");
        let o = s.joystick("org.other", "Set").unwrap();
        assert!(!o.wasd);
        // A radius out of range is ignored.
        assert_eq!(
            o.radius,
            andruna_compositor::input::joystick::DEFAULT_RADIUS
        );
        assert_eq!(s.joystick("org.bad", "Set"), None);
        assert_eq!(s.choices().joysticks.len(), 2);

        // The chosen center is kept per app.
        s.save_joystick_anchor("com.example.game", 0.5, 0.25)
            .unwrap();
        assert_eq!(
            s.joystick("com.example.game", "Set").unwrap().anchor,
            (0.5, 0.25)
        );
        assert_eq!(s.joystick("org.other", "Set").unwrap().anchor.0, 0.2);
        assert!(
            s.save_joystick_anchor("com.example.game", 1.5, 0.0)
                .is_err()
        );
        assert!(
            s.save_joystick_anchor("com.example.game", f32::NAN, 0.0)
                .is_err()
        );
        assert!(s.save_joystick_anchor("..\\x", 0.5, 0.5).is_err());
        // A broken file gives the default center.
        fs::write(s.joystick_file("org.other").unwrap(), "x=2\ny=0.5\n").unwrap();
        assert_eq!(s.joystick("org.other", "Set").unwrap().anchor.0, 0.2);

        // Uninstalling forgets the app's joystick.
        s.forget("com.example.game").unwrap();
        assert_eq!(s.joystick("com.example.game", "Set"), None);
        assert!(!s.joystick_file("com.example.game").unwrap().exists());
        assert!(s.joystick("org.other", "Set").is_some());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn an_app_has_several_windows_until_the_user_says_one() {
        let d = dir("several");
        let s = WindowSettings::new(d.clone());
        let app = "com.example.app";
        assert!(s.several_windows(app));
        fs::create_dir_all(&d).unwrap();
        fs::write(
            s.settings_file(),
            "default=large\nwindows.com.example.app=one\nwindows.org.b=several\n\
             windows.org.c=two\nwindows.no package=one\n",
        )
        .unwrap();
        assert!(!s.several_windows(app));
        assert!(s.several_windows("org.b") && s.several_windows("org.c"));

        // Each window has its own place, and all go with the app.
        let at = |left| Placement {
            left,
            top: 0,
            width_dip: 400,
            height_dip: 800,
        };
        for slot in 0..3 {
            assert!(s.remember_at(app, slot, &at(slot as i32)).unwrap());
        }
        assert!(s.remember_at("com.example.app2", 1, &at(9)).unwrap());
        for slot in 0..3 {
            assert_eq!(s.opening_at(app, slot).placement, Some(at(slot as i32)));
        }
        assert_eq!(s.saved(app), Some(at(0)));
        assert_eq!(s.opening_at(app, 3).placement, None);
        assert!(s.remember_at("..\\evil", 1, &at(1)).is_err());
        s.forget(app).unwrap();
        for slot in 0..3 {
            assert_eq!(s.saved_at(app, slot), None);
        }
        assert_eq!(s.saved_at("com.example.app2", 1), Some(at(9)));
        assert!(s.several_windows(app));
        let _ = fs::remove_dir_all(&d);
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
        assert_eq!(c.swipe_back, SwipeBack::Left);
        assert!(c.close_ends_app);
    }

    #[test]
    fn closing_a_window_keeps_the_app_by_default() {
        let read = |t: &str| WindowSizeChoices::parse(t).close_ends_app;
        assert!(!read(""));
        assert!(read("close_ends_app=yes\n"));
        assert!(!read("close_ends_app=yes\nclose_ends_app=no\n"));
        assert!(!read("close_ends_app=1\n"));
    }

    #[test]
    fn the_touchpad_swipe_is_off_by_default() {
        let read = |t: &str| WindowSizeChoices::parse(t).swipe_back;
        assert_eq!(read(""), SwipeBack::Off);
        assert_eq!(read("swipe_back=left\n"), SwipeBack::Left);
        assert_eq!(read("swipe_back=right\n"), SwipeBack::Right);
        assert_eq!(read("swipe_back=right\nswipe_back=off\n"), SwipeBack::Off);
        assert_eq!(read("swipe_back=up\n"), SwipeBack::Off);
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
