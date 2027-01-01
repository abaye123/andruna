# Quality debt to revisit after the preview

Shortcuts taken to reach the first public preview faster. Each entry says
what was simplified, why, and what the proper solution is. Agents add an
entry whenever they choose speed over the better design; the maintainer
reviews this list after the preview ships.

Format: **Area** - what was done; the proper fix; where (branch, commit, ADR).

## Runtime and framework

- **A picture of an image only from the legacy camera API** - the legacy
  `Camera.takePicture` tells sysd a picture comes
  (`andruna_camera_picture`), so with an image in place of a camera each
  picture after the first asks for an image again (ADR 0175, amendment of
  2026-12-18). Camera2 and CameraX still captures do not tell it: they
  keep the image of the answer until the camera is closed. Proper: call
  it from the Camera2 natives for a request with a JPEG output
  (`aosp/guest/jni/camera2_device.cpp`). (crates/andruna-media/src/camera_remote.rs,
  branch fix/gesher-checks)

- **GATT connect by a stored address: the other address type after a
  fixed wait** - a connection whose device object Windows made but that
  has not come up after 10 seconds is made again with the other address
  type; the system server waits 30 seconds in all. Proper: know the type
  (from a scan result or the paired device's record) and use it, trying
  both only when it is unknown. (crates/andruna-bluetooth/src/service.rs
  `OTHER_TYPE_AFTER`, branch fix/gesher-checks)

- **`fallocate` in its plain form only** - holes, zeroed or moved ranges
  and space past the end of a file (`FALLOC_FL_*`) are `EOPNOTSUPP`, as on
  a file system without them. Proper: `FSCTL_SET_ZERO_DATA` on a sparse
  file for the first two. (crates/andruna-lx/src/fs/data.rs)

- **A pipe with a name works within one process** - `mkfifo` makes the
  file, and what this process opens by the name is one pipe; another
  process of the app that opens it gets a pipe of its own, so the two do
  not hear each other. A descriptor that is open for both directions
  cannot be passed to another process. Proper: the pipe's data and counts
  in a named section, given up when a process ends.
  (crates/andruna-lx/src/fs/fifo.rs)

- **`sync` and `syncfs` flush this process's open files** - what the app
  wrote and closed is left to Windows' cache, which writes it by itself;
  a whole volume is flushed for administrators only. Proper: a flush by
  sysd of the app's files written since the last one.
  (crates/andruna-lx/src/fs/data.rs)

- **Boot image bounds not measured** - the boot image step runs dex2oat
  in a job with a 4 GiB memory limit, at most 4 compiler threads, 1 GiB
  of output and 10 minutes; none of these numbers is measured against
  dex2oat's real peak, and the child is put into the job a few
  milliseconds after it starts (std's `Command` cannot start it
  suspended). Proper: measure the peak committed memory (now in
  `sysd.log`, `peak_memory_mib`) on x64 and arm64 and set the limits
  from it; start andruna-app suspended inside the job. (crates/andruna-sysd/src/runtime.rs,
  crates/andruna-app/src/lib.rs `DEX2OAT_MAX_THREADS`, branch
  fix/installer-disk-use, ADR 0221)

- **Child processes: what reaches the program** - `execve` after `vfork`
  passes files, directories, devices, standard streams and lx pipes to the
  new process; sockets, eventfds, epoll, binder and memfds are closed in
  it. An lx pipe becomes a Windows pipe with a copy thread in the parent,
  so a child's writes complete once the copy thread has taken them (the
  pipe holds more than 64 KiB) and two descriptors of one pipe in the
  child share one Windows pipe end. Proper: passing sockets as duplicated
  Winsock sockets and other objects by their kind; lx pipes as Windows
  pipes from the start when a child may inherit them.
  (crates/andruna-lx/src/child/spawn.rs, ADR 0225)

- **Child processes: signals and wait** - a signal sent to a child takes
  its default action (TerminateProcess with the signal's exit code,
  NtSuspendProcess, NtResumeProcess) whatever handler the program set;
  `wait4`/`waitid` never report stops or continues; a child's `rusage`
  has CPU times only. A `vfork` child sees a provisional pid for itself
  until `execve` (the program's process does not exist yet), and raw
  `syscall` instructions in a `vfork` child (app code, ADR 0213) are not
  supported: only bionic's stubs resume the parent. Proper: signals
  delivered into the child's lx over a channel from the parent; stop
  reports from a suspended-process watch; the program's process created
  at `vfork` time when the pid matters.
  (crates/andruna-lx/src/child, crates/andruna-linker/src/vfork.rs,
  ADR 0225)

- **Raw `syscall` instructions in memory of no object** - only the first
  64 MiB of one `mprotect` are looked at, without a word about the rest; a
  thread that already runs in the code may reach an instruction before it is
  replaced; records of memory that was unmapped stay until an object is
  unloaded at the same place, and those of an unloaded library go with it
  though a copy of its code may still run. Proper: the scan before the pages
  become executable, records dropped at `munmap`, the bytes of known sites
  kept apart from where they were. (crates/andruna-linker/src/rawsys.rs,
  ADR 0213)

- **A program that replaces itself keeps its process** - `execve` of a
  program's own process (`env`, `nice`) starts the new program in a
  process of its own and waits for it: the program's pid is not the one
  its parent knows, and a stop or a signal its handler should see does not
  reach it (being ended does). A process with several threads, and an
  app's own, gets `ENOSYS`. Proper: the loader starting over in the same
  process, or the pid of the first process kept for the second.
  (crates/andruna-lx/src/child/replace.rs, ADR 0225)

- **Commands of `/system/bin` that are missing** - toybox is all there
  is besides `getprop` and the shell: Android's own programs (`am`, `pm`,
  `input`, `settings`, `logcat`, `dumpsys`, `ping`, `screencap` and more)
  fail with `ENOENT`, and so do toybox's six commands for SELinux.
  Commands that read what lx does not have (`/proc` of other processes,
  `/sys`) show only what is there. Proper: `am`, `pm`, `input`, `settings`
  and `cmd` as clients of the system server under the app's identity,
  `logcat` on the app's own log.
  (aosp/guest/system_bin, ADR 0276)

- **A subshell is a new process, not a copy** - mksh gives a new shell its
  state through a pipe (patches/external/mksh), where it would fork. What
  differs: each subshell costs a process start; the coprocess's output
  (`read -p`) cannot be read in a subshell, only its input written; the job
  list (`jobs`, `kill %1`) and the history are not passed; `$!` of a
  pipeline in the background is the shell that runs it, not its last
  command, and `$!` of a command whose words run or calculate something is a
  subshell's (which the program then replaces, so `kill $!` still ends it); a
  trap that the subshell sets is not run by a signal from outside (signals
  to a child take their default action, see above), and `kill $$` in a
  subshell finds no such process (a child can signal its own children
  only). Two children joined by a pipe lose what is still to be written
  when the process between them is ended. Proper: pipes that are Windows
  pipes from the start when a child may inherit them (no pump), and
  signals between the processes of one family; both are also in the
  entries on child processes above. (patches/external/mksh,
  crates/andruna-lx/src/child, ADR 0226)

- **`/system/lib64` lists one directory** - the search mount of ADR 0219
  resolves each name through every linker search directory, but
  `getdents` on `/system/lib64` lists only the first (the system root's
  `lib64`); the ART root's and the GLES libraries are found by name, not
  listed. Proper: a merged listing for search mounts in lx's directory
  reader. (crates/andruna-lx/src/fs/mount.rs, ADR 0219)

- **Boot image fixup without libart at a fixed address** - sysd writes
  the ArtMethods' final `data_` (code item pointers into the `.vdex` files
  it places in the view) and, on x86_64, the oat file's
  quick-to-interpreter bridge trampoline in place of the nterp
  trampoline; the nterp entry point itself cannot be written ahead,
  because libart has no fixed address (ADR 0171's file views do not give
  it one). On arm64
  the oat file's nterp trampoline stays as the entry point, so the
  nterp-to-nterp fast call is lost; its cost is not measured. sysd finds
  that libart accepts a fixed-up view by a text in libart
  (`andruna-boot-image-fixup-v1`, ART patch 0007) and keys the view file
  on libart's size and time, not on a checksum of the ART build. A `.vdex`
  file that lx cannot place where the view has it (its pages taken by an
  earlier mapping, or a written one) makes ART read the code item offsets
  from the image file (its ArtMethods section, once per image) and write
  every `data_`. lx knows that an unmapped copy-on-write run was never
  written only from Windows still reporting its pages as copy-on-write,
  and only for runs it did not re-protect. Proper: libart at a fixed address
  and the nterp entry point in the view; the ART build's checksum in the
  view file's name. (crates/andruna-sysd/src/apps/artfix.rs,
  patches/art/0007-boot-image-fixup-writes-only-changes.patch,
  mem/boot-image-clean-pages, ADR 0173)

- **UI limits on the package job** - with `window_owner = "app"` each
  app process runs in a job of its package, but the job has no
  `JOB_OBJECT_UILIMIT_*` at all (`UI_LIMITS = 0`, `CLIPBOARD_LIMITS_ON =
  false`): WebView2's browser, renderer and GPU processes inherit the
  app's job, and the renderer fails to launch under any UI limit
  (`launchFailed`, exit code `0x12`, every one of `GLOBALATOMS`,
  `SYSTEMPARAMETERS`, `DESKTOP`, `DISPLAYSETTINGS`, `EXITWINDOWS` alone,
  CI run 47563877502). What they would close: a global atom table of the
  app's own (`GLOBALATOMS`), depth behind the AppContainer for system
  parameters, desktops and display settings, logging off and shutting
  down (`EXITWINDOWS`), and with the clipboard limits a direct clipboard
  that bypasses sysd's broker. The job still gives kill on close, the
  watcher's process list and per-package accounting. Proper: WebView2's
  browser in a helper process in the same AppContainer, in a job without
  UI limits, and the app's own process in a job with them (together with
  T9, andruna-queue#7). (crates/andruna-sysd/src/hardening/job.rs,
  aow/t10-hardening, ADR 0172)

- **App-owned window hardening** - the window watcher and the indicators
  start once, with the first app-owned window's process, and are not
  retried when they fail to start (the window then has no sysd
  indicator, logged as `app_window_hardening_failed`). The posted input
  guard accepts a key up without a source while the key is up, and a
  character right after a real key down, whoever posted it. Proper:
  retry the watcher; for the guard, a source check for every key
  message once Windows reports one reliably for keys (measure on a
  desktop first). (crates/andruna-sysd/src/hardening,
  crates/andruna-compositor/src/sys/input_guard.rs, aow/t10-hardening,
  ADR 0172)

