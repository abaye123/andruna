//! The input dispatcher's end of a window's `InputChannel` (ADR 0053).
//!
//! The channel is an [`andruna_seqpacket::SeqPacket`] pair; the app's end
//! becomes an lx socket in the app process, read by libinput's
//! `InputConsumer` (the framework's `InputEventReceiver`). The compositor
//! publishes [`inputmsg`] messages on its end, as `InputPublisher` does on
//! Android, and reads the consumer's replies:
//!
//! - `FINISHED` for each sequence number (a batched move is finished once
//!   per sample message), with the time the app consumed it: the
//!   dispatcher's wait queue, for latency and responsiveness;
//! - `TIMELINE` (event id, GPU completed time, present time), which the
//!   framework reports for the first frame drawn after an input event:
//!   the input-to-pixel latency.
//!
//! A reader thread waits on the pipe and calls a waker (the compositor
//! posts a thread message to itself), so replies are taken on the
//! compositor thread with [`InputChannelPublisher::take_replies`].

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use andruna_seqpacket::{Error as PipeError, Send as SendMode, SeqPacket};

use crate::input::InputEvent;
use crate::inputmsg::{self, Message};

/// Why an event was not published.
#[derive(Debug)]
pub enum PublishError {
    /// The pipe is full: the app is behind (the event is dropped, as the
    /// dispatcher drops events for an unresponsive window).
    WouldBlock,
    /// The app closed its end.
    Closed,
    /// Not an `InputChannel` event (IME events go to the input method
    /// service, not to the window's channel).
    NotChannelEvent,
    Io(std::io::Error),
}

impl From<PipeError> for PublishError {
    fn from(e: PipeError) -> Self {
        match e {
            PipeError::WouldBlock => PublishError::WouldBlock,
            PipeError::Closed => PublishError::Closed,
            PipeError::Io(e) => PublishError::Io(e),
            e => PublishError::Io(std::io::Error::other(e.to_string())),
        }
    }
}

/// A reply from the app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reply {
    Finished {
        seq: u32,
        handled: bool,
        /// When the app consumed the event (uptime clock).
        consume_time_ns: i64,
        /// From publishing to the finished signal.
        latency_ns: i64,
    },
    Timeline {
        event_id: i32,
        gpu_completed_ns: i64,
        present_ns: i64,
    },
    /// A message that is not valid (counted, not fatal).
    Invalid,
    /// The app closed its end.
    Closed,
}

type Waker = Box<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct Inbox {
    replies: VecDeque<(Message, i64)>,
    invalid: u32,
    closed: bool,
}

/// The compositor's end of one window's `InputChannel`.
pub struct InputChannelPublisher {
    pipe: Arc<SeqPacket>,
    inbox: Arc<Mutex<Inbox>>,
    next_seq: u32,
    next_event_id: i32,
    /// Sequence numbers sent and not finished, oldest first: (seq, event
    /// id, publish time).
    pending: VecDeque<(u32, i32, i64)>,
    /// The sequence numbers of the pending key events.
    pending_keys: VecDeque<u32>,
    /// The focus events among them.
    pending_focus: VecDeque<u32>,
    reader: Option<std::thread::JoinHandle<()>>,
}

