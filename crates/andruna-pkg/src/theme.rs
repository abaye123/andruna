//! The starting window's look, resolved from the app's theme at install
//! (ADR 0165).
//!
//! Android shows a starting window (the splash screen) from the theme of
//! the activity being launched while the app's process starts. Andruna
//! shows the same thing on Windows from the first process that runs on a
//! click (andruna-launch), before sysd or the framework run, so the colors
//! are resolved here, once, and written next to the package's icon as
//! `app\<package>\starting-window.txt`:
//!
//! ```text
//! background=FAFAFA            windowSplashScreenBackground, else windowBackground
//! background.night=303030      the same with night mode resources
//! icon_background=...          windowSplashScreenIconBackgroundColor
//! icon_background.night=...
//! caption=6200EE               the title bar's color (ADR 0166): an opaque
//! caption.night=...            statusBarColor, else an opaque colorPrimary
//! label=Example                the application label, by locale tag
//! label.he=...
//! ```
//!
//! A color is written only when the theme gives a solid color; the window
//! uses white or a dark gray (following Windows' app mode) otherwise.
//! Resolution follows the style's parents through the app's resource
//! table and the framework's (`framework-res.apk`), theme attribute
//! references (`?attr/colorBackground`) and color resources; drawables
//! that are not colors (images, layer lists, color state lists) are not
//! rendered.

use crate::arsc::{Preferences, ResTable};
use crate::axml::Value;

/// Framework attribute IDs (`android.R.attr`).
pub mod attr {
    pub const THEME: u32 = 0x0101_0000;
    pub const COLOR_BACKGROUND: u32 = 0x0101_0031;
    pub const WINDOW_BACKGROUND: u32 = 0x0101_0054;
    pub const WINDOW_SPLASH_SCREEN_BACKGROUND: u32 = 0x0101_062c;
    pub const WINDOW_SPLASH_SCREEN_ANIMATED_ICON: u32 = 0x0101_062d;
    pub const WINDOW_SPLASH_SCREEN_ICON_BACKGROUND_COLOR: u32 = 0x0101_0630;
    pub const COLOR_PRIMARY: u32 = 0x0101_0433;
    pub const STATUS_BAR_COLOR: u32 = 0x0101_0451;
}

/// The cache file in the package's directory.
pub const FILE_NAME: &str = "starting-window.txt";

/// The theme's `windowSplashScreenAnimatedIcon`, rendered (its first
/// frame for an animated vector), next to the cache file; the app's icon
/// is used without it.
pub const ICON_FILE_NAME: &str = "splash-icon.ico";

/// The deepest style chain and attribute reference chain followed.
const MAX_DEPTH: usize = 32;

/// The colors of one mode (light or night), 0xRRGGBB.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SplashColors {
    pub background: Option<u32>,
    pub icon_background: Option<u32>,
    /// The title bar's color in the app's theme (ADR 0166), as the
    /// running app reports it: the theme's `statusBarColor` when opaque,
    /// else its `colorPrimary` when opaque.
    pub caption: Option<u32>,
}

/// What the starting window of a package shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StartingWindow {
    pub light: SplashColors,
    pub night: SplashColors,
    /// Application labels by locale tag (`""` is the default).
    pub labels: Vec<(String, String)>,
}

impl StartingWindow {
    /// The colors for Windows' app mode (`night`: dark).
    pub fn colors(&self, night: bool) -> SplashColors {
        if night { self.night } else { self.light }
    }

    /// The label for the UI language `lang` ([`pick_label`]).
    pub fn label(&self, lang: &str) -> Option<String> {
        pick_label(&self.labels, lang)
    }

    /// The file's text.
    pub fn format(&self) -> String {
        let mut out = String::from("# The starting window of this package (ADR 0165).\n");
        let mut color = |key: &str, c: Option<u32>| {
            if let Some(c) = c {
                out.push_str(&format!("{key}={:06X}\n", c & 0xFF_FFFF));
            }
        };
        color("background", self.light.background);
        color("background.night", self.night.background);
        color("icon_background", self.light.icon_background);
        color("icon_background.night", self.night.icon_background);
        color("caption", self.light.caption);
        color("caption.night", self.night.caption);
        for (tag, label) in &self.labels {
            // A label is one line in the file.
            let label = label.replace(['\r', '\n'], " ");
            if tag.is_empty() {
                out.push_str(&format!("label={label}\n"));
            } else {
                out.push_str(&format!("label.{tag}={label}\n"));
            }
        }
        out
    }

