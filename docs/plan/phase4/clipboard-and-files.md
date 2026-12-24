# Phase 4: clipboard and file pickers

Phase 4 asks for the clipboard (D-18) and file pickers (Storage Access
Framework, brokered by sysd, 04-security.md). sysd's side, the manager's side and the protocol came first (main);
branch `p3-input-java` adds the system server's Java side. Decisions:
[ADR 0073](../../decisions/0073-clipboard-brokered-by-sysd.md)
(clipboard), [ADR 0074](../../decisions/0074-document-grants-by-handle.md)
(document grants), [ADR 0089](../../decisions/0089-handles-adopted-by-path.md)
(handles in the system server, the broker channel at start),
[ADR 0090](../../decisions/0090-java-brokered-services-and-pickers.md)
(the Java services, the picker without an activity). 0089 and 0090 are
proposed.

## What runs where

```
app (AppContainer)            system server (Java)           sysd                       manager
ClipboardManager --Binder-->  clipboard service  --broker-->  clipboard: Windows clipboard
ContentResolver  --Binder-->  documents provider --broker-->  documents: grants, open
startActivity(OPEN_DOCUMENT)  picker activity    --broker-->  dialog queue  --pipe-->   Windows file dialog
```

- **sysd** (`crates/andruna-sysd`): `clipboard` (the Windows clipboard,
  formats, focus rule, change notices), `documents` (pickers through the
  dialog queue, grants, URIs, opening files, trees, persisted grants),
  `broker` (the system server's channel), `dialogs` (file pickers carry
  paths in their answer).
- **Protocol** (`crates/andruna-ipc`): dialog type 3 (file picker),
  `FinishPicker` (0x0024) and `PickResult` (0x8024) on the pipe; the
  broker channel (`broker.rs`) with its calls and notices.
- **Manager** (`ui/`): `FilePickerPrompt` (title, button, filter in
  Hebrew or English), `WindowsFileDialog` (the Common Item Dialog on an
  STA thread of its own), the dialog pump's picker path and
  `FinishPicker`.

## The interface the Java services call

The system server receives one end of a sequenced-packet pipe from sysd
(as andruna_inputd receives its IME channel, ADR 0054) and speaks
`andruna_ipc::broker` on it: one writer per direction, a call per Binder
call with the caller's uid and package (`Binder.getCallingUid()` and the
package manager's name for it), replies matched by `seq`, notices with
`seq` 0. `crates/andruna-ipc/README.md` lists the messages.

`clipboard` service (`IClipboard`), what each method sends:

| `IClipboard` | Call | Result |
| --- | --- | --- |
| `setPrimaryClip(clip, pkg, ...)` | ClipSet: label, MIME types, `EXTRA_IS_SENSITIVE`, items (text, HTML, URI; an image URI is read as the app with `ContentResolver.openInputStream` and sent as bytes with its type) | Done |
| `getPrimaryClip` | ClipGet | Clip or none (returns null) |
| `getPrimaryClipDescription` | ClipDescription | Clip without items |
| `hasPrimaryClip`, `hasClipboardText` | ClipHas | two booleans |
| `clearPrimaryClip` | ClipClear | Done |
| `addPrimaryClipChangedListener` / remove | ClipWatch on / off | Done; ClipChanged names the packages to call `dispatchPrimaryClipChanged` on |

An item URI under `content://org.andruna.clipboard/` is served by the
system server's provider for that authority with ClipOpen (a read-only
PNG handle). sysd decides the focus rule; the service does not repeat it.

Documents provider (authority `org.andruna.documents`, a
`DocumentsProvider` in the system server) and the picker activity
(replacing DocumentsUI for `ACTION_OPEN_DOCUMENT`,
`ACTION_CREATE_DOCUMENT`, `ACTION_OPEN_DOCUMENT_TREE`,
`ACTION_GET_CONTENT`):

