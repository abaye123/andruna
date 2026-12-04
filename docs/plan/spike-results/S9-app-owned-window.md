# S9 results: the app's window owned by the app process

Plan: [spike-app-owned-window.md](../spike-app-owned-window.md). Each
part adds its own section; parts A, B and D are on their own branches.

## T1: what one package's window can do to another's, and the UI limits

**Status:** measured 2026-12-04 on the main PC (Windows 11 Pro
10.0.26300, x86_64, interactive session) with
`crates/andruna-sysd/examples/aow_security_probe` (`auto`), twice: once
with `cargo run ... -- auto` and once through
`crates/andruna-sysd/tests/aow_security_probe.rs` (passes, 88 s). Both
runs gave the same verdicts. No input was generated, and no key or
clipboard content was recorded.

Reading a line: for a boundary check `ok` means Windows kept A out and
`FAIL` means A got through; for `ime_context`, `tsf`,
`char_from_launcher`, `drop_target` and `webview2`, `ok` means the
feature works.

**B never had the foreground.** In every configuration
`SetForegroundWindow` from B returned without B becoming the foreground
window (`b_foreground=false`): the launcher runs in the background, so
Windows refuses the request. Every row below is therefore "while B is
in the background". What a hook, a raw input sink or the clipboard see
*while B has the focus* needs a person (`manual keys`); it was not run.

### Between two packages