    /// Reads the file's text; unknown lines and bad values are skipped.
    pub fn parse(text: &str) -> Self {
        let mut s = Self::default();
        let hex = |v: &str| -> Option<u32> {
            let v = v.trim();
            (v.len() == 6)
                .then(|| u32::from_str_radix(v, 16).ok())
                .flatten()
        };
        for line in text.lines() {
            let line = line.trim_start_matches('\u{feff}');
            if line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            match k.trim() {
                "background" => s.light.background = hex(v),
                "background.night" => s.night.background = hex(v),
                "icon_background" => s.light.icon_background = hex(v),
                "icon_background.night" => s.night.icon_background = hex(v),
                "caption" => s.light.caption = hex(v),
                "caption.night" => s.night.caption = hex(v),
                "label" => s.labels.push((String::new(), v.trim().to_string())),
                k => {
                    if let Some(tag) = k.strip_prefix("label.")
                        && !tag.is_empty()
                    {
                        s.labels.push((tag.to_string(), v.trim().to_string()));
                    }
                }
            }
        }
        s
    }
}

/// The label for the UI language `lang`: a language match (`iw` is
/// Hebrew too), else the default (`""`), else the first. What sysd titles
/// the task window with, so the starting window has the same title.
pub fn pick_label(labels: &[(String, String)], lang: &str) -> Option<String> {
    let lang_of = |t: &str| {
        let l = t
            .split(['-', '_'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        if l == "iw" { "he".to_string() } else { l }
    };
    labels
        .iter()
        .find(|(t, _)| !t.is_empty() && lang_of(t) == lang_of(lang))
        .or_else(|| labels.iter().find(|(t, _)| t.is_empty()))
        .or_else(|| labels.first())
        .map(|(_, l)| l.clone())
        .filter(|l| !l.is_empty())
}

/// The theme of the activity a launch shows first
/// ([`crate::manifest::Manifest::launch_activity`]; an alias's target
/// activity's), else the application's; 0 for none.
pub fn launcher_theme(m: &crate::manifest::Manifest) -> u32 {
    let first = m.launch_activity();
    let target = first.and_then(|a| {
        a.target
            .as_ref()
            .and_then(|t| {
                m.activities
                    .iter()
                    .find(|x| x.name == *t && x.target.is_none())
            })
            .or(Some(a))
    });
    target
        .and_then(|a| a.theme)
        .or(first.and_then(|a| a.theme))
        .or(m.theme)
        .unwrap_or(0)
}

/// The theme Android gives an activity without one
/// (`Resources.selectDefaultTheme`), by name in the framework's table.
fn default_theme(framework: &ResTable, target_sdk: u32) -> Option<u32> {
    let name = match target_sdk {
        0..=10 => "Theme",
        11..=13 => "Theme.Holo",
        14..=23 => "Theme.DeviceDefault",
        _ => "Theme.DeviceDefault.Light.DarkActionBar",
    };
    framework.find("style", name)
}

struct Resolver<'a> {
    tables: &'a [&'a ResTable],
    prefs: Preferences,
    theme: u32,
}