impl std::fmt::Debug for InputChannelPublisher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InputChannelPublisher")
            .field("pending", &self.pending.len())
            .finish()
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl InputChannelPublisher {
    /// Takes the dispatcher's end of a channel pair; `waker` runs on the
    /// reader thread whenever replies arrive.
    pub fn new(pipe: SeqPacket, waker: Option<Waker>) -> std::io::Result<Self> {
        let pipe = Arc::new(pipe);
        let inbox = Arc::new(Mutex::new(Inbox::default()));
        let (p, i) = (pipe.clone(), inbox.clone());
        let reader = std::thread::Builder::new()
            .name("input-channel".into())
            .spawn(move || {
                loop {
                    match p.recv(None) {
                        Ok(b) => {
                            let now = crate::clock::uptime_ns();
                            let mut g = lock(&i);
                            match inputmsg::decode(&b) {
                                Ok(m) => g.replies.push_back((m, now)),
                                Err(_) => g.invalid += 1,
                            }
                        }
                        Err(PipeError::TooLarge) => lock(&i).invalid += 1,
                        Err(_) => {
                            lock(&i).closed = true;
                            if let Some(w) = &waker {
                                w();
                            }
                            return;
                        }
                    }
                    if let Some(w) = &waker {
                        w();
                    }
                }
            })?;
        Ok(Self {
            pipe,
            inbox,
            next_seq: 1,
            next_event_id: 1,
            pending: VecDeque::new(),
            pending_keys: VecDeque::new(),
            pending_focus: VecDeque::new(),
            reader: Some(reader),
        })
    }

    fn seq(&mut self) -> u32 {
        let s = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1).max(1);
        s
    }

    fn event_id(&mut self) -> i32 {
        let id = self.next_event_id;
        self.next_event_id = self.next_event_id.wrapping_add(1).max(1);
        id
    }

    fn send(
        &mut self,
        m: &Message,
        seq: u32,
        event_id: i32,
        now_ns: i64,
    ) -> Result<(), PublishError> {
        self.pipe.send(&inputmsg::encode(m), SendMode::NonBlock)?;
        if seq != 0 {
            self.pending.push_back((seq, event_id, now_ns));
        }
        Ok(())
    }

    /// Publishes a key, motion or focus event. Returns the event id (the
    /// id `TIMELINE` replies name).
    pub fn publish(&mut self, event: &InputEvent, now_ns: i64) -> Result<i32, PublishError> {
        let id = self.event_id();
        match event {
            InputEvent::Key(k) => {
                let seq = self.seq();
                self.send(&inputmsg::key_message(seq, id, k), seq, id, now_ns)?;
                self.pending_keys.push_back(seq);
            }
            InputEvent::Motion(e) => {
                let n = e.samples.len().max(1) as u32;
                let first = self.next_seq;
                for _ in 0..n {
                    self.seq();
                }
                for m in inputmsg::motion_messages(first, id, e) {
                    let seq = match &m {
                        Message::Motion { seq, .. } => *seq,
                        _ => 0,
                    };
                    self.send(&m, seq, id, now_ns)?;
                }
            }
            InputEvent::Focus { has_focus } => {
                let seq = self.seq();
                let m = Message::Focus {
                    seq,
                    event_id: id,
                    has_focus: *has_focus,
                };
                self.send(&m, seq, id, now_ns)?;
                self.pending_focus.push_back(seq);
            }
            InputEvent::Ime(_) => return Err(PublishError::NotChannelEvent),
        }
        Ok(id)
    }

    /// Tells the app whether the window is in touch mode.
    pub fn publish_touch_mode(
        &mut self,
        in_touch_mode: bool,
        now_ns: i64,
    ) -> Result<(), PublishError> {
        let id = self.event_id();
        let seq = self.seq();
        let m = Message::TouchMode {
            seq,
            event_id: id,
            is_in_touch_mode: in_touch_mode,
        };
        self.send(&m, seq, id, now_ns)
    }

    /// The replies that arrived since the last call.
    pub fn take_replies(&mut self) -> Vec<Reply> {
        let (msgs, invalid, closed) = {
            let mut g = lock(&self.inbox);
            let inv = std::mem::take(&mut g.invalid);
            (std::mem::take(&mut g.replies), inv, g.closed)
        };
        let mut out = Vec::with_capacity(msgs.len());
        for (m, at) in msgs {
            match m {
                Message::Finished {
                    seq,
                    handled,
                    consume_time,
                } => {
                    let Some(i) = self.pending.iter().position(|p| p.0 == seq) else {
                        out.push(Reply::Invalid);
                        continue;
                    };
                    let (_, _, sent) = self.pending.remove(i).unwrap_or_default();
                    self.pending_keys.retain(|k| *k != seq);
                    self.pending_focus.retain(|f| *f != seq);
                    out.push(Reply::Finished {
                        seq,
                        handled,
                        consume_time_ns: consume_time,
                        latency_ns: at - sent,
                    });
                }
                Message::Timeline {
                    event_id,
                    gpu_completed_time,
                    present_time,
                    ..
                } => out.push(Reply::Timeline {
                    event_id,
                    gpu_completed_ns: gpu_completed_time,
                    present_ns: present_time,
                }),
                // The consumer sends nothing else.
                _ => out.push(Reply::Invalid),
            }
        }
        out.extend((0..invalid).map(|_| Reply::Invalid));
        if closed {
            out.push(Reply::Closed);
        }
        out
    }

    /// Events sent and not finished.
    pub fn pending(&self) -> usize {
        self.pending.len()
    }

    /// Key events sent and not finished.
    pub fn pending_keys(&self) -> usize {
        self.pending_keys.len()
    }

    /// Whether a focus event was sent and is not finished.
    pub fn pending_focus(&self) -> bool {
        !self.pending_focus.is_empty()
    }

    /// When the oldest unfinished event was published (for the
    /// dispatcher's "not responding" timeout).
    pub fn oldest_pending_ns(&self) -> Option<i64> {
        self.pending.front().map(|p| p.2)
    }
}