- **App-owned main surface and task window by convention** - sysd names
  an app-owned window's main surface 1 to the window service without
  asking the app (`APP_MAIN_SURFACE`); the app's compositor gives its
  first surface id 1 (surface ids now have their own count) and
  `WindowHost::open` fails when it does not. Until the app reports its
  task window, the window watcher takes a window of the class
  `Andruna.Window` (the app's word) for it, for up to 30 seconds, and
  does not log it. Proper: the app reports its main surface id with
  `FromApp::Created` (a window protocol change), and the watcher learns
  the task window's handle before the window is shown (the app reports
  it before `ShowWindow`). (crates/andruna-app/src/window_host.rs,
  crates/andruna-sysd/src/hardening/watcher.rs, aow/main-surface,
  andruna-queue#14, ADR 0172)

- **App-owned windows: InputChannels** - with `window_owner=app` the app
  creates the main and child InputChannels in its own compositor
  (`andruna_app::window_input`), and sysd asks for them on the window
  channel and takes the app's ends out of its process
  (`andruna_sysd::wm::app_input`). The driver's replies go to their
  requests (T8); IME events and keyboard layouts go to sysd's IME broker
  (T6). Left: sysd opens the app process by its id for each channel
  instead of keeping the handle the supervisor holds, and waits up to 5 s
  for the app's answer on the window service's thread. Proper: the app
  process's handle kept with the app-owned window when the supervisor
  attaches it. (crates/andruna-sysd/src/wm/app_input.rs, wm/mod.rs,
  aow/t5-input-channels, ADR 0172)
- **App-owned windows: the app sweep's smoke input** - the interact stage
  of `cargo xtask app-sweep` looks for the task window among sysd's
  windows and types with posted `WM_CHAR` (`task_window`, `input_smoke`,
  `post_chars`). With `window_owner=app` the window is the app process's,
  and it drops posted characters by design (the input guard), so the
  stage says nothing about typing there. Proper: the background driver's
  focus, tap, keys and text, as `crates/andruna-sysd/tests/common/
  keyboard.rs` does. (xtask/src/app_sweep.rs, ADR 0164, ADR 0172)
- **App-owned windows: only task windows** - the broker keeps one
  checked window handle per task window; the dialogs and WebView hosts an
  app creates are not reported, so sysd's list of an app's windows (for
  toasts, focus and the window watcher) has only the task window.
  Proper: a `Created` per top-level window in the protocol and a bounded
  list per app in the broker. (crates/andruna-sysd/src/wm/broker.rs,
  aow/t4-sysd-broker, ADR 0172)
- **App-owned windows: message filter not applied** -
  `WindowManager::accept_app_message` lets an app's window send a
  registered message to a sysd window (`ChangeWindowMessageFilterEx`, S9
  part D item 9), but no sysd window calls it yet, since no message from
  the app's window to sysd is defined. Proper: call it for each registered
  message when one is added, on the window that receives it.
  (crates/andruna-sysd/src/wm/mod.rs, aow/t4-sysd-broker)
- **App-owned windows: settings by polling** - the broker's thread reads
  the window settings file's time every 500 ms while an app-owned window
  is open, as sysd's compositor thread does for its own windows. Proper:
  a directory change notification on `system\` shared by both.
  (crates/andruna-sysd/src/wm/mod.rs, aow/t4-sysd-broker)
- **App-owned windows: the splash is sysd's window** - with
  `window_owner=app`, a launch without the launcher's starting window
  (from the manager, a notification, a jump list entry, or the launcher
  while sysd runs) shows the splash in a window of sysd's compositor,
  which the app's window replaces as its starting window. sysd's
  compositor (about 21 MiB private) so starts for every such launch and
  the splash runs at medium integrity. Proper: the launcher's starting
  window for every launch, or an early window in andruna-app (ADR 0172,
  consequences), chosen by measuring which is on screen sooner.
  (crates/andruna-sysd/src/wm/starting.rs, aow/t7-start-focus, ADR 0172)

- **App-owned window: the editor's uid is the last caller of startInput** -
  sysd and andruna_inputd give IME text of an app-owned window only to
  the input connection whose `startInputOrWindowGainedFocus` came from
  the window's uid. andruna_inputd does not check that the caller's
  window token is the focused window of the guest's window manager, so
  a background process of the same uid could take the connection.
  Proper: andruna_inputd accepts a connection only for the window the
  window manager reports focused (the guest's focus lines). (aosp/guest/
  input/inputd/inputd.cpp, crates/andruna-sysd/src/ime, aow/t6-ime, ADR
  0172)
- **sysd-owned windows: mode changes for receivers that did not ask** -
  with `window_owner=sysd` a display event connection is opened without
  the receiver's registration, so a window that moves to a monitor with
  another refresh rate sends a mode change also to libgui's AChoreographer,
  which aborts the process. Connections of app-owned windows carry the
  registration. Fix: pass the flags in the open message, or drop the path
  with `window_owner=sysd` (crates/andruna-compositor/src/compositor.rs,
  crates/andruna-app/src/display.rs).
- **App-owned window: one key character map for all apps** - sysd keeps
  a single overlay in andruna_inputd and rewrites it for the layout of
  the window that has the focus (on `KeyboardLayout`, on focus and on its
  first IME text), as for its own task windows. A background app's key
  events read with the focused window's map. Proper: a map per display
  or per window in andruna_inputd. (crates/andruna-sysd/src/ime/broker.rs,
  aow/t6-ime, ADR 0172)

- **Windows Hello: which factor verified the user** - a prompt for a
  biometric only shows Windows Hello's dialog, which always offers the
  PIN too, and its result does not say which factor was used; the app is
  told a biometric. Verification times are kept in sysd's memory only,
  and the prompt's negative button and `BiometricManager.Strings` labels
  are not served. Proper: Windows' biometric framework (WinBio) for
  biometric-only prompts with Andruna's own dialog, which could also
  offer `BIOMETRIC_STRONG` with keys bound to the enrolled templates.
  (crates/andruna-sysd/src/hello.rs, java/services AuthService,
  p6-windows-hello, ADR 0169)

- **Windows Hello: removal of the PIN noticed when asked** - keys bound
  to the user are invalidated when sysd next asks Windows Hello's state
  (an app's `canAuthenticate`, a key generation, `isDeviceSecure`) and
  finds the PIN gone, not at the moment the user removes it; a PIN
  removed and set up again while no app asked leaves the keys valid.
  Proper: watch Windows Hello's credential changes (the Passport
  container's change notification, or the user's NGC key container) and
  invalidate at the change. (crates/andruna-sysd/src/hello.rs,
  hello/gaps, ADR 0169 amendment)

- **Credential confirmation without the app's theme** -
  `createConfirmDeviceCredentialIntent` shows Windows Hello's dialog over
  the app's window; there is no confirmation activity, so an app that
  waits for its own activity to stop (onStop) before the result does not
  see it (the activity is paused, as under a dialog). Proper: a
  translucent confirmation activity in the app's task. (java/services
  ConfirmCredential, hello/gaps, ADR 0169 amendment)

- **Passkeys: asset links in memory, no `include`** - sysd keeps a
  relying party's Digital Asset Links answer for an hour in memory only
  (fetched again after a restart) and does not follow statements that
  `include` another file, so a relying party that publishes its app
  statement only through an include gets `SecurityError`. Proper: follow
  includes (bounded depth and count, HTTPS only) and keep answers in
  sysd's data with their HTTP caching headers. (crates/andruna-sysd/src/passkey.rs,
  hello/passkeys, ADR 0177)

- **Passkeys: Windows may keep its dialog after a cancel** - on Windows
  build 26300 `WebAuthNCancelCurrentOperation` returns success and the
  request goes on, also when it is repeated for minutes. The app is
  answered 2 seconds after its cancel; the dialog stays until the user
  closes it or it times out, and until then other passkey requests are
  refused. Proper: end the request when Windows does, or run it in a
  process of its own that can be ended. (crates/andruna-sysd/src/passkey.rs,
  ADR 0177)

- **Credential Manager: no conditional UI, only microG as a provider** -
  Passkeys go through Windows' dialog and other credentials through the
  provider services that are there by default, which is microG's (ADR
  0282). `prepareGetCredential` lists nothing, `getCandidateCredentials`
  (autofill of passkeys in text fields) is missing, only passkeys can be
  created, providers the user would enable (password managers) are not
  asked, a provider's actions, locked entries and remote entries are not
  shown, and providers do not hear of `clearCredentialState`. When an app
  cancels a request while the chooser is open, the chooser stays until the
  user closes it (its answer is ignored). Proper: a setting for enabled
  providers and a selector that shows all of an answer, and the conditional
  UI on Windows' WebAuthn API version 7+. (java/services
  CredentialManagerService, CredentialSession, hello/passkeys, ADR 0177)

- **A sign-in that starts inside an app uses microG's own web page** -
  Without an account, "Sign in with Google" opens microG's login activity.
  It keeps its cookies in the web profile of microG's app, not in the one
  that is thrown away after each sign-in from the management app (ADR
  0180). Proper: send that activity to sysd's sign-in. (java/services
  CredentialSession, ADR 0282)

- **Thread stacks and I/O on lazily committed memory** - Windows writes
  a fault's exception record onto the faulting thread's stack and cannot
  commit a page for it, so the mapping a thread's stack or a signal stack
  lies in is committed in full when the thread starts (`clone`) or the
  stack is set (`sigaltstack`); a guest that switches its stack to lazy
  memory by itself can end the process on its first fault there. Windows
  I/O fails on reserved pages, so lx commits every guest I/O buffer
  first (`UserBuf`), the whole buffer even when the I/O uses less of it,
  and a buffer it cannot commit fails with `EFAULT` where Linux would
  kill the process for lack of memory. Proper: commit stacks on demand
  with a guard page Windows handles (stack bounds in the TEB), and
  commit I/O buffers only for the bytes transferred. (crates/andruna-lx/src/mem/lazy.rs,
  p6-lx-lazy-commit, ADR 0143)
- **Native stack overflows that still end the process silently** - the
  guard below a thread's stack gives Windows room to raise the exception
  (ADR 0232), but not in these cases: a stack the guest switches to by
  itself (coroutines, `swapcontext`), whose guard nobody arms; a stack
  without a `PROT_NONE` guard below it; a frame that reaches so far into
  the guard that the context record does not fit under it (about 2.6 KiB
  with AVX, more than 11.7 KiB with AMX, of bionic's 16 KiB); rarely, a
  guard in several Windows allocations in which the guest left data
  (`join_guard` does not move it). Windows I/O
  on a buffer in the guard also opens the page it touches until the guard
  is armed again. Proper: arm the guard of the stack a thread is found on
  at its system calls, and a larger guard where the processor has AMX.
  (crates/andruna-lx/src/stack.rs, ADR 0232)
- **Public API classes not built** - the framework build fails when a
  public SDK class is missing from the boot class path
  (`aosp/framework/api_check.py`), except the classes listed in
  `aosp/framework/api-absent.txt`: the AdServices, SDK sandbox and
  on-device personalization modules and Cronet's `android.net.http`
  (HttpEngine). Modules compiled with all their public classes but
  without their service (role, appsearch, health connect, device lock,
  profiling, UWB, ranging, VCN) answer null from `getSystemService`.
  librtp_jni is not built: AudioStream and AudioGroup
  throw as on a device without RTP support (the `rewrite` entries of
  `sources.toml`). The public members that are not built are listed with
  the reason in `aosp/framework/api-stubbed.txt` (the build fails on any
  other one): SipProfile's, whose address parser (external/nist-sip,
  javax.sip) has no license for those files. Proper: build librtp_jni,
  and those modules (Cronet's natives included); a SIP address parser
  with a clear license.
  org.apache.http.legacy is the only shared library, and its rule (declared
  by `<uses-library>`, or a target SDK below 28) is written twice: in
  java/services `Packages`/`SharedLibraries` (the app's
  `sharedLibraryFiles` and builtin `SharedLibraryInfo`) and in andruna-pkg
  `compile::shared_library_jars` (dex2oat's class loader context). There
  is no `getSharedLibraries` answer. Proper: one platform library list
  (as Android's /etc/permissions entries) that both read, and the
  package manager's shared library queries. (fix-framework-public-classes,
  p6-http-legacy)

- **Typed order of keys and committed text** - committed text is
  acknowledged by a `getTextBeforeCursor` probe on the editor's
  connection. An editor that does not answer holds the key events typed
  after the text for up to 1 s, and compositions (`setComposingText`)
  are not ordered with keys. Proper: one ordered input path for keys and
  text, as Android's input method sends keys through the same connection
  it commits on, or an acknowledged path for compositions too.
  (fix-input-ordering, docs/plan/phase3/input-framework.md)

- **Class loader namespaces** - libnativeloader's host variant with
  Andruna's namespaces (`nativeloader_andruna.cpp`): the class loader's
  `uses-native-library` libraries (sonameList) are not linked and the public
  library list is a constant (Android reads public.libraries.txt and the
  partitions' lists). No partition of Andruna's has public libraries of its
  own, so there is nothing to link today. Proper: build
  the target variant's library_namespaces against an Andruna linker
  configuration and link the uses-native-library libraries. (p5-native-libs,
  ADR 0112; ClassLoaderFactory makes the namespace since ADR 0198)
- **Code in splits is not compiled at install** - dex2oat compiles
  `base.apk` only. The dex files of feature splits, which the class loader
  takes since the system server parses splits, run in the interpreter and
  the JIT. Proper: compile each split with code too, its class loader
  context the base and the splits before it, as Android's dexopt does.
  (`crates/andruna-pkg/src/compile.rs`, fix/native-lib-lookup, ADR 0112)
- **Icon and labels from the base APK only** - the installer reads the
  app's icon and label resources from `base.apk`; an icon that is only in
  a density split gives "no icon" and the Andruna logo. Proper: resolve
  them over the base and its splits. (`crates/andruna-pkg/src/store.rs`,
  `presentation`, fix/native-lib-lookup)
- **Default namespace global group** - in the default namespace every
  library the executable needs stays in the global group (Andruna's
  earlier behavior); bionic's global group is the executable, its
  `LD_PRELOAD` and `DF_1_GLOBAL` libraries. Application namespaces follow
  bionic. Measured on a framework process (2026-12-11): under bionic's rule
  libopenjdk.so and libraries opened after it would bind to the copies of
  libbase and zlib that are linked statically into them and exported, which
  Android's are not, and libbase's logger and aborter would exist twice.
  Proper: hide the symbols of statically linked libraries in the art
  stage's shared objects, then bionic's rule in the default namespace too.
  (p5-native-libs, ADR 0112)
- **An app library's local group holds too much** - it is the whole
  dependency tree; bionic's ends at the direct dependencies in other
  namespaces, so what a system library needs is not searched. An app
  library that uses a symbol without needing its library links here and
  fails on Android; where a system library's own dependency exports a name
  that a later library of the app exports too, the wrong one is bound.
  Proper: bionic's `is_accessible` rule in `Linker::local_group`, for
  relocations and `dlsym`. (`crates/andruna-linker/src/linker.rs`, ADR 0112)
- **libandroid coverage** - absent from libandroid.so (an app that needs one
  fails to load): AInputTransferToken and AInputReceiver, ADisplayLuts,
  ANativeService, ANpuManager, and the system's own AActivityManager and
  ADynamicInstrumentationManager (the list that
  crates/andruna-linker/tests/ndk_symbols.rs checks). Socket tags answer
  ENOSYS.
  AStorageManager needs a "mount" service with OBB support; without it
  `AStorageManager_new` gives null. AChoreographer and ASurfaceTexture are
  libnativedisplay's exports found through libandroid (p5-native-graphics,
  ADR 0121), which needs libnativewindow.so and libnativedisplay.so through
  link-only placeholders instead of holding them; the system fonts are in
  libhwui.so with minikin, and found the same way. Proper: the rest of
  libandroid on the hwui stage's libraries
  (one stage with the framework's natives), libnativewindow and
  libnativedisplay folded in as on Android. (p5-native-libs, ADR 0113,
  ADR 0198)
- **ASurfaceControl and AImageDecoder in libandruna_view.so** - both are
  implemented in the hwui stage's libandruna_view.so (the stage with
  libgui's, HWUI's and Skia's headers) and libandroid.so and
  libjnigraphics.so forward each function there by name
  (aosp/guest/jni/view_forward.h); the decoder's asset stream calls
  libandroid's AAsset_* the same way back (asset_forward.cpp). Proper:
  libandroid and libjnigraphics built in one stage with the graphics
  libraries (needs build_guest.py's HWUI_LIBRARIES, in the sysroot stage's
  key, so it waits for the next change there). (p5-surface-control, ADR
  0121)
- **ASurfaceTransaction buffers through the CPU** - `setBuffer` copies the
  AHardwareBuffer into the child surface's window with ANativeWindow_lock
  when the transaction is applied (one copy per frame, RGBA_8888,
  RGBX_8888 and RGB_565 only); color layers, buffer transforms and HDR
  metadata are not shown. Proper: the compositor shows the buffer's
  Direct3D texture (ADR 0072) in the child surface's visual without a
  copy, with release fences, and color layers as solid visuals.
  (p5-surface-control, ADR 0121)
- **Sensors** (ADR 0167) - the guest natives talk to `sensorservice`
  through a hand-written client (aosp/guest/jni/sensor_client.cpp)
  instead of AOSP's libsensor; sensor ranges and resolutions are typical
  PC values, not the device's (Windows' sensor API does not report them);
  the system server polls process states every 500 ms to pause a
  background app's sensors. Proper: build libsensor once its libpermission,
  virtual device AIDL and aconfig dependencies are built; read ranges from
  the sensor driver's properties (`Windows.Devices.Sensors` custom
  properties or the HID descriptor); an activity manager callback on
  process state changes. (p6-sensors)
- **Redundant OES forwarders in libandruna_view.so** -
  aosp/guest/view/opengl_es1.cpp defines the OES_fixed_point,
  OES_single_precision and OES_blend_* names (hidden) for the framework's
  GL natives; libGLESv1_CM.so exports them itself since fix-gles1-exports.
  Proper: drop them from opengl_es1.cpp (keeping the *Bounds functions)
  with the next change of the hwui stage, which rebuilds it anyway.
  (fix-sweep-stale-runtime)
- **Missing public libraries** - libneuralnetworks, libOpenMAXAL and
  libwebviewchromium_plat_support are not shipped (libRS is, since ADR 0222;
  see "RenderScript's limits"); an app that needs one fails to load with
  "library not found". libamidi.so refuses every call, since there is no
  MIDI service, and libcamera2ndk.so lists no camera, since the PC's have
  hardware level LEGACY: an app whose only camera code is native finds none.
  libjnigraphics.so is built in the framework stage
  against libhwui.so by soname through a link-only placeholder, with
  AImageDecoder forwarded to libandruna_view.so (p5-native-graphics,
  p5-surface-control, ADR 0121). Proper: libjnigraphics in the hwui stage
  (see the entry above); libcamera2ndk's devices, requests and sessions on
  the in-process camera device of ADR 0156, and the list with them; MIDI on
  Windows' MIDI API. libstdc++.so needs libc++.so.1 (the guest
  link default); bionic's needs only libc. (p5-native-libs, ADR 0112,
  ADR 0113, ADR 0198)
- **RenderScript's limits** - RenderScript runs on the CPU reference
  driver without a script compiler: bcc, libbcinfo and LLVM are not built,
  so creating a ScriptC (a user `.rs` kernel) fails with RenderScript's
  error (patches/frameworks/rs 0003), and a ScriptGroup with a user kernel
  cannot be made. ScriptIntrinsicBLAS is not created (external/cblas and
  gemmlowp are not built; aosp/guest/renderscript/rs_blas_unavailable.cpp).
  `USAGE_IO_INPUT` allocations and RenderScriptGL are built but not
  verified. The libraries link the gles and hwui stages' libraries through
  link-only placeholders, without --no-undefined. Proper: build libbcc and
  libbcinfo with LLVM (or compile scripts on the host at install), build
  libblas and gemmlowp, test IO allocations with the camera, and build
  RenderScript in a stage that has the GLES and window libraries.
  (feature/renderscript-and-abilist, ADR 0222)
- **libmediandk's limits** - the codec's state machine is written twice,
  for Java (`aosp/guest/jni/media_codec.cpp`) and for the NDK
  (`aosp/guest/media/mediandk_codec.cpp`). `releaseOutputBufferAtTime` draws
  at once, every seek mode goes to the sync sample
  before, and the cached duration is unknown. No DRM or crypto. Proper: one
  codec core for both. (ADR 0198)
- **MediaMetadataRetriever's pictures** - every picture makes a decoder and
  decodes from the sync sample before it, and one by index also reads the
  times of all samples first, so an app that takes many in a row waits for
  the same work again. Without a time, the first sync sample is taken, not
  the one a file marks as its thumbnail (Android's extractors choose the
  largest of the first ones). Pixels that are not square stay so, pictures of
  10 bits come out as 8, and HEIF images, the capture frame rate, the
  languages of subtitles and XMP are not given. Proper: keep the decoder and
  the sample times between calls, and a reader for HEIF. (ADR 0277)
- **Libraries loaded at a reserved address are copied** - Windows maps files
  at 64 KiB steps, so a library that android_dlopen_ext loads into a caller's
  reservation is mostly read into private memory instead of mapped, and its
  RELRO pages are shared with other processes only where they line up. The
  cost for a large library was not measured. libart's forced loads of oat
  files into its reservation are refused for this reason, and ART maps them
  itself. Proper: reserve with placeholders the linker can split and map
  into, as it does for its own loads. (crates/andruna-linker/src/ext.rs,
  image.rs, dl.rs, ADR 0198)

- **Synthetic input for test instances** - the app sweep's `InjectTouch`
  and `DumpViews` requests are answered only by a sysd started with
  `--root`, and `DumpViews` lists the views of ViewDebug's dump, read
  through a file in `/data/system`. Proper: an instrumentation-grade test
  channel (accessibility tree or UiAutomation) with its own permission,
  shared by the sweep and the end-to-end tests. (p3-app-scripts)
- **Trusted roots and compat overrides** - apps get Windows' trusted roots
  as written when sysd started its first app (a root added later reaches
  apps after sysd restarts); CA certificates added inside Android
  (KeyChain) and per-app compatibility change overrides (`platform_compat`)
  are not supported. Proper: refresh the store when Windows' root store
  changes (a registry or store change notification); implement KeyChain's
  user store and `platform_compat`. (ADR 0127)

- **Connectivity** - apps follow Windows' network as it changes
  (ADR 0188), but only the network Windows uses, with the one that carries
  a VPN, is theirs: a request for another connected adapter (Wi-Fi beside
  a cable) is not satisfied, and sockets and DNS queries cannot be bound to
  one network. Callbacks by PendingIntent and `onLosing` are missing. Proper:
  per-network sockets in andruna-lx (`IP_UNICAST_IF`), then every connected
  adapter as a network.
  (crates/andruna-sysd/src/network, ConnectivityService)
- **Wi-Fi gaps** (ADR 0267) - `WifiStateChangedListener`, the local-only
  connection failure and suggestion status listeners are never told; an
  app's own `registerNetworkCallback` does not hear the network joined for
  it, only its request does; preferred channels of a specifier are not
  used; suggestions are forgotten when the system server ends, and Android's
  priorities among them are not followed; no enterprise, Passpoint or WEP
  networks; Windows' own list of known networks keeps a joined network's
  name; and `android.hardware.wifi` keeps its value from the system server's
  start (the features cache of app processes is written once). Proper:
  the listeners from sysd's events, the app's network in NetworkCallbacks as
  one more network of that package, suggestions in the system server's
  data; the feature needs a system server restart, as a reboot on Android.
  (WifiService, WifiNetworks, ConnectivityService)
- **Raw DNS queries are answered from Windows' parsed records** (ADR 0065) -
  a TXT string is cut at a NUL byte; RRSIG, DNSKEY, NSEC, NSEC3, NULL and a
  few more types are answered "not implemented"; the thread of a canceled
  query waits for Windows (at most 256 queries at a time); Windows answers
  a cached "no such name" as a timeout, so such a query goes to the server
  again. Proper: `DnsQueryRaw` with `DnsCancelQueryRaw` where Windows has
  them, this way elsewhere. (crates/andruna-lx/src/sys/dns.rs)
- **Network service discovery is limited by Windows' DNS-SD API**
  (ADR 0212) - advertising a subtype, a custom host name or addresses, a
  public key or a binary attribute value fails with
  `FAILURE_INTERNAL_ERROR`; a resolve gives one IPv4 and one IPv6 address
  (on a PC with Hyper-V possibly the virtual switch's); an attribute
  `key=` reads back as `key` (null); a name with a dot is withdrawn
  without a goodbye, so others see it lost only when its record expires;
  lost services are known only from goodbyes and expired records (a
  5 s sweep); `onServiceUpdated` comes once per found answer, not for
  later TXT or address changes. Proper: an mDNS responder of Andruna's
  own in sysd, which also lifts the rest, if the maintainer accepts a
  second responder on 5353. (crates/andruna-nsd, NsdService)
- **No Wi-Fi Direct** - `getSystemService(WIFI_P2P_SERVICE)` is null and
  the feature is not declared, as on an Android device without it; most
  phones have it, so an app may use the manager without a check and end.
  No app of the sweep ended on it. Proper: a `wifip2p` service that answers
  "P2P unsupported" over its Messenger, or Windows' Wi-Fi Direct.
  (aosp/framework/sources.toml, ADR 0124)
- **Media sessions and the media store** - Windows' media transport
  controls show each package's latest active session and send its buttons
  and the media keys back (ADR 0133). Still missing:
  - one session per package, not one per session;
  - no seeking from Windows' timeline, no shuffle, repeat or queue;
  - the position is sent on state changes only;
  - no other app lists the sessions;
  - the media store holds only what each app adds to its own shared
    storage (ADR 0128 amendment), see "Shared storage in the app's own data".

  Proper: an SMTC per session (or a combined one), with timeline seeking,
  shuffle, repeat and the queue; controls for background playback without
  a window; and the user's music, pictures and videos indexed through
  sysd. (ADR 0128, ADR 0133)
- **Shortcuts** - an app's manifest and dynamic shortcuts are in its jump
  list (ADR 0251), but pinning is unsupported
  (`isRequestPinItemSupported` is false), share targets of the shortcuts
  file are not read, the limit counts dynamic shortcuts per package and not
  with the manifest's per activity, and a list of an app that did not run
  since Andruna, or Windows' language, changed is the earlier one. Proper:
  a pin request asks the user and makes a Start menu shortcut to
  `--shortcut <id>`; share targets in the share sheet (ADR 0229); Android's
  limit per activity. (ShortcutService, ManifestShortcuts)
- **Native services** - a service with `android:nativeService` (API 37, an
  isolated process without the Android Runtime whose code is in a library)
  is not run: `bindService` answers false and `startService` null, as for a
  service that is not there. Chromium has no other way then: on API 37 its
  renderers are native services only, although the manifest has a service
  with a class too, so a Chromium browser (seen with version 153) shows its
  own screens and no page. Proper: a process that loads the library and calls
  its `ANativeService_onCreate`, with AOSP's `libs/native_activity_thread`
  and `INativeApplicationThread`, and ANativeService in libandroid.so. Such
  a browser needs stream socket pairs between processes too (below).
  (NativeServices, ActivityManagerService.resolveService)
- **Jobs** - `jobscheduler` starts an app's process for a ready job
  (`start-process <package> job`), persists jobs with `isPersisted`
  (jobs.bin in the system server's data), and decides charging and
  battery not low from sysd's power line and storage not low from the
  data volume's free space; but power and storage are looked at again
  only every 60 s while a job waits on them (no change callback),
  device idle is always unmet (jobs with it wait for their deadline), and
  user-initiated jobs are not supported. Proper:
  change notifications for power and storage, Windows' idle state. The
  network constraint follows Windows' changes (ADR 0188).
  (JobSchedulerService, p3-app-sweep-headless)
- **What the chooser leaves out** - no preview of what is shared, no
  direct share targets (`EXTRA_CHOOSER_TARGETS`, sharing shortcuts) and no
  custom actions of the app; two aliases of one activity are one entry,
  named after the activity; a `content:` address inside `EXTRA_INTENT`
  without a type is not looked up, so it finds only filters without a type;
  an "Always" for Windows' own handler is not offered, as no app's page
  could clear it. Proper: previews and direct targets in
  `ChooserDialog`, aliases kept as Android keeps them in
  `Packages.target`, the type asked from the provider, and a page
  for the defaults of Windows' handlers. (Chooser, ADR 0187 stage 4)
- **Details of starting activities** - `allowTaskReparenting` and the
  clearing on `FLAG_ACTIVITY_RESET_TASK_IF_NEEDED`
  (`clearTaskOnLaunch`, `finishOnTaskLaunch`) are not followed, the options a
  start carries (`ActivityOptions`: animations, the sender's opt-in to a
  background start) are ignored, and `getLaunchedFromUid` and
  `getLaunchedFromPackage` answer only activities of the same app, not
  one the caller shares its identity with
  (`setShareIdentityEnabled`). Proper: carry the options through
  `ActivityTaskManagerService.Start`. (ActivityStarts, ADR 0187 stage 3)
- **Declined role and device admin requests: startActivity only** - a
  request for a role or for device administration is answered
  `RESULT_CANCELED` without a screen (ADR 0215) when it comes through
  `startActivity`; through a pending intent or `startActivities` it still
  finds no activity. Proper: decide it in `ActivityTaskManagerService.start`,
  the one path of every start. (ActivityTaskManagerService.declined)
- **Owner of a permission declared twice** - the permission manager's
  metadata (`getPermissionInfo` and the others) takes the platform's
  declaration first, then the first among the packages in the order sysd
  lists them, where andruna-pkg's registry takes the system packages first,
  then the one installed first (ADR 0196); the two differ only for a name
  that two packages of the same signer declare. Proper: sysd sends the
  owner of each declared permission with the packages.
  (PermissionManagerService, PermissionRules)
- **Statsd** - `libstats_jni` drops every atom. Proper: decide whether
  metrics are ever collected locally (privacy review first). (startup audit)
- **android.os.Debug** - `dumpNativeHeap`, `dumpNativeMallocInfo`,
  `getUnreachableMemory` unregistered; dmabuf, GPU and Binder transaction
  counters answer -1. Proper: debuggerd client and libmemunreachable.
- **libunwindstack not built** - the process's own crash reports (faults,
  aborts, fdsan errors, host aborts) have native frames with build ids from
  the loader's unwinder (crates/andruna-linker/src/stack.rs, ADR 0190).
  What still has none is what asks libunwindstack inside the guest: the
  native part of ART's thread dumps (ANR traces). The loader's unwinder
  also ends at compiled Java code, which has neither `.eh_frame` in a
  loaded object nor a frame pointer, so a native crash below a Java call
  does not name the Java callers; and it does not follow translated arm64
  frames (the translator prints its own pc and lr). Proper: build
  libunwindstack, and read the frames of compiled code from the oat
  file's method headers and those of translated code from the translator's
  guest state.
- **Descriptor history without stacks** - crash reports after an fdsan
  error list the last operations on the descriptor; only descriptors 0 to
  2 have the stack of each, because taking one on every open and close
  costs too much. Who made the first owner's claim is never known: bionic
  records owners without a system call. Proper: a cheap frame capture at
  the system call entry, and an ANDRUNA hook in bionic's
  `android_fdsan_exchange_owner_tag`. (crates/andruna-lx/src/fd_history.rs)
- **Fast fails without a stack** - `abort()` of the C runtime is reported
  with its stack, but a raw `__fastfail` (Rust's abort after a panic that
  cannot unwind, a security cookie check) ends the process without running
  any of its code: the report has only the lines before it (the panic
  message, a failed allocation with the memory state). Proper: sysd, or a
  Windows Error Reporting runtime module, reads the stack from outside.
  (crates/andruna-linker/src/debug.rs)
- **Framework build stubs** - compile-only stubs in
  `aosp/framework/stubs/` (among them InlineMe, LoggingOnly, NoLogging and
  ChecksSdkIntAtLeast) and reproduced annotation processors in
  `aosp/framework/build.py`. Proper: build the real annotation libraries
  or keep the reproductions under test. (ADR 0075)
- **HardwareBuffer's limits** (ADR 0278) - YCbCr, BLOB, RAW and gray
  buffers are in memory: an EGL image of one fails, where Android's GPU
  samples YCbCr. `isSupported` says so; an allocation for the CPU and the GPU
  succeeds, for the readers and apps that only use the planes. A buffer cannot go to
  another process (reading its parcel fails). `Transaction.setBuffer`
  does nothing, and an ImageWriter on a window of the screen is refused.
  OpenGL ES into an ImageReader costs a GPU copy per frame. Proper: NV12
  textures with the EGL image of two planes, the texture's NT handle for
  other processes, buffers on the compositor's surfaces.
  (crates/andruna-gles/src/buffer.rs, crates/andruna-gles/src/queue.rs,
  aosp/guest/view/image_buffers.cpp)
- **Wide colour** - HWUI's wide colour type is fixed to RGBA8888 under
  ANDRUNA instead of asking the display. Proper: report the monitor's real
  capabilities (HDR, P3) through the compositor. (frameworks/base patch 0007)
- **Capture not refused by Windows** - capture is brokered by sysd after
  the RECORD_AUDIO check (ADR 0134). An app's own native code can still call
  WASAPI in its process; sysd ends an app that opens an input that way
  (ADR 0254), after a moment and not before. Loopback, and a program such
  code would start, are not noticed. Proper: a package identity per app
  (ADR 0114, option 2), with which Windows refuses the microphone (measured
  2026-12-23; loopback was not). It needs a certificate that Windows trusts
  or an installer with administrator rights: the maintainer decides when
  real apps show the need. (crates/andruna-media/src/capture_guard.rs)
- **Microphone setting read from the consent store** - sysd reads
  Windows' microphone privacy switches from the capability access
  manager's registry values (ADR 0176), a layout Windows does not
  document; if it changes, the check reads "no entry" and only the audio
  engine's own refusal applies. The use notice is a Windows notification
  shown by the management app (none when the manager does not run).
  Proper: a supported API for the desktop-app consent when Windows offers
  one, and a notice drawn by sysd itself. (`crates/andruna-media/src/privacy.rs`,
  ADR 0176)
- **Capture gaps** - not implemented on the brokered capture (ADR 0134):
  AudioRecord marker and periodic position events (the values are kept,
  no event is sent), a preferred input other than the default, the
  active microphones' details, microphone direction and zoom, shared
  capture history, routing change callbacks; OpenSL ES recorder markers
  and position updates; capture follows the default microphone as
  Windows processes it (no unprocessed source, no echo cancellation of
  Andruna's own output). Each capture is a sysd stream plus one copy and
  a pipe hop per period. Proper: each as an app needs it. (ADR 0134)
- **MediaRecorder's gaps** - MediaRecorder records
  AAC (MPEG-4, 3GPP, ADTS) and AMR-NB (3GPP, raw) from the default
  microphone (ADR 0176, ADR 0235), and video with either (ADR
  0259). `setNextOutputFile`, time lapse (`setCaptureRate`),
  H.263, MPEG-4 and VP8 video, AMR-WB, HE-AAC, Opus and Vorbis fail (IllegalStateException
  or `prepare`'s IOException); rates and bit rates are rounded to what
  Windows' AAC encoder takes; routing (`setPreferredDevice`) keeps the
  default input. A `CAMERA` source without `setCamera` opens no camera of
  its own, and its video is made of preview frames through an RGBA copy.
  Pictures have the PC clock's times and sound those of its samples, so a
  long recording drifts where the two clocks differ. Proper: the missing
  encoders in the process, the camera's NV12 frames straight to the
  encoder at the video's size, the capture's own times for the sound.
  (`crates/andruna-media/src/recorder.rs`, `aosp/guest/jni/media_recorder.cpp`)
- **Runtime permissions** (ADR 0134) - permission change listeners are not
  called; "select photos" (`READ_MEDIA_VISUAL_USER_SELECTED`) is not offered,
  only all or none; an app targeting API 32 or lower has its notifications on
  without the question Android asks at its first channel. An app below API 23
  holds its permissions from install and has a switch only for what it was
  asked about at its first use. Proper: each of these as on Android.
  (andruna-pkg `permissions::rule`, andruna-sysd `permissions`)
- **No game controllers** - connected controllers do not reach apps:
  there is no gamepad input, so `android.hardware.gamepad` is not
  declared even when the PC has one. Proper: controller input (XInput /
  Windows.Gaming.Input as `SOURCE_GAMEPAD` devices), declaring its
  feature. (ADR 0138)
- **Camera2 in the app process** - Camera2 (ADR 0156) runs in the app
  process: `AndrunaCameraService` and `AndrunaCameraDevice` stand in for
  the camera service and HAL, and frames are copied on the CPU (crop, scale,
  NV12 copy, JPEG encoding per output). A reader for `PRIVATE` images gets
  RGBA_8888 from the camera and from the decoders. Results carry no AE or
  AWB state (Windows does not report it). Proper: scaling into the dequeued
  buffers, AE and AWB state from the camera's controls.
  (`aosp/guest/jni/camera2_device.cpp`,
  `patches/frameworks/base/0009-camera2-in-process-camera-service.patch`)
- **Camera gaps** - a picture's EXIF block has its orientation only: no
  thumbnail, time, size or camera name; the preview is drawn with the
  CPU (a 720p NV12 to RGBA conversion per frame in the app process).
  Proper: the rest of EXIF and thumbnails in the host's encoder, and a GPU conversion into the preview buffer.
  A camera Media Foundation reads slowly (5 to 9 frames in 15 s from a
  laptop camera in a dim room, where DirectShow got 10 a second; ADR
  0151) is slow in apps too. Proper: find which part of the camera's
  Media Foundation pipeline (its device transform, the frame server)
  limits the rate, and set it up as DirectShow's path does.
  (`aosp/guest/jni/camera_legacy.cpp`, `aosp/guest/jni/camera_common.cpp`,
  `crates/andruna-media/src/camera.rs`)
- **Autofocus without areas or a distance** - (ADR 0253) an app cannot
  choose where to focus or set the lens by hand, and a lens that stands
  still counts as focused, sharp or not. A camera's autofocus feature is
  known from the second start of the system server on. No real camera with
  a focus motor was tried. Proper: Windows' extended camera controls
  (`KSPROPERTY_CAMERACONTROL_EXTENDED_FOCUSMODE`, regions of interest),
  which also report the focus state, and a test on such a camera.
  (`crates/andruna-media/src/camera_focus.rs`, `camera.rs`,
  `crates/andruna-sysd/src/features.rs`)
- **An image in place of a camera: shortcuts** - (ADR 0175) sysd keeps the
  answer to "Use the camera / Choose an image" while a stream of that
  camera is open and for 5 s after the last one closed, because the
  guest closes and reopens the camera when the app changes the preview or
  picture size and the camera channel has no "the app released the
  camera" message. An app that closes the camera and starts it again
  within 5 s is not asked again. Proper: the guest's camera objects send
  an explicit release (`Camera.release`, `CameraDevice.close`) on the
  channel, and the answer ends there (a guest change: a new host function
  called by both natives). Cancel fails the start with `ECANCELED`: the
  legacy camera throws "startPreview failed", and Camera2 gets
  `onDisconnected`, after which CameraX opens the camera again every 1 to
  4 s for up to 30 minutes. sysd refuses these opens without asking, for
  as long as they come less than 5 s apart, so a user who cancelled by
  mistake is asked again only after the app leaves the camera screen (or
  pauses) for 5 s. Proper: `AndrunaCameraDevice` reports a cancelled start
  as `ERROR_CAMERA_DISABLED`, on which CameraX closes the camera and tells
  the app, and the hold is not renewed. While the question is open the
  control channel waits for it, so a stop, a close or another camera's
  request of the same process waits for the answer too. Proper: sysd
  answers requests while it asks, and a close withdraws the question. The
  camera features are read when
  the system server starts, so turning the setting on gives a PC without
  a camera `android.hardware.camera` only after Andruna restarts (the
  camera list follows the setting at each app start). Proper: the system
  server re-reads the features when the setting changes.
  (`crates/andruna-media/src/camera_remote.rs`,
  `crates/andruna-sysd/src/camera_source.rs`,
  `crates/andruna-sysd/src/features.rs`)
- **The camera window takes pictures only** - `ACTION_VIDEO_CAPTURE`
  resolves to nothing, and a picture for a `file://` address (apps for
  Android 6 and older) is refused before the window opens. The hint for the
  front camera that some apps add is not read. Proper: record in the same
  window, and write the file with the app's own access.
  (`java/services/src/org/andruna/server/PictureCapture.java`,
  `ui/src/Andruna.Manager/Notifications/TakePictureWindow.cs`)