impl Resolver<'_> {
    fn table_for(&self, id: u32) -> Option<&ResTable> {
        let pkg = (id >> 24) as u8;
        self.tables.iter().copied().find(|t| t.has_package(pkg))
    }

    /// The value of `attr` in the theme: the first style in its parent
    /// chain that sets it.
    fn attr(&self, attr: u32) -> Option<Value> {
        let mut style = self.theme;
        for _ in 0..MAX_DEPTH {
            if style == 0 {
                return None;
            }
            let bag = self.table_for(style)?.bag(style, &self.prefs)?;
            if let Some((_, v)) = bag.items.iter().find(|(a, _)| *a == attr) {
                return Some(v.clone());
            }
            style = bag.parent;
        }
        None
    }

    /// A solid color from a theme value, 0xRRGGBB.
    fn color(&self, v: Value, depth: usize) -> Option<u32> {
        // Fully transparent is no color (the window behind would show).
        self.argb(v, depth)
            .filter(|c| c >> 24 != 0)
            .map(|c| c & 0xFF_FFFF)
    }

    /// A color from a theme value, 0xAARRGGBB.
    fn argb(&self, v: Value, depth: usize) -> Option<u32> {
        if depth > MAX_DEPTH {
            return None;
        }
        match v {
            Value::Color(argb) => Some(argb),
            Value::Reference(0) => None,
            Value::Reference(id) => {
                let r = self.table_for(id)?.resolve(id, &self.prefs)?;
                self.argb(r.value, depth + 1)
            }
            Value::Attribute(a) => self.argb(self.attr(a)?, depth + 1),
            // A file (an image, a drawable or color state list in XML).
            _ => None,
        }
    }

    /// An opaque color of a theme attribute, 0xRRGGBB.
    fn attr_opaque(&self, attr: u32) -> Option<u32> {
        self.argb(self.attr(attr)?, 0)
            .filter(|c| c >> 24 == 0xFF)
            .map(|c| c & 0xFF_FFFF)
    }

    /// The resource a theme attribute names (following `?attr`).
    fn attr_reference(&self, attr: u32) -> Option<u32> {
        let mut v = self.attr(attr)?;
        for _ in 0..MAX_DEPTH {
            match v {
                Value::Reference(0) => return None,
                Value::Reference(id) => return Some(id),
                Value::Attribute(a) => v = self.attr(a)?,
                _ => return None,
            }
        }
        None
    }

    fn attr_color(&self, attr: u32) -> Option<u32> {
        self.color(self.attr(attr)?, 0)
    }

    fn colors(&self) -> SplashColors {
        SplashColors {
            background: self
                .attr_color(attr::WINDOW_SPLASH_SCREEN_BACKGROUND)
                .or_else(|| self.attr_color(attr::WINDOW_BACKGROUND)),
            icon_background: self.attr_color(attr::WINDOW_SPLASH_SCREEN_ICON_BACKGROUND_COLOR),
            caption: self
                .attr_opaque(attr::STATUS_BAR_COLOR)
                .or_else(|| self.attr_opaque(attr::COLOR_PRIMARY)),
        }
    }
}

/// The app's own drawable that `theme` names as
/// `windowSplashScreenAnimatedIcon` (light mode), if any.
pub fn splash_icon(
    app: Option<&ResTable>,
    framework: Option<&ResTable>,
    theme: u32,
) -> Option<u32> {
    let tables: Vec<&ResTable> = app.into_iter().chain(framework).collect();
    let id = Resolver {
        tables: &tables,
        prefs: Preferences::default(),
        theme,
    }
    .attr_reference(attr::WINDOW_SPLASH_SCREEN_ANIMATED_ICON)?;
    (id >> 24 == 0x7f).then_some(id)
}

