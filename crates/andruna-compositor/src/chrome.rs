//! The window chrome around an app's window, apart from Windows' own
//! caption buttons (ADR 0031, ADR 0145): where its buttons are, what they
//! are called, when the location indicator shows, and where a tooltip goes.
//! Pure functions; [`crate::compositor`] draws and hit-tests with them and
//! [`crate::sys::uia`] reports the buttons to UI Automation.
//!
//! - The title bar has a back button at its left, and "Report a problem"
//!   (ADR 0261) beside Windows' caption buttons.
//! - The bottom bar (on unless the user turned it off) is a slim strip below
//!   the app's window, inside the Windows window, with a back button at its
//!   leading edge (left, or right when the UI language is written right to
//!   left), where Android's navigation bar has it.
//! - While the app uses the device's location, a location indicator shows
//!   at the bottom bar's trailing edge, or in the title bar left of Windows'
//!   caption buttons when there is no bottom bar. Clicking it opens the
//!   manual location choice (ADR 0136).

use std::time::{Duration, Instant};

use crate::config::dip_to_px;
use crate::geom::{Rect, Size};

/// The height of the bottom bar in Windows effective pixels (the title
/// bar's height).
pub const BOTTOM_BAR_HEIGHT_DIP: i32 = 32;

/// The width of a back button, in Windows effective pixels.
pub const BACK_WIDTH_DIP: i32 = 44;

/// The width of the location indicator, in Windows effective pixels.
pub const INDICATOR_WIDTH_DIP: i32 = 40;

/// The width of the report button, in Windows effective pixels.
pub const REPORT_WIDTH_DIP: i32 = 40;

/// The width of the fit button, in Windows effective pixels.
pub const FIT_WIDTH_DIP: i32 = 40;

/// How long the indicator stays after the last sign of location use: a
/// request for a position, or a registered listener's status check (the
/// system server checks every 5 s while one is registered).
pub const LOCATION_GRACE: Duration = Duration::from_secs(10);

/// The longest an app's single request keeps the indicator on by itself
/// (a request with a longer interval is renewed by its status checks).
pub const MAX_LOCATION_HOLD: Duration = Duration::from_secs(60);

/// How long the pointer rests on a button before its tooltip shows.
pub const TOOLTIP_DELAY: Duration = Duration::from_millis(500);

/// The longest a tooltip stays up while the pointer rests.
pub const TOOLTIP_TIMEOUT: Duration = Duration::from_secs(10);

/// A button of the chrome.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Button {
    /// The title bar's back button.
    CaptionBack,
    /// The bottom bar's back button.
    BarBack,
    /// The location indicator.
    Location,
    /// The title bar's "Report a problem" (ADR 0261).
    Report,
    /// The title bar's "Fit to window", while an activity keeps another
    /// size than the window's (ADR 0293).
    Fit,
}

impl Button {
    /// The UI Automation `AutomationId`.
    pub const fn automation_id(self) -> &'static str {
        match self {
            Button::CaptionBack => "AndrunaCaptionBack",
            Button::BarBack => "AndrunaBottomBarBack",
            Button::Location => "AndrunaLocationIndicator",
            Button::Report => "AndrunaReportProblem",
            Button::Fit => "AndrunaFitWindow",
        }
    }

    /// A small number unique among the buttons (UI Automation runtime ids).
    pub const fn index(self) -> i32 {
        match self {
            Button::CaptionBack => 1,
            Button::BarBack => 2,
            Button::Location => 3,
            Button::Report => 4,
            Button::Fit => 5,
        }
    }

    pub const fn is_back(self) -> bool {
        matches!(self, Button::CaptionBack | Button::BarBack)
    }
}

