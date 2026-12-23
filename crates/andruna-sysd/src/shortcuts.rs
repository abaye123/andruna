//! Apps' own shortcuts in their jump lists (ADR 0251): the system server's
//! `shortcuts` line, the icons drawn from the app's, and the list Windows
//! shows for a right click on the app's taskbar button.
//!
//! ```text
//! shortcuts <package> [<id hex>:<label hex>:<icon>]...
//! ```
//!
//! The line has all that is shown now, in order; none removes the list. An
//! `<icon>` is as in [`crate::notifications`], `-` for none, or `kept`: the
//! system server started since the app gave the icon and does not have it,
//! the file drawn then is still right.
//!
//! The icons are files in `<root>\shortcuts`, named by the package, the
//! shortcut and the content: Windows keeps an icon it read by its path.
//! An id and a label may name a person: they are not logged.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};

use andruna_ipc::is_valid_package_name;
use andruna_pkg::desktop::{JumpItem, short_hash};
use andruna_pkg::icon::notification as draw;

use crate::framework::unhex_str;
use crate::notifications::{IconSource, Icons};
use crate::{info, warn};

/// Most shortcuts shown: Windows' own default for a jump list.
pub const MAX_SHOWN: usize = 10;

/// Longest id: its hex is in a shell link's arguments, which hold 1024
/// characters (ShortcutLine.MAX_ID).
pub const MAX_ID: usize = 300;

/// Longest path a shell link takes for an icon (MAX_PATH with its NUL).
const MAX_PATH: usize = 259;

/// Where a shortcut's icon comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Icon {
    /// The app's own.
    App,
    Kept,
    Source(IconSource),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shortcut {
    pub id: String,
    pub label: String,
    pub icon: Icon,
}

/// What a package shows now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shown {
    pub package: String,
    pub shortcuts: Vec<Shortcut>,
}

/// Parses a `shortcuts` line after its first word. An icon this version
/// does not know leaves the shortcut the app's.
pub(crate) fn parse<'a>(w: &mut impl Iterator<Item = &'a str>) -> Option<Shown> {
    let package = w.next().filter(|p| is_valid_package_name(p))?;
    let mut shortcuts: Vec<Shortcut> = Vec::new();
    for word in w.by_ref().take(MAX_SHOWN) {
        let mut parts = word.splitn(3, ':');
        let id = unhex_str(parts.next()?).filter(|i| !i.is_empty() && i.len() <= MAX_ID)?;
        let label: String = unhex_str(parts.next()?)?
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        let icon = match parts.next()? {
            "kept" => Icon::Kept,
            i => IconSource::parse(i).map_or(Icon::App, Icon::Source),
        };
        if label.trim().is_empty() || shortcuts.iter().any(|s| s.id == id) {
            continue;
        }
        shortcuts.push(Shortcut { id, label, icon });
    }
    Some(Shown {
        package: package.to_string(),
        shortcuts,
    })
}

/// Gives a package's list to Windows; false when it is not shown there.
pub type ShowIn = Box<dyn Fn(&str, &[JumpItem]) -> std::io::Result<bool> + Send>;

/// Draws the icons and writes the lists, on a thread of its own: the system
/// server's output thread must not wait for an APK or the shell.
pub struct Presenter {
    tx: Sender<Shown>,
}

impl Presenter {
    /// `app_dir` holds the packages' files, `framework` is
    /// `framework-res.apk`, `dir` is for the icons. The thread ends with
    /// the presenter.
    pub fn start(
        app_dir: PathBuf,
        framework: PathBuf,
        dir: PathBuf,
        show: ShowIn,
    ) -> std::io::Result<Self> {
        let (tx, rx) = channel();
        std::thread::Builder::new()
            .name("shortcuts".into())
            .spawn(move || run(rx, Icons::new(app_dir, framework), &dir, show))?;
        Ok(Self { tx })
    }

    pub fn apply(&self, shown: Shown) {
        // The thread lives as long as the sender.
        let _ = self.tx.send(shown);
    }
}

fn run(rx: Receiver<Shown>, mut icons: Icons, dir: &Path, show: ShowIn) {
    for s in rx {
        let files = Files::of(dir, &s.package);
        let items: Vec<JumpItem> = s
            .shortcuts
            .iter()
            .map(|i| JumpItem {
                id: i.id.clone(),
                label: i.label.clone(),
                icon: match &i.icon {
                    Icon::App => None,
                    Icon::Kept => files.kept(&i.id),
                    Icon::Source(source) => icons
                        .raster(source)
                        .and_then(|r| draw::ico(&r))
                        .and_then(|ico| files.write(&i.id, &ico)),
                },
            })
            .collect();
        let own_icons = items.iter().filter(|i| i.icon.is_some()).count();
        match show(&s.package, &items) {
            Ok(shown) => {
                info!(
                    "app_shortcuts",
                    package = s.package,
                    count = items.len(),
                    icons = own_icons,
                    in_jump_list = shown
                );
                files.keep_only(&items);
            }
            // The list Windows still has names the earlier icons.
            Err(e) => warn!("app_shortcuts_not_shown", package = s.package, error = e),
        }
    }
}

/// The icon files of one package.
struct Files<'a> {
    dir: &'a Path,
    prefix: String,
}

