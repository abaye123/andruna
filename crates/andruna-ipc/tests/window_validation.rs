//! Validation of the window channel's app messages (ADR 0172) and a
//! mutation fuzz test of both decoders.
//!
//! The fuzz test takes the golden payloads (`tests/golden/window-v3.txt`)
//! as seeds and decodes many mutated copies of them (bit flips, byte
//! changes, truncation, insertion, length fields set to extremes). It
//! checks that the decoders never panic, and that whatever an untrusted
//! decode accepts is canonical (encodes back to the same bytes) and valid.
//! The crate has no `cargo fuzz` setup; this runs in `cargo test` with a
//! fixed seed, so a failure reproduces. `ANDRUNA_FUZZ_ITERATIONS` raises
//! the count for longer runs.

use andruna_ipc::window::{
    AndroidConfig, Capture, Display, DragMotion, FromApp, ImeEvent, Invalid, Layout, MAIN_SURFACE,
    MAX_COORD, MAX_ERROR_TEXT, MAX_EXTENT, MAX_IME_TEXT, MAX_PENDING, MAX_SURFACES, Placement,
    Rect, Session, Step, ToApp,
};

fn layout() -> Layout {
    Layout {
        config: AndroidConfig {
            font_scale: 1.0,
            density_dpi: 240,
            screen_width_dp: 411,
            screen_height_dp: 891,
            smallest_screen_width_dp: 411,
            orientation: 1,
            screen_layout: 0x122,
            ui_mode: 0x11,
            touchscreen: 1,
            keyboard: 2,
            keyboard_hidden: 1,
            hard_keyboard_hidden: 1,
            navigation: 1,
            navigation_hidden: 1,
            bounds: Rect::new(0, 0, 617, 1337),
            app_bounds: Rect::new(0, 0, 617, 1337),
            max_bounds: Rect::new(0, 0, 2560, 1600),
            windowing_mode: 5,
        },
        content: Rect::new(0, 48, 617, 1385),
        scale: 1.0,
        letterboxed: false,
    }
}

fn display() -> Display {
    Display {
        dpi: 144,
        width: 2560,
        height: 1600,
        refresh_period_ns: Some(16_666_667),
    }
}

fn config_msg(f: impl FnOnce(&mut Layout, &mut Display)) -> FromApp {
    let mut l = layout();
    let mut d = display();
    f(&mut l, &mut d);
    FromApp::Configuration {
        layout: l,
        changes: 0,
        display: d,
    }
}

fn refused(m: &FromApp, field: &str) {
    match m.validate() {
        Err(Invalid::Field(f)) => assert_eq!(f, field, "{m:?}"),
        other => panic!("{m:?}: expected field `{field}` refused, got {other:?}"),
    }
    // The untrusted decoder refuses the same message from its bytes.
    assert!(FromApp::decode_untrusted(&m.encode()).is_err(), "{m:?}");
}

#[test]
fn valid_configuration_passes() {
    assert_eq!(config_msg(|_, _| {}).validate(), Ok(()));
}