/// The user-visible names of the chrome, in the UI language (sysd gives
/// them from its string resources; English by default).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChromeText {
    /// The back buttons' accessible name.
    pub back: String,
    /// The back buttons' tooltip (and UI Automation help text).
    pub back_tip: String,
    /// The location indicator's accessible name.
    pub location: String,
    /// The location indicator's tooltip.
    pub location_tip: String,
    /// The report button's accessible name, and the window menu's item;
    /// empty: the window has neither (a launcher's starting window).
    pub report: String,
    /// The report button's tooltip.
    pub report_tip: String,
    /// The fit button's accessible name.
    pub fit: String,
    /// The fit button's tooltip.
    pub fit_tip: String,
    /// The UI language is written right to left: the title bar and the
    /// bottom bar are mirrored.
    pub rtl: bool,
}

impl Default for ChromeText {
    fn default() -> Self {
        Self {
            back: "Back".into(),
            back_tip: "Back (Alt+Left)".into(),
            location: "Location in use".into(),
            location_tip: "This app is using your location. Click to choose a location by hand."
                .into(),
            report: "Report a problem".into(),
            report_tip: "Report a problem with this app".into(),
            fit: "Fit to window".into(),
            fit_tip:
                "Fit to window. This screen may open again, and what you typed in it may be lost."
                    .into(),
            rtl: false,
        }
    }
}

impl ChromeText {
    pub fn name(&self, b: Button) -> &str {
        match b {
            Button::CaptionBack | Button::BarBack => &self.back,
            Button::Location => &self.location,
            Button::Report => &self.report,
            Button::Fit => &self.fit,
        }
    }

    pub fn tip(&self, b: Button) -> &str {
        match b {
            Button::CaptionBack | Button::BarBack => &self.back_tip,
            Button::Location => &self.location_tip,
            Button::Report => &self.report_tip,
            Button::Fit => &self.fit_tip,
        }
    }
}

/// Where the chrome's parts are in a window's client area, physical
/// pixels.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChromeLayout {
    /// The title bar.
    pub caption: Rect,
    /// The bottom bar, if the window has one.
    pub bar: Option<Rect>,
    /// The buttons shown, with their rectangles.
    pub buttons: Vec<(Button, Rect)>,
}

impl ChromeLayout {
    /// The button at a client point.
    pub fn hit(&self, x: i32, y: i32) -> Option<Button> {
        self.buttons
            .iter()
            .find(|(_, r)| r.contains(x, y))
            .map(|(b, _)| *b)
    }

    /// The same chrome without button `b`.
    pub fn without(mut self, b: Button) -> Self {
        self.buttons.retain(|(c, _)| *c != b);
        self
    }

    pub fn rect(&self, b: Button) -> Option<Rect> {
        self.buttons.iter().find(|(c, _)| *c == b).map(|(_, r)| *r)
    }

    /// Whether a client point is on the bottom bar.
    pub fn in_bar(&self, x: i32, y: i32) -> bool {
        self.bar.is_some_and(|r| r.contains(x, y))
    }
}

/// The bottom bar's height at `dpi`, 0 without a bar.
pub fn bar_height(bottom_bar: bool, dpi: u32) -> i32 {
    if bottom_bar {
        dip_to_px(BOTTOM_BAR_HEIGHT_DIP, dpi)
    } else {
        0
    }
}