- **Bluetooth gaps** - on the PC's radio (ADR 0135) these are not done:
  L2CAP sockets (Windows has none for apps), Bluetooth LE devices in
  classic discovery (`startDiscovery` finds only classic ones), the reason
  of a failed pairing, removing a pairing, `createBond` for an LE device
  with a random address, `ACTION_ACL_CONNECTED` and
  `ACTION_ACL_DISCONNECTED`, LE advertising and the GATT server
  role, scans for a PendingIntent, `CALLBACK_TYPE_MATCH_LOST`, periodic
  advertising, profiles other than A2DP and headset, and of these two all
  but the devices and their state (no broadcast when one connects, no
  codec, no active device: Windows uses them itself), the remote RSSI of a
  connection, PHY and connection priority
  choices, battery level, turning the radio on or off from an app
  (Android's enable dialog). Proper: advertising on
  `BluetoothLEAdvertisementPublisher`, a watcher of connections for the
  broadcasts. (ADR 0135, ADR 0268)
- **Audio output gaps** - not implemented on the WASAPI output (ADR 0114):
  volume shapers, aux effects, `AudioEffect` and `Visualizer` (no effect is
  listed and none can be made: aosp/guest/jni/audioeffect_none.cpp; first
  the equalizer and the loudness enhancer, which every device has), offload,
  direct and encoded formats, routing to a non-default device
  (`setPreferredDevice` is refused, streams follow the default output),
  OpenSL ES markers and position updates, playback rates, recorders, MIDI,
  3D and effects; ToneGenerator has the DTMF, supervisory and common
  proprietary tones only.
  Proper: each as an app needs it. (ADR 0114)
- **Video to a Surface is copied** - MediaCodec and MediaPlayer convert
  each NV12 picture to RGBA on the host and copy it into the window's
  buffer through `ANativeWindow_lock` (a nearest-neighbour stretch when the
  sizes differ). Proper: decoded textures shared with the compositor
  (DXGI surfaces into the child surface's swap chain, zero-copy).
  (aosp/guest/jni/media_common.cpp, ADR 0150)
- **Software decoder transforms only** - MediaCodec uses Media
  Foundation's synchronous transforms (most of them software; no D3D
  device manager is given, so no hardware decoding) and copies every
  buffer between the app's memory and the transform. Proper: asynchronous
  hardware transforms with a D3D11 device, output in GPU memory.
  (crates/andruna-media/src/codec.rs, ADR 0150)
- **Codec profiles from a table** - MediaCodecList lists a decoder when
  its transform can be activated, but its profiles, levels and size
  limits come from a fixed table per type, not from the transform.
  Proper: ask the transform (input types it takes, the D3D video
  decoder's profiles). (crates/andruna-media/src/codecs.rs, ADR 0150)
- **VP8, VP9 and AV1 on the processor** (ADR 0257) - Windows' hardware
  decoders are not used for them, AV1 decodes on one thread (rav1d's own
  threads end the process on a damaged stream), pictures of more than 8 bits
  are cut to 8 without tone mapping, and rav1d is a pinned revision and
  writes its complaints about a stream to stderr. Proper: the PC's decoder
  through D3D11 where it has one, P010 output, rav1d's next release with
  its threads once their panics are errors. (crates/andruna-media/src/vdec.rs)
- **Two encoders, on the processor** (ADR 0258) - H.264 and AAC only, AAC at 44.1
  and 48 kHz only, level and complexity ignored. Proper:
  Windows' hardware encoders (asynchronous transforms) for H.264 and HEVC,
  Opus and AMR encoders, AAC's lower rates.
  (crates/andruna-media/src/encoder.rs)
- **An encoder's input surface goes through the CPU** (ADR 0258) - pictures
  are read back and converted to NV12 in the app process; repeating the last
  picture (`repeat-previous-frame-after`), `max-fps-to-encoder`,
  `capture-rate` and `create-input-buffers-suspended` are ignored; a
  persistent surface of the NDK lives as long as the process. Proper: the
  conversion on the GPU into a texture a hardware encoder takes, and the
  keys. (`aosp/guest/media/input_surface.cpp`,
  `aosp/guest/view/input_surface.cpp`)
- **MediaMuxer writes MP4 and 3GPP only** (ADR 0258) - no WebM, HEIF or
  Ogg output, no VP8, VP9, AV1, Opus, MPEG-4 video, metadata or subtitle
  tracks, no HDR metadata, no `append`; the `moov` is always at the end,
  and the sample tables are in memory until `stop`. Proper: a WebM writer
  and VP9/AV1/Opus in MP4 next. (crates/andruna-media/src/mux.rs)
- **MediaCodec without the block model** - the block model (LinearBlock,
  HardwareBuffer) and secure decoding are refused, frame-rendered
  callbacks never come, and the render time of `releaseOutputBuffer` is
  ignored (drawn at once). Proper: as apps need them.
  (aosp/guest/jni/media_codec.cpp, ADR 0150)
- **Extractor seeking** - every MediaExtractor seek mode goes to the sync
  sample at or before the time; Ogg seeks restart the page walk from the
  file start and sample times come from packet durations. MediaPlayer
  takes SEEK_NEXT_SYNC and SEEK_CLOSEST_SYNC as SEEK_PREVIOUS_SYNC
  (SEEK_CLOSEST is exact). Proper: SEEK_TO_NEXT_SYNC and
  SEEK_TO_CLOSEST_SYNC, bisection over Ogg pages.
  (crates/andruna-media/src/extractor.rs, aosp/guest/jni/media_player.cpp,
  ADR 0150)
- **MediaPlayer track list** - `getTrackInfo` lists no tracks and
  `selectTrack` is not supported; timed text and subtitles are not
  played. Proper: the extractor's tracks in MediaPlayer's parcel form.
  (aosp/guest/jni/media_player.cpp, ADR 0150)
- **The next MediaPlayer begins after a short gap** - the player given to
  `setNextMediaPlayer` starts once the sound before it has played out, and
  decodes its first sound only then; Android's writes both into one output
  without a gap. Proper: the next player's first sound decoded ahead and
  written to the first one's stream. (aosp/guest/jni/media_player.cpp,
  ADR 0150)
- **OpenSL ES file players decode whole files** - OpenSL ES URI and file
  descriptor players still decode the whole file on the host before
  playing (ADR 0114). Proper: stream them on the extractor and decoders
  as MediaPlayer does. (aosp/guest/media/opensles.cpp, ADR 0150)
- **Audio focus details** - no delayed focus (AUDIOFOCUS_FLAG_DELAY_OK) and
  no external focus policy; the duck ramp is 250 ms for every usage.
  Proper: as apps need them. (ADR 0115)
- **MediaRouter2 after a change of the output** - a registered router hears
  of a new default output with the next volume change, not with the change
  itself. Proper: the audio port events (AudioPortEventHandler) in the
  system server. (java/services MediaRouterService)
- **Touches while the screen changes** - the pointer goes to the newest
  activity's window, also while that one is not laid out yet or finishes;
  only keys and the focus follow the activity in front. Proper: hit testing
  over the activities' windows that show, as Android's dispatcher.
  (`crates/andruna-compositor/src/compositor.rs` `deliver_main`, ADR 0086)
- **Editors are told apart by their app only** - andruna_inputd's report of
  a new input connection (kind 0x43) names the uid. An input connection that
  the window which lost the focus starts late counts as the new window's, and
  text that waited goes to it; the time for that is the few milliseconds of a
  start already under way. Proper: the report carries the window's token, and
  sysd compares it with the window that has the focus.
  (`aosp/guest/input/inputd/inputd.cpp` `sendEditor`,
  `crates/andruna-sysd/src/wm/mod.rs` `editor_started`, ADR 0086)
- **Keys behind text for a screen without an editor** - they wait for a
  second after the screen has handled its focus event, though it says at once
  that it has no editor: andruna_inputd's report without one (kind 0x43) may
  be followed by one with an editor. Proper: measure that gap in real apps and
  wait only so long after such a report.
  (`crates/andruna-compositor/src/editor_wait.rs`, ADR 0086)
- **Keys before the first InputChannel** - keys pressed in a task window that
  has no InputChannel yet (the app is starting) are dropped. Proper: they
  wait like those between two activities. (`compositor.rs`
  `new_input_channel`, `KeysTo::Newest`)
- **WindowId focus observers** - `View.getWindowId` gives the window's
  identity and its focus now; `WindowId.FocusObserver` is accepted and not
  called. Proper: the task window's and its dialogs' focus changes from
  WindowSession. (java/services WindowSession)
- **Surround Opus** - Ogg Opus with channel mapping family 1 (more than two
  channels) fails as unsupported: the Opus crate does not export the
  multistream decoder. Proper: the multistream decoder. (ADR 0126)
- **Calls: gaps** - a call plays to Windows' default output only: an app
  cannot move it to another one. Proper: a stream's endpoint chosen when it
  is opened, for the voice communication usage. The mode of an app that
  neither plays nor records for a call stays until it ends (Android: 6 s).
  Proper: sysd tells the system server who records. A Bluetooth headset is
  offered with its music profile only, which is no device for calls. Proper:
  its hands-free endpoint as a SCO device. Nothing shows that an app muted
  the microphone for all apps. Proper: a sign in the title bar of an app that
  records meanwhile, with the name of the app that muted it. (ADR 0273,
  java/services/src/org/andruna/server/CallAudio.java)
- **Audio latency on 10 ms engines** - the low-latency path keeps one
  engine period in the endpoint buffer; with a 10 ms engine period the
  stream clock gives 19.8 ms from write to presentation, at the 20 ms
  target with no margin. Proper: exclusive mode or smaller periods where
  the driver offers them, measured on more machines. (ADR 0114)
- **IME tracker** - `getImeTrackerService` answers null in
  `andruna_inputd` and the Java `input_method`, so ImeTracker events are
  dropped on the client. Proper: a tracker when IME show/hide requests are
  traced or reported. (branch `p3-audio-none-imetracker`)
- **ComposerService** - answers null under ANDRUNA; callers that need
  SurfaceFlinger features get nothing. Proper: route the needed calls to
  the compositor. (frameworks/native patch 0005)

- **Window resize** - the window service reports every frame change with
  `IWindow.resized(reportDraw=true)` and no buffer sync (no
  `syncWithBuffers`, no drag-resize mode): the old frame stays on screen,
  stretched by the compositor, until the app draws at the new size.
  `relayoutAsync` keeps only the title. Only task configurations are
  numbered (`TaskConfig.seq`); the global configuration's seq stays 1, so
  a global change (another monitor) relies on the activity manager's
  ConfigurationChangeItem alone. Proper: a configuration sequence for
  every configuration the system server sends, and a drawn-frame sync
  between resize and present. (p3-window-features, ADR 0088)

- **Input that an app makes or asks for** - a key or touch an app sends to
  itself (`Instrumentation.sendKeyDownUpSync`) does not arrive: on Android it
  does, in the app's own windows. `requestPointerCapture`, which games use
  for the mouse, never captures. The current input method subtype is null,
  so an app cannot tell the language of the Windows keyboard layout from it.
  Proper: sysd puts an app's own events into its input channel, the
  compositor hides and confines the pointer, and the layout's language is
  the subtype. (andruna_inputd, ADR 0054)

- **More windows per task** - dialogs and popups draw in surfaces of
  their own and get input channels of their own (ADR 0108), and are laid
  out again when the task window's frame changes, but a hidden and shown
  again window keeps its channel's old placement until its next
  relayout, and pointer capture and drag between windows are not
  handled. `FLAG_DIM_BEHIND` draws one black dim layer at the topmost
  dimming window's `dimAmount` over the whole app area; it is set at
  `relayout` only (a `dimAmount` changed through `relayoutAsync` waits
  for the next relayout), it does not fade in or out, and it does not dim
  a WebView's window of the activity below (the WebView stays above all
  composed content). The window test's AlertDialog
  shows its message clipped by its scroll view (the frame matches the
  size ViewRootImpl asked for; not investigated). Proper: per-window
  InputChannels with hit testing and focus in the compositor, the dim in
  the compositor's layer tree with the window animations.
  (p3-window-features)
- **Broadcast options** - of a broadcast's options only "replace pending"
  and "most recent" are used, not the merged policy or the foreground
  queue. With `window_owner=sysd` opening an app that runs without a window
  stops its process and starts a new one, so what ran in it ends. Proper:
  the merged policy in BroadcastQueues; the sysd-owned window path goes
  away. (Broadcasts, crates/andruna-sysd/src/supervisor.rs)
- **Generated code in a shared file mapping is trapped in place** - a raw
  system call in executable `MAP_SHARED` memory is replaced there, so in the
  app's file too, and a page's protection is put back as this `mprotect`
  asked, over a change by another thread in between. Not seen with an app.
  Proper: a private copy for such mappings, and the protection read under
  lx's mapping lock. (ADR 0213, `rawsys::replace`)