#[test]
fn configuration_out_of_range_is_refused() {
    let cases: Vec<(&str, FromApp)> = vec![
        (
            "font_scale",
            config_msg(|l, _| l.config.font_scale = f32::NAN),
        ),
        ("font_scale", config_msg(|l, _| l.config.font_scale = 0.0)),
        ("font_scale", config_msg(|l, _| l.config.font_scale = 11.0)),
        ("density_dpi", config_msg(|l, _| l.config.density_dpi = 0)),
        (
            "density_dpi",
            config_msg(|l, _| l.config.density_dpi = 100_000),
        ),
        (
            "screen_width_dp",
            config_msg(|l, _| l.config.screen_width_dp = -1),
        ),
        (
            "screen_height_dp",
            config_msg(|l, _| l.config.screen_height_dp = i32::MAX),
        ),
        (
            "smallest_screen_width_dp",
            config_msg(|l, _| l.config.smallest_screen_width_dp = 1000),
        ),
        ("orientation", config_msg(|l, _| l.config.orientation = 3)),
        (
            "screen_layout",
            config_msg(|l, _| l.config.screen_layout = 0x400),
        ),
        ("ui_mode", config_msg(|l, _| l.config.ui_mode = 0x40)),
        ("touchscreen", config_msg(|l, _| l.config.touchscreen = -1)),
        ("keyboard", config_msg(|l, _| l.config.keyboard = 4)),
        (
            "keyboard_hidden",
            config_msg(|l, _| l.config.keyboard_hidden = 4),
        ),
        (
            "hard_keyboard_hidden",
            config_msg(|l, _| l.config.hard_keyboard_hidden = 3),
        ),
        ("navigation", config_msg(|l, _| l.config.navigation = 5)),
        (
            "navigation_hidden",
            config_msg(|l, _| l.config.navigation_hidden = 3),
        ),
        (
            "bounds",
            config_msg(|l, _| l.config.bounds = Rect::new(10, 0, 5, 10)),
        ),
        (
            "app_bounds",
            config_msg(|l, _| l.config.app_bounds = Rect::new(0, 0, 10, i32::MAX)),
        ),
        (
            "max_bounds",
            config_msg(|l, _| l.config.max_bounds = Rect::new(-(1 << 21), 0, 0, 10)),
        ),
        (
            "windowing_mode",
            config_msg(|l, _| l.config.windowing_mode = 7),
        ),
        (
            "content",
            config_msg(|l, _| l.content = Rect::new(0, 0, 1 << 17, 10)),
        ),
        ("scale", config_msg(|l, _| l.scale = f32::INFINITY)),
        ("scale", config_msg(|l, _| l.scale = -1.0)),
        ("scale", config_msg(|l, _| l.scale = 17.0)),
        ("display.dpi", config_msg(|_, d| d.dpi = 0)),
        ("display.width", config_msg(|_, d| d.width = 0)),
        ("display.height", config_msg(|_, d| d.height = 1 << 17)),
        (
            "display.refresh_period_ns",
            config_msg(|_, d| d.refresh_period_ns = Some(0)),
        ),
        (
            "display.refresh_period_ns",
            config_msg(|_, d| d.refresh_period_ns = Some(i64::MAX)),
        ),
    ];
    for (field, m) in &cases {
        refused(m, field);
    }
}

#[test]
fn handles_are_checked() {
    assert_eq!(FromApp::Created { hwnd: 0x2_0A3C }.validate(), Ok(()));
    // Sign-extended 32-bit values are handles too.
    assert_eq!(
        FromApp::Created {
            hwnd: 0xFFFF_FFFF_8000_0010
        }
        .validate(),
        Ok(())
    );
    refused(&FromApp::Created { hwnd: 0 }, "hwnd");
    refused(&FromApp::Created { hwnd: 1 << 32 }, "hwnd");
    refused(
        &FromApp::Created {
            hwnd: 0x8000_0000_0000_0000,
        },
        "hwnd",
    );

    assert_eq!(
        FromApp::KeyboardLayout { hkl: 0x040D_040D }.validate(),
        Ok(())
    );
    refused(&FromApp::KeyboardLayout { hkl: 0 }, "hkl");
    refused(&FromApp::KeyboardLayout { hkl: 0x0409_0000 }, "hkl");
    refused(&FromApp::KeyboardLayout { hkl: 1 << 40 }, "hkl");

    let cap = |section, width, height| FromApp::Captured {
        id: 1,
        capture: Some(Capture {
            section,
            width,
            height,
        }),
    };
    assert_eq!(cap(0x1F4, 10, 10).validate(), Ok(()));
    refused(&cap(0, 10, 10), "section");
    refused(&cap(0x1F5, 10, 10), "section");
    refused(&cap(u64::MAX, 10, 10), "section");
    refused(&cap(1 << 32, 10, 10), "section");
    refused(&cap(0x1F4, 0, 10), "width");
    refused(&cap(0x1F4, 10, 1 << 17), "height");
}

