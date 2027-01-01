//! Golden payloads of the window channel (`andruna_ipc::window`, ADR 0172),
//! in `tests/golden/window-v5.txt`: one message per line, a name and the
//! payload (header and body, without the length prefix) in hex. The test
//! checks that the encoder produces exactly those bytes, that the decoder
//! reads them back, and that every app message in the file passes
//! validation. `ANDRUNA_BLESS=1 cargo test -p andruna-ipc --test
//! golden_window` rewrites the file after an intended change.

use andruna_ipc::accessibility::{Request, Update};
use andruna_ipc::account::Secret;
use andruna_ipc::window::{
    ActivitySpec, AndroidConfig, CHILD_INPUT_FOCUSABLE, CHILD_INPUT_TOUCH_MODAL,
    CHILD_INPUT_WATCH_OUTSIDE, Capture, ChromeText, Contact, Display, DragMotion, FromApp,
    HeldSize, Hold, ImeEvent, Joystick, Layout, LocationUse, Orientation, Placement, Point, Rect,
    Settings, SizePreset, Space, Spec, Splash, SplashColors, StartingWindow, Step, SwipeBack,
    ToApp,
};

pub fn spec() -> Spec {
    Spec {
        title: "Example \u{5d0}".into(),
        activity: ActivitySpec {
            resizeable: false,
            min_width_dp: Some(320),
            min_height_dp: None,
            orientation: Orientation::Portrait,
            min_aspect_ratio: None,
            max_aspect_ratio: Some(2.5),
            target_sdk: 35,
            hold: None,
        },
        caption_color: Some(0x12_3456),
        splash: Some(Splash {
            light: SplashColors {
                background: Some(0xFF_FFFF),
                icon_background: None,
            },
            dark: SplashColors {
                background: None,
                icon_background: Some(0x20_2020),
            },
        }),
        client_size: None,
        size_preset: SizePreset::TabletLandscape,
        placement: Some(Placement {
            left: -1200,
            top: 40,
            width_dip: 411,
            height_dip: 891,
        }),
        no_activate: false,
        app_user_model_id: "Andruna.App.com.example.app".into(),
        icon: vec![0, 0, 1, 0, 1, 0],
        starting_window: Some(StartingWindow {
            hwnd: 0x0003_04AC,
            pid: 4242,
        }),
        bottom_bar: true,
        chrome_text: ChromeText {
            back: "Back".into(),
            back_tip: "Back (Alt+Left)".into(),
            location: "Location in use".into(),
            location_tip: "This app is using your location.".into(),
            report: "Report a problem".into(),
            report_tip: "Report a problem with this app".into(),
            fit: "Fit to window".into(),
            fit_tip: "Fit".into(),
            rtl: true,
        },
        settings: Settings {
            app_title_bar: true,
            swipe_back: SwipeBack::Left,
        },
    }
}