- **Alarms have no quota** - Android limits how often an app's alarms
  allowed while idle go off; here an app that sets one exact alarm after
  another starts Andruna each time. An alarm is delivered at the start of
  its window. Persisted jobs do not start Andruna. Proper: Android's quotas,
  and jobs whose deadline comes. (ADR 0105, 0234)
- **Exact alarm permission without a setting** - SCHEDULE_EXACT_ALARM for
  apps targeting API 34+ counts as granted when sysd granted it at
  install; there is no "Alarms and reminders" switch. Proper: a per-app
  switch in the manager. (ADR 0105)
- **arm64 translation gaps** - host functions with struct
  arguments by value or HFA results, and non-JNI, non-printf calls with
  more than six integer and eight vector arguments interleaved on the
  stack, use the generic mapping (none found in the NDK's system
  interfaces); C++ exceptions and `longjmp` across x64 frames are not
  supported; arm64 `ucontext` registers are those of the block start
  unless `ANDRUNA_XLATE_PRECISE=1`. A fault inside an x64 function that
  guest code called (`strlen` of a bad pointer) gives the function up and
  runs the guest handler at the call (issue 136): a handler that returns
  makes the whole call again, where Linux resumes at the faulting
  instruction of arm64 libc, and its `ucontext` PC is the x64 function's
  address. A handler run from x64 code for any other signal (an
  asynchronous one, or a fault of x64 code the guest did not call) is a
  nested call: leaving it with `longjmp` keeps the x64 frames below it,
  which the translator says once per process, and what it changes in its
  `ucontext` has no effect. When x64 code that an arm64 handler on the
  alternate stack did not call itself faults below it, and an arm64 handler
  takes that fault too, both kinds of frames would grow on the one stack:
  the process ends by SIGSEGV with a report. Proper: a signature table
  for these functions, precise faults by default, x64 frames unwound on a
  `longjmp` out of a nested handler, asynchronous signals delivered in the
  run loop when a system call of the guest's own returns, a part of the
  alternate stack set aside for such a nested arm64 handler. (ADR 0118, p5-arm64-xlate,
  crates/andruna-xlate/src/signal.rs)
- **sigaltstack in a handler** - x64 code that calls `sigaltstack` in a
  handler on the alternate stack is not told `SS_ONSTACK`, and may change or
  disable that stack where Linux answers `EPERM`: the system call runs on the
  thread's Windows stack, whose stack pointer lx compares. arm64 code gets
  Linux's answers. Proper: the system call's entry hands lx the caller's
  stack pointer. (crates/andruna-lx/src/ffi/syscall.rs `sys_sigaltstack`)
- **arm64 code made at run time** - code the guest makes executable is
  tracked from its own `mmap`/`mprotect`/`munmap`/`mremap`/`madvise`
  (libc, `syscall()`, `svc`); memory x64 code releases for it (`free` of
  a heap block the guest made executable) stays registered until a guest
  mapping of the range replaces it. Such pages, and translated libraries'
  code, show without `x` in `/proc/self/maps`, since the host maps them
  non-executable; `/proc/self/auxv` is not served (`getauxval` works).
  LSE atomics and LDAPR are emulated one instruction at a
  time (a callback each) instead of translated, and not reported in
  `AT_HWCAP` yet. Proper: a release hook from
  andruna-lx's `munmap` to the translator; lx keeping the guest's
  protection for `maps` apart from the host's; `/proc/self/auxv` with
  the caller's vector; LSE in the JIT itself.
  (ADR 0216, crates/andruna-xlate/src/memory.rs, emulate.rs)
- **x64 code the guest makes executable, told by the host's protection** -
  a guest `mprotect` on pages the host executes now (an x86_64 library's
  text) keeps them x64 code; pages the guest took execute from stay x64
  code in a list until the guest unmaps or maps over them. Memory x64 code
  frees from that list (ART's JIT releasing a page an arm64 hook made
  writable) is not seen, so a later guest `PROT_EXEC` on the reused range
  would give the host execute instead of registering guest code. Proper:
  the release hook from andruna-lx's `munmap` named above, which drops
  the range from the list too. (ADR 0216 amendment of 2026-12-18,
  crates/andruna-xlate/src/memory.rs, fix/reports-sigill)
- **Child surface layer properties** - the view natives show a layer's
  position, scale (rotation and skew dropped), crop, alpha, visibility and
  z order; color layers (a SurfaceView's background), corner radius, blur
  and stretch are dropped, and an opaque surface's alpha below 1 also
  fades its black backing. Transactions apply when applied, not with the
  frame they were merged into, and their commit listeners run then;
  completed listeners (behind a disabled flag in this framework) and
  trusted presentation callbacks are not called. A SurfaceView's color
  layer is black below everything, which the window's backing already
  shows, and SurfaceView only scales its layer, so neither was needed for
  it. Proper: a compositor-side layer tree with color and effect visuals,
  transactions applied at the frame's present. (p3-surfaceview,
  p3-textureview, ADR 0120)
- **CPU drawing into windows** - Surface.lockCanvas posts the whole buffer
  (an upload of width x height x 4 bytes per frame, rows reversed) on a
  Direct3D 11 device per window, whatever the dirty rectangle. Proper:
  upload the dirty rectangle into a persistent texture and copy it into
  the back buffer, on a shared device. (p3-surfaceview, ADR 0120)
- **TextureView frames** - a SurfaceTexture's buffers are gralloc
  textures in the app process; HWUI imports each frame as an EGL image.
  `setOnFrameAvailableListener` works (TextureView needs it); frame rate
  hints (`onSetFrameRate`) reach nothing. Proper: forward frame rate hints
  to the compositor's display mode choice. (p3-textureview, ADR 0120)
- **ANativeWindow hints** - `setFrameRate`, `setBuffersTransform`,
  timestamps, crop and frame timeline info are accepted without effect;
  the buffer transform (rotation, mirroring) is not applied. A buffer the
  producer sized itself is stretched only for the window's own surface
  (child surfaces follow their layer tree). Proper: frame rate hints to the
  compositor's display mode choice, transforms in the surface visual.
  (p5-native-graphics, ADR 0121)
- **Vulkan: what Android has and this does not** - no
  `VK_ANDROID_external_memory_android_hardware_buffer` and no `SYNC_FD`
  handles, so the reported version is 1.0.3; no display timing, present wait
  or present id; one color space (sRGB) and only RGBA8 and RGB10A2
  swapchains (no RGB_565, RGBA16F or HDR); the CTS's dEQP tests were not run, so no dEQP
  level is declared; a validation layer packaged in a debuggable app
  (`libVkLayer_*.so`) is not enumerated (CDD 7.1.4.2 C-1-4), and the PC's
  implicit layers are off. Proper: AHardwareBuffer over the shared textures
  that already back swapchains, then each of the others, then dEQP.
  (crates/andruna-vulkan, ADR 0265)
- **Vulkan: ETC2 on drivers without it** - copies from such an image to a
  buffer are left out with a line in the log; an image copy between it and a
  size-compatible format (RGBA32_UINT) is not translated and reaches the
  driver as a copy of different sizes, which is invalid; a compute dispatch after such a copy finds its pipeline,
  descriptor sets and push constants again, but not push descriptors or
  descriptor buffers; ASTC is not decoded. Proper: an encoder for the
  copies back, and the remaining state. Seen on no real card yet: the tests
  force it. (crates/andruna-vulkan/src/etc2.rs, ADR 0265)
- **Vulkan: swapchain internals** - a process's allocator records are never
  freed (a few dozen bytes for each distinct allocator); no queue family
  ownership transfer is made when an image is acquired again, which no
  driver tested needs; Vulkan has a Direct3D 11 device of its own beside the
  process's (ADR 0172). One crash inside Intel's driver during the spike was
  not explained and not seen again. (crates/andruna-vulkan/src/present.rs,
  callbacks.rs, spikes/s9-vulkan)
- **A still window keeps the old size after a resize** - the app draws once
  for a new size, and that can be before the surface of a dialog, or of an
  activity on a surface of its own, has it: the window service asks sysd for
  the size, which comes to the app's producer on another way than
  `IWindow.resized`. The picture then stays in the old size until the app
  draws again. Seen in 13 of 20 resizes of a task window sysd owns, never in
  15 of one the app owns. Proper: the producer takes the size ViewRootImpl
  gives the window's `BLASTBufferQueue` (aosp/guest/view/andruna_view.cpp
  `Bbq_update`), so a frame never has another one. (ADR 0108)
- **An activity's window keeps its surface while it is shown** - an activity
  on the main surface that is brought to the front
  (`FLAG_ACTIVITY_REORDER_TO_FRONT`) while a translucent one above it lets it
  be seen does not move above that one. Proper: the main surface is only the
  window's background and every activity has a surface of its own.
  (java/services WindowSession.java, ActivityOrder.java; ADR 0108)
- **WebView z-order and placement** - a WebView is a child window of the
  task window above all composed content, outside the z order of the
  window's surfaces and their child surfaces (ADR 0120). Mitigated: the
  compositor sends the rectangles of the task's surfaces above its main
  surface and the host cuts those above the activity's own surface out of
  main-window WebViews, so a dialog,
  popup or SurfaceView over a WebView shows. Left: the cut is a surface's
  whole rectangle (a dialog's transparent shadow margin shows the window
  background, not the page), at most 8 rectangles. A WebView in a dialog
  or popup is placed at its window's offset in the task window (from the
  activity's window, found through the view's context: without an
  activity it keeps its own window's coordinates) and is not cut by the
  task's other surfaces. Views of the WebView's own window drawn after it
  and over it (a close button, an image) are cut out of its window by
  their rectangles (at most 8; containers without a visible background
  are looked into and views that draw nothing, such as a transparent
  touch catcher or an empty label, are passed over, but a view that draws
  anything cuts its whole rectangle, a partly transparent drawable
  included, and a container's own drawing without a background is not
  taken for cover; custom drawing order and elevation are not
  considered).
  WebView windows are placed in client pixels from the app area's origin
  and scale the compositor sends with the occluders (below the title bar,
  inside a letterbox), but a letterboxed WebView's page is rasterized at
  the app's density, not scaled with the window. Proper: the
  compositor places each adopted window from the surface it belongs to
  (offset, scale) and cuts it by the opaque part of what is above, or
  hosts the WebView2 visual in the composition tree once a cross-process
  visual is available. (p6-webview2, p6-webview-ime-zorder, ADR 0116)
- **WebView API gaps** - not backed by WebView2 yet: saved state, find in page,
  `capturePicture`, `goBackOrForward` beyond single steps (sent
  as repeated back or forward), DOM storage and database switches, text
  zoom, `clearCache` and `clearHistory` (no-ops), objects returned from JavaScript interface
  methods (null), `file://` links written in pages (blocked: app files
  load from an https origin), a translucent `setBackgroundColor` (shown
  opaque: WebView2 takes only opaque or fully transparent base colors). Proper: implement each on the matching
  WebView2 API (CallDevToolsProtocolMethod for find and state,
  ClearBrowsingData). (p6-webview2, ADR 0117)