/// Lays out the chrome of a client area of `client` at `dpi`. `caption_px`
/// is the title bar's height, `buttons` where Windows' caption buttons
/// start and end (at the left with `rtl`), `location` whether the location
/// indicator shows. The report and fit buttons are always laid out where
/// they fit; a window without one takes it out ([`ChromeLayout::without`]).
pub fn layout(
    client: Size,
    dpi: u32,
    caption_px: i32,
    buttons: (i32, i32),
    bottom_bar: bool,
    rtl: bool,
    location: bool,
) -> ChromeLayout {
    let back_w = dip_to_px(BACK_WIDTH_DIP, dpi);
    let ind_w = dip_to_px(INDICATOR_WIDTH_DIP, dpi);
    let caption = Rect::new(0, 0, client.width, caption_px.min(client.height));
    let system = buttons;
    let back_left = if rtl { client.width - back_w } else { 0 };
    let mut buttons = vec![(
        Button::CaptionBack,
        Rect::new(back_left, 0, back_left + back_w, caption.bottom),
    )];
    let h = bar_height(bottom_bar, dpi).min((client.height - caption.bottom).max(0));
    let bar = (h > 0).then(|| Rect::new(0, client.height - h, client.width, client.height));
    match bar {
        Some(b) => {
            let (back, ind) = if rtl {
                (
                    Rect::new(b.right - back_w, b.top, b.right, b.bottom),
                    Rect::new(b.left, b.top, b.left + ind_w, b.bottom),
                )
            } else {
                (
                    Rect::new(b.left, b.top, b.left + back_w, b.bottom),
                    Rect::new(b.right - ind_w, b.top, b.right, b.bottom),
                )
            };
            buttons.push((Button::BarBack, back));
            // Never over the back button in a very narrow window.
            if location && b.width() >= back_w + ind_w {
                buttons.push((Button::Location, ind));
            }
        }
        None => {
            // Beside Windows' buttons, never over the back button.
            let left = if rtl {
                system.1.max(0)
            } else {
                system.0.min(client.width) - ind_w
            };
            let fits = if rtl {
                left + ind_w <= back_left
            } else {
                left >= back_w
            };
            if location && fits {
                buttons.push((
                    Button::Location,
                    Rect::new(left, 0, left + ind_w, caption.bottom),
                ));
            }
        }
    }
    // Beside Windows' buttons, or beside the indicator when that is there;
    // left out where it would reach the back button.
    let report_w = dip_to_px(REPORT_WIDTH_DIP, dpi);
    let taken = buttons
        .iter()
        .find(|(b, r)| *b == Button::Location && r.top == 0)
        .map(|(_, r)| *r);
    let (left, fits) = if rtl {
        let left = taken.map_or(system.1.max(0), |r| r.right);
        (left, left + report_w <= back_left)
    } else {
        let left = taken.map_or(system.0.min(client.width), |r| r.left) - report_w;
        (left, left >= back_w)
    };
    if fits {
        buttons.push((
            Button::Report,
            Rect::new(left, 0, left + report_w, caption.bottom),
        ));
    }
    // Then the fit button, beside the report button.
    let fit_w = dip_to_px(FIT_WIDTH_DIP, dpi);
    let (left, fits) = if rtl {
        let left = left + report_w;
        (left, fits && left + fit_w <= back_left)
    } else {
        let left = left - fit_w;
        (left, fits && left >= back_w)
    };
    if fits {
        buttons.push((
            Button::Fit,
            Rect::new(left, 0, left + fit_w, caption.bottom),
        ));
    }
    ChromeLayout {
        caption,
        bar,
        buttons,
    }
}

/// When the location indicator shows: on while the app asks for positions,
/// and for [`LOCATION_GRACE`] after the last sign of use. An app that polls
/// (its last known position again and again) keeps it on: each position
/// handed out holds it for the gap since the one before, up to
/// [`MAX_LOCATION_HOLD`], so it goes out about one gap after the polling
/// stops.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LocationLight {
    until: Option<Instant>,
    /// When the app last got a position.
    last_position: Option<Instant>,
}

/// What the app did with the location (sysd's location broker reports it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocationUse {
    /// The app got (or waits for) a position; `hold` is how long the request
    /// covers (its interval or maximum age), capped at
    /// [`MAX_LOCATION_HOLD`].
    Position { hold: Duration },
    /// A status check: keeps an indicator that is on, never turns it on.
    Status,
    /// The app stopped (its process ended): off at once.
    Stopped,
}

