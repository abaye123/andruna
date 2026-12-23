//! Apps' notifications on their way to Windows (ADR 0096, 0200): the
//! system server's `notify` and `unnotify` lines, the logo drawn from the
//! app's icons, and the events the manager shows.
//!
//! ```text
//! notify <package> <id> <tag> <channel> <importance> <activity> <title> <text> [<key>=<value>]...
//!     small=<icon>      the small icon, the one every notification has
//!     large=<icon>      the large icon
//!     color=<AARRGGBB>  Notification.color, the small icon's
//!     sub=<hex>         what the app shows beside its name
//!     picture=<base64>  the big picture, a PNG or JPEG
//!     progress=<n>      thousandths done, or `busy`
//!     once=1            an update does not alert again
//!     action=<index>:<key>:<title hex>[:<label hex>]
//!                       a button, with the label of the text it takes
//!                       (ADR 0207); one word per button
//! unnotify <package> <id> <tag>
//! ```
//!
//! An `<icon>` is `res:<package>:<resource id, hex>`, which is drawn here
//! from the package's APKs, `img:<base64>` (a PNG or WebP) or
//! `adaptive:<base64>` (one with the margins of an adaptive icon). The
//! other words are as `NotificationCodec` describes. A key this version
//! does not know, or a value that is not what it should be, is left out:
//! the notification is shown without it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::SystemTime;

use andruna_ipc::{
    EventKind, MAX_NOTIFICATION_ACTIONS, Notification, NotificationAction, Progress,
    is_valid_package_name,
};
use andruna_pkg::icon::notification::{self as draw, Raster};

use crate::framework::{unbase64, unhex_str};
use crate::{info, warn};

/// Largest picture a line may carry (NotificationCodec.MAX_PICTURE).
pub const MAX_PICTURE: usize = 256 * 1024;

/// Drawn resource icons kept.
const CACHED: usize = 64;

/// Where an icon's pixels are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IconSource {
    /// A drawable resource of an installed package, or of the framework
    /// (`android`).
    Resource { package: String, id: u32 },
    /// An encoded image.
    Image { bytes: Vec<u8>, adaptive: bool },
}

impl IconSource {
    pub(crate) fn parse(s: &str) -> Option<Self> {
        let (kind, rest) = s.split_once(':')?;
        let image = |adaptive| {
            Some(Self::Image {
                bytes: unbase64(rest).filter(|b| !b.is_empty())?,
                adaptive,
            })
        };
        match kind {
            "res" => {
                let (package, id) = rest.split_once(':')?;
                let id = u32::from_str_radix(id, 16).ok().filter(|id| *id != 0)?;
                (package == FRAMEWORK || is_valid_package_name(package)).then(|| Self::Resource {
                    package: package.to_string(),
                    id,
                })
            }
            "img" => image(false),
            "adaptive" => image(true),
            _ => None,
        }
    }
}

/// The framework's package, whose resources are in `framework-res.apk`.
const FRAMEWORK: &str = "android";

/// A posted notification as the system server sent it: its icons are not
/// drawn yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Posted {
    pub notification: Notification,
    pub small: Option<IconSource>,
    pub large: Option<IconSource>,
    /// `Notification.color`; 0 for none.
    pub color: u32,
}

/// What happened to a package's notifications.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Posted(Box<Posted>),
    Removed {
        package: String,
        id: i32,
        tag: String,
    },
}

/// Parses a `notify` line after its first word.
pub(crate) fn parse_posted<'a>(w: &mut impl Iterator<Item = &'a str>) -> Option<Posted> {
    let package = w.next()?;
    if !is_valid_package_name(package) {
        return None;
    }
    let id = w.next()?.parse().ok()?;
    let tag = unhex_str(w.next()?)?;
    let channel = unhex_str(w.next()?)?;
    let importance: u8 = w.next()?.parse().ok()?;
    if importance > 5 {
        return None;
    }
    let activity = match w.next()? {
        "-" => String::new(),
        a if andruna_ipc::is_valid_activity_name(a) && !a.starts_with('.') => a.to_string(),
        _ => return None,
    };
    let title = unhex_str(w.next()?)?;
    let text = unhex_str(w.next()?)?;
    let mut p = Posted {
        notification: Notification {
            package: package.to_string(),
            id,
            tag,
            channel,
            title,
            text,
            importance,
            activity,
            icon_png: Vec::new(),
            sub_text: String::new(),
            picture: Vec::new(),
            progress: None,
            alert_once: false,
            actions: Vec::new(),
        },
        small: None,
        large: None,
        color: 0,
    };
    for word in w {
        let (key, value) = word.split_once('=')?;
        let n = &mut p.notification;
        match key {
            "small" => p.small = IconSource::parse(value),
            "large" => p.large = IconSource::parse(value),
            "color" => p.color = u32::from_str_radix(value, 16).unwrap_or(0),
            "sub" => n.sub_text = unhex_str(value).unwrap_or_default(),
            "picture" => {
                n.picture = unbase64(value)
                    .filter(|b| is_picture(b))
                    .unwrap_or_default();
            }
            "progress" => {
                n.progress = match value {
                    "busy" => Some(Progress::Busy),
                    v => v
                        .parse()
                        .ok()
                        .filter(|v| *v <= 1000)
                        .map(Progress::PerMille),
                };
            }
            "once" => n.alert_once = value == "1",
            "action" if n.actions.len() < MAX_NOTIFICATION_ACTIONS => {
                n.actions.extend(parse_action(value));
            }
            _ => {}
        }
    }
    Some(p)
}