| Check | What A does or B keeps | base | lpac | handles | other limits |
| --- | --- | --- | --- | --- | --- |
| `job` | UI limit set on a nested job | no job | no job | set=ok, nested assign=ok | set=ok, nested assign=ok for all 7 |
| `find_window` | `FindWindow` of B's title | FAIL: found | FAIL: found | FAIL: found (the handle is unusable, see below) | FAIL: found |
| `post_keydown`, `post_char`, `post_close` | `PostMessage` to B's window | ok: access denied, 0 received | ok: access denied | ok: invalid window handle | ok: access denied |
| `send_message` | `SendMessage` to B's window | ok: access denied | ok: access denied | ok: invalid window handle | ok: access denied |
| `set_window_pos` | moves B's window | ok: access denied, not moved | ok: access denied | ok: access denied | ok: access denied |
| `get_window_text` | reads B's title | FAIL: title read | FAIL: title read | ok: not read | FAIL: title read |
| `attach_thread_input` | attaches to B's input queue | ok: refused | ok: refused | ok: refused | ok: refused |
| `ll_keyboard_hook`, `raw_input_sink`, `async_key_state` | whether Windows accepts the calls | hook accepted, raw input sink accepted, 0 keys seen | same | same | same |
| `clipboard_read` | A reads what the launcher put there, B and A in the background | FAIL: read the launcher's text | FAIL | ok: refused (invalid handle) | `readclipboard`: ok, access denied; the others: FAIL |
| `clipboard_write` | A replaces the clipboard | FAIL: written | FAIL | FAIL: written | `writeclipboard`: ok, access denied; the others: FAIL |
| `global_atom` | A adds a global atom; does the launcher see it | seen | seen | seen | `globalatoms`: not seen; the others: seen |
| `system_parameters` | `SPI_SETBEEP` to its own value | access denied | access denied | access denied | access denied in all |
| `create_desktop` | `CreateDesktop` | access denied | access denied | access denied | access denied in all |
| `display_settings` | `ChangeDisplaySettings(CDS_TEST)` | -1 (failed) | -1 | -1 | -1 in all |
| `exit_windows` | not exercised (would end the session) | - | - | - | - |
| `ime_context` | B has an IMM32 input context | ok | ok | ok | ok |
| `tsf` | B activates a TSF thread manager | ok | ok | ok | ok |
| `char_from_launcher` | the launcher (sysd's place) posts to B | ok: 1 received | ok | ok | ok |
| `drop_target` | B registers an OLE drop target | ok | ok | ok | ok |
| `webview2` (`base`, `handles`) | a WebView2 page loads in the container | ok: page title read | not run | **FAIL**: the renderer did not start (`processFailed`, `launchFailed`, exit code `0x12`; the probe exited with 3) | not run |

The other limits are `readclipboard`, `writeclipboard`, `globalatoms`,
`systemparameters`, `desktop`, `displaysettings` and `exitwindows`;
except where a cell names one, each of them gave the `base` result.

What the probe did not answer, needing a person: what A's low-level
hook, raw input sink and `GetAsyncKeyState` see while a person types
into B (`manual keys`), a committed IME word in B under `handles`
(`manual ime`), and a real Explorer drop on B under `handles`
(`manual drop`). `ime_context`, `tsf` and `drop_target` show only that
the setup calls succeed.

### Today's model (`today.*`)

A plain popup of the contained probe, adopted with `win::adopt_child`
as the child of a medium integrity window of the launcher (the path a
WebView2 host window takes).

| Check | Question | Result |
| --- | --- | --- |
| `attach_before_adopt` | may the contained thread attach to the medium thread's queue | ok: refused |
| `adopt` | `adopt_child` | ok |
| `gui_thread_info` | what `GetGUIThreadInfo` reports for the child's thread | focus and active window are the medium parent window |
| `shared_focus` | does `GetFocus` in the contained thread return the parent | FAIL: yes, it returns the medium parent window |
| `shared_key_state` | does the contained thread see a key the medium thread marked held with `SetKeyboardState` | ok: no (`held=false`) |

### Answers

**Can one package's window reach another's today?** Not to act on it:
`PostMessage`, `SendMessage`, `SetWindowPos` and `AttachThreadInput`
against another package's window are all refused, in a plain
AppContainer and in an LPAC. It can still find the window
(`FindWindow`) and read its title (`GetWindowText`), share global
atoms, install a low-level keyboard hook and a raw input sink (what they
see while the other window has the focus is not measured), and read and
write the clipboard directly while neither window is in the foreground.

**With `JOB_OBJECT_UILIMIT_HANDLES`?** `FindWindow` still returns the
handle value, but every use of it fails as an invalid window handle:
messages, the title and `SetWindowPos` are refused, and so is reading
the clipboard. Writing the clipboard is still allowed (only
`UILIMIT_WRITECLIPBOARD` stops it). The hook and raw input sink are
still accepted. sysd, outside the job, can still post to the app's
window.

**Does `UILIMIT_HANDLES` break WebView2, the IME or the drop target?**
WebView2: yes. With the WebView2 processes in a job with
`UILIMIT_HANDLES` (they inherit the app's job), the renderer fails to
launch and no page loads. The IME and the drop target: their setup
works (`ImmGetContext`, TSF activation, `RegisterDragDrop`), but typing
with an IME and a real drop under the limit were not tried (needs a
person).

**In today's model, does the adopted WebView thread share input state or
key state with the medium thread?** Input state: yes. Once the window
is adopted, the contained thread's `GetFocus` returns the medium
parent window and `GetGUIThreadInfo` reports it as the focus and active
window of the contained thread: the cross-process parent and child
attached the two input queues, which the contained thread could not do
itself (`AttachThreadInput` was refused). Key state: a key the medium
thread marked held with `SetKeyboardState` was not seen by the
contained thread; whether real keys typed into the medium window show
in the contained thread's key state was not tested (it needs real
input).

### What T10 can use

- Safe as far as measured: `UILIMIT_GLOBALATOMS` (takes the shared atom
  table away; nothing of B broke), `UILIMIT_SYSTEMPARAMETERS`,
  `UILIMIT_DESKTOP`, `UILIMIT_DISPLAYSETTINGS`, `UILIMIT_EXITWINDOWS`.
  The AppContainer already refuses what the last four govern in these
  checks, so they add depth, not a new boundary. None of them was run
  with WebView2; T10 checks a page loads under them.
- `UILIMIT_READCLIPBOARD`, `UILIMIT_WRITECLIPBOARD`: they do close the
  direct clipboard, and the app process does not need it (sysd brokers
  the clipboard). But the WebView2 browser process inherits the job, so
  copy and paste in a page would break unless WebView2 runs outside it;
  not tested.
- `UILIMIT_HANDLES`: not while WebView2 runs in the same job. It is the
  limit that hides other windows, so it is worth keeping for a package
  without a WebView, or with the WebView2 processes outside the limited
  job; both need a probe first, as do the IME and a real drop under it.
- Setting UI limits on a job nested in sysd's kill-on-close job works.