impl LocationLight {
    /// Records a use at `now`; true when the indicator turned on or off.
    pub fn record(&mut self, now: Instant, u: LocationUse) -> bool {
        let was = self.is_on(now);
        match u {
            LocationUse::Position { hold } => {
                // The gap since the previous position, when the app asks
                // again within the longest hold: it is polling.
                let gap = self
                    .last_position
                    .map(|t| now.saturating_duration_since(t))
                    .filter(|g| *g <= MAX_LOCATION_HOLD)
                    .unwrap_or_default();
                self.last_position = Some(now);
                let end = now + hold.max(gap).min(MAX_LOCATION_HOLD) + LOCATION_GRACE;
                self.until = Some(self.until.filter(|t| *t > end).unwrap_or(end));
            }
            LocationUse::Status => {
                if was {
                    let end = now + LOCATION_GRACE;
                    self.until = self.until.map(|t| t.max(end));
                }
            }
            LocationUse::Stopped => {
                self.until = None;
                self.last_position = None;
            }
        }
        was != self.is_on(now)
    }

    pub fn is_on(&self, now: Instant) -> bool {
        self.until.is_some_and(|t| now < t)
    }

    /// How long until the indicator goes off, while it is on.
    pub fn remaining(&self, now: Instant) -> Option<Duration> {
        self.until
            .filter(|t| now < *t)
            .map(|t| t.saturating_duration_since(now))
    }
}