- **WebView message ports and POST** - ports carry strings only: a page's
  message that is not a string (an ArrayBuffer, an object) is dropped with
  a log line, as the framework's `WebMessage` holds text. The page's ends
  live in a script of the host's in the page (`ports.js`): the page can
  see the binding's name, and one that replaces `MessageChannel` or
  `window.dispatchEvent` for itself breaks its own ports. androidx.webkit's
  `WebMessageListener` and array buffer messages are not offered. A 307 or
  308 redirect of a POST in a WebView whose client overrides
  `shouldOverrideUrlLoading` is offered to the app and then goes on as a
  GET (WebView2 does not tell the method of a redirected navigation);
  without such a client it keeps its body. A target origin with a host
  outside ASCII matches no page (the page's origin has its punycode form,
  and Windows' own conversion maps some names to others). A message sent
  while the app decides on the credentials of the next page is dropped:
  WebView2 has already taken the page before it away, which Android still
  shows. Proper: a WebView2 API for
  message ports and for a navigation's method, should it offer them.
  (crates/andruna-webview/src/ui/messages.rs, ADR 0117)
- **A page's camera and microphone do not pass sysd** - after the app's
  grant and its `CAMERA` / `RECORD_AUDIO` check in the provider, WebView2
  captures itself, in the app's container, not through sysd's broker
  (ADR 0134, 0151). So sysd shows no "is using the microphone" (ADR 0176),
  the question and the chosen image in place of a camera (ADR 0175) do not
  apply, the PC's own camera is used, and Windows' microphone switch is
  left to the browser (sysd's check is not made). The permission check is
  in the app's process, as strong as ADR 0114's bypass allows. An app
  targeting an API level below 23 is refused, since sysd's question at the
  first use would be skipped. Protected media and MIDI requests are denied
  without `onPermissionRequest`. Tests use the browser's fake devices; a
  real camera and microphone were not tried. Proper: sysd told of the
  capture's start and end and asked before the grant, then frames from the
  broker. (crates/andruna-webview/src/ui/permission.rs, java/webkit
  MediaPermission, ADR 0117)
- **WebView back/forward list and darkening** -
  `copyBackForwardList` is the list DevTools gives after each history
  change; until that answer arrives (it is asynchronous) the list is
  inferred from the history event (URL, can go back, can go forward),
  which a `replaceState` or a jump of several entries can mislead, and
  items have no favicon. Algorithmic darkening (ADR 0227) is applied
  through DevTools emulation (`Emulation.setEmulatedMedia`,
  `Emulation.setAutoDarkModeOverride`), since WebView2 has no per-view
  darkening setting: a change made during a navigation waits for its
  completion, and the emulation is a debugging interface WebView2 may
  change. Proper: send the list with the history event itself (the host
  awaits DevTools before emitting), favicons from `GetFavicon`; darkening
  through a WebView2 per-view setting once one exists. (java/webkit
  History.java, Settings.java, crates/andruna-webview/src/ui/dark.rs, ADR
  0117, ADR 0227)
- **WebView credentials and certificates** - HTTP authentication,
  certificate errors and client certificate requests go to the app (ADR
  0214), with these gaps: `ClientCertRequest.proceed` with the app's own
  key fails the request (`ERROR_FAILED_SSL_HANDSHAKE`), as WebView2 only
  presents certificates whose key is in Windows' store; `proceed` with an
  empty user name and password cancels (WebView2 shows its own dialog for
  an empty response); a proxy's 407 is reported with the request's host
  (WebView2 does not tell it from a 401); `CERTIFICATE_IS_INVALID` is
  reported as `SSL_UNTRUSTED` though WebView2 uses it for other faults
  too; `getKeyTypes` is null; Digest and NTLM challenges are mapped but
  only Basic is tested. WebView2 completes a navigation that becomes a
  download (`CONNECTION_ABORTED`) before it raises `DownloadStarting`, so
  every aborted main-frame navigation's `onReceivedError` waits up to one
  second for a download (or the next navigation) before it is reported.
  Proper: present the app's key through a
  certificate store of the app's own that WebView2 reads (none exists
  today) or a TLS client in the provider; read 407 and the precise net
  error through the DevTools protocol (`Fetch.authRequired`,
  `Network.loadingFailed`). (crates/andruna-webview/src/ui/auth.rs,
  java/webkit Authentication.java, ADR 0214)
- **WebView request interception** - `shouldInterceptRequest`,
  `onLoadResource` and `ServiceWorkerClient` run on WebView2's
  WebResourceRequested with a deferral (p6-webview-intercept). Left:
  `isRedirect` and `hasGesture` are known only for the main frame's
  document (false for subresources and frames); a request is offered with
  the headers WebView2 reports (it may add or omit some Chromium on Android
  sends); `ServiceWorkerWebSettings` are kept but not applied; the app's
  calls run on a pool of 4 Java threads, and every request of an
  intercepting view waits for its answer (measured in
  docs/plan/phase6/webview.md); WebView2 opens speculative connections to
  a navigation's origin before the request is offered, kept off the PC
  only for `localhost:80/443` and the androidx asset host by resolver
  rules (ADR 0158), so another origin an app serves itself is still
  connected to. Proper: frame and redirect details from
  WebView2's frame and navigation events per request, the settings mapped
  to the profile, a pool sized like Chromium's.
  (crates/andruna-webview, java/webkit)
- **WebView universal access from file pages** -
  `setAllowUniversalAccessFromFileURLs` is applied by pausing every
  response of the view in the DevTools `Fetch` domain while it is on, and
  adding CORS headers that let the file origin read a cross-origin
  response (a preflight is answered as allowed, with the requested method
  and headers, or `*` when Chromium does not show them, which a
  credentialed request does not accept). Every response of such a view
  makes a round trip through the WebView's UI thread; whether Chromium
  hands preflights to the `Fetch` domain was not measured, so a request
  that needs one may still be refused. A file page's XHR or fetch of
  another file URL without `setAllowFileAccessFromFileURLs` fails as a
  network error. Proper: a measured check of preflights and of the cost
  in the WebView test with a server that sends no CORS headers, or an
  origin-wide CORS exemption should WebView2 offer one.
  (crates/andruna-webview/src/ui/file_access.rs, java/webkit)
- **WebView files, keys and permissions** - files chosen for an
  `<input type=file>` travel to the page as base64 in memory (large files
  cost memory twice); keys from Android's input path reach the page through
  the DevTools protocol (`Input.dispatchKeyEvent`; IME text through the
  WebView's `InputConnection`, but the IME sees no surrounding text: the
  page's field content is not reported back to it);
  `onCreateWindow` is always told `isDialog` false; Alt+Left inside WebView2's own
  window is turned into the back key but no test drives it (it needs real
  keyboard input in the foreground). Proper: stream chosen files from a
  file handle, an IME connection for the WebView view. (p6-webview-followups,
  ADR 0117)
- **WebView page geolocation by a page script** - `navigator.geolocation`
  is replaced at document creation by the provider's script
  (crates/andruna-webview/src/geolocation.js), which asks the app through
  the bridge origin: its methods are script functions (not native code),
  `navigator.permissions.query({name: 'geolocation'})` does not reflect
  the app's decision, a page whose CSP `connect-src` excludes the bridge
  origin gets `POSITION_UNAVAILABLE`, a frame of another origin is
  refused even with `allow="geolocation"`, and `watchPosition` long-polls
  the bridge (one pending request per watch). Proper: the browser's own
  geolocation fed by the app's positions (a position override per
  frame that never starts WebView2's Windows provider) with the
  permission answered through `PermissionRequested`, once a WebView2
  build lets the embedder supply positions. (crates/andruna-webview,
  java/webkit, ADR 0117)
- **WebView user agent version** - the default user agent carries the
  installed WebView2's version, queried once per process. Proper: follow
  runtime updates (NewBrowserVersionAvailable). (p6-webview2, ADR 0117)
- **App-owned window: WebView2's browser started by the app process** -
  with `window_owner = "app"` the WebView host window is a child of the
  app's own task window (task T9), but the WebView2 environment is still
  created by the app process itself, so WebView2's browser and renderer
  processes inherit the app's job, and that job cannot carry UI limits
  (WebView2's renderer does not start under any `JOB_OBJECT_UILIMIT_*`
  flag, task T10). Proper: start WebView2's browser from a helper process
  in the same AppContainer, in a job without UI limits, with the app's
  own process in a job with them; the host window stays the app's (the
  controller is created in it by window handle, which works across
  processes of one container and one integrity level), so only
  `ensure_environment` in `crates/andruna-webview/src/ui.rs` and the
  environment's process change. (aow/t9-webview, ADR 0172)
- **App-owned window: Direct2D per app process** - with
  `window_owner = "app"` the app's compositor and ANGLE share one
  Direct3D 11 device (`andruna_gles::device`, ADR 0172 amendment "one
  Direct3D device per app process"). The app path was about 20 MiB
  above the sysd path with a device each (94 to 100 MiB against 72 to
  77 MiB) and is about 6 to 9 MiB above it with the shared device (79
  to 85 MiB against 70 to 76 MiB, private working set, Notally, 2048
  and Editor, 2026-12-07). What is left is mostly the compositor's own
  Direct2D device, DirectComposition device and DirectWrite factory
  (about 5 to 6 MiB at the first drawing in a probe). Proper: draw the
  caption without a Direct2D device of its own if the rest is worth it;
  give the compositor a recovery path for a lost device.
  (crates/andruna-compositor/src/sys/gfx.rs,
  crates/andruna-gles/src/device.rs, ADR 0172)
- **App-owned window: the WebView click test posts its press** -
  `tests/webview_activity.rs` clicks the page of a WebView activity in
  the app's own window (`window_owner = "app"`) with posted
  `WM_LBUTTONDOWN` and `WM_LBUTTONUP` to the WebView's input window, so
  CI and agents do not move the desktop's real mouse. The real mouse
  press, the case integrity levels used to drop, is checked only by the
  ignored test
  `a_real_mouse_click_reaches_the_page_of_a_webview_activity_in_the_apps_own_window`
  (`SendInput` with `ANDRUNA_TEST_DESKTOP_INPUT=1`, otherwise a person
  clicks) and by `tests/app_window.rs` in the probe's window. Proper: run
  the ignored test on a desktop of its own in CI (a runner session no
  one uses). (crates/andruna-sysd/tests/webview_activity.rs,
  aow/t11-default, ADR 0172)
- **Task description label and icon not on the Windows window** -
  `Activity.setTaskDescription` is kept by the activity task service per
  package; its colors reach the title bar (ADR 0166), but its label and
  icon do not: the window's caption and taskbar entry keep the app's label
  and icon.
  Proper: a sysd control line for the task's label and icon (PNG),
  applied with the compositor's `set_title` and `WM_SETICON`.
  (java/services ActivityClientController, p6-services-missing-calls)
- **Running components disabled with `DONT_KILL_APP`** - the state is
  honored by the next query, start, bind and broadcast, but an activity,
  a service or a provider of the disabled component that already runs
  goes on in the living process; Android finishes or brings it down.
  Proper: end them in `EnabledSettings.changed` once the activity and
  service models of ADR 0187 can end a single component.
  (EnabledSettings, ADR 0187 stage 5)
- **No way back for an app that disabled itself** - a package that set
  its own state to disabled (`setApplicationEnabledSetting`) does not
  start any more, as on Android, where the user enables it again in
  Settings. The manager neither shows the state nor changes it; only
  uninstalling the app resets it. Starting it closes its splash and says
  that it did not open, as for every launch the system server refuses
  (ADR 0190), but not that the app turned itself off. Proper: an "Enable"
  action in the manager's app page, through sysd to the system server, and
  words of its own for a disabled app.
  (EnabledSettings, ADR 0187 stage 5)
- **Task removal and services** - closing an app's window, or
  `finishAndRemoveTask`, tells the package's started services that run
  (`onTaskRemoved` with the task's root intent) and stops those declared
  `stopWithTask`. A started service whose process does not run at that
  moment is not told later when it is brought up, as Android's pending
  start would. Proper: a pending task-removed
  start in ServiceRestart. (AppServices.taskRemoved)
- **Background start rules, the rest** - `startService` by an app that was
  in the background for a minute throws (API 26, ADR 0187 stage 8); a
  location, camera or microphone foreground service needs the type's
  permissions and a start while the app is in use (API 34, ADR 0248, ServiceRules.foregroundTypeDenial). Not
  applied: the limits on `startForegroundService` from the background (API
  31), the permissions the foreground service types other than location,
  camera and microphone need (API 34) and the time limits (API 35). Two cases are more open than a device's: an app in
  its first background minute may start the services of another app that is
  idle, and a service started through a pending intent is not checked.
  The system packages on the power-save allowlist (microG, ADR 0218) may
  start services from the background, as on Android, but their started
  services still stop after their minute in the background, which Android
  does not do for such apps (kept so that sysd still ends when no app is
  used, ADR 0132). Proper: ServiceRules with the caller's state for each of
  them, and the allowlist's apps left running once sysd's idle exit does
  not count a system package's background service.
  (AppServices, ActivityManagerService.refusedInBackground, stopIdleServices)
- **Two power-save allowlists** - `deviceidle` answers every app as exempt
  from battery optimizations (`isIgnoringBatteryOptimizations` true, ADR
  0125), but the background start rule exempts only Andruna's system
  packages (ADR 0218); on Android both read one list. An app that checks the
  exemption and then starts a service after a minute in the background is
  refused. Proper: one list, either every app (and no background start
  limit) or the system packages and the apps the user exempts (and the
  request for the exemption answered). Maintainer decision.
  (DeviceIdleControllerService, Packages.onSystemPowerSaveAllowlist)
- **A visible window without the focus counts as the top one** - its
  process is ranked TOP instead of one step lower; neither is ever ended.
  Proper: the focused window from sysd's `window-state`.
  (ActivityManagerService.processFacts)
- **Other apps' files are in a tree of their own** - an app with the
  permission has them at `/sdcard/Andruna/<app>/...`, not merged into
  `/sdcard/<directory>` as on Android (ADR 0255), so a fixed path of another
  app is not found. `mkdir`, `rename`, `chmod` and hard links by path there
  are refused; the media store renames. Photos the user selected
  (`READ_MEDIA_VISUAL_USER_SELECTED`) give nothing, and
  `requestLegacyExternalStorage` is not followed for an app that targets 29.
  Proper: a merged view, those calls through sysd, a picker of photos whose
  choice is kept, and the flag. (andruna-lx `fs::shared`, andruna-sysd
  `shared_media`)
- **What the user puts into an app's folder is opened to that app at its
  next start** (ADR 0236), and only the first 4000 entries are looked at. When
  Windows has a folder on another volume than Andruna's data, files of
  earlier versions stay in the app's data (and with them that directory), and
  a rename by path between the two fails with `EXDEV`. The manager has no
  button that opens the folders. Proper: the index's watch opens new files to
  the owner; sysd copies what cannot be renamed, with a check before the
  source goes; the button. (andruna-sysd `user_folders`)
- **The media store is not all of Android's** (ADR 0256): an item that is
  pending or in the trash keeps its file's name and place (Android names it
  `.pending-` or `.trashed-`, and empties the trash after 30 days); videos
  have no thumbnail and music no album art; the details of Matroska and WebM
  files are not read; `album_id`, `artist_id` and the collections of albums,
  artists, genres and playlists are missing; an app can learn that an item id is
  in use, and by which app, from `checkUriPermission` for another uid and
  from the addresses in change notices; `MediaStore.setIncludePending` is not
  followed (`QUERY_ARG_MATCH_PENDING` is); each change of a folder has all
  folders listed again. Files that do not lie in
  the user's folders are items only after `scan_file`. Proper: each of these,
  and an incremental watch. (MediaStoreProvider, andruna-sysd
  `shared_media`)
- **A picture without its location is a copy** (ADR 0255) - an app that may
  not know where another app's picture or video was taken reads a copy of the
  whole file, so a long video with a location opens as slowly as the drive
  copies it, needs its size again on the drive, and an open through the media
  store keeps a Binder thread of the system server until then; and it cannot open such a file to read and write at once (Android
  leaves the bytes out as it reads). Proper: a file system of sysd's that
  leaves them out, or reads through sysd. (andruna-sysd
  `shared_media::redacted`)
- **Values of system settings are checked for a few names** - Android
  validates every public `Settings.System` value; its validators are not
  in framework.jar, so `SystemSettings.valid` checks the switches, the
  screen timeout, rotation, font scale and clock format, and takes any
  value of the others (ADR 0203). Proper: a check for every public name.
  (SystemSettings, SettingsProvider)
- **An app cannot copy its own window** - `PixelCopy` of a window ends with
  `ERROR_SOURCE_NO_DATA`: the window draws into a swap chain of ANGLE that
  hands out no buffers, so there is no last queued buffer to read (issue 81).
  Screenshots an app makes of itself and session recorders get no picture.
  A `SurfaceView` or `TextureView` on a buffer queue is not affected. Proper:
  keep the last presented frame of the swap chain readable and answer
  `NATIVE_WINDOW_GET_LAST_QUEUED_BUFFER2` with a hardware buffer of it.
  (andruna-gles `native_window`)
- **Access that Andruna only explains** (ADR 0202) - battery optimization,
  usage access, notification listeners, Do Not Disturb access and exact
  alarms have no switch: the user reads a sentence (installs by apps have
  one since ADR 0211). Proper:
  each as a special app access on the manager's page of the app, once there
  is something behind it. (andruna-sysd `uri::settings_notice`)
- **An app's details page is Windows' list of apps** (ADR 0186) -
  `APPLICATION_DETAILS_SETTINGS` opens Windows' installed apps and
  `APP_NOTIFICATION_SETTINGS` its notification page, neither at the app,
  and the user sent there to change a permission finds no switch for it.
  Proper: the manager's page of that app, which has them (ADR 0203), opened by
  sysd for the package in the intent's data. (andruna-sysd
  `uri::settings_page`)

- **CA store and proxy from Windows** (ADR 0148) - running apps see a
  changed CA store at their next lookup but get no
  `KeyChain.ACTION_TRUST_STORE_CHANGED`; certificates under a partial
  distrust date in Microsoft's program stay trusted; SOCKS and per-scheme
  proxies other than HTTP(S) are not passed; a PAC answer's loopback proxy
  becomes reachable through a list pushed to the app hosts, so the first
  connection right after the answer can race the push (it then goes the
  blocked way and times out once). Proper: the broadcast, honoring the
  distrust date per chain, and asking sysd for any loopback connection
  the list does not decide. (crates/andruna-sysd/src/cacerts.rs,
  crates/andruna-sysd/src/proxy.rs, p6-ca-proxy)
- **Network statistics per app** (ADR 0155) - `netstats` answers the PC's
  adapter totals; per-app and per-interface counters are UNSUPPORTED and
  no usage history is kept, so NetworkStatsManager's queries are empty.
  Proper: per-process counts from an ETW network trace in sysd, mapped to
  app uids, and a stored history for NetworkStatsManager.
  (java/services NetworkStatsService, p6-netstats)
- **Links from Windows** (ADR 0199; spec D-17) - verified `https` App Links
  do not return to their app: Windows sends a browser's `https` link only
  to a packaged app that declares the host and that the site names. File
  types of intent filters are not registered with Windows either (the other
  half of D-17). A scheme another program gives up is noticed only at
  sysd's next start or package change. Proper: file types with the same
  consent; a watch on the registry keys of taken schemes; for `https`
  nothing is known that does not see all of the user's browsing.
  (crates/andruna-sysd/src/links.rs)
- **Handoff details** (ADR 0160, part A) - the denylist is a fixed list.
  Proper: one kept with Windows' own list of dangerous protocols.
  (crates/andruna-sysd/src/uri.rs)
- **Verified site links: what is not read** (ADR 0249) - `include`
  statements of an assetlinks.json (a site that uses only them does not
  confirm its app), and `relation_extensions` (rules by path and query,
  API 35): the filters of the manifest alone decide. The user cannot choose
  an unverified host for an app. The file is fetched also from a host that
  resolves to a private address; the app learns only whether it was
  confirmed. Proper: follow `include` with a limit on the files, apply
  UriRelativeFilterGroups in the system server, a list of the hosts with
  their own switches on the app's page, and the check of the connected
  address that downloads have. (crates/andruna-sysd/src/site_links.rs,
  java/services DomainRules)
- **One app's slow sites delay the others'** (ADR 0249) - one thread reads
  the sites, all of an app before the next app's. An app that names many
  hosts that answer slowly, but do answer, holds up the links of the apps
  after it; until then those links open the browser. Proper: one site of each
  app in turn, with a time budget for each app and a limit on the hosts.
  (crates/andruna-sysd/src/site_links.rs `run`, `read_sites`)

- **Vsync of a process without a window** - an app process started for
  background work serves its Choreographer from a timer at the primary
  display's refresh rate read once at the first connection (60 Hz when
  Windows reports none), not from the compositor clock; a rate change
  later is not followed and the records carry display id 0. The guest's
  `display_event_receiver.cpp` still says such a process has no
  connection (comment only; left to avoid a framework stage rebuild).
  Proper: the compositor clock (DWM) when the session has one, the timer
  only without it, and the comment updated with the next framework
  change. (crates/andruna-app/src/display.rs,
  crates/andruna-compositor/src/vsync.rs, fix/triage-small, ADR 0087
  amendment of 2026-12-06)
- **Raw `syscall` instructions in code written after it is executable** -
  the loader traps those of an object at load, and of other memory when
  the app's `mprotect` makes it executable. Code written into memory that
  is executable already (mapped or kept `PROT_WRITE | PROT_EXEC`), and a
  call whose number is loaded in a way `is_call_context` does not know,
  still reach the NT kernel. Proper: keep writable and executable memory
  apart (a page is one or the other, and is looked at when it is first
  executed after a write). The scan is
  repeated at every load (up to tens of milliseconds for a large library
  whose `0f 05` pairs lie outside its `.eh_frame` functions); proper: keep
  each library's sites by build id beside its other installed data.
  (crates/andruna-linker/src/rawsys.rs, fix/raw-syscall-anker, ADR 0213)
- **Exceptions on a goroutine's stack** - in x86_64 libraries made with Go
  the system calls, the memory they map and the pointer to the running
  goroutine no longer raise one (ADR 0213, amendment of 2026-12-24), but two
  things still do, and Windows writes the
  record over what lies below the goroutine's few KiB: a fault in Go code
  (the runtime turns a nil pointer into a panic, which programs may recover
  from), and a call that stays a trap because the instructions after it
  cannot move. Go code that spins without a system call is also not
  interrupted by the runtime's preemption signal, as signals are delivered
  at system calls. Proper: a stack of its own for exceptions, which Windows
  does not offer; or running such a library in the translator, whose guest
  stacks no exception touches. (crates/andruna-linker/src/rawsys/direct.rs,
  fix/go-calls-without-exceptions)
- **Touchpad gestures pulled by a timer, not tested on a touchpad** - the
  compositor pulls DirectManipulation's updates with a window timer
  (Windows' resolution, about 64 Hz) while a touchpad gesture runs, and
  stops after 500 ms without activity when no end was reported. No CI
  runner has a touchpad, so the scroll speed (64 dp per detent), the 2%
  pinch threshold and the reset between gestures are checked only by the
  unit tests of their logic. Proper: updates on the display's frames
  (the compositor's vsync), and a test with a hardware touchpad (or
  injected touchpad input, if Windows gains it) on the reference machine.
  (crates/andruna-compositor/src/sys/dmanip.rs, compositor.rs
  `touchpad_tick`, fix/uninstall-cleanup-and-pinch, ADR 0217)
- **PowerShell left as a fallback for ending processes** - the installer
  ends the install folder's processes with `andruna-sysd.exe
  --stop-folder`, but falls back to a PowerShell command when no sysd that
  knows it is at hand (a folder an interrupted installation left, or a
  version from before it). A command is not stopped by a script policy,
  but PowerShell itself may be blocked on a managed PC. Proper: drop the
  fallback once every installed version has `--stop-folder`, or ship a
  small signed helper in the installer itself.
  (installer/andruna.nsi `StopAndruna`, fix/uninstall-cleanup-and-pinch)

- **Held package files: updates wait, they do not go around** - an
  uninstall goes on when another program (a scanner, an Explorer
  preview) holds files of the app open without `FILE_SHARE_DELETE`: the
  held files stay in `app\<package>\` behind a `.removed` marker, removed
  at the next start or before the next install of the package, and the
  package name is refused until then. An update cannot move a held file
  aside or put the new one under its name, so it waits up to 30 s for the
  program to let go and is then refused (busy, naming the program as the
  Restart Manager reports it). Proper: code in a versioned directory per
  install (`app\<package>-<random>\`, the guest's `/data/app` path
  following it), so an update and a reinstall go into a fresh directory
  and the old one is removed when it is free; that touches every reader
  of `app\<package>` in sysd, the launcher and the tests.
  (crates/andruna-pkg/src/store.rs `uninstall`, `finish_removals`,
  `wait_for_held`; branch fix/gesher-items)

- **Held data of an uninstalled app, and an older Andruna** - the marker
  `data\.removed-<package>` lists the files that are to be deleted. An
  Andruna from before it does not know it: an app installed again there
  gets the held files. When this one runs again, it deletes only if no file
  was added or written since; else all of it stays, as data the user may
  have kept, and so do held files that the program holding them wrote
  after the uninstall. Proper: the data of each install in a directory of
  its own name, so that no later install can meet it.
  (crates/andruna-pkg/src/store.rs `finish_data_removal`)

## Performance

- **One ANGLE lock for every GL call** - ANGLE is built with
  `angle_force_context_check_every_call` (aosp/angle/CMakeLists.txt): GL
  calls of all threads of a process are serialized and a context switch
  between threads dirties the D3D11 back end's state, because that back
  end keeps one device state per display and Android apps draw from HWUI's
  render thread and their own GL threads at once (Flowit faulted in ANGLE
  without it). Proper: per-context device state in the back end (or
  ANGLE's Vulkan back end on D3D-capable drivers), measured against a game
  with a busy GL thread. Measured with `gl_thread_and_hwui_frame_times`
  (crates/andruna-sysd/tests/native_graphics.rs, ignored by default; Intel
  Arc 140V, 120 Hz, debug host binaries): a GLSurfaceView's GL thread
  making 400 draw calls per frame spends 0.31 to 0.33 ms (p99 0.53 to
  0.57) in onDrawFrame alone and 0.38 to 0.41 ms (p99 0.60 to 0.78) while
  HWUI draws a changing view every frame; the GL thread keeps 8.33 ms
  intervals (p99 8.6 to 8.7), the view 8.37 to 8.49 ms (p99 10.8 to 16.7,
  three runs each). The ANGLE build without the lock gives no baseline:
  the same app faults in ANGLE in every run, with and without the view
  redrawing (7 of 7). ANGLE misses the switch when a thread without a
  context frees one; `eglDestroyContext`, `eglReleaseThread` and the end of
  a current context go through a context of their own for it
  (`SWITCH`, crates/andruna-gles/src/egl.rs). (fix-egl-terminate,
  p5-native-graphics)

- **Binder without spinning** - p50 about 21 us against the 20 us target;
  adaptive spinning is the default to meet it. Proper: fewer cross-process
  wake-ups (shared-memory futex-like wait, priority hints). (ADR 0102)
- **Memory per app** - 87.3 MiB private working set for Editor with its
  window, 81.6 for Notally and 39.7 for the system server, one run on
  2026-12-04 after the shared library views (ADR 0171) and the compact
  symbol table; the clean boot image pages (ADR 0173) came after that.
  The target is 60 MB beyond the app's own use. Open: the graphics memory
  of a window, and not reading `.symtab` at load.
  (docs/plan/memory-baseline.md)
- **App start** - 1.4 to 3 s to onResume or first frame in development
  runs; no optimisation done yet.
- **arm64 translation speed** - JIT only (dynarmic): about 3.8x native x64
  time on the compute benchmark (hash 2x, insertion sort 5x, Mandelbrot
  4x), a host (libc) call about 74 ns; a JNI call into arm64 code costs
  about 240 ns, a callback whose
  address is not a known function start an exception dispatch (2.7 us).
  Blocks are translated ahead from the cache in the background, but the
  translation is redone each run (dynarmic's code cannot be saved).
  Proper: saved ahead-of-time code (an own translator), in the spec's
  background worker process. (ADR 0118 and its amendment)

## Product

- **microG is not in the CI installer job** (ADR 0178) - the job builds
  with `-NoRuntime`, so the staged `microg\` is checked only by release
  builds. Proper: a release-like installer job. (installer/build.ps1,
  .github/workflows/ci.yml, issue 20)
- **microG's check-in: the request is Andruna's, microG's profile is not
  set** - the identity reaches every framework process as `ro.product.*`
  and `ro.build.*` properties, and `checkin.rs` builds the first
  check-in request microG makes from it (the gate test sends that one
  request). Which device profile microG itself picks on Andruna (its own
  "native" profile reads these properties) is not set or checked yet,
  and the request's field numbers are written from the protocol as
  microG uses it, not generated from its definition. Proper: a system
  profile for microG that names the native identity, a check on a real
  install that microG's check-in sends these values, and the request
  checked against microG's protocol definition.
  (crates/andruna-sysd/src/identity.rs, crates/andruna-sysd/src/checkin.rs,
  issue 20)
- **Google account picture not kept** - `GoogleAccount` answers an empty
  `avatar_png`; the account store keeps no picture yet. Proper: microG
  hands the picture it fetched to sysd with the account (user data), and
  sysd answers it. (gms/account-store, ADR 0181)
- **Google tokens without microG's session** (ADR 0181, 0245) -
  `getAuthToken` for the Google account answers only with a token microG
  already issued for the calling app, and `addAccount` opens Andruna's
  sign-in; the sessions of ADR 0245 are used for the accounts of apps.
  Proper: bind microG's authenticator for new tokens too.
  (AccountManagerService.java)
- **Account manager calls not there** (ADR 0245) - `startAddAccountSession`,
  `startUpdateCredentialsSession`, `finishSession`,
  `isCredentialsUpdateSuggested` and `getAuthTokenLabel` answer "not
  supported"; the authenticator's cache for credentials is empty; the time
  of the last authentication is not kept; the question about a token does
  not show the token's label. Proper: the same sessions with the encrypted
  bundle Android gives. (AccountManagerService.java)
- **Sync's back-off is not kept** (ADR 0246) - after a restart a failing
  sync is tried again at once, and the notification about too many
  deletions is not shown (the sync stops, as Android's does before the
  user answers). Proper: keep the back-off with the state, and the
  notification. (SyncEngine.java, SyncService.java)

- **Installer of record: no detection or suggestion dialog yet** (ADR
  0174) - the setting, its storage, the curated list, the exact
  framework values and the report on a manual change are done; the
  detection (the app querying its own install source while the setting
  is off, then `store_intent`, `text` or `exit` within about 10 s), the
  suggestion dialog (once per versionCode, Try / Not now / Don't ask
  again) and the `helped` measurement on the next launch are not. Every
  report sent today has trigger `setting` and helped `unknown`. Proper:
  the system server replies `installer-query <pkg>` from
  `getInstallerPackageName` and `getInstallSourceInfo` when the caller is
  the package itself and the setting is off; sysd records the time,
  matches `market://details?id=` and Play store URLs in `startActivity`
  and the process exit in `Supervisor::ended`, and publishes an event
  the manager turns into the dialog and the `dialog` report; the `text`
  signal needs framework code in the app process (Dialog, Activity and
  Toast text). (java/services Control.java, crates/andruna-sysd,
  ui/src/Andruna.Manager, installer-of-record/code)
- **Installs by apps: what is left** (ADR 0211, amendment of
  2026-12-23) - `setDontKillApp` does not keep the app running (its files
  are replaced in place; proper: a directory per version); writing in the
  middle of a staged file is refused (a descriptor's position does not
  cross processes); what an app writes through its own descriptor is
  measured at its next `openWrite` and at commit, not while it writes; a
  session counts to the limit of 8 per app also as a child and for the 3
  days it is kept (Android: 50 for an app without `INSTALL_PACKAGES`);
  `Session.openRead` is missing. Not yet: a progress or "installed,
  open" window, the start of an install
  request from a pending intent with several activities, and the install
  source's package source (`PACKAGE_SOURCE_UNSPECIFIED`). Proper: each as
  Android has it. (java/services InstallRequests, PackageInstallerService;
  crates/andruna-sysd `app_installs`)

- **Installer of record: the guest test does not run on PRs** -
  `installer_source_app` runs nightly and on demand on x64
  (`framework.yml`, with `java/services` built against the farm's
  framework); a PR runs only the host tests of `java/services`. Proper: a
  PR job with the farm's framework. (.github/workflows/framework.yml,
  crates/andruna-sysd/tests/guest-tests.toml)

