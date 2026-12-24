//! The part of the IME channel to andruna_inputd (ADR 0053, 0054) that
//! carries text of app-owned windows: every message names the uid of the
//! package it comes from, and andruna_inputd gives the text only to an
//! editor of that uid.
//!
//! Besides the messages [`crate::input`] describes, the channel carries:
//!
//! - kind [`KIND_IME_FOR_UID`], sysd to andruna_inputd: the header (with
//!   the commit's sequence, 0 for text that is not acknowledged), the
//!   sender's uid (`u32`), then the body of the compositor's IME message
//!   (`andruna_compositor::wire`, kind 3). andruna_inputd calls the
//!   editor only when the process that has the input connection has that
//!   uid;
//! - kind [`KIND_EDITOR`], andruna_inputd to sysd (header only): the uid
//!   of the process whose editor has the input connection now, in the
//!   sequence field; [`NO_EDITOR`] for none;
//! - kind [`KIND_COMMIT_REFUSED`], andruna_inputd to sysd (header only):
//!   the committed text with the sequence in the header was not given to
//!   an editor, because none of the sender's uid has the input connection.
//!
//! andruna_inputd says that it knows these with `uid=1` on its ready line.
//! An andruna_inputd without it gets no text of app-owned windows at all:
//! sysd could not tell whose editor would take it.
//!
//! Sequences of commits sent here have [`BROKERED`] set, so their
//! acknowledgements (kind 0x41) are told from those of sysd's own task
//! windows, whose ids are small.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use andruna_compositor::input::{ImeEvent, InputEvent};
use andruna_compositor::wire::{self, HEADER_LEN, Message};
use andruna_seqpacket::{Error, Send as How, SeqPacket};

use crate::input::KIND_COMMIT_ACK;

/// IME text of a package's window, with the package's uid.
pub const KIND_IME_FOR_UID: u16 = 0x42;
/// The uid of the process whose editor has the input connection.
pub const KIND_EDITOR: u16 = 0x43;
/// A committed text no editor of the sender's uid took.
pub const KIND_COMMIT_REFUSED: u16 = 0x44;
/// [`KIND_EDITOR`]'s value when no editor has an input connection.
pub const NO_EDITOR: u32 = u32::MAX;
/// Set in the sequence of every commit sent through [`Channel`].
pub const BROKERED: u32 = 0x8000_0000;
/// The most committed texts of all windows that may wait for an answer.
pub const MAX_WAITING: usize = 4096;

/// What became of a committed text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommitOutcome {
    /// The editor took it.
    Taken,
    /// andruna_inputd did not deliver it: no editor of the sender's uid.
    Refused,
    /// The channel closed before an answer.
    Lost,
}

/// Runs once with the commit's sequence when its outcome is known.
pub type Done = Box<dyn FnOnce(u32, CommitOutcome) + Send>;

/// Hears of every input connection that starts: the uid of its process, or
/// `None` for a window that has no editor.
pub type OnEditor = Box<dyn Fn(Option<u32>) + Send + Sync>;

/// Why a message was not sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendError {
    /// andruna_inputd does not check the editor's uid.
    NoUidCheck,
    /// The channel is full: andruna_inputd reads slower than sysd writes.
    Full,
    /// The channel is closed or the write failed.
    Failed,
    /// [`MAX_WAITING`] commits wait already.
    Busy,
}

/// One message in the wire form of [`KIND_IME_FOR_UID`].
pub fn encode_for_uid(uid: u32, seq: u32, event: ImeEvent) -> Vec<u8> {
    let plain = wire::encode(&Message::Event {
        seq,
        event: InputEvent::Ime(event),
    });
    let mut m = Vec::with_capacity(plain.len() + 4);
    m.extend_from_slice(&((plain.len() + 4) as u32).to_le_bytes());
    m.extend_from_slice(&KIND_IME_FOR_UID.to_le_bytes());
    // The version and the sequence, then the uid before the body.
    m.extend_from_slice(&plain[6..HEADER_LEN]);
    m.extend_from_slice(&uid.to_le_bytes());
    m.extend_from_slice(&plain[HEADER_LEN..]);
    m
}