#[test]
fn input_channel_handles_are_checked() {
    let main = |handle| FromApp::InputChannel { id: 1, handle };
    assert_eq!(main(Some(0x2A8)).validate(), Ok(()));
    assert_eq!(main(None).validate(), Ok(()));
    refused(&main(Some(0)), "handle");
    refused(&main(Some(0x2A9)), "handle");
    refused(&main(Some(u64::MAX)), "handle");
    refused(&main(Some(1 << 32)), "handle");

    let child = |channel| FromApp::ChildInput { id: 1, channel };
    assert_eq!(child(Some((1, 0x2B0))).validate(), Ok(()));
    assert_eq!(child(Some((u64::MAX, 0x2B0))).validate(), Ok(()));
    assert_eq!(child(None).validate(), Ok(()));
    refused(&child(Some((0, 0x2B0))), "child");
    refused(&child(Some((1, 0))), "handle");
    refused(&child(Some((1, 0x2B2))), "handle");
    refused(&child(Some((1, u64::MAX))), "handle");
    refused(&child(Some((1, 1 << 32))), "handle");
}

#[test]
fn input_channel_replies_need_a_request() {
    let mut s = Session::new();
    assert!(s.accept(&FromApp::Created { hwnd: 0x10 }).is_ok());
    let main = |id| FromApp::InputChannel {
        id,
        handle: Some(0x2A8),
    };
    let child = |id| FromApp::ChildInput {
        id,
        channel: Some((7, 0x2B0)),
    };

    // A reply to a request never sent.
    assert!(s.accept(&main(1)).is_err());
    assert!(s.accept(&child(1)).is_err());

    // Each reply once, to its own kind of request.
    assert!(s.sent(&ToApp::InputChannel { id: 1 }));
    assert!(s.accept(&child(1)).is_err());
    assert!(s.accept(&main(1)).is_ok());
    assert!(s.accept(&main(1)).is_err());
    assert!(s.sent(&ToApp::ChildInput { id: 2 }));
    assert!(s.accept(&main(2)).is_err());
    assert!(
        s.accept(&FromApp::ChildInput {
            id: 2,
            channel: None
        })
        .is_ok()
    );
    assert!(s.accept(&child(2)).is_err());

    // The child messages are not requests and are not limited.
    for child in 0..2 * MAX_PENDING as u64 {
        assert!(s.sent(&ToApp::BindChildInput {
            child,
            surface: 0,
            rect: Rect::default(),
            flags: 0,
        }));
        assert!(s.sent(&ToApp::UnplaceChildInput { child }));
        assert!(s.sent(&ToApp::RemoveChildInput { child }));
    }

    // sysd stops asking when too many requests of a kind wait.
    for id in 0..MAX_PENDING as u32 {
        assert!(s.sent(&ToApp::InputChannel { id }));
        assert!(s.sent(&ToApp::ChildInput { id }));
    }
    assert!(!s.sent(&ToApp::InputChannel { id: 999 }));
    assert!(!s.sent(&ToApp::ChildInput { id: 999 }));
    // An answer frees a place.
    assert!(s.accept(&main(0)).is_ok());
    assert!(s.sent(&ToApp::InputChannel { id: 999 }));
    assert!(!s.sent(&ToApp::InputChannel { id: 1000 }));
    assert!(s.accept(&child(0)).is_ok());
    assert!(s.sent(&ToApp::ChildInput { id: 999 }));
    assert!(!s.sent(&ToApp::ChildInput { id: 1000 }));
}

#[test]
fn surface_answers_are_checked() {
    let added = |surface| FromApp::SurfaceAdded { id: 1, surface };
    assert_eq!(added(Some(2)).validate(), Ok(()));
    assert_eq!(added(Some(u64::from(u32::MAX))).validate(), Ok(()));
    assert_eq!(added(None).validate(), Ok(()));
    refused(&added(Some(0)), "surface");
    refused(&added(Some(MAIN_SURFACE)), "surface");
    refused(&added(Some(1 << 32)), "surface");
}