- **Starting window** (ADR 0165) - the launcher reads ADR 0109's window
  settings by compiling sysd's `wm/settings.rs` as its own module
  (`#[path]` in `crates/andruna-launch/src/starting.rs`). Proper: move
  the settings files' reader to a small shared crate (or to
  `andruna-compositor::config`). The splash icon is the first frame of an
  animated vector; `windowSplashScreenBrandingImage` and the icon's
  adaptive mask are not drawn. Proper: render them at install with the
  icon renderer (`crates/andruna-pkg/src/theme.rs`).
- **WebView2 processes that hang as they start** (ADR 0288) - in an
  AppContainer a WebView2 process can wait without end for the crash
  handler's pipe, and the page stays empty. The host ends that wait from
  outside, which it recognises by the system call only. Proper: a limit on
  the wait in WebView2; then remove the workaround.
  (`crates/andruna-webview/src/start_wait.rs`)
- **WebView2's crash handler runs** - the host passes `--disable-breakpad`,
  but WebView2 starts its crash handler all the same, and it may keep
  minidumps in the app's `app_webview` folder. Proper: a way to turn it off,
  which WebView2 does not have; until then, find out what it keeps and
  delete it with the app's logs.
  (`crates/andruna-webview/src/ui.rs`, `BROWSER_ARGUMENTS`)
- **An app cannot end a page's process** (ADR 0117) -
  `getWebViewRenderProcess()` returns null, `onRenderProcessUnresponsive`
  gets null in its place, and `onRenderProcessResponsive` is never sent, so
  an app can neither end a page that hangs nor learn that it goes on.
  Proper: a `WebViewRenderProcess` whose `terminate()` ends the view's
  renderer, and the second callback.
  (`java/webkit/src/org/andruna/webkit/WebViewImpl.java`)
- **Bundle targeting** (ADR 0149) - an app's countries and device groups
  are not known, so conditional modules and asset slices for them are left
  out (`crates/andruna-pkg/src/bundle.rs`).
- **APKs of 4 GiB inside a bundle** (ADR 0149) - a bundle file may be
  zip64, but each APK in it keeps Android's rule (no zip64), and a bundle
  is mapped whole to be read, so it needs that much address space, not
  memory. No change planned: Android installs no such APK either.
- **Toasts with a view need the app's window** (ADR 0200) - a custom-view
  toast, and every toast of an app that targets Android 10 or older, is a
  window inside the app's task window. With no task window it is not shown
  (Android 11 and later refuse it for apps in the background too; for an
  older target it is counted as missing). Proper: a top-level window for
  such a toast, like the text bubble's.
  (java/services/src/org/andruna/server/NotificationManagerService.java)
- **A dismissed notification stays active for the app** (ADR 0200) - when
  the user dismisses a notification in Windows, the app's `deleteIntent`
  is not sent and `getActiveNotifications` still lists it. Windows reports
  no dismissal to an unpackaged app's notifications. Proper: compare
  `AppNotificationManager.GetAllAsync` with the active ones now and then,
  and tell the system server what is gone.
  (ui/src/Andruna.Manager/Notifications/ToastPresenter.cs)
- **Notification images from Andruna's own providers** (ADR 0200) - an
  icon or picture behind a content address is read only from the app's own
  provider or one exported to it. Addresses of providers the system server
  itself answers (the media store) give no image, nor does a big picture
  that names a resource; the notification shows without it.
  (java/services/src/org/andruna/server/NotificationImages.java)
- **An app's first replacing rename can wait 20 s** - on a PC with a
  third-party virus scanner the first `rename` over an existing file in a
  process of a program it does not know waits up to 20 s at times (measured in
  the system server, in sysd and in an unrelated new program, ADR 0204).
  The system server's services (ADR 0204) and the stores of sysd that apps
  wait for (ADR 0206) no longer do. An app that saves its
  preferences probably does, on its main thread when it goes to the
  background; not measured. Proper: measure it in an app, sign
  with a certificate scanners trust, and report the program to their vendors.
  (crates/andruna-lx/src/sys/file.rs, `rename`)
- **Window placements have a writer of their own** - beside the writer of the
  other stores (ADR 0206), as the code of the placements was being changed
  elsewhere. It replaces the file itself, so where the first replacing rename
  waits 20 s, an Andruna that is closed before that loses the last places of
  its windows, as the other stores did before ADR 0204 kept their states
  beside the files. Proper: save them with `FileWriter::keep`, which then also
  needs to drop what waits for a package that is uninstalled.
  (crates/andruna-sysd/src/wm/placements.rs)
- **No screen for an app's notification channels** (ADR 0200) - channels
  are kept, but the user can change none of them: there is only the
  app-wide switch. Proper: the channels in the manager's app page (D-14).
- **Socket pairs between apps** - Binder passes pipes and
  sequenced-packet socket pairs (ADR 0260), but refuses an end of a stream
  or datagram pair (`ParcelFileDescriptor.createSocketPair`), and
  descriptors sent over a passed socket (`SCM_RIGHTS`) are dropped. Only
  sysd can be the other end of a stream, and pass descriptors on it
  (ADR 0268). Chromium gives each of its child processes an end of a stream
  pair and sends shared memory over it: the call fails, and the browser ends
  itself about 35 s after it opened a page. Proper: bridge them over the
  framed channel of named sockets (ADR 0272), which has half-close and
  handles; but its sender opens the receiving process to give it a handle,
  which an isolated process (another container and user id) may not do, so
  those handles have to go through sysd. (crates/andruna-lx/src/hostsock.rs,
  crates/andruna-lx/src/socket/channel.rs, crates/andruna-binder-device)
- **Kinds of descriptors between an app's processes** - over a named local
  socket (ADR 0272) internet, stream and datagram sockets, directories,
  eventfds, epoll and timers are `EOPNOTSUPP`, and a file's position is not
  shared after it was passed. Proper: duplicated Winsock sockets
  (`WSADuplicateSocket`), directories by handle, eventfds on a shared section,
  and socket ends over a channel of their own.
  (crates/andruna-lx/src/passed.rs)
- **A descriptor sent to a socket that closes just then** (ADR 0272) - its
  handle stays open in that process until it ends, when the message came after
  the last look into the pipe. Proper: the receiver fetches a handle from the
  sender when it takes the message. (crates/andruna-lx/src/socket/channel.rs)
- **A process killed while it sends a descriptor** (ADR 0272) - between the
  duplicate in the receiver and the message that tells of it, the handle stays
  open there until the receiver ends; when it is the write end of a pipe, its
  reader never sees the end. Proper: the receiver fetches the handle, with a
  fallback for a sender that is gone.
  (crates/andruna-lx/src/socket/channel.rs)
- **Threads of named local sockets** (ADR 0272) - each name has a thread that
  waits at its door, and each connection one per side. Proper: one completion
  port per process. (crates/andruna-lx/src/socket/names.rs, channel.rs)
- **A caller asks a full socket again** - when the queue of a listening or
  datagram socket in another process is full, `connect` and a first `sendto`
  look again every 5 to 40 ms. Proper: the door keeps the caller and answers
  when there is room. (crates/andruna-lx/src/socket/names.rs)
- **Datagram sockets that are connected** hear every sender, and a stream
  whose peer closed with unread data ends without `ECONNRESET`, within a
  process and between two. (crates/andruna-lx/src/socket.rs)
- **Window size before the manifest** - a task window opens before the
  system server reports the activity's orientation and resizability, so a
  window at its preset size can resize once when they arrive. Proper: read
  those attributes from the package database before opening. (ADR 0109)
- **Remembered placement** - the maximized state and Snap arrangement are
  not remembered (the snapped size is); a "Reset saved size" while the app
  runs is overwritten by the next move of its window. (ADR 0109)
- **Absent device features** (ADR 0125) - `appwidget` has no widget host; `search` indexes no searchable
  activities; `launcherapps` keeps change listeners but never calls them.
  (`power` and `thermalservice` are ADR 0123's.)

- **Location** (ADR 0136) - updates are one request to Windows per
  registration and interval (at least 1 s), not one shared stream; passive
  requests get the last position every 10 s. Not done: the "Precise"
  switch of Android 12's dialog (the app gets what it asked for), the
  `PROVIDERS_CHANGED` and `MODE_CHANGED` broadcasts,
  geofences, GNSS status and measurements, the geocoder, and "while using
  the app" (background services also receive positions; background
  location is never granted instead). `android.hardware.location.gps` is
  never declared, even with a GNSS device. The permission dialog waits for
  Windows' first answer (up to 4 s). Apps that get positions only through
  Google Play services' fused location by `PendingIntent` get none until
  microG's location (ADR 0153; the other forms are Andruna's, ADR 0209).
  Proper: a shared position stream in sysd (`PositionChanged`), the precise switch, foreground tracking from
  the activity manager, and the broadcasts.

- **A chosen place and microG** (ADR 0145, ADR 0153, ADR 0209) - since
  ADR 0209 stage 1 Andruna answers the fused location requests an app sends
  microG, except updates by `PendingIntent`: for those microG's own request
  reaches sysd, and the app gets the place of all apps, or the real
  position. A place for all apps reaches microG only when it starts, and
  its `gps` requests (ADR 0210). The picker and the app page say so once such
  updates were seen (before that, a general sentence). Proper: ADR 0209
  stage 3.

- **Fused location answered by Andruna: what stage 1 leaves out** (ADR
  0209) - the request's granularity is not passed on (an app that holds
  the precise location and asks for coarse granularity gets the precise
  position), nor its work source, throttle behavior or `waitForAccurate`;
  `flushLocations` answers at once. Geofencing, activity recognition, the
  settings check and `PendingIntent` updates stay microG's (stages 2 and
  3). The path of Google's client library is checked by hand with a
  third-party app's official release, not in CI, since that library may
  not be redistributed; CI uses microG's client classes. Proper: the
  granularity through `LocationRequest` once the system server honors it
  per request, stages 2 and 3, and a client library check that may run in
  CI if one becomes allowed.

- **App ops** - notes are not kept (no usage history), and the watchers of
  active, started and noted ops are not told (those of modes are). Proper:
  Android's attributed op history and its watchers.
  (java/services/src/org/andruna/server/AppOpsService.java)

- **Window chrome** (ADR 0145) - the bottom bar cannot be hidden (no
  window chrome setting in the manager); its buttons and the caption's
  back button are UI Automation buttons but not keyboard-focusable (Back
  is Alt+Left or Esc). Proper: a setting kept by the manager's settings
  writer, and focusable chrome buttons with a focus ring.

- **HIDL without its transport** - the framework's HIDL packages (the CAS
  interfaces that MediaCas falls back to, constants of the others) are
  declarations written by `aosp/framework/gen_hidl.py`: no Proxy, no
  parceling, no hwbinder natives, and `getService` throws what libhidl
  throws when a service does not exist. Of MediaDescrambler's natives only
  native_init exists, since no descrambler can be created. Proper: none
  needed while no HIDL or CAS service can exist on a PC; hidl-gen's output
  and those natives if one ever does.
  (fix/framework-stubs)

- **MediaParser's metrics are dropped** - libmediaparser-jni.so is
  Andruna's (`aosp/guest/mediaparser_jni_dropped.cpp`): its one native
  sends a record to the media.metrics service, which does not exist, as
  libstats_jni.so does for statsd. Proper: the module's JNI on
  libmediametrics when that service exists. (fix/framework-stubs)

- **The photo picker is the Windows file dialog** - `ACTION_PICK_IMAGES`
  and `ACTION_PICK` of images or videos open it for pictures and videos,
  read only. It has no limit of its own: when the user chooses more than
  `EXTRA_PICK_IMAGES_MAX`, the app gets the first ones and the user is not
  told; `EXTRA_PICK_IMAGES_IN_ORDER`, the launch tab and the accent color
  are ignored, the URIs are the documents provider's, and the embedded
  picker does not exist. `ACTION_PICK` of a contact is not answered.
  Proper: the dialog refuses to close with too many (IFileDialogEvents'
  `OnFileOk`) and says how many the app takes. (Pickers.java,
  ui/src/Andruna.Manager.Core/Dialogs/WindowsFileDialog.cs)
- **DownloadManager, first stage** (ADR 0220) - sysd downloads with
  WinHTTP and retries and resumes as Android (amendment of 2026-12-23),
  but: the network is the PC's default one as Windows reports it, not
  bound per download or app, and a size limit for metered networks
  (Android's `download_manager_max_bytes_over_mobile`) does not exist;
  a completion broadcast can come twice when the system server is killed
  in the moment between sending it and writing that it was sent, or when
  the disk refused the state before; a system server killed between the
  making of a file and the writing of its row leaves a partial file (the
  download takes a numbered name); a name Windows does not take (`a:b`)
  fails the download, where Android replaces the characters; the id
  of a removed download can be given again after a restart when it was
  the highest one; no network
  security config check (cleartext is allowed for every app); the
  extension of a name taken from the URL or `Content-Disposition` is not
  reconciled with the media type; the destinations an app may not name
  in Android 10 and later (`DESTINATION_EXTERNAL`, the system cache) are
  refused rather than mapped; stopping a stalled read takes up to the
  20 s receive timeout; `addCompletedDownload`, the Downloads UI, media
  scanning (`allowScanningByMediaScanner`), `setRequiresCharging` /
  `setRequiresDeviceIdle` (ignored: a PC is always on power for this),
  and `COLUMN_LOCAL_FILENAME` for apps that target below Android 7 (null)
  are not done. Proper: the app's network security config, ids that are
  never given twice (Android's `AUTOINCREMENT`), and the items above.
  (java/services DownloadsProvider.java, crates/andruna-sysd/src/downloads, fix/download-manager)

- **System services of a PC** (ADR 0139) - `media_metrics` stays null
  (no media.metrics service runs);
  `ACTION_BATTERY_CHANGED` is current when read but
  not sent on changes; the form of address an app sets for itself
  (`GrammaticalInflectionManager`) is not kept and changes no
  configuration; an app's VPN is declined and the PC's USB devices are not
  offered to apps; a change of an app's own locales reaches a process
  of the app without a running activity only at its next activity or
  process; an activity that handles `locale` gets the new resources but
  its `onConfigurationChanged` was not seen to run in the services test
  (the change was sent as an activity configuration change; the cause in
  the client is not found yet). Proper:
  the battery broadcast on sysd's power
  line, the form of address kept like the locales, the process
  configuration sent to every process of the package,
  the handled locale change reaching `onConfigurationChanged` (then
  check `changed=true` in `system_services.rs` again).

- **WebView provider package** (ADR 0144) - `org.andruna.webkit` is not
  listed by `getInstalledPackages` (as the platform package is not), and an
  app that loaded WebView is not stopped when WebView2 updates under it
  (the package reports the new version within 5 seconds, the app's WebView
  keeps the old runtime). Proper: the system packages in the installed
  list, and sysd stopping apps with a loaded WebView on a runtime update,
  as Android's package dependency does
  (`java/services/src/org/andruna/server/WebViewPackage.java`).

- **Data directory check before each start** - sysd checks the data
  directory, the guest directories and their parents and `tmp` (about a
  dozen descriptors) and repairs those; the directory layout marker
  (`app\<package>\dirs-layout`) is gone. A deeper directory or file of
  the app's own with a protected DACL that leaves the package out (set by
  hand, or restored that way) is not found: re-securing the data
  directory reaches only the entries that inherit. Proper: when the
  check repairs anything, walk the whole data tree (without following
  reparse points) and let protected entries inherit again.
  (crates/andruna-sysd/src/appcontainer/mod.rs `prepare_for_start`,
  p4-data-dir-repair)

- **Report worker tests run on fakes** - the handlers are tested in Node.js
  against fakes of GitHub, the cache, KV, R2 and the Durable Object, not in a
  Workers runtime. Proper: the same tests in a local Workers runtime.
  (services/report-worker, p4-report-send, ADR 0161)

- **The launcher's log writer** - andruna-launch writes `launch.log`
  with a small logfmt writer of its own (64 KB, one rotated file), a
  second copy of sysd's format and timestamp code, because the launcher
  does not link sysd. Proper: one shared logging module (in a small
  crate both use). (crates/andruna-launch/src/log.rs, fix/triage-small)

- **Joystick: center chosen only in the window** - the stick's center is
  chosen with "Set stick position" in the window menu; the manager can
  only reset it, and nothing on screen shows where the stick is or how
  large it is. The finger jumps from the center to the circle in one move.
  Proper: the manager's button asks sysd to start the choice in the open
  window, a translucent overlay shows the stick while choosing and while
  steering, and a game that needs it gets intermediate moves.
  (crates/andruna-compositor/src/input/joystick.rs, compositor.rs
  `pick_anchor`, ADR 0228)

## Tests and CI

- **Upgrade test: the installer mode needs a profile without Andruna** -
  the installer and sysd in product mode always use the user's
  `%LOCALAPPDATA%\Andruna`, so `tests/upgrade/run.ps1 -Mode Installer`
  refuses to run where that folder exists and runs only on CI runners or
  in Windows Sandbox; on a developer PC only `-Mode DataRoot` (sysd with
  `--root`, no installer) runs. The fixture of the in-process test is one
  release's data root and does not grow by itself. Proper: a data root
  override both the installer (`DATA_DIR`) and sysd honor for test
  installs, so the installer mode runs isolated anywhere; a fixture per
  release, captured by the release step. (tests/upgrade,
  crates/andruna-sysd/tests/upgrade.rs, branch test/upgrade-in-place)

- **Background driver pictures and idleness** - a minimized window's
  screenshot is its DirectComposition tree composed in a capture host, so
  WebView2 views (separate windows) are missing from it; `wait-idle` means
  "input handled and two screenshots 150 ms apart equal", not the app's
  message queue being idle. Proper: WebView2's own capture
  (`CapturePreview`) composited in, and an idle signal from the app's
  looper through the system server. (p6-background-driver, ADR 0164)
  DWM draws the caption buttons only on the window itself, so in that
  picture their area is filled with the caption color, without the
  glyphs (nothing is filled without a caption color, where the backdrop
  shows). Proper: the buttons drawn from the theme's glyphs, or the
  picture taken from the restored window off screen.
  (crates/andruna-compositor/src/sys/gfx.rs, aow/followups-15)

- **arm64 translation test objects** - `crates/andruna-linker/tests/xlate`
  is compiled by the test itself with llvm-mingw's clang against the farm's
  x64 and arm64 sysroots. Proper: a farm stage that builds both and a CI
  job that runs the test. (p5-arm64-xlate)

- **Timing test tolerance** - `display_events` uses the slow-adapter bound
  on CI runners. Proper: a hardware runner for timing tests.
- **End-to-end tests not on PRs** - the headless, window, clipboard and
  notification tests run nightly and on demand on x64 (`framework.yml`),
  not on PRs. On arm64 only the framework tests and the installer's
  end-to-end test run, not the sysd guest tests. `audio_app` and
  `audio_giant_stopwatch` run only locally, because the runners have no
  sound device. (crates/andruna-sysd/tests/guest-tests.toml)
- **Manager end to end in CI** - `tests/manager-e2e/run.ps1` runs in CI
  without the guest, so Open and uninstalling a running app are checked
  only locally (`-Launch`); it uses the committed test app, not a real
  one. Proper: the guest on the CI runner (farm artifacts) and `-Launch`
  there. (p4-clear-data-followups)
- **Window reference image** - one reference screenshot with a tolerant
  comparison. Proper: per-DPI references and a pixel-diff policy.
- **Test directories outside the profile ledger's sweep** - tests that make
  AppContainer profiles take their data directory from
  `appcontainer::ledger::test_data_dir` (`%TEMP%\andruna-t\<pid>-<start>`,
  swept by the next test process when its owner no longer runs). Tests
  without profiles still use their own `%TEMP%` names (for example
  `andruna-pkg-db-<pid>`, `andruna-docs-*`) and leak them when killed; spike
  S7's fixed profile `andruna.s7.test` is not in a ledger and is only
  removed by `cargo xtask clean-profiles --apply` or `s7 cleanup`. The
  proper fix: one shared test-directory helper (a small dev-only crate)
  used by every crate's tests. (p6-profile-ledger, ADR 0162)
- **Google wire goldens copied into the manager's tests** -
  `ui/tests/Andruna.Manager.Tests/GoogleWireTests.cs` holds the lines of
  `crates/andruna-ipc/tests/golden/v1-google.txt` a second time and
  checks them against the file only when it exists. Proper: read the
  file, as `GoldenWireTests` does.
- **Google page not in the manager end-to-end run** - the page is checked
  by view model tests against a test sysd and by screenshots; the CI
  manager end-to-end run uses a sysd without the Google account requests.
  Proper: a step in `tests/manager-e2e/run.ps1` that opens the page and
  checks the tier once sysd answers them. (gms/manager-page)
- **What microG sends without an account is not captured on the wire** -
  ADR 0182 lists the check-in, the push registration and the push
  connection from microG's published behaviour, the endpoints in its
  pinned files and `crates/andruna-sysd/src/checkin.rs`; nobody has yet
  recorded microG's traffic on a running Andruna with no account (when
  the check-in runs, how often, which fields, whether anything else is
  contacted). Seen so far: with a fresh profile the pinned microG has
  device registration off (`checkin_enable_service`): a sign-in asks for
  Google's page without a check-in (`crates/andruna-sysd/tests/microg_app.rs`),
  and its other callers check the same setting, which ADR 0182 and the
  privacy text do not say. Proper: a release check that records it (a
  proxy through the user's proxy settings, ADR 0148) and corrects the
  privacy page and the terms if they differ. (gms/microg-default, ADR
  0182)
- **microG announced to a live system server only at the line level** -
  `crates/andruna-sysd/tests/microg_default.rs` checks the lines the
  supervisor sends when microG is shown, against a pipe in place of the
  system server; hiding it at runtime (`package-reset ... removed`) and
  the system server's answer to both are not run with the guest. Proper:
  a framework test that turns microG off and on while the system server
  runs and checks `PackageManager` from an app. (gms/microg-default)
- **What is open is guessed from processes** - the updater decides that no
  app is open from the windows and processes of the install folder
  (`InstalledWork`): a process of a package other than `android`, microG
  and its store counts even without a window, because sysd's `Status`
  counts microG as a host and does not say why a process lives. It errs on
  the side of waiting: an app process that sysd keeps for speed (ADR 0187,
  later stages) holds a waiting update back. The package of a process is
  read from the display name of its AppContainer profile. Proper: a sysd
  request that says which processes work for the user, from the process
  ranking of ADR 0187. (ui/src/Andruna.Manager.Core/Updates/RunningWork.cs,
  feature/auto-update, ADR 0193)
- **An update downloads the whole installer** - about 410 MB for both
  architectures, of which a PC needs one. Proper: an installer per
  architecture for updates (about half), and later only what changed.
  (feature/auto-update, ADR 0193)
- **The updater's real path from release to release is not tested** -
  tests cover the updater with stand-in installers and the installer with
  stand-in programs; nothing updates a full Andruna with the guest to
  another full build, with apps open and microG running. Proper: a step in
  `tests/e2e/run.ps1` that installs one build, updates to a second with
  `/UPDATE`, and runs an app after it. (feature/auto-update, ADR 0193)
- **No watchdog for an account added outside the manager's sign-in** (ADR
  0191) - sysd bounds microG's sign-in screen only when the management app
  opened it. The same screen opened from microG's own settings can still
  wait without an end, and uses microG's common WebView profile. Proper: sysd treats every start of microG's sign-in
  activity as a sign-in (its own profile, the limits, the message in a
  dialog). (crates/andruna-sysd/src/gms/signin.rs)
