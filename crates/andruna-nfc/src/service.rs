//! sysd's NFC service (ADR 0230): answers the system server's
//! [`wire::Request`]s on the PC's contactless readers and sends
//! [`wire::Event`]s.
//!
//! One thread watches the readers from the first [`wire::Request::Info`]
//! on. While the system server polls, each card on a contactless reader
//! is connected, described and announced; its connection lives on a
//! thread of its own, since PC/SC has no timeout for a command.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use crate::atr;
use crate::pcsc::{Card, Error, ReaderState, Readers};
use crate::wire::{Event, Request, Response, TagInfo};

/// Never a tag; one that was is [`ENODEV`].
const ENOENT: i32 = -2;
const EIO: i32 = -5;
const EINVAL: i32 = -22;
const ENODEV: i32 = -19;
const ETIMEDOUT: i32 = -110;

/// How long one wait for a reader's change lasts (the service's end is
/// seen between waits).
const WAIT: Duration = Duration::from_secs(2);
/// The pause after a failed wait (Windows' smart card service starts with
/// the first reader).
const RETRY: Duration = Duration::from_secs(3);
/// PC/SC's "get data": the UID of the card.
const GET_UID: [u8; 5] = [0xff, 0xca, 0x00, 0x00, 0x00];
/// PC/SC's "get data": the ATS of a type A card.
const GET_ATS: [u8; 5] = [0xff, 0xca, 0x01, 0x00, 0x00];

type Sink = Arc<dyn Fn(Vec<u8>) + Send + Sync>;

enum Job {
    Transmit {
        data: Vec<u8>,
        reply: mpsc::Sender<Result<Vec<u8>, Error>>,
    },
    Reset {
        reply: mpsc::Sender<Result<(), Error>>,
    },
}

/// A card being served.
struct Tag {
    reader: String,
    /// [`ReaderState::count`] when it was found.
    count: u16,
    jobs: mpsc::Sender<Job>,
}

#[derive(Default)]
struct State {
    readers: Vec<ReaderState>,
    polling: bool,
    watching: bool,
    tags: HashMap<u32, Tag>,
    next: u32,
}

pub struct Service {
    sink: Sink,
    readers: Arc<dyn Readers>,
    state: Mutex<State>,
    /// Held while cards are connected, so one is not announced twice.
    finding: Mutex<()>,
    ended: AtomicBool,
}

/// The data of a response whose status word is 90 00.
fn data_of(r: Result<Vec<u8>, Error>) -> Option<Vec<u8>> {
    let mut v = r.ok()?;
    if !v.ends_with(&[0x90, 0x00]) {
        return None;
    }
    v.truncate(v.len() - 2);
    Some(v)
}

/// Serves one card until its [`Tag`] goes away.
fn serve(mut card: Box<dyn Card>, jobs: &mpsc::Receiver<Job>) {
    for job in jobs {
        match job {
            Job::Transmit { data, reply } => {
                let r = card.transmit(&data);
                if reply.send(r).is_err() {
                    // Nobody waited so long: what this command left in the
                    // card does not reach the next one.
                    let _ = card.reset();
                }
            }
            Job::Reset { reply } => {
                let _ = reply.send(card.reset());
            }
        }
    }
}

