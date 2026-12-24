//! What an app drags inside its own windows (`View.startDragAndDrop`, ADR
//! 0274), with both owners of its task window (ADR 0172): a long press and
//! a move of the background driver's finger (ADR 0164), the app's picture
//! at the finger, and Android's `DragEvent`s for the app's views.
//!
//! `tests/own-drag-app/owndrag.apk` has a part to drag from, one that takes
//! what is dropped and one that does not, and a popup window to drag from.
//!
//! Needs what `tests/window.rs` needs; missing pieces skip the test unless
//! `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use andruna_compositor::compositor::WindowId;
use andruna_compositor::drive::{Gesture, Point};

#[allow(dead_code)]
#[path = "common/apps.rs"]
mod apps;
mod common;

use apps::{Env, STEP};

const APP: &str = "org.andruna.owndrag";
/// The picture's size (Part.Shadow).
const PICTURE: usize = 80 * 60;
/// Longer than a long press.
const HOLD: Duration = Duration::from_millis(900);

fn apk() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\own-drag-app\owndrag.apk")
}

/// A part of the app: its place in the app's main window.
#[derive(Clone, Copy, Debug)]
struct Part {
    left: f32,
    top: f32,
    width: f32,
    height: f32,
}

impl Part {
    fn at(&self, x: f32, y: f32) -> Point {
        Point::app(self.left + self.width * x, self.top + self.height * y)
    }

    fn middle(&self) -> Point {
        self.at(0.5, 0.5)
    }

    /// Where the drag `which` of a part to drag from starts.
    fn which(&self, which: u8) -> Point {
        self.at((f32::from(which) + 0.5) / 5.0, 0.5)
    }
}

struct App<'a> {
    env: &'a Env,
    window: WindowId,
}

impl App<'_> {
    fn part(&self, name: &str) -> Part {
        let (l, _) = self.env.wait_for(0, &format!("{name} place "), STEP);
        let n: Vec<f32> = l.split(' ').skip(2).map(|n| n.parse().unwrap()).collect();
        Part {
            left: n[0],
            top: n[1],
            width: n[2],
            height: n[3],
        }
    }

    fn drive(&self, g: Gesture) {
        self.env
            .supervisor
            .windows()
            .drive(self.window, &g)
            .unwrap();
    }

    /// A long press at `from`, then the finger goes to `to` and lifts; what
    /// the app said until `until`, and nothing but that.
    fn drag(&self, from: Point, to: Point, until: &str) -> Vec<String> {
        let start = self.env.reports().len();
        self.drive(Gesture::Swipe {
            from,
            to,
            duration: Duration::from_millis(400),
            hold: HOLD,
        });
        self.env.wait_for(start, until, STEP);
        // What should not follow would come now.
        std::thread::sleep(Duration::from_millis(300));
        self.env.reports()[start..].to_vec()
    }

    /// Drags as [`App::drag`], slowly, and looks at the window until the
    /// picture shows in `color` (RGB) during it.
    fn picture(&self, from: Point, to: Point, color: [u8; 3]) {
        let start = self.env.reports().len();
        let most = std::thread::scope(|s| {
            let finger = s.spawn(|| {
                self.drive(Gesture::Swipe {
                    from,
                    to,
                    duration: Duration::from_secs(4),
                    hold: HOLD,
                });
            });
            self.env.wait_for(start, "source starts true", STEP);
            let mut most = 0;
            while !finger.is_finished() && most < PICTURE * 9 / 10 {
                let img = self
                    .env
                    .supervisor
                    .windows()
                    .screenshot(self.window)
                    .expect("screenshot");
                let near = |a: u8, b: u8| a.abs_diff(b) <= 8;
                let n = img
                    .bgra
                    .chunks_exact(4)
                    .filter(|p| {
                        near(p[2], color[0]) && near(p[1], color[1]) && near(p[0], color[2])
                    })
                    .count();
                most = most.max(n);
                std::thread::sleep(Duration::from_millis(30));
            }
            most
        });
        assert!(
            (PICTURE * 9 / 10..PICTURE * 11 / 10).contains(&most),
            "{most} pixels of the picture's {PICTURE} in {color:?}"
        );
        self.env.wait_for(start, "source ended", STEP);
    }
}

fn has(lines: &[String], line: &str) -> bool {
    lines.iter().any(|l| l == line)
}

#[track_caller]
fn assert_has(lines: &[String], want: &[&str]) {
    for w in want {
        assert!(has(lines, w), "no `{w}` in {lines:#?}");
    }
}

#[track_caller]
fn assert_none(lines: &[String], start: &str) {
    assert!(
        !lines.iter().any(|l| l.starts_with(start)),
        "`{start}` in {lines:#?}"
    );
}

/// The numbers at the end of the report that starts with `start` are about
/// `want`.
#[track_caller]
fn assert_place(lines: &[String], start: &str, want: (f32, f32)) {
    let l = lines
        .iter()
        .find_map(|l| l.strip_prefix(start))
        .unwrap_or_else(|| panic!("no `{start}` in {lines:#?}"));
    let n: Vec<f32> = l.trim().split(' ').map(|n| n.parse().unwrap()).collect();
    assert!(
        (n[0] - want.0).abs() <= 2.0 && (n[1] - want.1).abs() <= 2.0,
        "`{start}{l}`, not about {want:?}"
    );
}