impl<'a> Files<'a> {
    fn of(dir: &'a Path, package: &str) -> Self {
        Self {
            dir,
            prefix: format!("{}-", short_hash(package.as_bytes())),
        }
    }

    fn all(&self) -> Vec<PathBuf> {
        std::fs::read_dir(self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(&self.prefix))
            .map(|e| e.path())
            .collect()
    }

    fn stem(&self, id: &str) -> String {
        format!("{}{}-", self.prefix, short_hash(id.as_bytes()))
    }

    /// The icon written for `id` before.
    fn kept(&self, id: &str) -> Option<PathBuf> {
        let stem = self.stem(id);
        self.all().into_iter().find(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with(&stem))
        })
    }

    fn write(&self, id: &str, ico: &[u8]) -> Option<PathBuf> {
        let path = self
            .dir
            .join(format!("{}{}.ico", self.stem(id), short_hash(ico)));
        if path.as_os_str().len() > MAX_PATH {
            return None;
        }
        // The name is the content's: a file of the full length is right.
        if std::fs::metadata(&path).is_ok_and(|m| m.len() == ico.len() as u64) {
            return Some(path);
        }
        std::fs::create_dir_all(self.dir)
            .and_then(|()| std::fs::write(&path, ico))
            .inspect_err(|e| warn!("app_shortcut_icon_not_written", error = e))
            .ok()?;
        Some(path)
    }

    /// Removes the package's icons that `items` do not show.
    fn keep_only(&self, items: &[JumpItem]) {
        for p in self.all() {
            if !items.iter().any(|i| i.icon.as_ref() == Some(&p)) {
                let _ = std::fs::remove_file(p);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(s: &str) -> Option<Shown> {
        parse(&mut s.split(' '))
    }

    #[test]
    fn lines() {
        let s = line("a.b 61:41:- 62:420a42:kept 63:43:res:a.b:7f010001 64:44:new:x").unwrap();
        assert_eq!(s.package, "a.b");
        let got: Vec<_> = s
            .shortcuts
            .iter()
            .map(|s| (s.id.as_str(), s.label.as_str(), s.icon.clone()))
            .collect();
        assert_eq!(
            got,
            [
                ("a", "A", Icon::App),
                ("b", "B B", Icon::Kept),
                (
                    "c",
                    "C",
                    Icon::Source(IconSource::Resource {
                        package: "a.b".into(),
                        id: 0x7f01_0001
                    })
                ),
                ("d", "D", Icon::App),
            ]
        );
        assert_eq!(line("a.b").unwrap().shortcuts, []);
        // Without a label there is nothing to show, and an id opens one.
        assert_eq!(
            line("a.b 61:-:- 62:42:- 62:43:-").unwrap().shortcuts.len(),
            1
        );
        assert_eq!(line("../a 61:41:-"), None);
        assert_eq!(line("a.b 61:41"), None);
        assert_eq!(line("a.b -:41:-"), None);
        assert_eq!(line(&format!("a.b {}:41:-", "61".repeat(301))), None);
        let many: String = (0..20).map(|i| format!(" {:02x}:41:-", 97 + i)).collect();
        assert_eq!(
            line(&format!("a.b{many}")).unwrap().shortcuts.len(),
            MAX_SHOWN
        );
    }

    /// Icons are drawn to files that follow what is shown, for each package
    /// on its own, and stay for a list whose icons the system server lost.
    #[test]
    fn icons_follow_the_lists() {
        use andruna_pkg::testkit::apk::circle_png;
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("shortcuts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (tx, rx) = channel();
        let p = Presenter::start(
            root.join("app"),
            root.join("none.apk"),
            root.join("shortcuts"),
            Box::new(move |package, items| {
                tx.send((package.to_string(), items.to_vec())).unwrap();
                // The second answer of a package that Windows refuses.
                if package == "c.d" && items.is_empty() {
                    return Err(std::io::Error::other("refused"));
                }
                Ok(true)
            }),
        )
        .unwrap();
        let give = |shown| {
            p.apply(shown);
            rx.recv().unwrap().1
        };
        let show = |l: &str| give(line(l).unwrap());
        // Its first shortcut with a circle for an icon.
        let circle = |l: &str, argb| {
            let mut shown = line(l).unwrap();
            shown.shortcuts[0].icon = Icon::Source(IconSource::Image {
                bytes: circle_png(64, argb),
                adaptive: false,
            });
            give(shown)
        };
        let first = circle("a.b 61:41:- 62:42:-", 0xFFFF_0000);
        let red = first[0].icon.clone().unwrap();
        assert!(std::fs::read(&red).unwrap().starts_with(&[0, 0, 1, 0]));
        assert_eq!(first[1].icon, None);
        let other = circle("c.d 61:41:-", 0xFFFF_0000);
        // After a start of the system server: the file is still there.
        assert_eq!(show("a.b 61:41:kept")[0].icon, Some(red.clone()));
        // Another icon is another file; the old one goes with it.
        let blue = circle("a.b 61:41:-", 0xFF00_00FF);
        assert_ne!(blue[0].icon, Some(red.clone()));
        assert_eq!(show("a.b"), []);
        assert_eq!(show("c.d"), []);
        // Once the thread took another line, it is done with those.
        show("e.f");
        assert!(!red.exists() && !blue[0].icon.as_ref().unwrap().exists());
        assert!(other[0].icon.as_ref().unwrap().exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
