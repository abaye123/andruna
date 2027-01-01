//! The starting window (ADR 0165): what the launcher shows at once, before
//! sysd runs, until the app's task window replaces it.
//!
//! It is a task window of the launcher's own compositor, made from the
//! same [`WindowSpec`] sysd uses for the app (title, icon, AppUserModelID,
//! size preset or remembered placement, chrome in the UI language) with the
//! splash the package's install resolved from its theme
//! (`app\<package>\starting-window.txt`, [`andruna_pkg::theme`]). sysd's
//! task window opens hidden at the starting window's place, draws the same
//! splash, and shows over it with the app's first frame; the launcher then
//! closes its window.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;

use andruna_compositor::chrome::ChromeText;
use andruna_compositor::compositor::{
    Compositor, Event, Splash, SplashColors, WindowId, WindowSpec,
};
use andruna_compositor::sys::shell;
use andruna_pkg::theme::{self, StartingWindow};

use crate::l10n::{self, Lang};

// The window size settings sysd reads (ADR 0109), shared as source: the
// starting window opens where sysd's task window would.
#[allow(dead_code)]
#[path = "../../andruna-sysd/src/wm/settings.rs"]
mod window_settings;

/// A starting window on screen.
pub struct Shown {
    pub compositor: Compositor,
    pub window: WindowId,
    pub events: Receiver<Event>,
    /// Its window handle, for sysd.
    pub hwnd: isize,
}

/// `%LOCALAPPDATA%\Andruna`, or the `--root` given.
pub fn data_root(root: Option<&Path>) -> Option<PathBuf> {
    match root {
        Some(r) => Some(r.to_path_buf()),
        None => std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("Andruna")),
    }
}

/// What the starting window of an installed package shows.
pub struct Look {
    pub title: String,
    pub icon: Option<PathBuf>,
    pub splash_icon: Option<PathBuf>,
    pub light: SplashColors,
    pub dark: SplashColors,
    /// The title bar's color from the app's theme in light and dark mode
    /// (ADR 0166), as sysd's window starts with it.
    pub caption_light: Option<u32>,
    pub caption_dark: Option<u32>,
}

/// The look of `package` from its directory under `root`; `None` when it
/// is not installed (the launch then reports that, without a window).
pub fn look(root: &Path, package: &str, languages: &[String]) -> Option<Look> {
    let dir = root.join("app").join(package);
    if !dir.is_dir() {
        return None;
    }
    let cached = std::fs::read_to_string(dir.join(theme::FILE_NAME))
        .map(|t| StartingWindow::parse(&t))
        .unwrap_or_default();
    let colors = |c: theme::SplashColors| SplashColors {
        background: c.background,
        icon_background: c.icon_background,
    };
    let file = |name: &str| Some(dir.join(name)).filter(|p| p.is_file());
    let lang = languages.first().map_or("en", String::as_str);
    Some(Look {
        title: cached.label(lang).unwrap_or_else(|| package.to_string()),
        icon: file("icon.ico"),
        splash_icon: file(theme::ICON_FILE_NAME).or_else(|| file("icon.ico")),
        light: colors(cached.light),
        dark: colors(cached.night),
        caption_light: cached.light.caption,
        caption_dark: cached.night.caption,
    })
}

/// Shows the starting window of `package`. `None` when the package is not
/// installed, already has a window (the launch only brings it forward), or
/// the window could not be made.
pub fn show(root: &Path, package: &str, languages: &[String], lang: Lang) -> Option<Shown> {
    let look = look(root, package, languages)?;
    let id = andruna_pkg::desktop::app_user_model_id(package);
    if shell::find_window(&id).is_some() {
        return None;
    }
    let settings = window_settings::WindowSettings::new(root.join("system"));
    let opening = settings.opening(package);
    // The title bar in the theme's color when the manager's setting is on
    // (ADR 0166), the color sysd's task window starts with.
    let caption_color = settings
        .app_title_bar()
        .then(|| {
            if andruna_compositor::sys::win::apps_use_dark_theme() {
                look.caption_dark
            } else {
                look.caption_light
            }
        })
        .flatten();
    let text = |key: &str| l10n::text(lang, key, &[("app", &look.title)]);
    let (compositor, events) = Compositor::start().ok()?;
    let window = compositor
        .create_window(WindowSpec {
            title: look.title.clone(),
            bottom_bar: true,
            chrome_text: ChromeText {
                back: text("chrome_back"),
                back_tip: text("chrome_back_tip"),
                location: text("chrome_location"),
                location_tip: text("chrome_location_tip"),
                // Nothing to report yet: the app's window brings the button.
                report: String::new(),
                report_tip: String::new(),
                fit: String::new(),
                fit_tip: String::new(),
                rtl: lang.is_rtl(),
            },
            splash: Some(Splash::load(
                look.splash_icon.as_deref(),
                look.light,
                look.dark,
            )),
            size_preset: opening.preset,
            placement: opening.placement,
            app_user_model_id: Some(id),
            icon: look.icon.clone(),
            caption_color,
            ..Default::default()
        })
        .ok()?;
    let hwnd = compositor.native_window(window).ok().flatten()?;
    Some(Shown {
        compositor,
        window,
        events,
        hwnd,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_look_comes_from_the_install_cache() {
        let root = std::env::temp_dir().join(format!("andruna-launch-look-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("app").join("com.example.look");
        std::fs::create_dir_all(&dir).unwrap();
        assert!(look(&root, "com.example.other", &[]).is_none());

        // No cache yet (a package installed before it existed): the
        // package name, no colors (white or dark), no icon.
        let l = look(&root, "com.example.look", &[]).unwrap();
        assert_eq!(l.title, "com.example.look");
        assert_eq!(l.light, SplashColors::default());
        assert!(l.icon.is_none() && l.splash_icon.is_none());

        std::fs::write(
            dir.join(theme::FILE_NAME),
            "background=FAFAFA\nbackground.night=303030\nicon_background.night=1565C0\n\
             caption=6200EE\nlabel=Look\nlabel.iw=\u{05de}\u{05e8}\u{05d0}\u{05d4}\n",
        )
        .unwrap();
        std::fs::write(dir.join("icon.ico"), b"ico").unwrap();
        let l = look(&root, "com.example.look", &["he-IL".into()]).unwrap();
        assert_eq!(l.title, "\u{05de}\u{05e8}\u{05d0}\u{05d4}");
        assert_eq!(l.light.background, Some(0xFA_FAFA));
        assert_eq!(l.dark.background, Some(0x30_3030));
        assert_eq!(l.dark.icon_background, Some(0x15_65C0));
        assert_eq!(l.caption_light, Some(0x62_00EE));
        assert_eq!(l.caption_dark, None);
        assert_eq!(l.icon, Some(dir.join("icon.ico")));
        assert_eq!(l.splash_icon, Some(dir.join("icon.ico")));
        let l = look(&root, "com.example.look", &["fr-FR".into()]).unwrap();
        assert_eq!(l.title, "Look");

        std::fs::write(dir.join(theme::ICON_FILE_NAME), b"ico").unwrap();
        let l = look(&root, "com.example.look", &[]).unwrap();
        assert_eq!(l.splash_icon, Some(dir.join(theme::ICON_FILE_NAME)));
        let _ = std::fs::remove_dir_all(&root);
    }
}