impl Service {
    /// `sink` gets each event's bytes (the broker's `Notice::Nfc`).
    pub fn new(
        readers: Arc<dyn Readers>,
        sink: impl Fn(Vec<u8>) + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            sink: Arc::new(sink),
            readers,
            state: Mutex::default(),
            finding: Mutex::new(()),
            ended: AtomicBool::new(false),
        })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn emit(&self, e: &Event) {
        if !self.ended.load(Ordering::SeqCst) {
            (self.sink)(e.encode());
        }
    }

    /// Answers one request (its bytes); the response's bytes.
    pub fn handle(self: &Arc<Self>, request: &[u8]) -> Vec<u8> {
        let Ok(q) = Request::decode(request) else {
            return Response::Status(EINVAL).encode();
        };
        self.answer(q).encode()
    }

    fn answer(self: &Arc<Self>, q: Request) -> Response {
        match q {
            Request::Info => {
                self.watch();
                Response::Readers(contactless(&self.state().readers))
            }
            Request::Poll { on } => {
                self.watch();
                {
                    let mut s = self.state();
                    s.polling = on;
                    if !on {
                        return Response::Status(0);
                    }
                    // A new poll finds the card on the reader again, as a
                    // phone does: it is a new tag.
                    s.tags.clear();
                }
                self.find();
                Response::Status(0)
            }
            Request::Transceive {
                tag,
                timeout_ms,
                data,
            } => {
                // Class FF is PC/SC's for the reader itself (its settings,
                // keys and firmware), and no card's: refused.
                if data.first() == Some(&0xff) {
                    return Response::Status(EINVAL);
                }
                let (reply, answer) = mpsc::channel();
                if let Err(s) = self.job(tag, Job::Transmit { data, reply }) {
                    return s;
                }
                match answer.recv_timeout(Duration::from_millis(u64::from(timeout_ms.max(1)))) {
                    Ok(Ok(r)) => Response::Data(r),
                    Ok(Err(e)) => self.failed(tag, e),
                    Err(mpsc::RecvTimeoutError::Timeout) => Response::Status(ETIMEDOUT),
                    Err(mpsc::RecvTimeoutError::Disconnected) => Response::Status(ENODEV),
                }
            }
            Request::Reset { tag } => {
                let (reply, answer) = mpsc::channel();
                if let Err(s) = self.job(tag, Job::Reset { reply }) {
                    return s;
                }
                match answer.recv() {
                    Ok(Ok(())) => Response::Status(0),
                    Ok(Err(e)) => self.failed(tag, e),
                    Err(_) => Response::Status(ENODEV),
                }
            }
            Request::Present { tag } => {
                let s = self.state();
                let here = s.tags.get(&tag).is_some_and(|t| {
                    s.readers
                        .iter()
                        .any(|r| r.name == t.reader && r.present && r.count == t.count)
                });
                Response::Status(if here { 0 } else { ENODEV })
            }
        }
    }

    fn job(&self, tag: u32, job: Job) -> Result<(), Response> {
        let s = self.state();
        let known = tag != 0 && tag <= s.next;
        let t = s
            .tags
            .get(&tag)
            .ok_or(Response::Status(if known { ENODEV } else { ENOENT }))?;
        t.jobs.send(job).map_err(|_| Response::Status(ENODEV))
    }

    /// The response to a failure of `tag`'s card; a card that is gone is
    /// announced.
    fn failed(&self, tag: u32, e: Error) -> Response {
        match e {
            Error::Lost => {
                let gone = self.state().tags.remove(&tag).is_some();
                if gone {
                    self.emit(&Event::Removed { tag });
                }
                Response::Status(ENODEV)
            }
            Error::NoService | Error::Other(_) => Response::Status(EIO),
        }
    }

    /// Starts the watcher, once, with the readers as they are now.
    fn watch(self: &Arc<Self>) {
        {
            let mut s = self.state();
            if s.watching {
                return;
            }
            s.watching = true;
            s.readers = self.readers.wait(&[], Duration::ZERO).unwrap_or_default();
        }
        // The service's end ends the watcher: it keeps no reference while
        // it waits.
        let weak = Arc::downgrade(self);
        let readers = self.readers.clone();
        let spawned = std::thread::Builder::new()
            .name("nfc-readers".into())
            .spawn(move || {
                loop {
                    let Some(last) = weak.upgrade().and_then(|s| s.last()) else {
                        return;
                    };
                    let now = readers.wait(&last, WAIT);
                    let Some(me) = weak.upgrade() else {
                        return;
                    };
                    match now {
                        Ok(now) => me.changed(now),
                        Err(_) => {
                            me.changed(Vec::new());
                            drop(me);
                            std::thread::sleep(RETRY);
                        }
                    }
                }
            });
        if spawned.is_err() {
            self.state().watching = false;
        }
    }

    /// The readers as known, None once the service ended.
    fn last(&self) -> Option<Vec<ReaderState>> {
        (!self.ended.load(Ordering::SeqCst)).then(|| self.state().readers.clone())
    }

    /// The readers are `now`.
    fn changed(self: &Arc<Self>, now: Vec<ReaderState>) {
        let (before, after, removed, polling) = {
            let mut s = self.state();
            if s.readers == now {
                return;
            }
            let before = contactless(&s.readers);
            let after = contactless(&now);
            let removed: Vec<u32> = s
                .tags
                .iter()
                .filter(|(_, t)| {
                    !now.iter()
                        .any(|r| r.name == t.reader && r.present && r.count == t.count)
                })
                .map(|(id, _)| *id)
                .collect();
            for id in &removed {
                s.tags.remove(id);
            }
            s.readers = now;
            (before, after, removed, s.polling)
        };
        if before != after {
            self.emit(&Event::Readers(after));
        }
        for tag in removed {
            self.emit(&Event::Removed { tag });
        }
        if polling {
            self.find();
        }
    }

    /// Connects and announces each card on a contactless reader that is
    /// not served yet.
    fn find(self: &Arc<Self>) {
        let _one = self.finding.lock().unwrap_or_else(|e| e.into_inner());
        let new: Vec<ReaderState> = {
            let s = self.state();
            s.readers
                .iter()
                .filter(|r| {
                    r.contactless
                        && r.present
                        && !s
                            .tags
                            .values()
                            .any(|t| t.reader == r.name && t.count == r.count)
                })
                .cloned()
                .collect()
        };
        for r in new {
            let Ok(mut card) = self.readers.connect(&r.name) else {
                continue;
            };
            let uid = data_of(card.transmit(&GET_UID)).unwrap_or_default();
            let ats = data_of(card.transmit(&GET_ATS));
            let Some(d) = atr::describe(&r.atr, ats.as_deref()) else {
                continue;
            };
            let (jobs, queue) = mpsc::channel();
            let spawned = std::thread::Builder::new()
                .name("nfc-card".into())
                .spawn(move || serve(card, &queue));
            if spawned.is_err() {
                continue;
            }
            let tag = {
                let mut s = self.state();
                if !s.polling {
                    return;
                }
                s.next = s.next.wrapping_add(1).max(1);
                let id = s.next;
                s.tags.insert(
                    id,
                    Tag {
                        reader: r.name.clone(),
                        count: r.count,
                        jobs,
                    },
                );
                id
            };
            self.emit(&Event::Tag(TagInfo {
                tag,
                kind: d.kind as u8,
                iso_dep: d.iso_dep,
                uid,
                historical: d.historical,
                app_data: d.app_data,
                prot_info: d.prot_info,
            }));
        }
    }

    /// Ends everything (the system server ended).
    pub fn reset(&self) {
        self.ended.store(true, Ordering::SeqCst);
        let mut s = self.state();
        s.polling = false;
        s.tags.clear();
    }
}

fn contactless(readers: &[ReaderState]) -> u32 {
    readers.iter().filter(|r| r.contactless).count() as u32
}
