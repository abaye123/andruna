//! What an app drags itself (ADR 0274), with the background driver's
//! touches (ADR 0164): the app loses the gesture and hears nothing more of
//! it, its picture follows the finger above everything the app shows, also
//! when the app let go of that surface, the pointer's way is reported, and
//! after the end the next gesture is the app's again.

use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use andruna_compositor::android::motion;
use andruna_compositor::app_drag::DragMotion;
use andruna_compositor::channel::{InputChannel, InputPublisher};
use andruna_compositor::compositor::{
    Compositor, DragSpec, Event, SurfaceId, WindowId, WindowSpec,
};
use andruna_compositor::drive::{Contact, Point, Step};
use andruna_compositor::geom::{Rect, Size};
use andruna_compositor::input::InputEvent;
use andruna_compositor::producer::{Connection, RemoteSurface};
use andruna_compositor::surface::{BufferFormat, NativeSurface, SurfaceHandle, create_device};
use andruna_compositor::sys::win;

const RED: (u8, u8, u8) = (255, 0, 0);
const BLUE: (u8, u8, u8) = (0, 0, 255);

struct Fixture {
    c: Compositor,
    rx: Receiver<Event>,
    w: WindowId,
    /// The top of the app's window in the screenshots.
    top: i32,
    /// The actions of the motion events the app gets, with their device.
    motions: Receiver<(i32, i32)>,
}

impl Fixture {
    fn contact(&self, at: (f32, f32), down: bool) {
        let c = Contact {
            id: 0,
            at: Point::app(at.0, at.1),
            down,
        };
        self.c.drive(self.w, Step::Touch(vec![c])).unwrap();
    }

    fn touch(&self, x: f32, y: f32) {
        self.contact((x, y), true);
    }

    fn lift(&self, x: f32, y: f32) {
        self.contact((x, y), false);
    }

    fn action(&self) -> (i32, i32) {
        self.motions.recv_timeout(Duration::from_secs(5)).unwrap()
    }

    fn quiet(&self) {
        let got = self.motions.recv_timeout(Duration::from_millis(200));
        assert!(got.is_err(), "the app got {got:?}");
    }

    /// The next report of the drag.
    fn step(&self) -> DragMotion {
        let end = Instant::now() + Duration::from_secs(5);
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            match self.rx.recv_timeout(left) {
                Ok(Event::Drag { window, motion }) if window == self.w => return motion,
                Ok(_) => {}
                Err(_) => break,
            }
        }
        panic!("no report of the drag");
    }

    fn shows(&self, at: (i32, i32), want: (u8, u8, u8)) {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            let img = self.c.screenshot(self.w).expect("screenshot");
            let i = (((at.1 + self.top) as u32 * img.width + at.0 as u32) * 4) as usize;
            let got = (img.bgra[i + 2], img.bgra[i + 1], img.bgra[i]);
            let close = |a: u8, b: u8| (i32::from(a) - i32::from(b)).abs() <= 8;
            if close(got.0, want.0) && close(got.1, want.1) && close(got.2, want.2) {
                return;
            }
            assert!(Instant::now() < end, "{at:?} shows {got:?}, not {want:?}");
            std::thread::sleep(Duration::from_millis(30));
        }
    }
}