#[test]
fn surface_requests_are_checked_before_they_are_sent() {
    let add = |z, rect| ToApp::AddSurface {
        id: 1,
        z,
        rect,
        translucent: false,
    };
    let frame = Rect::new(0, 0, 100, 50);
    assert_eq!(add(1, frame).check_surface(), Ok(()));
    assert_eq!(add(1, frame).check_surface(), Ok(()));
    assert_eq!(
        add(0, frame).check_surface(),
        Err(Invalid::Field("z")),
        "not above the main surface"
    );
    for bad in [
        Rect::new(0, 0, 0, 50),
        Rect::new(10, 0, 5, 50),
        Rect::new(0, 0, MAX_EXTENT + 1, 50),
        Rect::new(MAX_COORD + 1, 0, MAX_COORD + 2, 50),
    ] {
        assert_eq!(
            add(1, bad).check_surface(),
            Err(Invalid::Field("rect")),
            "{bad:?}"
        );
    }
    let layout = |surface| ToApp::LayoutSurface {
        surface,
        rect: frame,
    };
    assert_eq!(layout(2).check_surface(), Ok(()));
    for s in [0, MAIN_SURFACE, 1 << 32] {
        assert_eq!(layout(s).check_surface(), Err(Invalid::Field("surface")));
        assert_eq!(
            ToApp::RemoveSurface { surface: s }.check_surface(),
            Err(Invalid::Field("surface"))
        );
    }
    let dim = |per_mille| ToApp::DimSurface {
        surface: 2,
        per_mille,
    };
    assert_eq!(dim(0).check_surface(), Ok(()));
    assert_eq!(dim(1000).check_surface(), Ok(()));
    assert_eq!(dim(1001).check_surface(), Err(Invalid::Field("per_mille")));
    assert_eq!(ToApp::Focus.check_surface(), Ok(()));
}

#[test]
fn surfaces_are_answered_once_unique_and_limited() {
    let mut s = Session::new();
    assert!(s.accept(&FromApp::Created { hwnd: 0x10 }).is_ok());
    let add = |id| ToApp::AddSurface {
        id,
        z: 1,
        rect: Rect::new(0, 0, 10, 10),
        translucent: false,
    };
    let added = |id, surface| FromApp::SurfaceAdded {
        id,
        surface: Some(surface),
    };
    // An answer without a request.
    assert!(s.accept(&added(1, 2)).is_err());
    // Each answer once.
    assert!(s.sent(&add(1)));
    assert!(s.accept(&added(1, 2)).is_ok());
    assert!(s.has_surface(2));
    assert!(s.accept(&added(1, 3)).is_err());
    // An id the window already has.
    assert!(s.sent(&add(2)));
    assert!(s.accept(&added(2, 2)).is_err());
    // A refused add adds nothing.
    assert!(s.sent(&add(3)));
    assert!(
        s.accept(&FromApp::SurfaceAdded {
            id: 3,
            surface: None
        })
        .is_ok()
    );
    // Removed: gone, and its id may come back.
    assert!(s.sent(&ToApp::RemoveSurface { surface: 2 }));
    assert!(!s.has_surface(2));
    assert!(s.sent(&add(4)));
    assert!(s.accept(&added(4, 2)).is_ok());

    // At most MAX_SURFACES surfaces and requests together.
    let mut s = Session::new();
    assert!(s.accept(&FromApp::Created { hwnd: 0x10 }).is_ok());
    for id in 0..MAX_SURFACES as u32 {
        assert!(s.sent(&add(id)));
        assert!(s.accept(&added(id, u64::from(id) + 2)).is_ok());
    }
    assert!(!s.sent(&add(999)), "the window has as many as it may");
    assert!(s.sent(&ToApp::RemoveSurface { surface: 2 }));
    assert!(s.sent(&add(999)));
    assert!(!s.sent(&add(1000)), "a waiting request counts");
}

#[test]
fn placement_and_frames_are_checked() {
    let p = |left, top, width_dip, height_dip| {
        FromApp::Placement(Placement {
            left,
            top,
            width_dip,
            height_dip,
        })
    };
    assert_eq!(p(-1200, 40, 411, 891).validate(), Ok(()));
    refused(&p(i32::MIN, 0, 10, 10), "left");
    refused(&p(0, i32::MAX, 10, 10), "top");
    refused(&p(0, 0, 0, 10), "width_dip");
    refused(&p(0, 0, 10, -5), "height_dip");
    refused(&FromApp::FirstFrame { at_ns: -1 }, "at_ns");
}