/// `<index>:<key>:<title>[:<label>]`; None for one without a title.
fn parse_action(s: &str) -> Option<NotificationAction> {
    let mut w = s.split(':');
    let a = NotificationAction {
        index: w.next()?.parse().ok()?,
        key: u32::from_str_radix(w.next()?, 16).ok()?,
        title: unhex_str(w.next()?).filter(|t| !t.is_empty())?,
        reply: match w.next() {
            Some(label) => Some(unhex_str(label)?),
            None => None,
        },
    };
    w.next().is_none().then_some(a)
}

fn is_picture(b: &[u8]) -> bool {
    b.len() <= MAX_PICTURE
        && (b.starts_with(b"\x89PNG\r\n\x1a\n") || b.starts_with(&[0xFF, 0xD8, 0xFF]))
}

/// Draws the notifications' logos and publishes the events, in the order
/// the system server sent them, on a thread of its own: the system
/// server's output thread must not wait for an APK to be read.
pub struct Presenter {
    tx: Sender<Change>,
}

impl Presenter {
    /// `app_dir` holds the packages' files, `framework` is
    /// `framework-res.apk`. The thread ends with the presenter.
    pub fn start(
        app_dir: PathBuf,
        framework: PathBuf,
        publish: impl Fn(EventKind) + Send + 'static,
    ) -> std::io::Result<Self> {
        let (tx, rx) = channel();
        std::thread::Builder::new()
            .name("notifications".into())
            .spawn(move || run(rx, Icons::new(app_dir, framework), publish))?;
        Ok(Self { tx })
    }

    pub fn apply(&self, change: Change) {
        // The thread lives as long as the sender.
        let _ = self.tx.send(change);
    }
}

fn run(rx: Receiver<Change>, mut icons: Icons, publish: impl Fn(EventKind)) {
    for change in rx {
        publish(match change {
            Change::Posted(p) => {
                let (icon_png, shown) = icons.logo(&p);
                let mut n = p.notification;
                n.icon_png = icon_png;
                info!(
                    "notification_posted",
                    package = n.package,
                    id = n.id,
                    importance = n.importance,
                    icon = shown
                );
                EventKind::NotificationPosted(n)
            }
            Change::Removed { package, id, tag } => {
                info!("notification_removed", package = package, id = id);
                EventKind::NotificationRemoved { package, id, tag }
            }
        });
    }
}

/// Draws notifications' logos, and what else an `<icon>` names.
pub(crate) struct Icons {
    app_dir: PathBuf,
    framework: PathBuf,
    /// Drawn resources by package, its APK's time and the resource; `None`
    /// for one that cannot be drawn.
    drawn: HashMap<(String, Option<SystemTime>, u32), Option<Raster>>,
}

impl Icons {
    pub(crate) fn new(app_dir: PathBuf, framework: PathBuf) -> Self {
        Self {
            app_dir,
            framework,
            drawn: HashMap::new(),
        }
    }

    /// The logo of `p` as a PNG and what it shows, for the log: the
    /// notification's icons, else the app's icon, else nothing.
    fn logo(&mut self, p: &Posted) -> (Vec<u8>, &'static str) {
        let small = p.small.as_ref().and_then(|s| self.raster(s));
        let large = p.large.as_ref().and_then(|s| self.raster(s));
        if let Some(png) = draw::compose(small.as_ref(), large.as_ref(), p.color) {
            let shown = match (small.is_some(), large.is_some()) {
                (true, true) => "small+large",
                (true, false) => "small",
                _ => "large",
            };
            return (png, shown);
        }
        let icon = self
            .app_dir
            .join(&p.notification.package)
            .join(andruna_pkg::store::ICON_PNG);
        match std::fs::read(icon).ok().and_then(|b| draw::app_icon(&b)) {
            Some(png) => (png, "app"),
            None => (Vec::new(), "none"),
        }
    }

    pub(crate) fn raster(&mut self, source: &IconSource) -> Option<Raster> {
        match source {
            IconSource::Image { bytes, adaptive } => {
                let r = draw::image(bytes)?;
                if *adaptive {
                    draw::adaptive(r)
                } else {
                    Some(r)
                }
            }
            IconSource::Resource { package, id } => self.resource(package, *id),
        }
    }

    fn resource(&mut self, package: &str, id: u32) -> Option<Raster> {
        let apks = if package == FRAMEWORK {
            Vec::new()
        } else {
            apks(&self.app_dir.join(package))
        };
        let time = apks
            .first()
            .and_then(|a| std::fs::metadata(a).and_then(|m| m.modified()).ok());
        let key = (package.to_string(), time, id);
        if let Some(r) = self.drawn.get(&key) {
            return r.clone();
        }
        let r = draw::resource(&apks, Some(&self.framework), id);
        if r.is_none() {
            warn!(
                "notification_icon_not_drawn",
                package = package,
                resource = format!("{id:#010x}")
            );
        }
        if self.drawn.len() >= CACHED {
            self.drawn.clear();
        }
        self.drawn.insert(key, r.clone());
        r
    }
}