impl Drop for InputChannelPublisher {
    fn drop(&mut self) {
        self.pipe.shutdown();
        if let Some(t) = self.reader.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::android::{key, motion, source};
    use crate::input::{KeyEvent, MotionEvent, MotionSample, PointerCoords, PointerProperties};
    use std::time::Duration;

    fn reply(app: &SeqPacket, m: &Message) {
        app.send(&inputmsg::encode(m), SendMode::Block).unwrap();
    }

    fn wait_replies(p: &mut InputChannelPublisher, n: usize) -> Vec<Reply> {
        let mut v = Vec::new();
        let t = std::time::Instant::now();
        while v.len() < n {
            v.extend(p.take_replies());
            assert!(t.elapsed() < Duration::from_secs(2), "replies: {v:?}");
            std::thread::sleep(Duration::from_millis(1));
        }
        v
    }

    #[test]
    fn publish_finish_and_timeline() {
        let (disp, app) = SeqPacket::pair().unwrap();
        let mut p = InputChannelPublisher::new(disp, None).unwrap();
        let k = KeyEvent {
            device_id: 1,
            source: source::KEYBOARD,
            action: key::ACTION_DOWN,
            flags: 0,
            key_code: 29,
            scan_code: 30,
            meta_state: 0,
            repeat_count: 0,
            down_time_ns: 1,
            event_time_ns: 1,
        };
        let id = p.publish(&InputEvent::Key(k), 10).unwrap();
        let m = inputmsg::decode(&app.recv(None).unwrap()).unwrap();
        let Message::Key { seq, body } = m else {
            panic!("{m:?}")
        };
        assert_eq!(body.event_id, id);
        assert_eq!(body.key_code, 29);

        let e = MotionEvent {
            device_id: 3,
            source: source::TOUCHSCREEN,
            action: motion::ACTION_MOVE,
            action_button: 0,
            flags: 0,
            meta_state: 0,
            button_state: 0,
            classification: 0,
            down_time_ns: 0,
            raw_offset: (0.0, 0.0),
            pointers: vec![PointerProperties {
                id: 0,
                tool_type: 1,
            }],
            samples: (0..2)
                .map(|i| MotionSample {
                    event_time_ns: i,
                    coords: vec![PointerCoords::xy(i as f32, 1.0)],
                })
                .collect(),
        };
        p.publish(&InputEvent::Motion(e), 20).unwrap();
        let mut seqs = vec![seq];
        for _ in 0..2 {
            match inputmsg::decode(&app.recv(None).unwrap()).unwrap() {
                Message::Motion { seq, .. } => seqs.push(seq),
                m => panic!("{m:?}"),
            }
        }
        assert_eq!(p.pending(), 3);
        for s in &seqs {
            reply(
                &app,
                &Message::Finished {
                    seq: *s,
                    handled: true,
                    consume_time: 30,
                },
            );
        }
        reply(
            &app,
            &Message::Timeline {
                seq: 0,
                event_id: id,
                gpu_completed_time: 40,
                present_time: 50,
            },
        );
        reply(
            &app,
            &Message::Finished {
                seq: 999,
                handled: true,
                consume_time: 0,
            },
        );
        let r = wait_replies(&mut p, 5);
        assert!(matches!(
            r[0],
            Reply::Finished {
                handled: true,
                consume_time_ns: 30,
                ..
            }
        ));
        assert_eq!(
            r[3],
            Reply::Timeline {
                event_id: id,
                gpu_completed_ns: 40,
                present_ns: 50
            }
        );
        assert_eq!(r[4], Reply::Invalid);
        assert_eq!(p.pending(), 0);

        // A focus event is told from the others.
        assert!(!p.pending_focus());
        p.publish(&InputEvent::Focus { has_focus: true }, 60)
            .unwrap();
        assert!(p.pending_focus());
        assert_eq!(p.pending_keys(), 0);
        let Message::Focus { seq, .. } = inputmsg::decode(&app.recv(None).unwrap()).unwrap() else {
            panic!("no focus event")
        };
        reply(
            &app,
            &Message::Finished {
                seq,
                handled: true,
                consume_time: 70,
            },
        );
        wait_replies(&mut p, 1);
        assert!(!p.pending_focus());

        drop(app);
        let r = wait_replies(&mut p, 1);
        assert_eq!(r, vec![Reply::Closed]);
        assert!(matches!(
            p.publish(&InputEvent::Focus { has_focus: true }, 0),
            Err(PublishError::Closed)
        ));
    }
}