#[test]
fn ime_text_is_checked() {
    let composing = |text: &str, cursor, target| {
        FromApp::ImeEvent(ImeEvent::Composing {
            text: text.into(),
            cursor,
            target,
        })
    };
    // Cursor and target count UTF-16 units: an astral character is two.
    assert_eq!(composing("a\u{1F600}", 3, Some((1, 3))).validate(), Ok(()));
    refused(&composing("ab", 3, None), "cursor");
    refused(&composing("ab", -1, None), "cursor");
    refused(&composing("ab", 0, Some((2, 1))), "target");
    refused(&composing("ab", 0, Some((-1, 1))), "target");
    refused(&composing("ab", 0, Some((0, 3))), "target");
    refused(&composing("a\0b", 0, None), "text");
    refused(&composing(&"x".repeat(MAX_IME_TEXT + 1), 0, None), "text");

    let commit = |text: &str| FromApp::ImeCommit {
        id: 1,
        text: text.into(),
    };
    assert_eq!(commit("\u{5e9}\u{5dc}\u{5d5}\u{5dd}\n").validate(), Ok(()));
    assert_eq!(commit(&"x".repeat(MAX_IME_TEXT)).validate(), Ok(()));
    refused(&commit(""), "text");
    refused(&commit("\u{1b}[2J"), "text");
    refused(&commit(&"x".repeat(MAX_IME_TEXT + 1)), "text");
    refused(
        &FromApp::ImeEvent(ImeEvent::Commit {
            text: String::new(),
        }),
        "text",
    );

    refused(
        &FromApp::Driven {
            id: 1,
            error: Some("e".repeat(MAX_ERROR_TEXT + 1)),
        },
        "error",
    );
}

#[test]
fn malformed_bytes_are_refused() {
    let good = FromApp::Idle { id: 3, idle: true }.encode();
    assert!(FromApp::decode_untrusted(&good).is_ok());
    // Another version.
    let mut b = good.clone();
    b[0] += 1;
    assert!(FromApp::decode_untrusted(&b).is_err());
    // A non-zero id in the header.
    let mut b = good.clone();
    b[4] = 1;
    assert!(FromApp::decode_untrusted(&b).is_err());
    // A boolean that is not 0 or 1.
    let mut b = good.clone();
    *b.last_mut().unwrap() = 2;
    assert!(FromApp::decode_untrusted(&b).is_err());
    // Trailing bytes and truncation.
    let mut b = good.clone();
    b.push(0);
    assert!(FromApp::decode_untrusted(&b).is_err());
    assert!(FromApp::decode_untrusted(&good[..good.len() - 1]).is_err());
    // An unknown kind is refused, in both directions (new kinds do not
    // change the version; see the module documentation).
    let mut b = ToApp::Close.encode();
    b[2..4].copy_from_slice(&0x02FFu16.to_le_bytes());
    assert!(ToApp::decode(&b).is_err());
    let mut b = FromApp::Destroyed.encode();
    b[2..4].copy_from_slice(&0x02FFu16.to_le_bytes());
    assert!(FromApp::decode_untrusted(&b).is_err());
    // A kind of the other direction.
    assert!(FromApp::decode(&ToApp::Close.encode()).is_err());
    assert!(ToApp::decode(&FromApp::Destroyed.encode()).is_err());
    // An unknown IME event tag.
    let mut b = FromApp::ImeEvent(ImeEvent::FinishComposing).encode();
    *b.last_mut().unwrap() = 9;
    assert!(FromApp::decode_untrusted(&b).is_err());
    // An absent optional value is one tag byte with nothing after it.
    let mut b = FromApp::Captured {
        id: 1,
        capture: None,
    }
    .encode();
    b.extend_from_slice(&[0; 16]);
    assert!(FromApp::decode_untrusted(&b).is_err());
}