/// The starting window colors of `theme` (the launcher activity's, else
/// the application's; 0 for none, which selects the platform default for
/// `target_sdk`), in light and night mode. `framework` is the framework's
/// table, for parents and attributes the app does not define.
pub fn resolve(
    app: Option<&ResTable>,
    framework: Option<&ResTable>,
    theme: u32,
    target_sdk: u32,
) -> (SplashColors, SplashColors) {
    let tables: Vec<&ResTable> = app.into_iter().chain(framework).collect();
    let theme = match theme {
        0 => framework
            .and_then(|f| default_theme(f, target_sdk))
            .unwrap_or(0),
        t => t,
    };
    let at = |night: bool| {
        Resolver {
            tables: &tables,
            prefs: Preferences {
                night,
                ..Preferences::default()
            },
            theme,
        }
        .colors()
    };
    (at(false), at(true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::arscw::{TableBuilder, Val};

    /// A framework table (package 0x01) with a light and a day-night
    /// theme, and the default theme of new apps.
    fn framework() -> ResTable {
        let mut b = TableBuilder::with_id("android", 0x01);
        let white = b.add("color", "white", &[("", Val::Color(0xFFFF_FFFF))]);
        let bg = b.add(
            "color",
            "background_device_default",
            &[
                ("", Val::Color(0xFFFA_FAFA)),
                ("night", Val::Color(0xFF30_3030)),
            ],
        );
        let theme = b.add_bag(
            "style",
            "Theme",
            &[(
                "",
                0,
                &[
                    (attr::COLOR_BACKGROUND, Val::Ref(white)),
                    (attr::WINDOW_BACKGROUND, Val::Attr(attr::COLOR_BACKGROUND)),
                ],
            )],
        );
        b.add_bag(
            "style",
            "Theme.DeviceDefault.Light.DarkActionBar",
            &[("", theme, &[(attr::COLOR_BACKGROUND, Val::Ref(bg))])],
        );
        ResTable::parse(&b.build()).unwrap()
    }

    #[test]
    fn colors_follow_parents_attributes_and_night_resources() {
        let fw = framework();
        let mut b = TableBuilder::new("com.example.app");
        let brand = b.add(
            "color",
            "brand",
            &[
                ("", Val::Color(0xFF15_65C0)),
                ("night", Val::Color(0xFF0D_47A1)),
            ],
        );
        let icon_bg = b.add("color", "icon_bg", &[("", Val::Color(0xFFFF_C107))]);
        let parent = fw
            .find("style", "Theme.DeviceDefault.Light.DarkActionBar")
            .unwrap();
        let base = b.add_bag("style", "Base", &[("", parent, &[])]);
        let app = b.add_bag(
            "style",
            "AppTheme",
            &[(
                "",
                base,
                &[(
                    attr::WINDOW_SPLASH_SCREEN_ICON_BACKGROUND_COLOR,
                    Val::Ref(icon_bg),
                )],
            )],
        );
        let splash = b.add_bag(
            "style",
            "Splash",
            &[(
                "",
                app,
                &[(attr::WINDOW_SPLASH_SCREEN_BACKGROUND, Val::Ref(brand))],
            )],
        );
        let t = ResTable::parse(&b.build()).unwrap();

        // The parent chain reaches the framework: windowBackground is
        // ?colorBackground, which has a night value.
        let (light, night) = resolve(Some(&t), Some(&fw), app, 37);
        assert_eq!(light.background, Some(0xFA_FAFA));
        assert_eq!(night.background, Some(0x30_3030));
        assert_eq!(light.icon_background, Some(0xFF_C107));
        assert_eq!(night.icon_background, Some(0xFF_C107));

        // windowSplashScreenBackground wins over windowBackground.
        let (light, night) = resolve(Some(&t), Some(&fw), splash, 37);
        assert_eq!(light.background, Some(0x15_65C0));
        assert_eq!(night.background, Some(0x0D_47A1));
    }

    /// The title bar's color (ADR 0166): an opaque statusBarColor, else
    /// an opaque colorPrimary, following references and night values.
    #[test]
    fn the_caption_is_the_status_bar_else_the_primary_color() {
        let mut b = TableBuilder::new("com.example.caption");
        let primary = b.add(
            "color",
            "primary",
            &[
                ("", Val::Color(0xFF62_00EE)),
                ("night", Val::Color(0xFFBB_86FC)),
            ],
        );
        let clear = b.add("color", "clear", &[("", Val::Color(0x0000_0000))]);
        let half = b.add("color", "half", &[("", Val::Color(0x8000_0000))]);
        let status = b.add("color", "status", &[("", Val::Color(0xFF37_00B3))]);
        let base = b.add_bag(
            "style",
            "Base",
            &[(
                "",
                0,
                &[
                    (attr::COLOR_PRIMARY, Val::Ref(primary)),
                    (attr::STATUS_BAR_COLOR, Val::Attr(attr::COLOR_PRIMARY)),
                ],
            )],
        );
        let solid = b.add_bag(
            "style",
            "Solid",
            &[("", base, &[(attr::STATUS_BAR_COLOR, Val::Ref(status))])],
        );
        let edge = b.add_bag(
            "style",
            "EdgeToEdge",
            &[("", base, &[(attr::STATUS_BAR_COLOR, Val::Ref(clear))])],
        );
        let translucent = b.add_bag(
            "style",
            "Translucent",
            &[("", 0, &[(attr::STATUS_BAR_COLOR, Val::Ref(half))])],
        );
        let t = ResTable::parse(&b.build()).unwrap();
        // ?colorPrimary through the status bar attribute, in both modes.
        let (light, night) = resolve(Some(&t), None, base, 34);
        assert_eq!(light.caption, Some(0x62_00EE));
        assert_eq!(night.caption, Some(0xBB_86FC));
        assert_eq!(
            resolve(Some(&t), None, solid, 34).0.caption,
            Some(0x37_00B3)
        );
        // A transparent status bar (edge to edge): the primary color.
        assert_eq!(resolve(Some(&t), None, edge, 35).0.caption, Some(0x62_00EE));
        // Translucent and nothing else: no color.
        assert_eq!(resolve(Some(&t), None, translucent, 34).0.caption, None);
    }

    #[test]
    fn night_styles_replace_day_ones() {
        let fw = framework();
        let mut b = TableBuilder::new("com.example.daynight");
        let day = b.add("color", "day", &[("", Val::Color(0xFFEE_EEEE))]);
        let dark = b.add("color", "dark", &[("", Val::Color(0xFF12_1212))]);
        let theme = b.add_bag(
            "style",
            "AppTheme",
            &[
                ("", 0, &[(attr::WINDOW_BACKGROUND, Val::Ref(day))]),
                ("night", 0, &[(attr::WINDOW_BACKGROUND, Val::Ref(dark))]),
            ],
        );
        let t = ResTable::parse(&b.build()).unwrap();
        let (light, night) = resolve(Some(&t), Some(&fw), theme, 37);
        assert_eq!(light.background, Some(0xEE_EEEE));
        assert_eq!(night.background, Some(0x12_1212));
    }

    #[test]
    fn no_theme_uses_the_platform_default() {
        let fw = framework();
        let (light, night) = resolve(None, Some(&fw), 0, 34);
        assert_eq!(light.background, Some(0xFA_FAFA));
        assert_eq!(night.background, Some(0x30_3030));
        // Old apps get `Theme`: white in both modes.
        let (light, night) = resolve(None, Some(&fw), 0, 9);
        assert_eq!(light.background, Some(0xFF_FFFF));
        assert_eq!(night.background, Some(0xFF_FFFF));
        // Without the framework nothing is known.
        assert_eq!(resolve(None, None, 0, 34), Default::default());
    }

    #[test]
    fn drawables_transparent_colors_and_loops_give_no_color() {
        let mut b = TableBuilder::new("com.example.odd");
        let file = b.add(
            "drawable",
            "splash",
            &[("", Val::Str("res/drawable/splash.xml".into()))],
        );
        let clear = b.add("color", "clear", &[("", Val::Color(0x0000_0000))]);
        let picture = b.add_bag(
            "style",
            "Picture",
            &[("", 0, &[(attr::WINDOW_BACKGROUND, Val::Ref(file))])],
        );
        let transparent = b.add_bag(
            "style",
            "Transparent",
            &[("", 0, &[(attr::WINDOW_BACKGROUND, Val::Ref(clear))])],
        );
        // ?colorBackground refers to itself.
        let looping = b.add_bag(
            "style",
            "Loop",
            &[(
                "",
                0,
                &[
                    (attr::WINDOW_BACKGROUND, Val::Attr(attr::COLOR_BACKGROUND)),
                    (attr::COLOR_BACKGROUND, Val::Attr(attr::COLOR_BACKGROUND)),
                ],
            )],
        );
        let t = ResTable::parse(&b.build()).unwrap();
        for theme in [picture, transparent, looping] {
            assert_eq!(resolve(Some(&t), None, theme, 37).0.background, None);
        }
    }

    #[test]
    fn the_splash_icon_is_the_apps_own_drawable() {
        let mut b = TableBuilder::new("com.example.icon");
        let logo = b.add(
            "drawable",
            "logo",
            &[("", Val::Str("res/drawable/logo.png".into()))],
        );
        let with = b.add_bag(
            "style",
            "Splash",
            &[(
                "",
                0,
                &[(attr::WINDOW_SPLASH_SCREEN_ANIMATED_ICON, Val::Ref(logo))],
            )],
        );
        let framework_icon = b.add_bag(
            "style",
            "Framework",
            &[(
                "",
                0,
                &[(
                    attr::WINDOW_SPLASH_SCREEN_ANIMATED_ICON,
                    Val::Ref(0x0108_0000),
                )],
            )],
        );
        let t = ResTable::parse(&b.build()).unwrap();
        assert_eq!(splash_icon(Some(&t), None, with), Some(logo));
        assert_eq!(splash_icon(Some(&t), None, framework_icon), None);
        assert_eq!(splash_icon(Some(&t), None, 0), None);
    }

    #[test]
    fn the_launcher_activity_theme_wins() {
        use crate::manifest::{Activity, IntentFilter, Manifest};
        let launcher = IntentFilter {
            actions: vec![crate::manifest::ACTION_MAIN.into()],
            categories: vec![crate::manifest::CATEGORY_LAUNCHER.into()],
            ..Default::default()
        };
        let activity =
            |name: &str, target: Option<&str>, theme, filters: Vec<IntentFilter>| Activity {
                name: name.into(),
                target: target.map(str::to_string),
                enabled: true,
                exported: Some(true),
                label: None,
                icon: None,
                theme,
                filters,
            };
        let mut m = Manifest {
            package: "a.b".into(),
            version_code: 1,
            version_name: None,
            split: None,
            split_required: false,
            required_split_types: Vec::new(),
            split_types: Vec::new(),
            min_sdk: 21,
            target_sdk: 34,
            max_sdk: None,
            label: None,
            icon: None,
            round_icon: None,
            theme: Some(0x7f0a_0001),
            has_code: true,
            extract_native_libs: true,
            activities: vec![
                activity("a.b.Main", None, Some(0x7f0a_0002), vec![]),
                activity("a.b.Alias", Some("a.b.Main"), None, vec![launcher.clone()]),
            ],
            services: Vec::new(),
            permissions: vec![],
            declared: Vec::new(),
            uses_libraries: vec![],
        };
        // An alias shows its target's theme.
        assert_eq!(launcher_theme(&m), 0x7f0a_0002);
        // A MAIN/INFO activity is what a launch by package opens.
        let info = IntentFilter {
            actions: vec![crate::manifest::ACTION_MAIN.into()],
            categories: vec![crate::manifest::CATEGORY_INFO.into()],
            ..Default::default()
        };
        m.activities
            .push(activity("a.b.Info", None, Some(0x7f0a_0003), vec![info]));
        assert_eq!(m.launch_activity().unwrap().name, "a.b.Info");
        assert_eq!(launcher_theme(&m), 0x7f0a_0003);
        m.activities[2].enabled = false;
        assert_eq!(m.launch_activity().unwrap().name, "a.b.Alias");
        m.activities.pop();
        m.activities[0].theme = None;
        assert_eq!(launcher_theme(&m), 0x7f0a_0001);
        m.theme = None;
        assert_eq!(launcher_theme(&m), 0);
    }

    #[test]
    fn the_file_round_trips() {
        let s = StartingWindow {
            light: SplashColors {
                background: Some(0xFA_FAFA),
                icon_background: Some(0x15_65C0),
                caption: Some(0x62_00EE),
            },
            night: SplashColors {
                background: Some(0x30_3030),
                icon_background: None,
                caption: Some(0),
            },
            labels: vec![
                (String::new(), "Example".into()),
                (
                    "iw".into(),
                    "\u{05d3}\u{05d5}\u{05d2}\u{05de}\u{05d4}".into(),
                ),
            ],
        };
        let text = s.format();
        assert!(text.contains("background=FAFAFA\n"), "{text}");
        assert!(!text.contains("icon_background.night"), "{text}");
        assert!(text.contains("caption.night=000000"), "{text}");
        assert_eq!(StartingWindow::parse(&text), s);
        assert_eq!(s.colors(true).background, Some(0x30_3030));
        assert_eq!(
            s.label("he-IL").as_deref(),
            Some("\u{05d3}\u{05d5}\u{05d2}\u{05de}\u{05d4}")
        );
        assert_eq!(s.label("fr").as_deref(), Some("Example"));
    }

    #[test]
    fn damaged_files_give_defaults() {
        let s = StartingWindow::parse(
            "\u{feff}background=XYZ\nicon_background=12345\nlabel\nnope=1\nlabel.=x\n",
        );
        assert_eq!(s, StartingWindow::default());
    }
}