#[test]
fn an_apps_drag_follows_the_finger() {
    win::init_thread();
    let (c, rx) = Compositor::start().expect("compositor");
    let w = c
        .create_window(WindowSpec {
            title: "Andruna app drag test".into(),
            client_size: Some(Size::new(400, 300)),
            no_activate: true,
            ..Default::default()
        })
        .expect("window");
    let end = Instant::now() + Duration::from_secs(5);
    let layout = loop {
        if let Some(l) = c.layout(w).unwrap() {
            break l;
        }
        assert!(Instant::now() < end, "no layout");
        std::thread::sleep(Duration::from_millis(20));
    };
    let (comp_end, app_end) = InputChannel::pair(64 * 1024).unwrap();
    c.attach_input(w, InputPublisher::new(comp_end)).unwrap();
    let conn = Connection::from_channel(app_end).unwrap();
    let (tx, motions) = mpsc::channel();
    conn.set_input_handler(Some(Box::new(move |e| {
        if let InputEvent::Motion(m) = e {
            let _ = tx.send((m.action_masked(), m.device_id));
        }
        true
    })));

    // The app's window is red, the picture of its drag blue, 60 x 40.
    let content = Rect::new(0, 0, layout.content.width(), layout.content.height());
    let main = c.add_app_surface(w, 0, content, usize::MAX, false).unwrap();
    let device = create_device().unwrap();
    let fill = |id: u64, color: [f32; 4]| {
        let s: std::sync::Arc<RemoteSurface> =
            conn.surface(id, Duration::from_secs(5)).expect("attached");
        let (width, height) = s.size();
        let chain = NativeSurface::open(
            &device,
            &SurfaceHandle {
                handle: s.handle(),
                width,
                height,
            },
            BufferFormat::Rgba8888,
        )
        .unwrap();
        chain.clear(color).unwrap();
        chain.present(0).unwrap();
        s.presented(width, height, false);
        (s, chain)
    };
    let _main = fill(main.0, [1.0, 0.0, 0.0, 1.0]);
    c.first_frame(w).unwrap();
    let picture = || {
        let id = conn
            .create_child(main.0, 60, 40, true, Duration::from_secs(5))
            .expect("child surface");
        (id, fill(id, [0.0, 0.0, 1.0, 1.0]))
    };
    let f = Fixture {
        c,
        rx,
        w,
        top: layout.content.top,
        motions,
    };
    f.shows((100, 100), RED);

    let (shadow, _s) = picture();
    let spec = |device, shadow| DragSpec {
        device,
        pointer: 0,
        shadow: Some(SurfaceId(shadow)),
        hot: (30, 20),
        opacity: 1.0,
    };
    // Nothing is down.
    assert_eq!(f.c.start_drag(w, spec(0, shadow)).unwrap(), None);
    f.touch(100.0, 100.0);
    let (action, device_id) = f.action();
    assert_eq!(action, motion::ACTION_DOWN);
    // Another device, another pointer, a surface that is not a child.
    let good = spec(device_id, shadow);
    for bad in [
        spec(device_id + 1, shadow),
        DragSpec { pointer: 5, ..good },
        spec(device_id, main.0),
        spec(device_id, shadow + 100),
    ] {
        assert_eq!(f.c.start_drag(w, bad).unwrap(), None, "{bad:?}");
    }
    f.quiet();

    assert_eq!(f.c.start_drag(w, good).unwrap(), Some((100, 100)));
    assert_eq!(f.action().0, motion::ACTION_CANCEL);
    assert_eq!(f.c.start_drag(w, good).unwrap(), None, "one at a time");
    f.shows((72, 82), BLUE);
    f.shows((128, 118), BLUE);
    f.shows((66, 100), RED);
    // View releases the surface as soon as the drag runs.
    conn.remove_child(shadow).unwrap();

    f.touch(200.0, 150.0);
    assert_eq!(f.step(), DragMotion::Move { x: 200, y: 150 });
    f.shows((200, 150), BLUE);
    f.shows((100, 100), RED);
    f.touch(-20.0, 150.0);
    assert_eq!(f.step(), DragMotion::Leave);
    f.touch(60.0, 60.0);
    assert_eq!(f.step(), DragMotion::Move { x: 60, y: 60 });
    f.lift(60.0, 60.0);
    assert_eq!(f.step(), DragMotion::Drop { x: 60, y: 60 });
    // Shown until the drop is answered.
    f.shows((60, 60), BLUE);
    f.quiet();
    f.c.end_drag(w).unwrap();
    f.shows((60, 60), RED);

    // The next gesture is the app's.
    f.touch(60.0, 60.0);
    assert_eq!(f.action().0, motion::ACTION_DOWN);

    // Ended while the finger is down: the rest of the gesture is nobody's.
    let (shadow, _s) = picture();
    assert_eq!(
        f.c.start_drag(w, spec(device_id, shadow)).unwrap(),
        Some((60, 60))
    );
    assert_eq!(f.action().0, motion::ACTION_CANCEL);
    f.c.end_drag(w).unwrap();
    f.shows((60, 60), RED);
    assert_eq!(
        f.c.start_drag(w, spec(device_id, shadow)).unwrap(),
        None,
        "the finger is not the app's any more"
    );
    f.touch(80.0, 80.0);
    f.lift(80.0, 80.0);
    f.quiet();
    f.touch(90.0, 90.0);
    assert_eq!(f.action().0, motion::ACTION_DOWN);
    f.lift(90.0, 90.0);
    assert_eq!(f.action().0, motion::ACTION_UP);

    // Without a picture.
    f.touch(50.0, 50.0);
    assert_eq!(f.action().0, motion::ACTION_DOWN);
    let bare = DragSpec {
        shadow: None,
        ..good
    };
    assert_eq!(f.c.start_drag(w, bare).unwrap(), Some((50, 50)));
    assert_eq!(f.action().0, motion::ACTION_CANCEL);
    f.lift(50.0, 50.0);
    assert_eq!(f.step(), DragMotion::Drop { x: 50, y: 50 });
    f.c.end_drag(w).unwrap();

    // With the mouse.
    let mouse = |x, y, buttons| {
        let step = Step::Mouse {
            at: Point::app(x, y),
            buttons,
            in_range: true,
        };
        f.c.drive(w, step).unwrap();
    };
    let until = |action| {
        loop {
            let (a, device) = f.action();
            if a == action {
                return device;
            }
        }
    };
    mouse(50.0, 50.0, motion::BUTTON_PRIMARY);
    let device = until(motion::ACTION_DOWN);
    assert_ne!(device, device_id);
    let bare = DragSpec { device, ..bare };
    assert_eq!(f.c.start_drag(w, bare).unwrap(), Some((50, 50)));
    until(motion::ACTION_CANCEL);
    mouse(70.0, 80.0, motion::BUTTON_PRIMARY);
    assert_eq!(f.step(), DragMotion::Move { x: 70, y: 80 });
    mouse(70.0, 80.0, 0);
    assert_eq!(f.step(), DragMotion::Drop { x: 70, y: 80 });
    f.c.end_drag(w).unwrap();
    f.c.close(w).unwrap();
}
