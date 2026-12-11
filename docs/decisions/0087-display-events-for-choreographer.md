# 0087 - Display events for Choreographer from the compositor

**Status:** accepted by the maintainer, 2026-12-01 (proposed 2026-11-29)

## Context
Choreographer (and every `DisplayEventReceiver`) paces an app's frames to
vsync events. On a device each receiver has a connection to
SurfaceFlinger's event thread: libgui's `DisplayEventReceiver` asks
`ISurfaceComposer.createDisplayEventConnection` over Binder, reads
`DisplayEventReceiver::Event` records from a `BitTube` socket, and asks
for the next vsync (`requestNextVsync`) or every n-th one
(`setVsyncRate`) over Binder. In Andruna the vsync is the compositor
clock in sysd (`vsync::VsyncSource`, ADR 0047), the app process has no
Binder connection to sysd, and its only conduit to the compositor is the
task window's channel (ADR 0055, ADR 0056). The framework's
`android.view.DisplayEventReceiver` natives were not built (libgui is in
the hwui stage, libandroid_runtime in the framework stage).

## Decision
- **One sequenced-packet pipe per receiver** (`andruna-seqpacket`, as
  the InputChannel of ADR 0053), its app end a guest socket
  (`andruna_lx::hostsock`). On it the compositor writes libgui's own
  224-byte `Event` records (vsync, mode change), with compile-time layout
  assertions on both sides; the receiver writes 8-byte requests
  (`next`: the next vsync once; `rate n`: every n-th, 0 stops), which take
  the place of the Binder calls.
- **Connections are asked for on the window channel**: the app sends
  `OpenDisplayEvents {request}`, the compositor creates the pipe, keeps
  its end, duplicates the other into the app process (the process handle
  the window got with its first surface or input channel) and answers
  `DisplayEvents {request, handle}`. Guest code reaches this through the
  host function `__andruna_display_events_open(flags)` (andruna-app),
  which returns the socket or `-ENODEV` without a window channel.
- **The framework's natives** for `android.view.DisplayEventReceiver` are
  Andruna's (`aosp/guest/view/display_event_receiver.cpp`, in
  libandroid_runtime): the same Java contract and callbacks as AOSP's
  `android_view_DisplayEventReceiver.cpp`, the same dispatch on the
  receiver's Looper as libgui's `DisplayEventDispatcher` (stale vsyncs
  dropped before a request, one request outstanding), reading the records
  from the socket. Without a connection `nativeInit` throws the
  RuntimeException Android throws when the event connection cannot be
  made.
- **Pacing per display.** Each connection follows its window's monitor:
  a compositor tick is a vsync of that display when the display's refresh
  period (from the frame's per-display timing, which follows dynamic
  refresh rates) has elapsed since the previous one; a slower monitor
  gets every second tick. Records are sent at their vsync time, never
  before (the clock thread can wake early). A window moving to a monitor
  with another period gets a mode change record (mode id 1, the
  `display` service's mode id).
- **Frame timelines**: 4 per vsync; timeline `i` has vsync id
  `tick id + i`, deadline `vsync + (i + 1) * period` (the composition
  that can still take the frame) and expected presentation one period
  later. `frameInterval` is the display's period.
- **Idle**: the dispatcher holds a vsync subscription only while a
  connection waits, and for 12 ticks after the last request
  (resubscribing every frame missed ticks), so no app drawing means no
  wakeups.
- The window closing ends its connections; the app closing a receiver
  ends its connection.

## Consequences
- Choreographer, its frame data API (`postVsyncCallback`, frame
  timelines) and the receiver's Java code run unchanged.
- HWUI's render thread (AChoreographer in libnativedisplay, libgui's
  `DisplayEventReceiver`) does not use this yet: libgui still asks for
  SurfaceFlinger. A small libgui patch onto the same host function and
  records is the next step; the record format is already libgui's.
- One host thread per connection reads requests; apps open one or two
  receivers.
- The wire format of the window channel gains two message kinds (0x20,
  0xA0); both sides ship together.

## Amendment, 2026-12-06 (pending the maintainer's review)
- **A process without a window gets a vsync source of its own.** Since
  background starts (ADR 0104, amendment of 2026-12-05) an app process
  can run without a window channel. `__andruna_display_events_open` then
  returned `-ENODEV`, `nativeInit` threw, and an app whose startup code
  calls `Choreographer.getInstance()` (androidx's `InitializationProvider`
  does during `bindApplication`) crashed at start. On Android
  Choreographer always has a vsync source. Now such a process serves its
  connections itself: the same `DisplayEventServer`, pacing and records
  as the compositor's, fed by a timer source on the uptime clock
  (`VsyncSource::start_timer`) at the primary display's refresh rate, or
  60 Hz when Windows reports none. The connection carries display id 0
  and no mode changes.
- The timer thread runs only while some connection waits for a vsync,
  as the compositor clock's does: a background process that does not
  draw has no wakeups.
- A process with a window is unchanged: its connections come from the
  compositor on its window channel. The window channel is in place
  before the guest starts, so a process never switches sources.

## Amendment, 2026-12-11 (pending the maintainer's review)
- **The window closing no longer ends its connections.** A process goes on
  without its window while a service of it runs (ADR 0187), and any
  Choreographer use there (an animator, a handler that posts a frame)
  threw "Failed to schedule next vertical sync pulse" and crashed the app.
  A connection now lives until the app closes its end, also when the
  compositor of an app-owned window is gone: the dispatch thread ends with
  its last connection.
- A connection opened after the window closed comes from the process's own
  timer source, as in a process that never had a window.
- **A process that owns its window serves its connections itself at all
  times** (ADR 0187, stage 6). A Choreographer keeps its one connection for
  the life of its thread, while the process's window may close and another
  open. The server's clock changes instead: the compositor clock at the
  rate of the window's display while there is a window, the timer while
  there is none. A change of the rate is told with a mode change record.
  Only with sysd's own compositor does a connection come from the window
  channel, and such a process never gets a second window.