pub fn layout() -> Layout {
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

pub fn to_app() -> Vec<(&'static str, ToApp)> {
    vec![
        ("to_app.spec", ToApp::Spec(Box::new(spec()))),
        (
            "to_app.spec_minimal",
            ToApp::Spec(Box::new(Spec {
                title: String::new(),
                activity: ActivitySpec {
                    resizeable: true,
                    min_width_dp: None,
                    min_height_dp: None,
                    orientation: Orientation::Unspecified,
                    min_aspect_ratio: None,
                    max_aspect_ratio: None,
                    target_sdk: 0,
                    hold: None,
                },
                caption_color: None,
                splash: None,
                client_size: Some((800, 600)),
                size_preset: SizePreset::PhonePortrait,
                placement: None,
                no_activate: true,
                app_user_model_id: String::new(),
                icon: vec![],
                starting_window: None,
                bottom_bar: false,
                chrome_text: ChromeText::default(),
                settings: Settings::default(),
            })),
        ),
        ("to_app.set_title", ToApp::SetTitle("Notes".into())),
        ("to_app.set_icon", ToApp::SetIcon(vec![0, 0, 1, 0])),
        ("to_app.set_icon_own", ToApp::SetIcon(Vec::new())),
        (
            "to_app.joystick",
            ToApp::Joystick(Some(Joystick {
                anchor_x: 0.25,
                anchor_y: 0.75,
                radius: 0.12,
                wasd: true,
                menu_text: "Set stick position".into(),
            })),
        ),
        ("to_app.joystick_off", ToApp::Joystick(None)),
        (
            "to_app.accessibility",
            ToApp::Accessibility(Secret::new(Update::Acted { seq: 5, done: true }.encode())),
        ),
        (
            "to_app.set_caption_color",
            ToApp::SetCaptionColor(Some(0xAB_CDEF)),
        ),
        (
            "to_app.set_caption_color_none",
            ToApp::SetCaptionColor(None),
        ),
        (
            "to_app.settings",
            ToApp::Settings(Settings {
                app_title_bar: false,
                swipe_back: SwipeBack::Right,
            }),
        ),
        (
            "to_app.location_position",
            ToApp::LocationUsed(LocationUse::Position { hold_ms: 30_000 }),
        ),
        (
            "to_app.location_status",
            ToApp::LocationUsed(LocationUse::Status),
        ),
        (
            "to_app.location_stopped",
            ToApp::LocationUsed(LocationUse::Stopped),
        ),
        ("to_app.focus", ToApp::Focus),
        (
            "to_app.pass_foreground",
            ToApp::PassForeground { pid: 4242 },
        ),
        (
            "to_app.drive_touch",
            ToApp::Drive {
                id: 1,
                step: Step::Touch(vec![
                    Contact {
                        id: 0,
                        at: Point {
                            x: 10.5,
                            y: 20.0,
                            space: Space::Client,
                        },
                        down: true,
                    },
                    Contact {
                        id: 7,
                        at: Point {
                            x: 1.0,
                            y: 2.0,
                            space: Space::Dp,
                        },
                        down: false,
                    },
                ]),
            },
        ),
        (
            "to_app.drive_mouse",
            ToApp::Drive {
                id: 2,
                step: Step::Mouse {
                    at: Point {
                        x: 5.0,
                        y: 6.0,
                        space: Space::App,
                    },
                    buttons: 1,
                    in_range: true,
                },
            },
        ),
        (
            "to_app.drive_scroll",
            ToApp::Drive {
                id: 3,
                step: Step::Scroll {
                    at: Point::default(),
                    vertical: -1.0,
                    horizontal: 0.5,
                },
            },
        ),
        (
            "to_app.drive_key",
            ToApp::Drive {
                id: 4,
                step: Step::Key {
                    code: 4,
                    down: true,
                },
            },
        ),
        (
            "to_app.drive_text",
            ToApp::Drive {
                id: 5,
                step: Step::Text("\u{5e9}\u{5dc}\u{5d5}\u{5dd}".into()),
            },
        ),
        (
            "to_app.drive_focus",
            ToApp::Drive {
                id: 6,
                step: Step::Focus(false),
            },
        ),
        ("to_app.input_idle", ToApp::InputIdle { id: 9 }),
        (
            "to_app.capture_minimized",
            ToApp::CaptureMinimized { id: 10 },
        ),
        ("to_app.close", ToApp::Close),
        (
            "to_app.start_drag",
            ToApp::StartDrag {
                id: 18,
                device: 4,
                pointer: 1,
                shadow: 9,
                hot: (-3, 40),
                per_mille: 707,
            },
        ),
        ("to_app.end_drag", ToApp::EndDrag),
        (
            "to_app.keyboard",
            ToApp::Keyboard {
                asked: 3,
                show: true,
            },
        ),
        ("to_app.ime_committed", ToApp::ImeCommitted { id: 77 }),
        (
            "to_app.activity",
            ToApp::Activity(ActivitySpec {
                resizeable: true,
                min_width_dp: None,
                min_height_dp: Some(480),
                orientation: Orientation::Landscape,
                min_aspect_ratio: Some(1.5),
                max_aspect_ratio: None,
                target_sdk: 34,
                hold: Some(Hold {
                    id: 7,
                    size: Some(HeldSize {
                        width: 540,
                        height: 864,
                        density_dpi: 240,
                    }),
                }),
            }),
        ),
        ("to_app.input_channel", ToApp::InputChannel { id: 12 }),
        (
            "to_app.focus_input_channel",
            ToApp::FocusInputChannel { id: Some(12) },
        ),
        (
            "to_app.focus_input_channel_none",
            ToApp::FocusInputChannel { id: None },
        ),
        ("to_app.editor_ready", ToApp::EditorReady),
        ("to_app.touch_mode", ToApp::TouchMode { on: true }),
        ("to_app.child_input", ToApp::ChildInput { id: 13 }),
        (
            "to_app.bind_child_input",
            ToApp::BindChildInput {
                child: 0x1_0000_0002,
                surface: 0x0000_7F00_0000_1234,
                rect: Rect::new(-10, 48, 400, 600),
                flags: CHILD_INPUT_TOUCH_MODAL | CHILD_INPUT_FOCUSABLE,
            },
        ),
        (
            "to_app.bind_child_input_no_surface",
            ToApp::BindChildInput {
                child: 3,
                surface: 0,
                rect: Rect::default(),
                flags: CHILD_INPUT_WATCH_OUTSIDE,
            },
        ),
        (
            "to_app.remove_child_input",
            ToApp::RemoveChildInput {
                child: 0x1_0000_0002,
            },
        ),
        (
            "to_app.unplace_child_input",
            ToApp::UnplaceChildInput { child: 3 },
        ),
        (
            "to_app.add_surface",
            ToApp::AddSurface {
                id: 16,
                z: 2,
                rect: Rect::new(84, 491, 534, 881),
                translucent: true,
            },
        ),
        (
            "to_app.layout_surface",
            ToApp::LayoutSurface {
                surface: 2,
                rect: Rect::new(-20, 40, 600, 1200),
            },
        ),
        (
            "to_app.dim_surface",
            ToApp::DimSurface {
                surface: 2,
                per_mille: 600,
            },
        ),
        ("to_app.remove_surface", ToApp::RemoveSurface { surface: 2 }),
    ]
}

pub fn from_app() -> Vec<(&'static str, FromApp)> {
    vec![
        ("from_app.created", FromApp::Created { hwnd: 0x0002_0A3C }),
        (
            "from_app.configuration",
            FromApp::Configuration {
                layout: layout(),
                changes: 0,
                display: Display {
                    dpi: 144,
                    width: 2560,
                    height: 1600,
                    refresh_period_ns: Some(16_666_667),
                },
            },
        ),
        (
            "from_app.configuration_change",
            FromApp::Configuration {
                layout: Layout {
                    scale: 0.75,
                    letterboxed: true,
                    ..layout()
                },
                changes: 0x0000_0D80,
                display: Display {
                    dpi: 96,
                    width: 1920,
                    height: 1080,
                    refresh_period_ns: None,
                },
            },
        ),
        (
            "from_app.placement",
            FromApp::Placement(Placement {
                left: -1200,
                top: 40,
                width_dip: 411,
                height_dip: 891,
            }),
        ),
        ("from_app.close_requested", FromApp::CloseRequested),
        ("from_app.location_indicator", FromApp::LocationIndicator),
        ("from_app.report_problem", FromApp::ReportProblem),
        (
            "from_app.accessibility",
            FromApp::Accessibility(Secret::new(Request::Focus { seq: 4 }.encode())),
        ),
        (
            "from_app.joystick_anchor",
            FromApp::JoystickAnchor { x: 0.5, y: 0.25 },
        ),
        (
            "from_app.first_frame",
            FromApp::FirstFrame {
                at_ns: 1_234_567_890,
            },
        ),
        ("from_app.shown", FromApp::Shown),
        (
            "from_app.drag_started",
            FromApp::DragStarted {
                id: 18,
                at: Some((100, 200)),
            },
        ),
        (
            "from_app.drag_started_none",
            FromApp::DragStarted { id: 19, at: None },
        ),
        (
            "from_app.drag_move",
            FromApp::Drag(DragMotion::Move { x: 101, y: 0 }),
        ),
        ("from_app.drag_leave", FromApp::Drag(DragMotion::Leave)),
        (
            "from_app.drag_drop",
            FromApp::Drag(DragMotion::Drop { x: 7, y: 900 }),
        ),
        ("from_app.drag_cancel", FromApp::Drag(DragMotion::Cancel)),
        (
            "from_app.keyboard",
            FromApp::Keyboard {
                asked: 3,
                visible: true,
                bottom: 420,
            },
        ),
        (
            "from_app.ime_composing",
            FromApp::ImeEvent(ImeEvent::Composing {
                text: "\u{304b}\u{3093}".into(),
                cursor: 2,
                target: Some((0, 1)),
            }),
        ),
        (
            "from_app.ime_composing_empty",
            FromApp::ImeEvent(ImeEvent::Composing {
                text: String::new(),
                cursor: 0,
                target: None,
            }),
        ),
        (
            "from_app.ime_commit_event",
            FromApp::ImeEvent(ImeEvent::Commit {
                text: "\u{6f22}".into(),
            }),
        ),
        (
            "from_app.ime_finish",
            FromApp::ImeEvent(ImeEvent::FinishComposing),
        ),
        (
            "from_app.ime_commit",
            FromApp::ImeCommit {
                id: 77,
                text: "\u{5e9}\u{5dc}\u{5d5}\u{5dd}".into(),
            },
        ),
        (
            "from_app.keyboard_layout",
            FromApp::KeyboardLayout { hkl: 0x040D_040D },
        ),
        ("from_app.destroyed", FromApp::Destroyed),
        ("from_app.driven", FromApp::Driven { id: 1, error: None }),
        (
            "from_app.driven_error",
            FromApp::Driven {
                id: 2,
                error: Some("no focused editor".into()),
            },
        ),
        ("from_app.idle", FromApp::Idle { id: 9, idle: true }),
        (
            "from_app.captured",
            FromApp::Captured {
                id: 10,
                capture: Some(Capture {
                    section: 0x1F4,
                    width: 617,
                    height: 1385,
                }),
            },
        ),
        (
            "from_app.captured_none",
            FromApp::Captured {
                id: 11,
                capture: None,
            },
        ),
        (
            "from_app.input_channel",
            FromApp::InputChannel {
                id: 12,
                handle: Some(0x2A8),
            },
        ),
        (
            "from_app.input_channel_none",
            FromApp::InputChannel {
                id: 14,
                handle: None,
            },
        ),
        (
            "from_app.child_input",
            FromApp::ChildInput {
                id: 13,
                channel: Some((0x1_0000_0002, 0x2B0)),
            },
        ),
        (
            "from_app.child_input_none",
            FromApp::ChildInput {
                id: 15,
                channel: None,
            },
        ),
        (
            "from_app.surface_added",
            FromApp::SurfaceAdded {
                id: 16,
                surface: Some(2),
            },
        ),
        (
            "from_app.surface_added_none",
            FromApp::SurfaceAdded {
                id: 17,
                surface: None,
            },
        ),
    ]
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn render() -> String {
    let mut out = String::from(
        "# Golden payloads of the window channel, version 3 (ADR 0172).\n\
         # <name> <payload hex: header and body, no length prefix>\n\
         # Generated by crates/andruna-ipc/tests/golden_window.rs; do not edit by hand.\n",
    );
    for (name, m) in to_app() {
        out.push_str(&format!("{name} {}\n", hex(&m.encode())));
    }
    for (name, m) in from_app() {
        out.push_str(&format!("{name} {}\n", hex(&m.encode())));
    }
    out
}

#[test]
fn golden_window_payloads() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/window-v5.txt");
    let expected = render();
    if std::env::var_os("ANDRUNA_BLESS").is_some() {
        std::fs::write(&path, &expected).unwrap();
    }
    let actual = std::fs::read_to_string(&path)
        .unwrap()
        .replace("\r\n", "\n");
    assert_eq!(actual, expected, "{} is out of date", path.display());
    for (name, m) in to_app() {
        assert_eq!(ToApp::decode(&m.encode()), Ok(m), "{name}");
    }
    for (name, m) in from_app() {
        assert_eq!(FromApp::decode(&m.encode()), Ok(m.clone()), "{name}");
        assert_eq!(FromApp::decode_untrusted(&m.encode()), Ok(m), "{name}");
    }
}