#[test]
fn session_orders_messages() {
    let mut s = Session::new();
    // Nothing before Created.
    assert!(s.accept(&FromApp::Shown).is_err());
    assert!(s.accept(&FromApp::Created { hwnd: 0x10 }).is_ok());
    assert!(s.created());
    assert!(s.accept(&FromApp::Created { hwnd: 0x10 }).is_err());
    assert!(s.accept(&config_msg(|_, _| {})).is_ok());

    // Replies only to requests sysd made, once each.
    assert!(s.accept(&FromApp::Idle { id: 1, idle: true }).is_err());
    assert!(s.sent(&ToApp::InputIdle { id: 1 }));
    assert!(s.accept(&FromApp::Driven { id: 1, error: None }).is_err());
    assert!(s.accept(&FromApp::Idle { id: 1, idle: true }).is_ok());
    assert!(s.accept(&FromApp::Idle { id: 1, idle: true }).is_err());
    assert!(s.sent(&ToApp::Drive {
        id: 5,
        step: Step::Focus(true)
    }));
    assert!(s.accept(&FromApp::Driven { id: 5, error: None }).is_ok());
    assert!(s.sent(&ToApp::CaptureMinimized { id: 6 }));
    assert!(
        s.accept(&FromApp::Captured {
            id: 6,
            capture: None
        })
        .is_ok()
    );

    // sysd stops asking when too many requests wait.
    for id in 0..MAX_PENDING as u32 {
        assert!(s.sent(&ToApp::InputIdle { id }));
    }
    assert!(!s.sent(&ToApp::InputIdle { id: 999 }));

    // IME commits wait for ImeCommitted; their number is bounded.
    let commit = FromApp::ImeCommit {
        id: 1,
        text: "a".into(),
    };
    let mut accepted = 0;
    while s.accept(&commit).is_ok() {
        accepted += 1;
        assert!(accepted <= 10_000);
    }
    assert!(s.sent(&ToApp::ImeCommitted { id: 1 }));
    assert!(s.accept(&commit).is_ok());

    // Nothing after Destroyed.
    assert!(s.accept(&FromApp::Destroyed).is_ok());
    assert!(s.accept(&FromApp::CloseRequested).is_err());
}

// ---------------------------------------------------------------------------
// Mutation fuzzing.

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

fn seeds() -> Vec<Vec<u8>> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/window-v3.txt");
    let text = std::fs::read_to_string(path).unwrap();
    text.lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(|l| {
            let hex = l.split_whitespace().nth(1).unwrap();
            (0..hex.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
                .collect()
        })
        .collect()
}

fn mutate(rng: &mut Rng, b: &mut Vec<u8>) {
    for _ in 0..=rng.below(4) {
        match rng.below(7) {
            0 if !b.is_empty() => {
                let i = rng.below(b.len());
                b[i] ^= 1 << rng.below(8);
            }
            1 if !b.is_empty() => {
                let i = rng.below(b.len());
                b[i] = rng.next() as u8;
            }
            2 => {
                let n = rng.below(b.len() + 1);
                b.truncate(n);
            }
            3 => {
                let i = rng.below(b.len() + 1);
                b.insert(i, rng.next() as u8);
            }
            4 if b.len() >= 2 => {
                // A length or count field at an extreme.
                let i = rng.below(b.len() - 1);
                let v: u16 = [0, 1, 0xFF, 0x7FFF, 0xFFFF][rng.below(5)];
                b[i..i + 2].copy_from_slice(&v.to_le_bytes());
            }
            5 if b.len() >= 4 => {
                let i = rng.below(b.len() - 3);
                let v: u32 = [0, 0x8000_0000, 0xFFFF_FFFF, 0x7F80_0000][rng.below(4)];
                b[i..i + 4].copy_from_slice(&v.to_le_bytes());
            }
            _ => {
                let n = rng.below(8);
                for _ in 0..n {
                    b.push(rng.next() as u8);
                }
            }
        }
    }
}

