# 0260 - Pipes passed between processes

**Status:** accepted, 2026-12-23 (the maintainer chose pipes between apps on
2026-12-22)

## Context
A pipe or a socket pair is an object inside one process (`andruna-lx`), and
Binder passed on only what has a Windows handle: files, shared memory and
sockets to another process. An app that answers with a pipe
(`ContentProvider.openPipeHelper`, `ParcelFileDescriptor.createPipe`,
`createReliablePipe`), as mail and cloud apps do for an attachment they
fetch while it is read, gave the other app a FileNotFoundException.

## Decision
- **An end becomes a Windows pipe when it is passed.** The one-way pipe is
  made at that moment, its handle takes the place of the end and Binder
  duplicates it into the receiver. A thread in the sender moves the bytes
  between it and the lx pipe, and counts as the reader or writer that was
  passed, so the ends of data and broken pipes arrive as on Linux.
- **The receiver moves nothing until it uses the end.** A process that only
  passes an end on (as the system server) passes the same handle.
- **A connected `SOCK_SEQPACKET` socket** (a reliable pipe's status channel)
  becomes a message-mode pipe, also bridged from its first use only. Both
  sides are lx, and mark each message with what it is. So a receive that
  finds nothing and may not wait first asks the other process for all it sent
  before (1 s at most): the status of a reliable pipe is there when the data
  has ended. Messages for a passed end that nobody used come back to the
  copies of it that are left. Shutting down the writing side ends the other
  side's reads and leaves the way back open.
- **The sender says what a handle is**, in the high half of the Binder
  object's value. The receiver does not ask the handle: a call on a pipe of
  another process, even for its type, can be made to wait by that process and
  would hold up a Binder thread, of the system server too. A false claim gives
  a descriptor that fails when it is used.
- **A pipe used within one process costs what it did**, and has Linux's exact
  behavior. Only a passed one has the deviations listed in
  `crates/andruna-lx/src/pipe.rs`: more data fits in it than 64 KiB, a writer
  learns one write late that the reader is gone, and data a process wrote
  just before it was killed can be lost.
- **No new access.** The pipe has an unguessable name that is used up when it
  is made; only the process Binder gives the handle to can use it. What the
  other side sends is bytes, never interpreted here.

## Alternatives
- *A ring in shared memory with events.* No threads for the bytes, but the
  death of a process that holds an end would have to be found out by other
  means, and `poll` needs a waiting thread all the same.
- *Windows pipes for every lx pipe.* Slower within a process, where nearly
  all pipes are used, and without Linux's atomic writes and readiness.

## Consequences
- A pipe end in use between two processes has a thread on each side.
- What a copy of a passed socket end took and did not read is lost when that
  copy closes; on Linux another copy would read it.
- Asking for what was sent before reaches one process: when a process in the
  middle has used the end and passes messages on through another socket, a
  receive that may not wait can miss what is still on its way there.
- Stream and datagram socket pairs are still refused, and descriptors are not
  passed over a bridged socket (quality debt).
- Tests: `crates/andruna-lx/src/pipe.rs` and `hostsock.rs`,
  `crates/andruna-binder-device/tests/transport.rs` (two processes) and
  `tests/uri-grants-app` (two apps, both directions, 0 bytes, 1 and 300,000,
  a reader that stops early, a source that fails).