fn own_drags(owner: &str) {
    let Some(env) = Env::new("owndrag", owner, &[apk()], "own-drag: ") else {
        return;
    };
    let (window, _) = env.open(APP);
    let app = App { env: &env, window };
    // Without a finger there is nothing to drag with.
    env.wait_for(0, "source idle false", STEP);
    let source = app.part("source");
    let target = app.part("target");
    let plain = app.part("plain");
    let popup = app.part("popup");

    // The view that takes it gets the drop, with what the app dragged.
    let l = app.drag(source.which(0), target.middle(), "source ended");
    assert_has(
        &l,
        &[
            "source down",
            "source starts true",
            "source cancel",
            "source started text/plain local=mine",
            "target started text/plain local=mine",
            "plain started text/plain local=mine",
            "target entered",
            "target over",
            "target dropped dragged words local=mine permissions=false",
        ],
    );
    assert_place(
        &l,
        "target drop at ",
        (target.width / 2.0, target.height / 2.0),
    );
    assert!(l.iter().any(|l| l.starts_with("target ended true ")));
    assert!(l.iter().any(|l| l.starts_with("source ended true ")));
    assert_none(&l, "source up");
    assert_none(&l, "popup ");
    assert_none(&l, "plain ended");

    // Nobody takes it: the source hears where it was let go.
    let l = app.drag(source.which(0), plain.middle(), "source ended");
    assert_has(&l, &["target entered", "target exited"]);
    let at = plain.middle();
    assert_place(&l, "source ended false ", (at.x, at.y));
    assert_none(&l, "target drop");

    // Let go outside the window.
    let l = app.drag(
        source.which(0),
        Point::app(-120.0, target.middle().y),
        "source ended",
    );
    assert!(l.iter().any(|l| l.starts_with("source ended false ")));
    assert_none(&l, "target drop");

    // The app ends its drag while the finger is down.
    let start = env.reports().len();
    std::thread::scope(|s| {
        let finger = s.spawn(|| {
            app.drive(Gesture::Swipe {
                from: source.which(1),
                to: target.middle(),
                duration: Duration::from_millis(400),
                hold: Duration::from_secs(3),
            });
        });
        env.wait_for(start, "source ended false", STEP);
        assert!(!finger.is_finished(), "it ended with the finger");
    });
    std::thread::sleep(Duration::from_millis(300));
    let l = env.reports()[start..].to_vec();
    assert_has(&l, &["source starts true", "source cancel"]);
    assert_none(&l, "target entered");
    assert_none(&l, "target down");
    assert_none(&l, "source up");

    // One drag at a time.
    let l = app.drag(source.which(2), target.middle(), "source ended");
    assert_has(&l, &["source starts true", "source second false"]);
    assert!(l.iter().any(|l| l.starts_with("source ended true ")));
    let n = l.iter().filter(|l| l.starts_with("target started")).count();
    assert_eq!(n, 1, "{l:#?}");

    // Nothing but the gesture is dragged.
    let l = app.drag(source.which(4), target.middle(), "source ended");
    assert_has(
        &l,
        &[
            "target started none local=mine",
            "target dropped nothing local=mine permissions=false",
        ],
    );

    // Out of a popup window: only that window hears of it, and the main
    // window under the finger takes nothing.
    let l = app.drag(popup.which(0), target.middle(), "popup ended");
    assert_has(&l, &["popup started text/plain local=mine"]);
    assert!(l.iter().any(|l| l.starts_with("popup ended false ")));
    assert_none(&l, "target ");
    assert_none(&l, "source ");

    // For all windows of the app, the popup's own object stays its own.
    let l = app.drag(popup.which(1), target.middle(), "popup ended");
    assert_has(
        &l,
        &[
            "popup started text/plain local=mine",
            "target started text/plain local=null",
            "target entered",
            "target dropped dragged words local=null permissions=false",
        ],
    );
    assert!(l.iter().any(|l| l.starts_with("popup ended true ")));

    // A global drag with access to what is dragged.
    let l = app.drag(popup.which(2), target.middle(), "popup ended");
    assert_has(
        &l,
        &["target dropped dragged words local=null permissions=true"],
    );

    // The picture at the finger, and the app's new one.
    app.picture(source.which(0), target.middle(), [0, 0, 255]);
    app.picture(source.which(3), target.middle(), [255, 0, 255]);
    let end = Instant::now() + STEP;
    let gone = || {
        let img = env.supervisor.windows().screenshot(window).unwrap();
        !img.bgra
            .chunks_exact(4)
            .any(|p| p[2] > 247 && p[1] < 8 && p[0] > 247)
    };
    while !gone() {
        assert!(Instant::now() < end, "the picture stays after the drag");
        std::thread::sleep(Duration::from_millis(50));
    }

    // The app has its touches again.
    let start = env.reports().len();
    app.drive(Gesture::Tap {
        at: source.which(0),
        hold: Duration::from_millis(40),
    });
    env.wait_for(start, "source up", STEP);
    assert_has(&env.reports()[start..], &["source down"]);
}

#[test]
fn drags_in_a_window_of_the_app() {
    own_drags("app");
}

#[test]
fn drags_in_a_window_of_sysd() {
    own_drags("sysd");
}