/// What [`Channel::dispatch`] made of a message from andruna_inputd.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Incoming {
    /// A message of this module; nothing is left to do.
    Handled,
    /// The acknowledgement of a commit of one of sysd's own task windows.
    OwnAck(u32),
    /// Not a message sysd knows.
    Unknown,
}

/// sysd's end of the IME channel for text of app-owned windows.
pub struct Channel {
    pipe: Arc<SeqPacket>,
    uid_checks: bool,
    /// The uid of the process whose editor has the input connection.
    editor: Mutex<Option<u32>>,
    on_editor: Mutex<Option<OnEditor>>,
    /// The commits andruna_inputd has not answered, by sequence.
    waiting: Mutex<HashMap<u32, Done>>,
    next: AtomicU32,
}

impl std::fmt::Debug for Channel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Channel")
            .field("uid_checks", &self.uid_checks)
            .field("editor", &self.editor_uid())
            .field("waiting", &self.waiting().len())
            .finish()
    }
}

impl Channel {
    /// The channel on sysd's end `pipe` of andruna_inputd's descriptor.
    /// `uid_checks`: andruna_inputd's ready line had `uid=1`.
    pub fn new(pipe: Arc<SeqPacket>, uid_checks: bool) -> Self {
        Self {
            pipe,
            uid_checks,
            editor: Mutex::new(None),
            on_editor: Mutex::new(None),
            waiting: Mutex::new(HashMap::new()),
            next: AtomicU32::new(1),
        }
    }

    fn waiting(&self) -> MutexGuard<'_, HashMap<u32, Done>> {
        self.waiting.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether andruna_inputd delivers text only to an editor of the
    /// sender's uid.
    pub fn checks_uid(&self) -> bool {
        self.uid_checks
    }