/// Where a tooltip of `size` goes for a button at `button` (screen
/// coordinates), on a monitor whose work area is `work`: centered below
/// the button, or above it when there is no room below (the bottom bar at
/// the bottom of the screen), kept inside the work area.
pub fn place_tooltip(work: Rect, button: Rect, size: Size, dpi: u32) -> Rect {
    let gap = dip_to_px(4, dpi);
    let mut x = button.left + (button.width() - size.width) / 2;
    let below = button.bottom + gap;
    let mut y = if below + size.height <= work.bottom {
        below
    } else {
        button.top - gap - size.height
    };
    x = x.clamp(work.left, (work.right - size.width).max(work.left));
    y = y.clamp(work.top, (work.bottom - size.height).max(work.top));
    Rect::from_size(x, y, size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bar_buttons_mirror_in_rtl() {
        let l = layout(Size::new(600, 900), 96, 32, (462, 600), true, false, true);
        assert_eq!(l.bar, Some(Rect::new(0, 868, 600, 900)));
        assert_eq!(l.rect(Button::BarBack), Some(Rect::new(0, 868, 44, 900)));
        assert_eq!(
            l.rect(Button::Location),
            Some(Rect::new(560, 868, 600, 900))
        );
        assert_eq!(l.rect(Button::CaptionBack), Some(Rect::new(0, 0, 44, 32)));
        let r = layout(Size::new(600, 900), 96, 32, (0, 138), true, true, true);
        assert_eq!(r.rect(Button::BarBack), Some(Rect::new(556, 868, 600, 900)));
        assert_eq!(r.rect(Button::Location), Some(Rect::new(0, 868, 40, 900)));
        // The title bar too, opposite Windows' buttons.
        assert_eq!(
            r.rect(Button::CaptionBack),
            Some(Rect::new(556, 0, 600, 32))
        );
        assert_eq!(r.hit(570, 880), Some(Button::BarBack));
        assert!(r.in_bar(300, 880) && !r.in_bar(300, 860));
        assert_eq!(r.hit(300, 880), None);
    }

    #[test]
    fn the_fit_button_is_beside_the_report_button() {
        let l = layout(Size::new(600, 900), 96, 32, (462, 600), true, false, false);
        assert_eq!(l.rect(Button::Report), Some(Rect::new(422, 0, 462, 32)));
        assert_eq!(l.rect(Button::Fit), Some(Rect::new(382, 0, 422, 32)));
        let r = layout(Size::new(600, 900), 96, 32, (0, 138), true, true, false);
        assert_eq!(r.rect(Button::Report), Some(Rect::new(138, 0, 178, 32)));
        assert_eq!(r.rect(Button::Fit), Some(Rect::new(178, 0, 218, 32)));
        // Left out before it reaches the back button.
        let n = layout(Size::new(250, 900), 96, 32, (112, 250), true, false, false);
        assert!(n.rect(Button::Report).is_some() && n.rect(Button::Fit).is_none());
    }

    #[test]
    fn sized_by_dpi_and_without_a_bar() {
        let l = layout(
            Size::new(900, 1350),
            144,
            48,
            (700, 900),
            true,
            false,
            false,
        );
        assert_eq!(l.bar, Some(Rect::new(0, 1302, 900, 1350)));
        assert_eq!(l.rect(Button::BarBack), Some(Rect::new(0, 1302, 66, 1350)));
        assert_eq!(l.rect(Button::Location), None);
        // No bar: the indicator goes to the title bar, left of Windows'
        // buttons.
        let l = layout(
            Size::new(900, 1350),
            144,
            48,
            (700, 900),
            false,
            false,
            true,
        );
        assert_eq!(l.bar, None);
        assert_eq!(l.rect(Button::Location), Some(Rect::new(640, 0, 700, 48)));
        // Mirrored: right of them.
        let l = layout(Size::new(900, 1350), 144, 48, (0, 200), false, true, true);
        assert_eq!(l.rect(Button::Location), Some(Rect::new(200, 0, 260, 48)));
        // No room beside the back button.
        for (rtl, buttons) in [(false, (100, 300)), (true, (0, 200))] {
            let l = layout(Size::new(300, 1350), 144, 48, buttons, false, rtl, true);
            assert_eq!(l.rect(Button::Location), None, "{rtl}");
        }
        assert_eq!(bar_height(true, 192), 64);
        assert_eq!(bar_height(false, 192), 0);
    }

    #[test]
    fn the_report_button_is_beside_windows_buttons() {
        let size = Size::new(600, 900);
        let l = layout(size, 96, 32, (462, 600), true, false, true);
        let r = Rect::new(422, 0, 462, 32);
        assert_eq!(l.rect(Button::Report), Some(r));
        assert_eq!(l.hit(430, 10), Some(Button::Report));
        assert_eq!(l.hit(421, 10), Some(Button::Fit));
        assert_eq!(l.without(Button::Report).hit(430, 10), None);
        // Mirrored, and at another DPI.
        let l = layout(size, 96, 32, (0, 138), true, true, false);
        assert_eq!(l.rect(Button::Report), Some(Rect::new(138, 0, 178, 32)));
        let l = layout(
            Size::new(1200, 900),
            192,
            64,
            (924, 1200),
            true,
            false,
            false,
        );
        assert_eq!(l.rect(Button::Report), Some(Rect::new(844, 0, 924, 64)));
        // The location indicator in the title bar keeps its place.
        for (rtl, buttons, location, report) in
            [(false, (462, 600), 422, 382), (true, (0, 138), 138, 178)]
        {
            let l = layout(size, 96, 32, buttons, false, rtl, true);
            assert_eq!(l.rect(Button::Location).unwrap().left, location);
            assert_eq!(l.rect(Button::Report).unwrap().left, report);
        }
        // Left out rather than over the back button.
        for (width, shown) in [(222, true), (221, false), (100, false)] {
            let s = Size::new(width, 900);
            let l = layout(s, 96, 32, (width - 138, width), true, false, false);
            assert_eq!(l.rect(Button::Report).is_some(), shown, "{width}");
            let l = layout(s, 96, 32, (0, 138), true, true, false);
            assert_eq!(l.rect(Button::Report).is_some(), shown, "{width} mirrored");
        }
    }

    #[test]
    fn location_light_follows_use() {
        let t0 = Instant::now();
        let mut l = LocationLight::default();
        // A status check alone never turns it on.
        assert!(!l.record(t0, LocationUse::Status));
        assert!(!l.is_on(t0));
        // A request for a position with a 1 s interval.
        assert!(l.record(
            t0,
            LocationUse::Position {
                hold: Duration::from_secs(1)
            }
        ));
        assert!(l.is_on(t0 + Duration::from_secs(10)));
        assert!(!l.is_on(t0 + Duration::from_secs(11)));
        // A listener's status checks every 5 s keep it on.
        let mut t = t0;
        for _ in 0..10 {
            t += Duration::from_secs(5);
            l.record(t, LocationUse::Status);
            assert!(l.is_on(t + Duration::from_secs(9)));
        }
        assert_eq!(l.remaining(t), Some(LOCATION_GRACE));
        // A long request is capped.
        l.record(
            t,
            LocationUse::Position {
                hold: Duration::from_secs(3600),
            },
        );
        assert_eq!(l.remaining(t), Some(MAX_LOCATION_HOLD + LOCATION_GRACE));
        // A shorter one does not shorten it.
        l.record(
            t,
            LocationUse::Position {
                hold: Duration::ZERO,
            },
        );
        assert_eq!(l.remaining(t), Some(MAX_LOCATION_HOLD + LOCATION_GRACE));
        assert!(l.record(t, LocationUse::Stopped));
        assert!(!l.is_on(t));
    }

    #[test]
    fn polling_the_last_position_keeps_the_light_on() {
        let last = LocationUse::Position {
            hold: Duration::ZERO,
        };
        let t0 = Instant::now();
        let mut l = LocationLight::default();
        // One last position alone: the grace only.
        assert!(l.record(t0, last));
        assert!(l.is_on(t0 + Duration::from_secs(9)));
        assert!(!l.is_on(t0 + LOCATION_GRACE));
        // Asked every 12 s (more than the grace): after the second poll,
        // which tells the gap, on all the time.
        let mut t = t0 + Duration::from_secs(12);
        assert!(l.record(t, last));
        for _ in 0..10 {
            let next = t + Duration::from_secs(12);
            assert!(
                l.is_on(next - Duration::from_millis(1)),
                "on until the next poll"
            );
            t = next;
            l.record(t, last);
        }
        // Stopped: off one gap and the grace after the last poll.
        assert!(l.is_on(t + Duration::from_secs(21)));
        assert!(!l.is_on(t + Duration::from_secs(22)));
        // Status checks alone do not bring it back or keep it on after it
        // went out.
        let later = t + Duration::from_secs(30);
        assert!(!l.record(later, LocationUse::Status));
        assert!(!l.is_on(later));
        // A poll long after (more than the longest hold): a new start.
        let again = t + Duration::from_secs(120);
        l.record(again, last);
        assert_eq!(l.remaining(again), Some(LOCATION_GRACE));
        // A gap is capped at the longest hold.
        let slow = again + Duration::from_secs(59);
        l.record(slow, last);
        assert_eq!(
            l.remaining(slow),
            Some(Duration::from_secs(59) + LOCATION_GRACE)
        );
        // The app's end clears what it learned.
        assert!(l.record(slow, LocationUse::Stopped));
        l.record(slow + Duration::from_secs(5), last);
        assert_eq!(
            l.remaining(slow + Duration::from_secs(5)),
            Some(LOCATION_GRACE)
        );
    }

    #[test]
    fn tooltips_stay_on_screen() {
        let work = Rect::new(0, 0, 1920, 1040);
        let s = Size::new(120, 30);
        // Below a title bar button.
        assert_eq!(
            place_tooltip(work, Rect::new(100, 100, 144, 132), s, 96),
            Rect::from_size(62, 136, s)
        );
        // Above a bottom bar button at the bottom of the screen.
        assert_eq!(
            place_tooltip(work, Rect::new(0, 1008, 44, 1040), s, 96),
            Rect::from_size(0, 974, s)
        );
        // At the right edge.
        assert_eq!(
            place_tooltip(work, Rect::new(1900, 500, 1920, 520), s, 192).right,
            1920
        );
    }

    #[test]
    fn names() {
        let t = ChromeText::default();
        assert_eq!(t.name(Button::BarBack), "Back");
        assert_eq!(t.name(Button::Location), "Location in use");
        assert!(t.tip(Button::CaptionBack).contains("Alt+Left"));
        assert_eq!(t.name(Button::Report), "Report a problem");
        assert_ne!(
            Button::BarBack.automation_id(),
            Button::CaptionBack.automation_id()
        );
    }
}