- **Dangerous permissions of apps are asked for by name** - the question
  about a permission that another package declares as `dangerous` shows the
  permission's name, not its declared label, description or declaring app,
  and each is asked for on its own, also when their declarations share a
  group. A grant is kept when the declaring package is removed, and counts
  again when a package declares the name again. Proper: the declared label
  and group in sysd's dialog, and the grant dropped with the declarer.
  (ADR 0196) (crates/andruna-sysd/src/permissions.rs)
- **A job does not keep the addresses of its clip data** -
  `JobInfo.Builder.setClipData` with grant flags gives nothing of its own:
  the job reads such an address only while the app still holds the grant it
  got it with. Proper: give it when the job is scheduled, with the job as
  the owner, and end it when the job is done. (ADR 0196)
  (java/services/src/org/andruna/server/JobSchedulerService.java)
- **Overlay windows stay in the app's window, and nothing follows
  Settings.System** - a `TYPE_APPLICATION_OVERLAY` window shows only inside
  its app's own task window, so a floating button is gone when that window
  is minimized; and the system settings apps write (screen brightness and
  timeout, ringtones, font scale) are kept and read back, but Andruna
  follows none of them. Proper: overlay windows of their own, and the
  settings that make sense per app window applied to it.
  (WindowSession.java, SettingsProvider.java, ADR 0203)
- **Settings that follow the PC change without a word** - an observer of
  `location_mode`, `wifi_on` or `bluetooth_on` is not told when Windows
  changes them; who reads them gets the value of now. Apps listen to the
  broadcasts of these services. Proper: `SettingsProvider.globalChanged`
  from each service, as for `auto_time`. (DeviceSettings.java, ADR 0203)
- **Memory of an app's process from the system** -
  `ActivityManager.getProcessMemoryInfo` answers one record for each
  process asked for, with 0 in every figure: the system server is another
  process and Windows gives it no detail of an app's memory. Proper: sysd,
  which owns the app's process, gives its private and shared sizes over the
  control channel, for the caller's own processes only, as Android does.
  (java/services/src/org/andruna/server/ActivityManagerService.java)
- **Processor details an app reads from files** - `/proc/cpuinfo` has no
  `CPU implementer` and no part number on arm64, and
  `/sys/devices/system/cpu/cpu<n>` is empty (no frequency limits). An arm64
  app translated on an x64 PC reads the PC's own x86 `/proc/cpuinfo`, not
  the arm64 features it can use. Proper: the identification register and the
  nominal speed from Windows' registry, and the translator's features for
  code it translates. (crates/andruna-lx/src/cpuinfo.rs, fs/proc.rs)
- **Sizes of packages are not measured** -
  `StorageStatsManager.queryStatsForPackage` and `queryStatsForUid` fail with
  the `IOException` they declare, also for the caller's own package. Proper:
  sysd measures the package's code, data and cache directories (with a
  cache, the walk is slow) and answers through the broker channel.
  `StorageManager.getCacheSizeBytes` fails the same way.
  (java/services/src/org/andruna/server/StorageStatsService.java)
- **No cache is cleared for an app that allocates space** - Android deletes
  other apps' cached files above their quota to make room for
  `StorageManager.allocateBytes`, and counts them in `getAllocatableBytes`.
  Here only the free space of the Windows drive counts, and the request
  fails when it is not enough. Proper: with the sizes above, sysd clears the
  caches of apps that are not running.
  (java/services/src/org/andruna/server/StorageManagerService.java)
- **A virtual display is display 0** - `DisplayManager.createVirtualDisplay`
  is not implemented, and its 0 is a valid display: the app gets a
  `VirtualDisplay` whose display is the default one, and nothing is drawn on
  its surface. Proper: a display of the app's own whose windows the
  compositor draws on that surface; until then null, Android's answer when a
  display cannot be created, once it is known what an app that shows a
  presentation on it does then.
  (java/services/src/org/andruna/server/DisplayManagerService.java)
- **The Wi-Fi adapter's bands are not known** - an app is told 2.4 GHz only
  (`WifiManager.is5GHzBandSupported` is false on every PC). Proper: the
  adapter's physical types from Windows, in sysd's `wifi` line.
  (java/services/src/org/andruna/server/WifiService.java)

## Saved passwords (ADR 0208, stage 1)

- **The list's place is polled** - while a list is up sysd looks at the
  app's window ten times a second to follow it, and takes the list away
  and shows it again after a move. Proper: window events from the
  compositor and the window channel, and a "move" of a standing dialog.
  (crates/andruna-sysd/src/passwords/mod.rs, supervisor.rs `passwords`)
- **The list has no keyboard** - the app's field keeps the focus, and the
  arrow keys do not go into the list; a screen reader finds it only as a
  window. Proper: the autofill service takes the unhandled keys the app
  reports (`dispatchUnhandledKey`) and sysd passes them to the list.
  (java/services/src/org/andruna/server/AutofillManagerService.java,
  ui/src/Andruna.Manager/Notifications/SignInOfferWindow.cs)
- **Steps of a sign-in in separate activities** - the user name of an
  earlier activity is not known, so the question to save has the password
  alone. Proper: sessions of one task linked, as Android's
  `FLAG_DELAY_SAVE` does. (AutofillManagerService.java)
- **A copied password outlives a killed sysd** - the minute is counted in
  sysd; a normal end clears the copy, a killed process does not. Proper:
  the next start clears a copy of ours that is still the clipboard's.
  (crates/andruna-sysd/src/passwords/mod.rs)

## Contacts provider (ADR 0231)

- **Contacts are read only** - an insert, update or delete by an app with
  WRITE_CONTACTS changes nothing and says so. Proper: a contact list of
  Andruna's own in Windows' store (`ContactList`), which apps write to, after
  the maintainer decides it. (ContactsProvider.java,
  crates/andruna-sysd/src/contacts.rs)
- **Empty tables** - groups, the user's profile, frequent contacts, settings,
  vCards and the whole API before Android 2.0 (authority `contacts`) have no
  rows although there are contacts. Proper: views of the same rows for the
  legacy API, vCards made from them, the profile from Windows' own "me"
  contact. (ContactsProvider.java `rowsOf`)
- **Windows' store from a program without a package** - it works, but
  Windows' documentation does not promise it. Whether its change event
  always comes is not known either, so the store is read again when the
  last read is 30 seconds old; a change nobody reported reaches observers
  only with the next query. Proper: a source Windows documents for desktop
  programs, when there is one. (crates/andruna-sysd/src/contacts.rs)
- **All contacts are sent at each change** - the whole list, not what
  changed, and the tables are made again. Proper: Windows' change tracker.
  (crates/andruna-sysd/src/contacts.rs, ContactsProvider.java `refresh`)
- **A photo opened with `openFileDescriptor`** - the app gets shared memory,
  whose size it sees rounded up to pages (zeros after the picture); as a
  stream or an asset descriptor its length is exact. Proper: the exact size
  of a shared memory object passed over binder. (ContactsProvider.java
  `file`, crates/andruna-lx/src/shm.rs)
- **Photos in a query** - `data15` of at most 100 photos of 256 KB or less
  is filled per query; opening a photo's address always works. Proper: a
  cursor window that reads them as rows are read. (ContactsProvider.java
  `loadPhotos`)
- **Column sets from ContactsContract's interfaces** - each table's
  columns are those its documentation names, not the provider's own
  projection maps, and a requested column the provider does not know is
  returned empty instead of refused with IllegalArgumentException.
  Proper: the projection maps of each table, with unknown columns refused.
  (java/services/src/org/andruna/server/ContactsTables.java)
- **Permission checked at the call, not at acquire** - Android refuses an
  app without READ_CONTACTS or WRITE_CONTACTS (and without a grant under the
  authority) already in `getContentProvider`; here the provider's calls
  refuse. Proper: the activity manager checks a system provider's read and
  write permissions when it hands the provider out.
  (java/services/src/org/andruna/server/ActivityManagerService.java,
  ContactsProvider.java)

## Windows' share sheet (ADR 0229)

- **A closed sheet is guessed where Windows does not tell** - without
  `ShareCanceled`, the sheet counts as closed once the app's window has been
  in front again for 1.5 seconds; with no such sign the share waits up to
  10 minutes with the app's activity paused. Proper: an event of the sheet's
  own window. (crates/andruna-sysd/src/share/win.rs `wait`)
- **Shared files are cleaned up by time** - they stay 24 hours after a
  choice, checked only at the next share and at sysd's start; a share that
  needs their room deletes the oldest before that, also when its target did
  not read them yet (one that has a file open keeps it). Proper: delete them
  when the target is done (`DataPackage.Destroyed`). (crates/andruna-sysd/src/share/mod.rs)
- **Slow providers hold the room of shares** - a file that is copied for a
  share has all the bytes it may have reserved until the copy ends, as its
  size is not known. A provider that gives nothing for 60 s ends it, but one
  that gives a byte now and then does not, and two such files keep other
  apps from sharing files. Proper: a bound per app, or room reserved as it is
  written. (crates/andruna-sysd/src/share/mod.rs `room`,
  java/services/src/org/andruna/server/WindowsShare.java)
- **HTML and links are shared as plain text** - `EXTRA_HTML_TEXT` is not
  passed on and a text that is a link is not offered as one. Proper:
  `SetHtmlFormat` and `SetWebLink`. (java/services/src/org/andruna/server/WindowsShare.java,
  crates/andruna-sysd/src/share/win.rs)

## Text to speech (ADR 0239)

- **Two unit tests load Windows' voices into the test process** -
  `windows_voices_speak` and `a_stop_cancels_windows`. A voice that crashes
  ends the whole test program (seen once in CI, arm64, 0xc0000409, with a
  program that had passed before). The product has them in processes of
  their own (ADR 0287). Proper: both go through the helper, as
  tests/speech_helper.rs does. (crates/andruna-sysd/src/speech.rs)
- **Only TextToSpeech reaches the engine** - an app that finds the engine's
  service and binds it itself with `bindService` gets false. Proper: hand such
  a connection the same in-process engine. (SpeechPackage.java,
  patches/frameworks/base/0013)
- **The whole utterance before its first sound** - Windows gives the stream
  when the synthesis is complete, so a long text starts later (about 0.7 s
  for 4000 characters). Proper: synthesize sentence by sentence.
  (crates/andruna-sysd/src/speech.rs)
- **A voice's process has the user's rights** (ADR 0287) - it is apart from
  sysd, but not in a container: a voice of another maker can do what a
  program of the user's can, as in any Windows program that speaks. Proper:
  an AppContainer, once every kind of voice is known to load in one.
  (crates/andruna-sysd/src/speech/helper.rs)
- **Rates below 0.5 and above 6, pitches above 2** - they are held to Windows'
  limits instead of refused. Proper: stretch the sound beyond them.
  (crates/andruna-sysd/src/speech.rs `RATE`, `PITCH`)
- **`TtsSpan` is ignored** - the text is spoken as written. Proper: SSML's
  `say-as` for the spans that have one.
  (patches/frameworks/base/0013 `synthesize`)
- **The default engine cannot be changed** - Windows' voices are the default
  also when the user installed another engine; an app must ask for that one
  by name. Proper: a choice in the manager, given as
  `Settings.Secure.TTS_DEFAULT_SYNTH`. (SpeechPackage.java)
- **No news of an installed voice** - `ACTION_TTS_DATA_INSTALLED` is not
  sent; an app sees a new voice when it asks again, three seconds later at
  most. Proper: watch Windows' list. (TextToSpeechManagerService.java)
- **The languages Windows offers are a fixed list** - read from Microsoft's
  page on 2026-12-23; a language added since is `LANG_NOT_SUPPORTED` until
  its voice is installed. Proper: ask Windows for its optional features.
  (SpeechVoices.java `OFFERED`)
- **`ACTION_GET_SAMPLE_TEXT` has no answer** - no activity handles it, so an
  app that asks for a sample sentence finds none. Proper: a sentence for each
  language Windows offers. (SpeechPackage.java)
- **Voice data is always Windows'** - `ACTION_CHECK_TTS_DATA` and
  `ACTION_INSTALL_TTS_DATA` without a package go to Windows' voices also when
  the user installed another engine that handles them. Proper: Android's
  choice between the two. (PackageManagerService.java `resolveIntent`,
  UriHandoff.java)
- **The default speech recogniser cannot be changed** - it is the one
  installed first. The notification about the microphone names the
  recogniser, not the app it listens for. Proper: a choice in the
  management app, kept by sysd, and both names. (java/services
  Recognizers, ADR 0285)

- **A speech session ends with a binder, not a process** - the calls are
  one-way and name no pid, so an app that passes another app's binder as its
  token keeps its own sessions counted after its end. Proper: end the
  sessions of a uid with its last process. (java/services
  RecognitionSession, ADR 0285)

- **The voices' binder is written twice** - its codes and parcels are in the
  framework patch and in the service, and nothing but the guest test compares
  them. Proper: an AIDL interface both are built from.
  (patches/frameworks/base/0013, TextToSpeechManagerService.java)
- **No event for the words of a file** - `synthesizeToFile` reports no
  `onRangeStart`, because Android's `FileSynthesisCallback` would report wrong
  numbers. Proper: fix the order there and send the events.
  (patches/frameworks/base/0013 `read`)

## NFC on a PC/SC reader (ADR 0230)

- **No NDEF** - a tag never has the `Ndef` technology, with or without
  `FLAG_READER_SKIP_NDEF_CHECK`, and `NDEF_DISCOVERED` is never sent.
  Proper: the NDEF application of type 4 tags over `IsoDep`, and type 2
  tags through the reader's storage card commands. (NfcService.java)
- **No card emulation** - `android.hardware.nfc.hce` is not declared and
  `CardEmulation` does not exist. PC/SC has no standard way to emulate a
  card. Proper: none known for common readers.
- **A card starts no app** - only reader mode and foreground dispatch get
  cards; the manifest's `TECH_DISCOVERED` and `TAG_DISCOVERED` filters are
  not looked at. Proper: Android's tag dispatch with the chooser.
  (NfcService.java `deliver`)
- **ATQA and SAK not known, raw frames fail** - `NfcA.getAtqa()` is empty,
  `getSak()` says only ISO 14443-4 (0x20) or not, `NfcA` and `NfcB`
  `transceive` fail, and storage cards (MIFARE Classic, Ultralight) give
  their UID only. ISO 14443-4 commands that are not APDUs depend on the
  reader. Proper: the vendor commands of common readers.
  (crates/andruna-nfc, NfcService.java)
- **Contactless readers known by name** - a reader with a name that says
  nothing counts only after a contactless card was on it, and that is
  forgotten when sysd ends. Proper: remember such readers.
  (crates/andruna-nfc/src/pcsc.rs)
- **A reader connected after the start** - without a reader at the start
  NFC comes only with the next start of the system server. Proper: tell
  the user in the manager and offer the restart. (NfcService.java)

- **The Google account's viewers are kept by name** (ADR 0238) - when the
  account file cannot be written at an uninstall, that is only logged, and
  a later app of the same name would see the account. Proper: keep the
  app's signer with the choice, as the accounts of apps keep the uid.
  (crates/andruna-sysd/src/gms/)

- **Printing** (ADR 0242) - no preview; pages are printed as pictures of at
  most 300 dots per inch; the size `PrintManager.print` was given is only
  the dialog's default, and per-page sizes are scaled to the paper; Windows'
  dialog stays open when the app ends while it is shown. Proper: a preview in
  Windows' own print window from pages the app renders, vector output
  from a converter in the app's container, and closing the dialog.
  (crates/andruna-sysd/src/print, PrintManagerService.java)
- **Split permissions** (ADR 0134) - of what Android adds to an older app's
  requests, only notifications and reading for writing files are added.
  An app that targets API 32 or lower and looks for `READ_MEDIA_IMAGES` is
  told that it does not have it; only the app op of such a permission
  answers as on Android. Proper: Android's list of split permissions,
  answered with the group. (crates/andruna-pkg/src/permissions.rs)
- **YuvImage makes no Ultra HDR picture** (ADR 0076) - `compressToJpegR`
  answers false: libultrahdr is not built. Proper: build it into libhwui.
  (aosp/modules/hwui.cmake, patches/frameworks/base/0003)
- **A sensor connection's late reply leaks its handle** - `SENSOR_REPLY`
  that arrives after the caller gave up is not closed, because its bytes do
  not say which call they answer. Proper: a request id in the reply, as for
  the other calls (PendingCalls). (java/services Broker.java)
- **An input device that delivers nothing** - an output endpoint that stands
  still is noticed after 3 seconds and the stream goes on without it; an
  input endpoint that does so lets a blocking `AudioRecord.read` wait until
  the app stops it. Proper: silence in its place, as Android's audio service
  gives. (crates/andruna-media/src/stream.rs)
- **A refused home network on a Public network** (ADR 0247) - Windows counts
  its devices as the internet there, so only the checks in lx, sysd and
  WebView refuse them; native code that calls Windows directly is not
  stopped, nor is a page the app opens by a name that resolves to a local
  address. Proper: a block rule in Windows' firewall for the container's SID
  and the local ranges, made by an elevated helper with the user's consent.
  (crates/andruna-lx/src/inet/local.rs, crates/andruna-webview/src/ui.rs)
- **The home network allowed while the app runs** (ADR 0247) - datagrams and
  incoming connections on a Private network work only after the app's next
  start, and so does its WebView. Proper: datagram sockets made by sysd too,
  or an offer to start the app again. (crates/andruna-lx/src/inet)
- **A page's capture ends where Android gives silence** (ADR 0248) - when
  the app is left, the microphone of a page ends (`ended`) and a request is
  refused; on Android it hears silence and goes on by itself when the app is
  back, here the page must ask again. When only the camera goes (a foreground
  service keeps the microphone), the sound of the same `getUserMedia` call
  ends with the picture. The app's process does this at sysd's word, so
  native code of the app could prevent it. Proper: the frames of a page's
  capture from sysd's broker, as an app's own.
  (crates/andruna-webview/src/ui/permission.rs)