    /// The uid of the process whose editor has the input connection, as
    /// andruna_inputd last reported it.
    pub fn editor_uid(&self) -> Option<u32> {
        *self.editor.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Who hears of the editors, from the thread that reads the channel,
    /// after [`Channel::editor_uid`] has the new one.
    pub fn set_editor_handler(&self, h: OnEditor) {
        *self.on_editor.lock().unwrap_or_else(|e| e.into_inner()) = Some(h);
    }

    /// How many commits wait for an answer.
    pub fn waiting_commits(&self) -> usize {
        self.waiting().len()
    }

    fn write(&self, m: &[u8]) -> Result<(), SendError> {
        // Never waits: a full pipe is the sender's loss, not sysd's.
        self.pipe.send(m, How::NonBlock).map_err(|e| match e {
            Error::WouldBlock => SendError::Full,
            _ => SendError::Failed,
        })
    }

    /// IME text of the package with uid `uid` for its editor, without an
    /// acknowledgement.
    pub fn send_event(&self, uid: u32, event: ImeEvent) -> Result<(), SendError> {
        if !self.uid_checks {
            return Err(SendError::NoUidCheck);
        }
        self.write(&encode_for_uid(uid, 0, event))
    }

    /// Committed text of the package with uid `uid`. `done` runs once,
    /// from the thread that reads the channel, when andruna_inputd
    /// answered or the channel closed; it does not run when this returns
    /// an error. Returns the commit's sequence.
    pub fn send_commit(&self, uid: u32, text: String, done: Done) -> Result<u32, SendError> {
        if !self.uid_checks {
            return Err(SendError::NoUidCheck);
        }
        let seq = {
            let mut w = self.waiting();
            if w.len() >= MAX_WAITING {
                return Err(SendError::Busy);
            }
            let seq = loop {
                let s = BROKERED | self.next.fetch_add(1, Ordering::Relaxed);
                // BROKERED alone is what a wrapped counter gives.
                if s != BROKERED && !w.contains_key(&s) {
                    break s;
                }
            };
            // Before the send: the answer can arrive before it returns.
            w.insert(seq, done);
            seq
        };
        let m = encode_for_uid(uid, seq, ImeEvent::Commit { text });
        if let Err(e) = self.write(&m) {
            self.waiting().remove(&seq);
            return Err(e);
        }
        Ok(seq)
    }

    /// Stops waiting for commit `seq` (its window is gone, or the answer
    /// took too long); its `done` does not run.
    pub fn forget(&self, seq: u32) {
        self.waiting().remove(&seq);
    }

    fn complete(&self, seq: u32, outcome: CommitOutcome) {
        // The lock is released before `done` runs.
        let done = self.waiting().remove(&seq);
        if let Some(done) = done {
            done(seq, outcome);
        }
    }

    /// Takes one message from andruna_inputd.
    pub fn dispatch(&self, m: &[u8]) -> Incoming {
        if m.len() < HEADER_LEN {
            return Incoming::Unknown;
        }
        let kind = u16::from_le_bytes([m[4], m[5]]);
        let seq = u32::from_le_bytes([m[8], m[9], m[10], m[11]]);
        match kind {
            KIND_COMMIT_ACK if seq & BROKERED == 0 => Incoming::OwnAck(seq),
            KIND_COMMIT_ACK => {
                self.complete(seq, CommitOutcome::Taken);
                Incoming::Handled
            }
            KIND_COMMIT_REFUSED => {
                self.complete(seq, CommitOutcome::Refused);
                Incoming::Handled
            }
            KIND_EDITOR => {
                let uid = (seq != NO_EDITOR).then_some(seq);
                *self.editor.lock().unwrap_or_else(|e| e.into_inner()) = uid;
                if let Some(h) = &*self.on_editor.lock().unwrap_or_else(|e| e.into_inner()) {
                    h(uid);
                }
                Incoming::Handled
            }
            _ => Incoming::Unknown,
        }
    }

    /// The channel closed: no editor is known any more, and every waiting
    /// commit ends as [`CommitOutcome::Lost`].
    pub fn closed(&self) {
        *self.editor.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let all: Vec<(u32, Done)> = self.waiting().drain().collect();
        for (seq, done) in all {
            done(seq, CommitOutcome::Lost);
        }
    }
}

/// Reads andruna_inputd's messages from `pipe` until the channel closes:
/// those of `channel` go to it, the acknowledgements of sysd's own task
/// windows to `own_ack`. sysd runs this on one thread per andruna_inputd.
pub fn read_loop(pipe: &SeqPacket, channel: &Channel, own_ack: impl Fn(u32)) {
    loop {
        match pipe.recv(None) {
            Ok(m) => {
                if let Incoming::OwnAck(id) = channel.dispatch(&m) {
                    own_ack(id);
                }
            }
            // A message that is too large was dropped; the next one is
            // read as usual.
            Err(Error::TooLarge | Error::Timeout) => {}
            Err(_) => break,
        }
    }
    channel.closed();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    fn header(kind: u16, seq: u32) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(&(HEADER_LEN as u32).to_le_bytes());
        v.extend_from_slice(&kind.to_le_bytes());
        v.extend_from_slice(&wire::VERSION.to_le_bytes());
        v.extend_from_slice(&seq.to_le_bytes());
        v
    }

    fn pair(uid_checks: bool) -> (Channel, SeqPacket) {
        let (ours, theirs) = SeqPacket::pair().unwrap();
        (Channel::new(Arc::new(ours), uid_checks), theirs)
    }

    fn recv(p: &SeqPacket) -> Vec<u8> {
        p.recv(Some(Duration::from_secs(10))).unwrap()
    }

    #[test]
    fn uid_message_is_the_ime_message_with_the_uid_before_its_body() {
        let event = ImeEvent::Composing {
            text: "\u{05E9}\u{05DC}".into(),
            cursor: 2,
            target: Some((0, 1)),
        };
        let plain = wire::encode(&Message::Event {
            seq: 7,
            event: InputEvent::Ime(event.clone()),
        });
        let m = encode_for_uid(10_078, 7, event);
        assert_eq!(m.len(), plain.len() + 4);
        assert_eq!(
            u32::from_le_bytes(m[..4].try_into().unwrap()) as usize,
            m.len()
        );
        assert_eq!(u16::from_le_bytes([m[4], m[5]]), 0x42);
        assert_eq!(m[6..12], plain[6..12]);
        assert_eq!(u32::from_le_bytes(m[12..16].try_into().unwrap()), 10_078);
        assert_eq!(m[16..], plain[12..]);
        // The body as andruna_inputd reads it: op, cursor, target, text.
        assert_eq!(m[16], 1);
        assert_eq!(i32::from_le_bytes(m[17..21].try_into().unwrap()), 2);
        assert_eq!(u32::from_le_bytes(m[29..33].try_into().unwrap()), 4);
        assert_eq!(&m[33..], "\u{05E9}\u{05DC}".as_bytes());
        // Not a kind the compositor's decoder takes for its own.
        assert!(wire::decode(&m).is_err());
    }

