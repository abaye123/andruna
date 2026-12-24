# 0272 - Named local sockets between the processes of an app

**Status:** proposed, until the maintainer's review. Built: stages 6 and 7 of
[ADR 0262](0262-several-processes-per-app.md) for sockets with a name.

## Context
An app with several processes, or with a program of its own, connects them
with `AF_UNIX` sockets that have a name: `LocalServerSocket`, crash
reporters, proxies, media and browser engines. In `andruna-lx` a name was
known only inside the process that bound it; from another one `connect` was
refused.

On Linux abstract names are shared by all processes of the PC, and on Android
by all apps: what keeps them apart is SELinux, which refuses most connections
between apps, and an app can take a name before another one does. A path in an
app's data directory is reachable by that app only.

## Decision: Windows has the names
- **There is no table of names and no broker of ours.** A bound socket is the
  server of a Windows named pipe, its *door*, whose name is a digest of the
  socket's name. Windows gives it to one process
  (`FILE_FLAG_FIRST_PIPE_INSTANCE`; a second `bind` is `EADDRINUSE`) and takes
  it back when the last socket closes or the process ends in any way. Nothing
  can be stale, and nothing has to notice a death.
- **An app's names are its own.** The door is under `\\.\pipe\LOCAL\`, which
  in an AppContainer is the container's own directory. Which app a process
  belongs to is therefore its token's container, never something a message
  says. Another app does not find the name, cannot open the pipe by its full
  name and cannot take it (access denied, tested), and has the same name for
  itself. We refuse all connections between apps, where Android refuses most:
  an app sees `ECONNREFUSED`, as when nobody listens. Packages with a shared
  user id have containers of their own and do not meet either.
- **What a path names is its file** (volume and file id), so a hard link or a
  renamed file leads to the socket, and a new file at the same path does not
  lead to the old one. A path whose socket is gone is `ECONNREFUSED`, and one
  that was unlinked is `ENOENT`, both as on Linux.
- **The package's processes join** at their start (`andruna_lx::socket::join`),
  programs that an app starts with them. Other processes (the system server,
  tools) know their own names only, as before.

## Decision: how a connection is made
1. The caller makes a pipe for the connection, with a random name of 128
   bits, opens the door and says its socket's type, that name and its own
   socket's name.
2. A thread behind the door opens the pipe, asks Windows whether the process
   that made it is the one at the door, queues the connection for `accept`
   (or takes the sender, for datagrams) and answers.
3. The caller asks Windows the same about the other side.

`SO_PEERCRED` and `SCM_CREDENTIALS` give the process id that Windows says, and
the app's own uid. The name of the other socket is what the other side says,
as it is of the same app.

## Decision: what is sent
- **One message pipe carries both directions**, the transport of
  [ADR 0260](0260-pipes-between-processes.md). The sender writes to it itself,
  so what was sent before a process ended arrives. A thread on each side
  waits for what comes; a call that may not wait looks into the pipe itself,
  so `poll`, `epoll` and `MSG_DONTWAIT` miss nothing that was sent.
- **A window** of 212,992 bytes (Linux's default buffer) may be on its way in
  one direction. Room comes back when the other app has read. The pipe holds
  more than that, so a write to it never waits, and who waits for room waits
  as for every lx object: with signals and timeouts, and no lock held.
- **Descriptors** are handles that the sender duplicates into the receiver:
  files, pipes, shared memory and the ends that Binder passes. Other kinds
  (internet, stream and datagram sockets, directories, eventfds, epoll,
  timers) are `EOPNOTSUPP`, and nothing of that message is sent.

## Decision: a peer that is hostile, stopped or dying
The processes of an app are one trust domain: they can already open each
other ([ADR 0262](0262-several-processes-per-app.md)). A bug in one still must
not take the others with it:

| What | Limit | Beyond it |
|---|---|---|
| Names of a process | 256 | `ENOMEM` |
| Connections of a process with others | 512 | `ENOMEM` for who connects; the other side waits as for a full queue |
| Waiting for `accept`, from other processes | what `listen` said, at most 128 | The caller waits, or `EAGAIN` |
| Senders a datagram socket hears | 64 | The same |
| Bytes on their way in one direction | 212,992, each message counting at least 512 | The sender waits, or `EAGAIN` |
| Silence at a door | 1 s | The guest is sent away |
| No answer from a door | 5 s, 1 s for a call that may not wait | `EAGAIN` |

What comes is parsed as untrusted. A message that is not exactly one of the
protocol's, or more than the window allows, ends that connection, with what
was good before still readable. No wait on another process has no end or
happens under a lock that others need.

## Deviations from Linux
They are listed in `crates/andruna-lx/src/socket.rs`. An app could notice:
the kinds of descriptors above; a file's position is passed and not shared
afterwards; a peer that closes with unread data gives the end of data, not
`ECONNRESET`; `connect` to a process that is stopped fails after 5 s.

Within a process too, a write to a socket whose reader shut down its reading
side is now `EPIPE`, and a stream write of no bytes sends nothing (before, the
reader saw the end of the data).

## Alternatives
- *A table in sysd, which brokers each connection.* sysd would have to know
  every bind and close, clean up after deaths, and be in the way of each
  connection, for an identity that Windows already guarantees.
- *A table in shared memory, as the siblings'.* Any process of the app could
  damage it, and a death while it is locked has to be repaired.
- *Windows' own `AF_UNIX`.* Streams only, no abstract names between
  processes, no descriptors and no credentials.
- *TCP on loopback.* Reachable by other means than the name, and without
  message boundaries, descriptors or credentials.

## Consequences
- A process that did not have named sockets pays nothing. A name has a
  thread, a connection has one on each side.
- A round trip between two processes takes 70 to 100 microseconds in a debug build
  (`local_sockets.rs` prints it).
- The rest of what stage 7 was to bring, sockets without a name that Binder
  passes, stays as it is in [quality-debt.md](../plan/quality-debt.md).
- Tests: `crates/andruna-lx/src/socket/` (names, races, limits, bad guests
  and peers, a fuzz test of the messages), `crates/andruna-lx/tests/local_sockets.rs`
  (two processes), `crates/andruna-sysd/tests/local_socket_container.rs` (two
  AppContainers) and `local_sockets_app.rs` (two apps with the same names).