#[test]
fn fuzz_decoders() {
    let iterations: usize = std::env::var("ANDRUNA_FUZZ_ITERATIONS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(100_000);
    let seeds = seeds();
    assert!(seeds.len() > 30);
    let mut rng = Rng(0x5EED_0172_A0B1_C2D3);
    let mut accepted = 0usize;
    for _ in 0..iterations {
        let mut b = seeds[rng.below(seeds.len())].clone();
        mutate(&mut rng, &mut b);
        if let Ok(m) = FromApp::decode_untrusted(&b) {
            accepted += 1;
            assert_eq!(m.encode(), b, "not canonical: {m:?}");
            assert_eq!(m.validate(), Ok(()));
            let mut s = Session::new();
            let _ = s.accept(&FromApp::Created { hwnd: 0x10 });
            let _ = s.accept(&m);
        }
        if let Ok(m) = ToApp::decode(&b) {
            assert_eq!(m.encode(), b, "not canonical: {m:?}");
        }
    }
    // Some mutations keep a valid message (a changed id or text byte);
    // the test exercises the accept path as well as the refusals.
    assert!(accepted > 0);
}

#[test]
fn joystick_anchors_are_fractions_of_the_window() {
    assert!(
        FromApp::JoystickAnchor { x: 0.0, y: 1.0 }
            .validate()
            .is_ok()
    );
    assert!(
        FromApp::JoystickAnchor { x: 0.3, y: 0.7 }
            .validate()
            .is_ok()
    );
    refused(&FromApp::JoystickAnchor { x: -0.1, y: 0.5 }, "x");
    refused(
        &FromApp::JoystickAnchor {
            x: f32::NAN,
            y: 0.5,
        },
        "x",
    );
    refused(&FromApp::JoystickAnchor { x: 0.5, y: 1.5 }, "y");
    refused(
        &FromApp::JoystickAnchor {
            x: 0.5,
            y: f32::INFINITY,
        },
        "y",
    );
}

#[test]
fn a_keyboard_covers_a_part_of_a_window_or_nothing() {
    let k = |visible, bottom| FromApp::Keyboard {
        asked: 1,
        visible,
        bottom,
    };
    for ok in [k(true, 0), k(true, 300), k(false, 0)] {
        assert!(FromApp::decode_untrusted(&ok.encode()).is_ok(), "{ok:?}");
    }
    for bad in [
        k(true, -1),
        k(true, i32::MAX),
        k(false, 1),
        k(true, i32::MIN),
    ] {
        refused(&bad, "bottom");
    }
}

#[test]
fn drags_come_only_after_their_start_and_end_with_the_drop() {
    let start = |id| ToApp::StartDrag {
        id,
        device: 1,
        pointer: 0,
        shadow: 0,
        hot: (0, 0),
        per_mille: 1000,
    };
    let at = |x, y| FromApp::Drag(DragMotion::Move { x, y });
    let mut s = Session::new();
    assert!(s.accept(&FromApp::Created { hwnd: 0x10 }).is_ok());
    assert!(s.accept(&at(1, 1)).is_err());
    let answer = |id, at| FromApp::DragStarted { id, at };
    assert!(s.accept(&answer(1, None)).is_err());

    // The app's compositor reports on a thread of its own: also before
    // the answer.
    assert!(s.sent(&start(1)));
    assert!(s.accept(&at(1, 1)).is_ok());
    assert!(s.accept(&answer(1, Some((0, 0)))).is_ok());
    assert!(s.accept(&answer(1, Some((0, 0)))).is_err());
    assert!(s.accept(&FromApp::Drag(DragMotion::Leave)).is_ok());
    assert!(s.accept(&at(2, 2)).is_ok());
    // sysd's end crosses a move on its way.
    assert!(s.sent(&ToApp::EndDrag));
    assert!(s.accept(&at(3, 3)).is_ok());
    assert!(
        s.accept(&FromApp::Drag(DragMotion::Drop { x: 3, y: 3 }))
            .is_ok()
    );
    assert!(s.accept(&at(4, 4)).is_err());

    // Let go before the answer: it does not start the drag again.
    assert!(s.sent(&start(2)));
    assert!(s.accept(&FromApp::Drag(DragMotion::Cancel)).is_ok());
    assert!(s.accept(&answer(2, Some((0, 0)))).is_ok());
    assert!(s.accept(&at(5, 5)).is_err());

    // Refused by the app.
    assert!(s.sent(&start(3)));
    assert!(s.accept(&answer(3, None)).is_ok());
    assert!(s.accept(&at(6, 6)).is_err());

    refused(&at(MAX_COORD + 1, 0), "x");
    refused(
        &FromApp::Drag(DragMotion::Drop {
            x: 0,
            y: -MAX_COORD - 1,
        }),
        "y",
    );
    refused(&answer(4, Some((i32::MIN, 0))), "x");
}
