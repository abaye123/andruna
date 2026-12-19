//! The NFC service against a reader made by this test: finding cards,
//! APDUs, a card taken away, a slow card, readers coming and going.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::{Duration, Instant};

use andruna_nfc::pcsc::{Card, Error, ReaderState, Readers};
use andruna_nfc::service::Service;
use andruna_nfc::wire::{
    Event, OP_INFO, OP_POLL, OP_PRESENT, OP_RESET, OP_TRANSCEIVE, Request, Response,
};

const PICC: &str = "Test PICC 0";
const ENODEV: i32 = -19;
const ENOENT: i32 = -2;
const ETIMEDOUT: i32 = -110;

#[derive(Default)]
struct Bench {
    readers: Mutex<Vec<ReaderState>>,
    changed: Condvar,
    resets: Arc<AtomicU32>,
}

/// A type A card that answers SELECT of AID F0 01 and takes `F0` ms for
/// instruction F0.
struct TestCard {
    bench: Arc<Bench>,
    count: u16,
}

impl Card for TestCard {
    fn transmit(&mut self, apdu: &[u8]) -> Result<Vec<u8>, Error> {
        let here = self
            .bench
            .readers
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.present && r.count == self.count);
        if !here {
            return Err(Error::Lost);
        }
        Ok(match apdu {
            [0xff, 0xca, 0, ..] => vec![0x08, 1, 2, 3, 0x90, 0],
            [0xff, 0xca, 1, ..] => vec![6, 0x75, 0x77, 0x81, 0x02, 0x80, 0x90, 0],
            [0, 0xa4, 4, 0, 2, 0xf0, 1, ..] => vec![0x6f, 0, 0x90, 0],
            [0, 0xf0, ..] => {
                std::thread::sleep(Duration::from_millis(400));
                vec![0x90, 0]
            }
            _ => vec![0x6d, 0],
        })
    }

    fn reset(&mut self) -> Result<(), Error> {
        self.bench.resets.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

struct TestReaders(Arc<Bench>);

impl Readers for TestReaders {
    fn wait(&self, last: &[ReaderState], timeout: Duration) -> Result<Vec<ReaderState>, Error> {
        let g = self.0.readers.lock().unwrap();
        let (g, _) = self
            .0
            .changed
            .wait_timeout_while(g, timeout, |r| r[..] == *last)
            .unwrap();
        Ok(g.clone())
    }

    fn connect(&self, reader: &str) -> Result<Box<dyn Card>, Error> {
        let g = self.0.readers.lock().unwrap();
        let r = g.iter().find(|r| r.name == reader && r.present);
        let count = r.ok_or(Error::Lost)?.count;
        drop(g);
        Ok(Box::new(TestCard {
            bench: self.0.clone(),
            count,
        }))
    }
}

impl Bench {
    fn set(&self, f: impl FnOnce(&mut Vec<ReaderState>)) {
        f(&mut self.readers.lock().unwrap());
        self.changed.notify_all();
    }
    fn put(&self) {
        self.set(|r| {
            r[0].present = true;
            r[0].count += 1;
            r[0].atr = vec![0x3b, 0x81, 0x80, 0x01, 0x80, 0x80];
        });
    }
    fn take(&self) {
        self.set(|r| {
            r[0].present = false;
            r[0].count += 1;
            r[0].atr.clear();
        });
    }
}

fn reader(name: &str, contactless: bool) -> ReaderState {
    ReaderState {
        name: name.into(),
        contactless,
        present: false,
        count: 0,
        atr: Vec::new(),
    }
}

struct Run {
    bench: Arc<Bench>,
    service: Arc<Service>,
    events: mpsc::Receiver<Event>,
}

impl Run {
    fn new(readers: Vec<ReaderState>) -> Self {
        let bench = Arc::new(Bench::default());
        bench.set(|r| *r = readers);
        let (tx, events) = mpsc::channel();
        let tx = Mutex::new(tx);
        let service = Service::new(Arc::new(TestReaders(bench.clone())), move |e| {
            let _ = tx.lock().unwrap().send(Event::decode(&e).unwrap());
        });
        Self {
            bench,
            service,
            events,
        }
    }

    fn ask(&self, op: u8, q: &Request) -> Response {
        Response::decode(op, &self.service.handle(&q.encode())).unwrap()
    }

    fn event(&self) -> Event {
        self.events
            .recv_timeout(Duration::from_secs(5))
            .expect("an event within 5 s")
    }

    fn tag(&self) -> u32 {
        match self.event() {
            Event::Tag(t) => t.tag,
            e => panic!("not a tag: {e:?}"),
        }
    }

    fn send(&self, tag: u32, timeout_ms: u32, data: &[u8]) -> Response {
        self.ask(
            OP_TRANSCEIVE,
            &Request::Transceive {
                tag,
                timeout_ms,
                data: data.to_vec(),
            },
        )
    }
}

const SELECT: [u8; 8] = [0, 0xa4, 4, 0, 2, 0xf0, 1, 0];

#[test]
fn a_card_is_found_answers_and_is_lost() {
    let run = Run::new(vec![reader(PICC, true), reader("Contact 0", false)]);
    assert_eq!(run.ask(OP_INFO, &Request::Info), Response::Readers(1));
    // Without polling a card is not announced.
    run.bench.put();
    assert!(run.events.recv_timeout(Duration::from_millis(300)).is_err());
    // Polling finds the card already there.
    let on = Request::Poll {
        on: true,
        again: false,
    };
    assert_eq!(run.ask(OP_POLL, &on), Response::Status(0));
    let Event::Tag(t) = run.event() else {
        panic!("no tag");
    };
    assert_eq!((t.kind, t.iso_dep), (1, true));
    assert_eq!(t.uid, [0x08, 1, 2, 3]);
    assert_eq!(t.historical, [0x80]);
    assert_eq!(
        run.send(t.tag, 1000, &SELECT),
        Response::Data(vec![0x6f, 0, 0x90, 0])
    );
    // Commands for the reader itself are not an app's.
    assert_eq!(
        run.send(t.tag, 1000, &[0xff, 0xca, 0, 0, 0]),
        Response::Status(-22)
    );
    let present = Request::Present { tag: t.tag };
    assert_eq!(run.ask(OP_PRESENT, &present), Response::Status(0));
    assert_eq!(
        run.ask(OP_RESET, &Request::Reset { tag: t.tag }),
        Response::Status(0)
    );
    assert_eq!(run.bench.resets.load(Ordering::SeqCst), 1);

    run.bench.take();
    assert_eq!(run.event(), Event::Removed { tag: t.tag });
    assert_eq!(run.send(t.tag, 1000, &SELECT), Response::Status(ENODEV));
    assert_eq!(run.ask(OP_PRESENT, &present), Response::Status(ENODEV));

    // The next card is a new tag.
    run.bench.put();
    let second = run.tag();
    assert_ne!(second, t.tag);
    // Stopping and starting the poll leaves it as it is.
    run.ask(
        OP_POLL,
        &Request::Poll {
            on: false,
            again: false,
        },
    );
    run.ask(OP_POLL, &on);
    assert!(run.events.recv_timeout(Duration::from_millis(300)).is_err());
    assert_eq!(
        run.send(second, 1000, &SELECT),
        Response::Data(vec![0x6f, 0, 0x90, 0])
    );
    // Polling again finds it as a new tag; the old one is no more.
    run.ask(
        OP_POLL,
        &Request::Poll {
            on: true,
            again: true,
        },
    );
    assert_ne!(run.tag(), second);
    assert_eq!(run.send(second, 1000, &SELECT), Response::Status(ENODEV));
    run.service.reset();
}

#[test]
fn a_card_lost_during_a_command() {
    let run = Run::new(vec![reader(PICC, true)]);
    run.ask(
        OP_POLL,
        &Request::Poll {
            on: true,
            again: false,
        },
    );
    run.bench.put();
    let tag = run.tag();
    // The command says so, whether or not the watcher saw it yet.
    run.bench.readers.lock().unwrap()[0].present = false;
    assert_eq!(run.send(tag, 1000, &SELECT), Response::Status(ENODEV));
    assert_eq!(run.event(), Event::Removed { tag });
}

#[test]
fn a_slow_command_times_out_and_the_card_is_reset() {
    let run = Run::new(vec![reader(PICC, true)]);
    run.ask(
        OP_POLL,
        &Request::Poll {
            on: true,
            again: false,
        },
    );
    run.bench.put();
    let tag = run.tag();
    let t = Instant::now();
    assert_eq!(
        run.send(tag, 50, &[0, 0xf0, 0, 0]),
        Response::Status(ETIMEDOUT)
    );
    assert!(t.elapsed() < Duration::from_millis(350));
    assert_eq!(
        run.send(tag, 2000, &SELECT),
        Response::Data(vec![0x6f, 0, 0x90, 0])
    );
    assert_eq!(run.bench.resets.load(Ordering::SeqCst), 1);
}

#[test]
fn readers_come_and_go() {
    let run = Run::new(Vec::new());
    assert_eq!(run.ask(OP_INFO, &Request::Info), Response::Readers(0));
    run.bench.set(|r| r.push(reader(PICC, true)));
    assert_eq!(run.event(), Event::Readers(1));
    run.bench.set(|r| r.push(reader("Contact 0", false)));
    run.bench.set(|r| r.clear());
    assert_eq!(run.event(), Event::Readers(0));
}

#[test]
fn bad_requests_are_refused() {
    let run = Run::new(Vec::new());
    assert_eq!(
        Response::decode(OP_INFO, &run.service.handle(&[9])),
        Ok(Response::Status(-22))
    );
    assert_eq!(run.send(5, 10, &SELECT), Response::Status(ENOENT));
}

/// The PC's own readers: the call works with and without any.
#[test]
fn windows_readers_are_listed() {
    let readers = andruna_nfc::system_readers();
    match readers.wait(&[], Duration::ZERO) {
        Ok(l) => {
            println!("{} readers", l.len());
            // Nothing changes: the wait lasts, so the watcher is idle.
            let t = Instant::now();
            if readers.wait(&l, Duration::from_millis(600)) == Ok(l) {
                assert!(t.elapsed() >= Duration::from_millis(550));
            }
        }
        Err(e) => assert_eq!(e, Error::NoService, "{e}"),
    }
}