| Framework | Call | Result |
| --- | --- | --- |
| picker activity, `onCreate` | DocPick: action, MIME types (`getType()` and `EXTRA_MIME_TYPES`), `EXTRA_ALLOW_MULTIPLE`, `EXTRA_TITLE`, `EXTRA_INITIAL_URI` | Docs: `setResult(RESULT_OK)` with the URI (or `ClipData` of URIs) and `FLAG_GRANT_READ_URI_PERMISSION | FLAG_GRANT_WRITE_URI_PERMISSION | FLAG_GRANT_PERSISTABLE_URI_PERMISSION`; empty: `RESULT_CANCELED`; NoDialogHost: `RESULT_CANCELED` and a log line |
| `openDocument(id, mode, signal)` | DocOpen: the document URI, the mode | Handle: adopt as a descriptor, return `ParcelFileDescriptor.adoptFd` |
| `queryDocument`, `queryRoots` (one root per tree grant is not needed: trees are opened by URI) | DocQuery | Docs: the `Document` columns |
| `queryChildDocuments` | DocChildren | Docs |
| `createDocument` | DocCreate | Docs (the new document id) |
| `deleteDocument` | DocDelete | Done |
| `takePersistableUriPermission`, `releasePersistableUriPermission` (activity manager's URI grants) | DocPersist | Done |
| `getPersistedUriPermissions` | DocPersisted | Grants |

Errors map to exceptions: Denied to `SecurityException`, NotFound to
`FileNotFoundException`, Invalid to `IllegalArgumentException`, Io to
`IOException`, Unsupported to `UnsupportedOperationException`.

## The Java side (java/services)

| Class | What it does |
| --- | --- |
| `Broker` | The channel: opened from `broker <handle>` on the control channel (`/dev/andruna-handle/<handle>`, ADR 0089); calls by any Binder thread, one writer, replies matched by `seq` on a reader thread, notices to a listener; error replies become the exceptions of the table below; `adopt` opens a reply's handle with the access of the caller's mode as a `ParcelFileDescriptor`; `caller` checks the claimed package against the packages sysd announced for the Binder caller's uid |
| `BrokerCodec` | The messages, written and read as `crates/andruna-ipc/src/broker.rs` does (plain Java) |
| `ClipboardService` | `clipboard`: setPrimaryClip, setPrimaryClipAsPackage, clearPrimaryClip, getPrimaryClip, getPrimaryClipDescription, hasPrimaryClip, hasClipboardText, add/removePrimaryClipChangedListener, getPrimaryClipSource (null), areClipboardAccessNotificationsEnabledForUser (false); a refused or failed call is an empty clipboard |
| `BrokerProvider` | `org.andruna.documents` and `org.andruna.clipboard` as `IContentProvider`s from the activity manager's `getContentProvider`: openFile, openAssetFile, openTypedAssetFile, getType (DocQuery), getTypeAsync, getStreamTypes, `call` createDocument and deleteDocument; `query` and the rest throw `UnsupportedOperationException` and are counted (no `CursorWindow` natives) |
| `Pickers` | `startActivity` with ACTION_OPEN_DOCUMENT, ACTION_GET_CONTENT, ACTION_CREATE_DOCUMENT, ACTION_OPEN_DOCUMENT_TREE: DocPick on a thread, then an `ActivityResultItem` to the calling activity (onPause, onActivityResult, onResume) |
| `UriGrantsManagerService` | `uri_grants`: takePersistableUriPermission and releasePersistableUriPermission (DocPersist, documents authority only; others `SecurityException` as Android answers without a grant), getUriPermissions (DocPersisted, for `getPersistedUriPermissions`) |
| `ActivityTaskManagerService.startActivity` | the pickers; other intents `START_INTENT_NOT_RESOLVED` (ActivityNotFoundException), counted |

sysd (`Supervisor::connect_broker`) makes the pipe pair when it starts
the system server, serves its end with the system server's process as
the peer handles are duplicated into, duplicates the other end into the
process and sends `broker <value>` before waiting for `ready`.
## Verification

| What | How | Result |
| --- | --- | --- |
| Clipboard formats with the real Windows clipboard | `cargo test -p andruna-sysd --test clipboard`: an app's Hebrew text and HTML read by PowerShell and Windows Forms in another process; Windows text, HTML (as browsers write it) and a bitmap read by the focused app; an app's image pasted by Windows Forms with its pixels; sensitive clips marked out of history; change notices from Windows copies; clearing | passes (on a user's PC only with `ANDRUNA_TEST_CLIPBOARD=1`, as it replaces what the user copied; needs an unlocked session; skipped while Windows shows the lock screen, failed with `ANDRUNA_REQUIRE_CLIPBOARD=1`) |
| Focus rule, listeners, fidelity of an app's clip | unit tests in `clipboard/mod.rs` (an in-memory clipboard in tests only) | passes |
| CF_HTML | unit tests in `clipboard/html.rs` | passes |
| Grants | `cargo test -p andruna-sysd --test documents`: open, write, truncate, append, other packages refused, persistence across sysd instances, uninstall, trees (children, create with ` (1)`, delete), a junction inside a tree and `..` refused, create mode, MIME filters, initial folder | passes |
| Broker channel | `cargo test -p andruna-sysd --test broker`: a real seqpacket pipe, a picker answered through the dialog queue, handles duplicated into the test process and read and written, a 300 KiB Hebrew clip in parts, notices | passes |
| Pipe | `tests/server.rs`: FinishPicker over the pipe, refused answers, PickResult | passes |
| Manager codec | `ui/tests`: golden payloads (`v1-dialogs.txt`) both ways, the pump's picker path with FakeSysd | passes |
| Windows file dialog | `ui/tests` `WindowsFileDialogTests`: open in Hebrew (title and button checked), a file typed and chosen; save with the default extension; cancellation | passes (needs an unlocked desktop) |
| Whole path | `ui/tests` `RealSysdPickerTests`: the real `andruna-sysd.exe --test-dialogs`, a picker requested on the pipe, shown by the pump as the Windows file dialog, chosen, granted, content URI returned | passes |
| Java codec | `python java/services/build.py --test` (host JDK; CI rust x64 job): the 25 golden parts of `crates/andruna-ipc/tests/golden/v1-broker.txt` (`cargo test -p andruna-ipc --test golden_broker` writes and checks them) decoded and written again byte for byte, a 100 000-letter Hebrew clip split into 4 parts and joined, interleaved parts, truncated and trailing bytes refused | passes |
| Handles in the system server | `cargo test -p andruna-lx --lib handles`: a file handle opened as `/dev/andruna-handle/<v>` read (Hebrew) and written, closed with its descriptor; a read-only open refuses writes; a seqpacket pipe end becomes a socket (messages both ways); a process handle refused (ENXIO), a bad name ENOENT | passes |
| The system server with sysd | `cargo test -p andruna-sysd --test clipboard_files` with the framework of farm run 46287055300 and andruna-services.jar staged (local, x64): the system server starts with `clipboard`, `uri_grants` and the providers registered (ready 583 / 669 ms), sysd's log shows `broker_channel` and the system server's `@andruna broker connected` (`broker_connected`) | passes; the app then ends in `bindApplication` (`Canvas.nSetCompatibilityVersion`: no graphics natives without the hwui stage, and with another branch's hwui stage HWUI's registration aborts), so the app-level steps are not reached |
| Java services compile | `python java/services/build.py` against the farm's `framework-classes.jar` (javac, d8) | passes |
| From an app | `cargo test -p andruna-sysd --test clipboard_files`: `clipfiles.apk` installs (`clipfiles_apk_installs`); the end-to-end test (copy and paste Hebrew through ClipboardManager, ACTION_OPEN_DOCUMENT answered through the dialog queue, the document read through the ContentResolver) needs the framework to reach onResume | install passes; end to end not run yet (skipped: the framework is not staged here, and activities do not reach onResume on the framework build yet, docs/plan/phase2/headless-activity.md) |
| Screenshots | `ANDRUNA_SCREENSHOTS=<dir> dotnet test --filter WindowsFileDialogTests.Screenshots`: open, save and folder pickers in Hebrew and English | taken (`scratch/p4-clipboard-files/screenshots`, not committed) |

The dialog's own controls follow the Windows display language; the
title, the button, the file name label and the filter name follow
Andruna's language. On a Hebrew Windows the dialog is mirrored by
Windows itself.

## Not done

- The end-to-end run from an app (above): it waits for activities to
  reach onResume on the framework build.
- Images an app copies are sent as their URI; reading them as the app
  (its `ContentResolver`) needs a context of the caller in the system
  server.
- Document queries (`query`, so `DocumentFile` names and sizes) need the
  `CursorWindow` natives; `queryRoots` and `queryChildDocuments` with them.
- "Pasted from" notice (Android 12), the IME exception to the focus
  rule, RTF, Explorer file lists on the clipboard.
- MediaStore, `ACTION_GET_CONTENT` with read-only grants, rename and
  move of documents, Windows privacy settings for files.