    #[test]
    fn nothing_is_sent_without_the_uid_check() {
        let (c, peer) = pair(false);
        assert_eq!(
            c.send_event(10_078, ImeEvent::FinishComposing),
            Err(SendError::NoUidCheck)
        );
        assert_eq!(
            c.send_commit(10_078, "a".into(), Box::new(|_, _| panic!("ran")))
                .unwrap_err(),
            SendError::NoUidCheck
        );
        assert_eq!(c.waiting_commits(), 0);
        assert!(!peer.has_message().unwrap());
    }

    #[test]
    fn commit_outcomes_reach_their_own_callbacks() {
        let (c, peer) = pair(true);
        let (tx, rx) = mpsc::channel();
        let mut seqs = Vec::new();
        for name in ["a", "b", "c"] {
            let tx = tx.clone();
            let seq = c
                .send_commit(
                    10_078,
                    name.into(),
                    Box::new(move |seq, o| tx.send((name, seq, o)).unwrap()),
                )
                .unwrap();
            assert_ne!(seq & BROKERED, 0);
            let m = recv(&peer);
            assert_eq!(u16::from_le_bytes([m[4], m[5]]), KIND_IME_FOR_UID);
            assert_eq!(u32::from_le_bytes(m[8..12].try_into().unwrap()), seq);
            assert_eq!(m[16], 2);
            assert_eq!(&m[33..], name.as_bytes());
            seqs.push(seq);
        }
        assert_eq!(c.waiting_commits(), 3);
        // Answers in another order, one refused, one for a commit sysd
        // does not wait for, one twice.
        assert_eq!(
            c.dispatch(&header(KIND_COMMIT_REFUSED, seqs[1])),
            Incoming::Handled
        );
        assert_eq!(
            c.dispatch(&header(KIND_COMMIT_ACK, seqs[2])),
            Incoming::Handled
        );
        assert_eq!(
            c.dispatch(&header(KIND_COMMIT_ACK, BROKERED | 0x7FFF_0000)),
            Incoming::Handled
        );
        assert_eq!(
            c.dispatch(&header(KIND_COMMIT_ACK, seqs[2])),
            Incoming::Handled
        );
        assert_eq!(rx.try_recv(), Ok(("b", seqs[1], CommitOutcome::Refused)));
        assert_eq!(rx.try_recv(), Ok(("c", seqs[2], CommitOutcome::Taken)));
        assert!(rx.try_recv().is_err());
        c.closed();
        assert_eq!(rx.try_recv(), Ok(("a", seqs[0], CommitOutcome::Lost)));
        assert_eq!(c.waiting_commits(), 0);
    }

    #[test]
    fn own_acknowledgements_and_unknown_messages_are_told_apart() {
        let (c, _peer) = pair(true);
        assert_eq!(c.dispatch(&header(KIND_COMMIT_ACK, 5)), Incoming::OwnAck(5));
        assert_eq!(c.dispatch(&header(0x7F, 5)), Incoming::Unknown);
        assert_eq!(c.dispatch(&[1, 2, 3]), Incoming::Unknown);
        assert_eq!(c.dispatch(&[]), Incoming::Unknown);
    }

    #[test]
    fn editor_follows_the_reports() {
        let (c, _peer) = pair(true);
        assert_eq!(c.editor_uid(), None);
        c.dispatch(&header(KIND_EDITOR, 10_078));
        assert_eq!(c.editor_uid(), Some(10_078));
        c.dispatch(&header(KIND_EDITOR, 10_079));
        assert_eq!(c.editor_uid(), Some(10_079));
        c.dispatch(&header(KIND_EDITOR, NO_EDITOR));
        assert_eq!(c.editor_uid(), None);
        c.dispatch(&header(KIND_EDITOR, 10_078));
        c.closed();
        assert_eq!(c.editor_uid(), None);
    }