- **An app is not told that it hears silence** (ADR 0248) -
  `AudioRecordingConfiguration.isClientSilenced` stays false. Proper: the
  recording configurations carry the state of
  `while-in-use`. (java/services AudioService)
- **"Only this time" lasts until the process ends** - Android ends it a
  minute after the app was left, unless a foreground service goes on.
  Proper: a timer in sysd on `while-in-use`, which revokes and ends the
  process as Android does. (crates/andruna-sysd/src/permissions.rs)

## Drags from Windows and in an app (ADR 0241, 0274)

- **No drags out of an app or between apps** - what an app drags stays in its
  windows, also with `DRAG_FLAG_GLOBAL`. Proper: an OLE drag source in sysd
  that takes over when the pointer leaves the window, with files from the
  app's providers. (java/services/src/org/andruna/server/DragDrop.java,
  crates/andruna-sysd/src/drag/)
- **An app's drag ends without an animation** - the picture goes at once when
  nobody took the drop; Android moves it back to where it came from, or to
  the app (`DRAG_FLAG_REQUEST_SURFACE_FOR_RETURN_ANIMATION`). The mouse
  pointer does not become a grabbing hand. Proper: both in the compositor.
  (crates/andruna-compositor/src/app_drag.rs, compositor.rs `end_drag`)
- **No drag by an accessibility action** - `performDrag` without a picture
  returns null: there is no pointer to follow. Proper: Android's drag that
  starts and drops where an action says (`dropForAccessibility`).
  (java/services/src/org/andruna/server/WindowSession.java)
- **Folders are not taken** - Proper: a tree address with the drop, if apps
  turn out to read one. (crates/andruna-sysd/src/drag/mod.rs `describe`)
- **Content that is no file on the disk** - a picture dragged out of a web
  page, an attachment out of a mail program (`FileContents`), arrives as its
  text or HTML or not at all. Files a program deletes right after the drop
  are gone when the app reads them late. Proper: sysd copies both to a file
  of its own that ends with the drop's permissions.
  (crates/andruna-sysd/src/drag/win.rs `offer`)
- **Elevated programs** - a drag from a program run as administrator was not
  measured. When its process's token or its mouse capture cannot be read, the
  drag is not taken. (crates/andruna-sysd/src/drag/win.rs)
- **Dropped files stay granted to the system** - sysd keeps a record per
  dropped file until it ends; no app reaches it once its permissions ended.
  Proper: the system server tells sysd when the last grant of a drop ends.
  (crates/andruna-sysd/src/documents/mod.rs, DragDrop.java)
- **One thread for all drags** - while a program takes long to give the
  files of a drop, or hangs in it, no other drag reaches an app. Proper: a
  thread per drag. (crates/andruna-sysd/src/drag/win.rs)
- **The disk is asked while Windows drags** - sysd looks whether each file is
  a folder when the drag comes over a window; on a network drive that does
  not answer, the drag stops for that time. Proper: ask on another thread and
  answer when it is known. (crates/andruna-sysd/src/drag/mod.rs)

## Windows' touch keyboard (ADR 0271)

- **A window the keyboard covers wholly stays there** - its insets are its
  whole height; Android moves a freeform window up. Proper: move the task
  window while the keyboard shows and back after it.
  (crates/andruna-compositor/src/touch_keyboard.rs)
- **No animation of the insets** - they change at once, and an app gets no
  control over them (`controlWindowInsetsAnimation` for `ime()`,
  `WindowInsetsAnimation` callbacks). Proper: an insets control with a leash
  that follows Windows' animation. (java/services WindowSession.java `fill`)
- **The keyboard does not suit the field** - a number or an address field gets
  the usual layout. Proper: `EditorInfo.inputType` as a TSF input scope.
  (aosp/guest/input/inputd/inputd.cpp, crates/andruna-compositor/src/sys/ime.rs)
- **It does not come back with its window** - Android opens the keyboard again
  for a window that had it when a dialog over it closes or the app returns.
  Proper: `shouldRestoreImeVisibility`.
  (aosp/guest/input/inputd/soft_input.h)
- **Its place is asked for every 300 ms** while it shows - Windows says nothing
  when the user moves or docks it. Proper: an event, if Windows gets one.
  (crates/andruna-compositor/src/compositor.rs `KEYBOARD_PLACE_MS`)
- **The user's "Never" is read from an undocumented value** - Proper: an
  interface of Windows, if one comes.
  (crates/andruna-compositor/src/sys/touch_keyboard.rs `never_shown`)
- **The insets of an app-owned window are not tested with a keyboard** - the
  guest test's stand-in reaches sysd's compositor only; for the app's process
  the refusal, the messages and sysd's side are tested. Proper: a stand-in the
  test can put into the app's process.
  (crates/andruna-sysd/tests/touch_keyboard.rs)

## An app's own proxy and adapter (ADR 0250)

- **What passes a chosen adapter by** - programs an app starts, Windows'
  name lookups, WebRTC in web pages and native code that calls Windows
  directly use the adapter Windows chooses. Proper: hand the choice to child
  processes, a resolver bound to the adapter (`DnsQueryEx` with an interface
  index), and a filter per container SID, which needs an administrator.
  (crates/andruna-lx/src/inet/route.rs)
- **WebView's proxy at the next start** - the browser takes it on its command
  line. Proper: restart the browser when no page is open, or say on the page
  that the app has to start again. (crates/andruna-webview/src/ui.rs)
- **Legacy broadcasts are the PC's** - `CONNECTIVITY_ACTION` tells every app
  about the default network, also one tied to another adapter; the queries
  answer right. Proper: a broadcast per app. (java/services
  NetworkCallbacks.java, ConnectivityService.java)
- **Few kinds of own proxies** - HTTP with the Basic login and SOCKS5 with a
  user and password; no proxy over TLS, no script per app. Proper: Digest and
  Negotiate, and TLS to the proxy, in sysd.
  (crates/andruna-sysd/src/app_proxy.rs, app_proxy/tunnel.rs)
- **Windows' proxy change is told to every app** - an app with a proxy of its
  own gets Windows' in the `PROXY_CHANGE_ACTION` broadcast and its own right
  after. Proper: a broadcast per app. (java/services SystemServer.java)
- **Only the first proxy of a list for checked downloads** - a download of an
  app that was not asked for the home network is connected by sysd
  (`app_proxy::bridge`), which takes the first entry of a script's answer;
  when that proxy is down the download waits instead of trying the next.
  Proper: go through the list. (crates/andruna-sysd/src/app_proxy.rs `serve`)
- **All through the proxy, but no UDP** (ADR 0289) - calls and games that need
  it fail also with a SOCKS5 proxy that could carry it. Proper: UDP ASSOCIATE
  in sysd, a relay socket per app socket. (crates/andruna-lx/src/inet/through.rs)
- **The old browser with `window_owner=sysd`** - turning "all connections" on
  ends the app's browser through its job, which that fallback setting does not
  give; there the browser ends by itself, a moment later.
  (crates/andruna-sysd/src/supervisor.rs `set_app_proxy`)
- **A web page's connection that breaks can look complete** - the forwarder in
  the app's process ends the browser's side cleanly also after a reset, so an
  answer without a length may be cut. Proper: a reset, as sysd's side does.
  (crates/andruna-app/src/web_way.rs `pass`)
- **Programs an app starts have no way through the proxy** - with all
  connections through it theirs fail. Proper: a channel to sysd for child
  processes. (crates/andruna-lx/src/child)
- **`getsockname` of a connection through the proxy** gives the loopback
  address of sysd's end, as for every connection sysd makes. Proper: the
  address of the adapter that leads to the proxy.
  (crates/andruna-lx/src/inet/mod.rs)
- **sysd's own reads for an app** (`assetlinks.json` for links and passkeys)
  take Windows' proxy, and a download that runs when the user turns "all
  connections" on goes on the old way. Proper: `app_proxy::bridge` for the
  first, a new start of the download for the second.
  (crates/andruna-sysd/src/passkey/fetch.rs, downloads)
- **A process that does not read** - a test for a process that stops reading
  sysd's channel (it must not hold up other apps) needs a process of its own.
  (crates/andruna-sysd/src/apps/mod.rs `post`)

- **A report's picture does not know secure surfaces** - `FLAG_SECURE` of a
  window stops the picture of a report (ADR 0261), `SurfaceView.setSecure`
  on a surface inside an unprotected window does not. Proper: carry the
  surface's secure flag to sysd as well. (java/services SecureWindows.java,
  crates/andruna-sysd/src/wm/report.rs)
- **Blacking out needs a pointer** - the tool that hides a part of a report's
  picture is drawn with the mouse, a pen or touch; with the keyboard a picture
  can only be removed. Proper: a rectangle moved and sized with the arrow
  keys. (ui/src/Andruna.Manager/Pages/PictureEditor.cs)

- **An upload ends with the program** - installation files go on when the
  window is closed, but not after the manager ends or the PC restarts; the
  report is there without them. Proper: keep the ticket and the file list on
  the disk and go on at the next start.
  (ui/src/Andruna.Manager.Core/Reports/ReportSendFlow.cs)
- **The proofs of the user's reports are plain text** in
  `diagnostics\my-reports.json`: a program of the same user could reply as
  the reporter. Proper: DPAPI. (Reports/FollowStore.cs)
- **News only inside the window** - a badge and a banner, no Windows
  notification. (ViewModels/ReportCenterViewModel.cs `ReportNewsViewModel`)
- **An issue beyond the newest 500 changes** is not noticed when the program
  did not run for long. Proper: ask for such an issue by itself.
  (Reports/FollowWatcher.cs `MaxPages`)

## Backup of an app's data (ADR 0263)

- **A sparse file is saved at its full length** - a file with holes takes its
  whole length in the backup and on the disk after a restore. Proper: save
  the allocated ranges (`FSCTL_QUERY_ALLOCATED_RANGES`).
  (crates/andruna-backup/src/walk.rs)
- **Each restored file is flushed by itself** - many small files take longer
  than they have to. Proper: flush the volume's files in parallel.
  (crates/andruna-backup/src/restore.rs)
- **Not kept** - times of directories, and extended attributes that an app
  set itself. Proper: entries of their own in the file.
  (crates/andruna-backup/src/archive.rs)
- **Short names** - a saved name such as `ABCDEF~1` can meet the short name
  Windows gave to another file of the same directory; the restore then says
  that the file is damaged. Proper: restore the long names first.
  (crates/andruna-backup/src/restore.rs)
- **exFAT is not tested** - a volume of it needs an administrator to mount.
  A test refuses the rename of the open file as such a file system may; the
  backup is then renamed by its name. (crates/andruna-backup/src/tests.rs)
- **A full drive is tested with a writer that says so** - not with a small
  volume, which needs an administrator to mount.
  (crates/andruna-backup/src/tests.rs)
- **An app's own `BackupAgent` is not run** - its files are saved as they
  are. Proper: run the agent in the app's process, as Android does.
  (crates/andruna-sysd/src/backup.rs)

## Several processes per app (ADR 0262)

- **An asker without a process id** - a oneway Binder call carries none, and
  the installer's question about an app is asked without one: such a dialog
  ends with the last process of its app instead of the one that asked. Proper:
  take the process from the token the call carries. (java/services Broker.java
  `caller`, InstallRequests.java)
- **Speech bindings count for all processes of the app** - `createSession` is
  oneway, so the engine is as important as the app's most important process,
  not as the one that speaks. Proper: find the process by the callback the
  app sends. (java/services ActivityManagerService.java `bindSpeechEngine`)
- **Isolated services, the rest** - `BIND_EXTERNAL_SERVICE` runs the service
  as its own package's, not the caller's; `BIND_SHARED_ISOLATED_PROCESS` and
  `allowSharedIsolatedProcess` give each service its own process; with
  `useAppZygote` the process starts as any other and
  `android:zygotePreloadName` is not called. (java/services Packages.java
  `process`, AppServices.java)
- **An isolated process has a small folder it can write to** - its root, with
  `/data/system` and `/data/misc`, is its own for the run; on Android it can
  write nowhere. Proper: a container that only reads it.
  (crates/andruna-sysd/src/apps/isolated.rs)
- **A process named like an isolated one** - `android:process=":a.b.Service"`
  and the isolated service `a.b.Service` of the main process have the same
  key, and the service is not started; Android keeps the two apart.
  (java/services Packages.java `isIsolated`)
- **A refused page is still asked for** - WebView2 sends the request of a
  navigation that is canceled at its start for `shouldOverrideUrlLoading`
  (7 of 7 in a local test), so a page the app lets pass is requested twice
  and one it takes itself once. Android asks the app first. Proper: the
  decision before the request, for example with the request itself held
  back. (crates/andruna-webview/src/ui.rs, `navigation_starting`)
- **A first page that did not load once in a guest test** -
  `a_shared_browser_outlives_the_process_that_started_it` waited 20 s for
  the page of a second app, once in five runs (2026-12-30); the log of that
  time was rotated away and is kept from now on. Proper: find the cause when
  it is seen again. (crates/andruna-sysd/tests/remote_processes.rs)
- **NTLM through Windows' proxy with a chosen adapter** - sysd ends the
  connection after each plain `http` request, so that none goes unseen; a
  login of several steps, as NTLM's, needs the connection kept, and works
  for `https` alone. Proper: read each request of a kept connection.
  (crates/andruna-sysd/src/app_proxy.rs, `pass_on`)
- **A proxy of Windows on this PC is not asked what it may reach** - an app
  without network choices of its own talks to such a proxy itself, over a
  connection that sysd makes and does not read (ADR 0148). A proxy that
  connects to `localhost` leads the app to services of this PC, and to the
  home network without the permission of ADR 0247. From reading the code,
  not tried; an app with a chosen adapter is checked. Proper: sysd reads
  these requests too, as for an app's own proxy (`pass_on`), after measuring
  what that costs. (crates/andruna-sysd/src/proxy.rs, `connect_for`)
- **A new window's page right after a refused one** - without multiple
  windows a `window.open` loads in the same view at once, and WebView2
  drops it when a navigation refused for `shouldOverrideUrlLoading` has not
  ended yet. Proper: it waits as the app's own loads do.
  (crates/andruna-webview/src/ui.rs, `new_window_requested`)
- **A hung browser stays while its app runs** - WebView2's processes that an
  ended process started are left alone as long as any process of the app
  runs, also when none of them uses them. Proper: ask who holds the data
  directory. (crates/andruna-sysd/src/hardening/job.rs `end_browser`)
- **Programs of an app without a job** - the programs an app started end
  with its process, found in the app's job. With `window_owner=sysd` an app
  has none, and they go on until sysd ends. Proper: a job in every case.
  (crates/andruna-sysd/src/apps/mod.rs)
- **A futex wake does not reach other processes** - a wait on shared memory
  looks at the word every 10 ms instead (every millisecond at first), and
  `FUTEX_WAKE` does not count waiters elsewhere. A wake without a change of
  the word is missed. PI futexes know their own process only. Proper: a queue
  of waiters in the siblings' table, by a key that travels with the shared
  memory. (crates/andruna-lx/src/futex.rs)
- **Memory of a cached process is read once**, when it becomes cached; one
  that grows while it is cached counts with the old figure.
  (crates/andruna-sysd/src/supervisor.rs `set_cached`)
- **killBackgroundProcesses spares a process with a window**, also a
  minimized one: Android ends it and keeps its task, which a window on the PC
  cannot show. (java/services ActivityManagerService.java)

## Screen readers (ADR 0269)

- **Scrolling has no numbers** - Android says that a view can scroll further
  and not how far, so the scroll position is told as 0, 50 or 100 percent.
  Proper: `CollectionInfo` and the scroll events' positions where apps fill
  them. (crates/andruna-compositor sys/uia_app.rs)
- **Text without its layout** - a line is a paragraph, and no text range has
  rectangles, so a reader's highlight frames the whole field. Proper: ask
  with `EXTRA_DATA_TEXT_CHARACTER_LOCATION_KEY`. (a11y/text.rs, uia_app.rs)
- **Every heading is of level 1** - Android has no levels.
- **A long list without recycling is read slowly** - each of its rows is a
  request once it is older than a second; about 1,000 rows took 4.5 to 11 s
  in a debug build on a busy PC. Proper: ask for a row's neighbors with it.
  (AccessibilityBridge.java `FETCH`)
- **Containers named by their children** raise no name event when a child's
  text changes. (a11y/mod.rs `changes`)
- **Windows that sysd owns are not read** (`window_owner=sysd`). Proper: the
  same provider over sysd's own windows, or the end of that owner.
- **Narrator that crashed** leaves its running flag in the registry, and
  accessibility stays on until it starts and ends again. Proper: look for its
  process. (crates/andruna-sysd/src/wm/accessibility.rs)

## A stop of an app (ADR 0262)

- **Jobs and alarms outlive the user's stop** - they start the app again when
  they are due; only the jobs that run or are due at the stop end. Android's
  force stop cancels them all. (java/services JobSchedulerService.java,
  AlarmManagerService.java)
- **A job with queued work comes back after a stop** - a running one whose
  `JobWorkItem`s are not completed stays, and is started again at once.
  Proper: a stop drops the work. (java/services JobSchedulerService.finish)
- **A lost `package-stopped` line** - when it cannot be sent, the system
  server goes on with the older number, and sysd refuses its background
  starts of the package until the next stop. Proper: a refusal carries the
  current number. (crates/andruna-sysd/src/processes.rs `tell_stops`)
- **An app that restarts itself by an alarm right after its start** - the user
  is told that it closed at once when it had been there for less than 3 s, as
  its alarm comes 5 s later (Android's shortest time) and sysd waits 1 s.
  Proper: the system server says that an alarm of the app is due.
  (crates/andruna-sysd/src/supervisor.rs `tell_closed`)
- **An app that finishes its screen and ends its process** may start the
  activity below it when that one never launched. Whether Android does too is
  not checked. Proper: compare on a device, then keep or drop it in
  `Tasks.processDied`.
- **A start while the reason of a process's end is awaited** can lose its
  intent when it goes to an activity that waits to start again. Proper: skip
  the activities whose request changed since the loss
  (`ActivityTaskManagerService.startAgain`).

## Several windows per app (ADR 0270)

- **A task's icon only as a picture** - `TaskDescription` with a resource id or
  an icon file shows the app's icon. Proper: load it from the app's resources
  in the system server. (java/services TaskTitles.java)
- **The user's choice is read at a start** - turning several windows on counts
  from the app's next start, as sysd sends `task-windows` with it. Proper: send
  the line when the settings file changes.
  (crates/andruna-sysd/src/supervisor.rs)
- **A document's place is not its own** - the second window open at a time
  opens where the second one was last, whatever it shows, and an app's windows
  do not come back together after a restart.
  (crates/andruna-sysd/src/wm/placements.rs)
- **Windows' own dialogs belong to the window in use** - Windows Hello,
  passkeys, printing, sharing and the list of saved passwords open over the
  window of the app the user is in, or was in last, not over the one whose
  activity asked. Proper: the requests carry the activity's window.
  (crates/andruna-sysd/src/supervisor.rs, `WindowManager::window_of`)
- **NFC asks do not name their window** - a foreground dispatch counts for the
  window whose activity resumes or pauses at the call; an app that asks at
  another time gets the cards in the window used last. (java/services
  NfcService.java, `ActivityTaskManagerService.windowCalling`)
- **A window that the app destroys itself** - native code that calls
  `DestroyWindow` on a task window takes its picture away, and the system
  server goes on counting the window. Proper: sysd treats it as the user's
  close. (crates/andruna-sysd/src/wm/mod.rs `Event::Destroyed`)
- **`setLaunchBounds` is ignored** - a new window opens at the app's size, not
  at the bounds the app asked for. (java/services
  ActivityTaskManagerService.java)

## Extra components (ADR 0286)

- **A download stops when the page is left** - it is kept and goes on when the
  user chooses Continue. Proper: it runs for the life of the manager, as an
  update does, and the page shows it. (ui/src/Andruna.Manager/Pages/ComponentsPage.xaml.cs)
- **The manager knows one of Google's certificates** - it refuses Google's
  package names and that certificate; the check for any certificate that
  names Google is only in the packaging tool, since sysd reports a signer's
  hash and not its name. Proper: InspectPackage gives the certificate's
  subject. (ui/src/Andruna.Manager.Core/Components/ComponentCatalogue.cs)
- **An update is not undone** - when a later app of the package is refused, an
  app that was already updated keeps the new version. Proper: one install
  session over several apps in sysd, committed together.
  (ui/src/Andruna.Manager.Core/Components/ComponentService.cs)
- **No step for the default recogniser** - there is no setting to choose one
  (ADR 0285); with two installed, the first stays. Proper: the setting, then a
  step for it.
- **Updates of components are seen only on the page** - nothing asks for the
  list by itself. Proper, if wanted: a check with the updater's, which the
  user can turn off.

## Google services

- **Kept data of a newer version, several apps** - an app that installs
  several apps in one session is refused when one of them is older than its
  kept data (ADR 0292); for one app the user is asked. Proper: the question
  names the apps whose data goes. (crates/andruna-sysd app_installs.rs)
- **Kept data of another build** - when the user uninstalls Google's own
  services and keeps their data, microG is installed over that data, as at
  every start of sysd. Android refuses an install over kept data of another
  signer. Proper: the store remembers the signer of kept data, and microG
  starts with a directory of its own. (crates/andruna-pkg store.rs,
  crates/andruna-sysd microg.rs)