/// A package's APKs, the base first.
fn apks(dir: &Path) -> Vec<PathBuf> {
    let base = dir.join("base.apk");
    if !base.is_file() {
        return Vec::new();
    }
    let mut splits: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "apk") && *p != base)
        .collect();
    splits.sort();
    splits.insert(0, base);
    splits
}

#[cfg(test)]
mod tests {
    use super::*;

    fn posted(line: &str) -> Option<Posted> {
        parse_posted(&mut line.split(' '))
    }

    #[test]
    fn bad_extras_do_not_lose_the_notification() {
        let p = posted(
            "a.b 1 - - 3 - 74 78 small=res:..\\x:7f010001 large=img:%% color=zz sub=abc \
             picture=AAAA progress=1001 once=2 new=thing",
        )
        .unwrap();
        assert_eq!(p.notification.title, "t");
        assert_eq!((&p.small, &p.large, p.color), (&None, &None, 0));
        assert!(p.notification.picture.is_empty() && p.notification.sub_text.is_empty());
        assert!(p.notification.progress.is_none() && !p.notification.alert_once);
        // A button that is not one leaves the others.
        let p = posted(
            "a.b 1 - - 3 - - - action=256:1:74 action=1:x:74 action=1:1:- action=1:1:74:7 \
             action=1:1:74:-:- action=1:1:74:-",
        )
        .unwrap();
        assert_eq!(
            p.notification.actions,
            [NotificationAction {
                index: 1,
                key: 1,
                title: "t".into(),
                reply: Some(String::new()),
            }]
        );
        let many = format!("a.b 1 - - 3 - - -{}", " action=1:1:74".repeat(9));
        assert_eq!(
            posted(&many).unwrap().notification.actions.len(),
            MAX_NOTIFICATION_ACTIONS
        );
        // A word that is no pair is not this format.
        assert!(posted("a.b 1 - - 3 - 74 78 x").is_none());
        assert_eq!(IconSource::parse("res:a.b:0"), None);
        assert_eq!(
            IconSource::parse("res:android:01080078"),
            Some(IconSource::Resource {
                package: "android".into(),
                id: 0x0108_0078
            })
        );
    }

    fn dir(name: &str) -> PathBuf {
        let d = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("notifications-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("com.example.app")).unwrap();
        d
    }

    /// An icon of the app's resources is drawn; without one that can be,
    /// the app's own icon is the logo, and without that there is none.
    #[test]
    fn the_logo_falls_back_to_the_apps_icon() {
        use andruna_pkg::testkit::apk::{ApkSpec, IconSpec, circle_png};
        use andruna_pkg::testkit::zipw::ZipWriter;
        let d = dir("logo");
        let app = d.join("com.example.app");
        let mut spec = ApkSpec::new("com.example.app");
        spec.icon = IconSpec::Png(0xFFFF_FFFF);
        let mut w = ZipWriter::new();
        for e in spec.entries() {
            w.add(e);
        }
        std::fs::write(app.join("base.apk"), w.finish()).unwrap();

        let (tx, rx) = channel();
        let p = Presenter::start(d.clone(), d.join("none.apk"), move |e| {
            let _ = tx.send(e);
        })
        .unwrap();
        let post = |small: &str| {
            let line = format!("com.example.app 1 - - 3 - 74 78 {small} color=ff00aa00");
            p.apply(Change::Posted(Box::new(posted(&line).unwrap())));
            match rx.recv().unwrap() {
                EventKind::NotificationPosted(n) => n.icon_png,
                e => panic!("{e:?}"),
            }
        };
        // The only mipmap of the APK (a white circle, tinted on a disc).
        let table = {
            let map = std::fs::read(app.join("base.apk")).unwrap();
            let a = andruna_pkg::zip::Archive::parse(&map).unwrap();
            andruna_pkg::arsc::ResTable::parse(&a.read_name("resources.arsc").unwrap().unwrap())
                .unwrap()
        };
        let id = table.find("mipmap", "ic_launcher").unwrap();
        let own = post(&format!("small=res:com.example.app:{id:08x}"));
        assert!(own.starts_with(b"\x89PNG"));
        assert!(post("small=res:com.example.app:7f7f0001").is_empty());
        std::fs::write(app.join("icon.png"), circle_png(256, 0xFF00_00FF)).unwrap();
        let fallback = post("small=res:com.example.app:7f7f0001");
        assert!(fallback.starts_with(b"\x89PNG") && fallback != own);

        p.apply(Change::Removed {
            package: "com.example.app".into(),
            id: 1,
            tag: String::new(),
        });
        assert!(matches!(
            rx.recv().unwrap(),
            EventKind::NotificationRemoved { id: 1, .. }
        ));
        let _ = std::fs::remove_dir_all(&d);
    }
}