    #[test]
    fn a_forgotten_commit_has_no_outcome() {
        let (c, _peer) = pair(true);
        let seq = c
            .send_commit(10_078, "a".into(), Box::new(|_, _| panic!("ran")))
            .unwrap();
        c.forget(seq);
        assert_eq!(c.dispatch(&header(KIND_COMMIT_ACK, seq)), Incoming::Handled);
        c.closed();
    }

    #[test]
    fn a_peer_that_does_not_read_costs_no_wait() {
        let (c, peer) = pair(true);
        let text = "x".repeat(4096);
        let started = std::time::Instant::now();
        let mut full = 0;
        for _ in 0..10_000 {
            match c.send_event(10_078, ImeEvent::Commit { text: text.clone() }) {
                Ok(()) => {}
                Err(SendError::Full) => full += 1,
                Err(e) => panic!("{e:?}"),
            }
        }
        // 40 MB do not fit in the pipe, and nothing waited for room.
        assert!(full > 0);
        assert!(started.elapsed() < Duration::from_secs(20));
        // What was sent arrives whole.
        let m = recv(&peer);
        assert_eq!(m.len(), HEADER_LEN + 4 + 17 + 4096);
    }

    #[test]
    fn a_closed_channel_fails_the_send_and_keeps_nothing() {
        let (c, peer) = pair(true);
        drop(peer);
        let r = c.send_commit(10_078, "a".into(), Box::new(|_, _| panic!("ran")));
        // The first write to a pipe whose peer is gone may still be taken.
        match r {
            Ok(_) => {
                let r = c.send_commit(10_078, "b".into(), Box::new(|_, _| panic!("ran")));
                assert_eq!(r.unwrap_err(), SendError::Failed);
                assert_eq!(c.waiting_commits(), 1);
            }
            Err(e) => {
                assert_eq!(e, SendError::Failed);
                assert_eq!(c.waiting_commits(), 0);
            }
        }
        // Forgets the first one without running it.
        c.waiting().clear();
    }

    #[test]
    fn read_loop_serves_both_kinds_and_ends_with_the_channel() {
        let (ours, theirs) = SeqPacket::pair().unwrap();
        let ours = Arc::new(ours);
        let c = Arc::new(Channel::new(ours.clone(), true));
        let (own_tx, own_rx) = mpsc::channel();
        let reader = {
            let (pipe, c) = (ours.clone(), c.clone());
            std::thread::spawn(move || read_loop(&pipe, &c, |id| own_tx.send(id).unwrap()))
        };
        let (tx, rx) = mpsc::channel();
        let seq = c
            .send_commit(
                10_078,
                "a".into(),
                Box::new(move |_, o| tx.send(o).unwrap()),
            )
            .unwrap();
        recv(&theirs);
        theirs
            .send(&header(KIND_EDITOR, 10_078), How::Block)
            .unwrap();
        theirs
            .send(&header(KIND_COMMIT_ACK, 9), How::Block)
            .unwrap();
        theirs
            .send(&header(KIND_COMMIT_ACK, seq), How::Block)
            .unwrap();
        let wait = Duration::from_secs(10);
        assert_eq!(own_rx.recv_timeout(wait), Ok(9));
        assert_eq!(rx.recv_timeout(wait), Ok(CommitOutcome::Taken));
        assert_eq!(c.editor_uid(), Some(10_078));
        // A commit that waits when andruna_inputd goes away is lost, and
        // the editor with it.
        let (tx, rx) = mpsc::channel();
        c.send_commit(
            10_078,
            "b".into(),
            Box::new(move |_, o| tx.send(o).unwrap()),
        )
        .unwrap();
        drop(theirs);
        assert_eq!(rx.recv_timeout(wait), Ok(CommitOutcome::Lost));
        reader.join().unwrap();
        assert_eq!(c.editor_uid(), None);
    }
}
