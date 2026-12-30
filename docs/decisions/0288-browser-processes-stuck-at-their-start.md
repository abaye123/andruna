# 0288 - Browser processes stuck at their start

**Status:** accepted, 2026-12-30 (proposed 2026-12-25).

## Context
Now and then a page in an app stays empty: WebView2 reports its renderer as
unresponsive after 30 seconds, or nothing at all. Dumps show a WebView2
process whose first thread never left the start of `msedge_elf.dll`. It
waits, without a limit, for the pipe of WebView2's crash handler
(`WaitNamedPipeW`, `\\.\pipe\LOCAL\crashpad_...`), which was busy when the
process first tried. In an AppContainer a wait by a pipe's `LOCAL\` name does
not end when the pipe gets free; by the pipe's full name, or outside a
container, it ends at once. It happens when the PC is busy. The fault is in
Windows and WebView2; an app cannot recover from it.

Measured on GitHub's runners with 8 busy processes on 4 cores (run
51767113949, 2026-12-25; a round is the contained tests of
`crates/andruna-webview`, a hang a probe that ran for over 20 s):

| | Rounds | Hangs | Waits ended |
|---|---|---|---|
| arm64, without this decision | 77 | 33 | |
| arm64, with it | 186 | 0 | 207 |
| x64, without it | 70 | 3 | |
| x64, with it | 34 | 0 | 0 |

The three on x64 finished and their tests passed, so they were slow, and no
wait had to be ended there. The hang is not shown on x64, though the wait by
a `LOCAL\` name does not end there either.

## Decision
The WebView host ends that wait (`crates/andruna-webview/src/start_wait.rs`),
from the app's own process and only in an AppContainer.

- **Which processes.** Before the browser starts, the host puts itself into a
  job of its own. The job limits nothing; it tells which processes start in
  it. Looked at are those in the job that run `msedgewebview2.exe`. A handle
  held from the start keeps a process id from being used again, and a thread
  is touched only while it belongs to that process.
- **When.** 2 seconds after the start, then once a second until 20 seconds.
  The thread that does it sleeps while no browser process is starting.
- **What counts as stuck.** At most 8 threads, and the first of them is in
  the system call `NtFsControlFile` at two looks 250 ms apart, without having
  run between them. The call's number is read from a thread of our own that
  listens at a pipe.
- **What is done.** `CancelSynchronousIo` on that thread, at most 3 times for
  a process, and one log line with the time, the try and the result.
- **Rights.** `PROCESS_QUERY_LIMITED_INFORMATION`;
  `THREAD_QUERY_LIMITED_INFORMATION` and `THREAD_GET_CONTEXT` to look, and
  `THREAD_TERMINATE`, which the call needs, only on a thread that looks
  stuck. The process has these by itself: the container gets no new right,
  and no process outside it takes part.

## How sure it is
The system call is known, not its purpose: that is on the thread's stack, and
reading it would need the right to read the process's memory. Another control
call that keeps the first thread for over 2 seconds could be ended too. The
likely one is the registration with the crash handler that follows the wait;
such a process would run without crash reports. The caller gets an error
either way, not a wrong result. `ThreadLastSystemCall` is not a documented
interface; where it does not answer, nothing is ended.

## Simpler ways that do not work
- **More free pipe instances:** the pipe is the crash handler's, under a
  random name.
- **One process at a time:** WebView2 starts them, and has no such option.
- **No crash handler:** `--disable-breakpad` does not stop it. Neither do
  `--edge-webview-disable-crash-reporting` and the switches found in the
  runtime's files (`EDGE_CRASHPAD_ASYNC_ENABLED`,
  `DISABLE_SECONDARY_CRASHPAD`, `msEnableCrashPadDeferral`): with each the
  hang came back.
- **sysd does it:** it would act on processes in a container from outside,
  by an id the container controls. The host can do the same with less.

## Consequences
- One more thread and one more job in a process that shows a web view.
- A stuck page appears after about 2 to 3 seconds.
- Processes of one app that share a data directory share a browser, which is
  in the job of the one that started it. When that one ends first, nobody
  looks after processes the browser starts later.
- To be removed when WebView2 limits that wait.
