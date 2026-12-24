# Phase 5, first part: app native libraries on x64

**Status:** 2026-12-02, branch `p5-native-libs`. Decisions:
[ADR 0112](../../decisions/0112-linker-namespaces-for-app-native-libraries.md)
(linker namespaces for app native libraries) and
[ADR 0113](../../decisions/0113-native-activity-and-the-ndk-libandroid.md)
(NativeActivity and the NDK's libandroid), both proposed. Serves the phase
5 exit criteria "app native libraries through andruna-linker", "x64 native
libraries" and "NativeActivity games run".

## What works

- **Install.** andruna-pkg selects the ABI (x86_64 first; arm64-v8a on x64
  recorded for translation) and extracts the libraries to
  `lib/<instruction set>` when `extractNativeLibs` is true; with false it
  leaves them in the APK (stored, page aligned, which it already checked),
  except for a translated ABI (arm64-v8a on x64), which it extracts all
  the same (ADR 0112, amended 2026-12-18).
  The system server's packages give `primaryCpuAbi` and `nativeLibraryDir`
  as Android's package manager does, so the class loader's library path is
  `lib/x86_64` and `base.apk!/lib/x86_64`.
- **Linker namespaces** (andruna-linker): bionic's create, link and
  `android_dlopen_ext` with a namespace; resolution in the requesting
  object's namespace, isolation, links by shared library name, the exempt
  list, `dlopen` in the caller's namespace, bionic's global group in app
  namespaces; libraries mapped from `archive!/entry`.
- **Class loader namespaces** (libnativeloader under ANDRUNA): one isolated
  namespace per class loader, linked to the default namespace with
  Android's public libraries. System.loadLibrary, System.load and
  NativeActivity open the app's libraries there; JNI_OnLoad and
  RegisterNatives run as before (ART's own path).
- **Public libraries:** libc, libm, libdl, liblog, libandroid, libEGL,
  libGLESv1_CM, libGLESv2, libGLESv3, libnativewindow, libnativehelper,
  libbinder_ndk, libicu, libicuuc, libicui18n, libz, libstdc++ and
  libOpenSLES and libaaudio (through WASAPI, ADR 0114).
- **NativeActivity:** libandroid_runtime registers NativeActivity and
  InputQueue; libandroid.so is the NDK's (native activity, input queue and
  events, looper, assets, configuration, trace; no sensors yet).

## Verification

- `cargo test -p andruna-linker` (unit tests: archive entries, namespace
  paths, links) and `--test guest` with the guest objects
  (`python aosp/tools/build_guest.py --arch x64 linker-tests`):
  `namespace_test` loads one library name in two namespaces, each with
  its own dependency, checks isolation (a default-namespace library is
  not found by name and not accessible by path until a link shares it),
  the namespace's global group (an app library binds its own dependency's
  `ltdep_pick`, not the executable's dependency's), `dlopen` from a
  library loading in its namespace, and a namespace whose path is inside
  a zip archive (`app.apk!/lib`, stored and page aligned, mapped from the
  archive).
- `cargo test -p andruna-pkg --test install`: an arm64-only app installs
  on x64 with arm64-v8a recorded and its libraries in `lib/arm64`;
  `extractNativeLibs="false"` leaves x86_64 libraries in the APK and
  extracts arm64 ones.
- `crates/andruna-sysd/tests/native_app.rs` (release build, the farm's
  art, boot image and hwui stages, the framework stage of this branch
  built with `cargo xtask guest-dev framework`, ANGLE on the laptop's
  GPU): for `native.apk` and `native-mapped.apk`, see the results below.
- `cargo xtask app-sweep --native --stage window` with the five apps of
  `tests/app-sweep/native-apps.toml`; results below.

### The test app (`native_app.rs`, passing)

With the farm's art stage of this branch (run 46784099889) and its
framework stage built locally, both APKs pass, on the maintainer's laptop
(Intel Arc 140V, ANGLE on Direct3D 11):

| | `native.apk` (extracted) | `native-mapped.apk` (from the APK) |
| --- | --- | --- |
| Install | 117 ms | 88 ms |
| Library path (dladdr) | `/data/app/org.andruna.nativeapp/lib/x86_64/libnativetest.so` | `/data/app/org.andruna.nativeapp.mapped/base.apk!/lib/x86_64/libnativetest.so` |
| JNI_OnLoad, RegisterNatives (`add 5`), `Java_` lookup with an app dependency (`dep 4242`) | yes | yes |
| `dlopen("liblog.so")` from the app library | ok | ok |
| `dlopen("libart.so")` from the app library | refused: not found in namespace `clns-1` | refused, same |
| `System.loadLibrary("absent")` | UnsatisfiedLinkError | UnsatisfiedLinkError |
| Second `System.loadLibrary` | same library, JNI_OnLoad once | same |
| NativeActivity: asset, lifecycle, input queue, window, EGL frame, color in the screenshot | yes | yes |
| Key to native code | 106 ms | 129 ms |

The first run with the farm's art stage built before
`libnativeloader` defined `ANDRUNA` failed the JNI part with
`library "libnativedep.so" not found needed by "libnativetest.so"` (the
library opened in the default namespace): the state of every app library
with a dependency of its own before this branch.

### The NativeActivity of the test app, details

Measured with the farm's art stage before the class loader namespaces
were compiled in (the JNI part then failed) and this branch's framework
stage:

- onCreate (sdk 37, internal data path), the asset `hello.txt` read
  through `AAssetManager_open` (22 bytes), onStart, onResume, the input
  queue attached to the main looper, the window (2160x1296) created and
  drawn with EGL and GLES 2 on ANGLE; the screenshot's center has the
  clear color.
- A key: WM_SETFOCUS, then 'A' (scan code 0x1E) posted to the task window
  reaches the native code as AKEYCODE_A through `AInputQueue_getEvent` in
  101 ms.
- Timeline of one run (sysd's log): app process created at 0 ms,
  MainActivity's first event at 876 ms, NativeActivity onCreate at 951 ms,
  input queue at 987 ms, window created at 997 ms, first frame drawn with
  EGL at 1008 ms. Install of `native.apk` (21 KB, three libraries
  extracted) 55 to 270 ms.

### The native sweep after the blockers (2026-12-02)

`cargo xtask app-sweep --native --stage window` on p5-bluetooth (farm
outputs of run 46824048037): all five apps reach their first frame and
survive. RetroArch and GLXY open their libraries through their class
loaders; Sipdroid, KeePassDX and Port Authority do not reach theirs in the
sweep. What it took: the `power` service (ADR 0123), the Java EGL and
GLES bindings (graphics), the Wi-Fi classes and `wifi` service (ADR 0124),
Bluetooth's classes without an adapter (ADR 0131) and SQLite's file locks
(lx).

### The native sweep with the namespaces

`cargo xtask app-sweep --native --stage window` (art of run 46784099889,
this branch's framework stage built locally):

| App | Opened by its class loader | How far the app gets |
| --- | --- | --- |
| RetroArch (NativeActivity) | `libretroarch-activity.so` (21 MB; needs libandroid, libEGL, libGLESv2, liblog, libdl, libOpenSLES, libz, libc, libm), by NativeActivity | onResume; then `PowerManager` is null (no `power` service in the system server) |
| GLXY (libGDX) | `libgdx.so` (needs libstdc++) | onCreate; then the Java EGL bindings (`EGLImpl`) are missing |
| Sipdroid | not reached | `android.net.wifi.WifiManager` class absent, before the codecs load |
| KeePassDX | not reached (its libraries load when a database opens) | first frame; then `SQLITE_IOERR_LOCK` |
| Port Authority | not reached | `SQLITE_IOERR_LOCK` before its library loads |

Every library an app asked for loaded; what stops the five apps is
outside native code. The blockers, for the tracks that own them: a
`power` service (system server), the Java EGL and GLES bindings
(`com.google.android.gles_jni`, `android.opengl`; graphics), the
`android.net.wifi` module (connectivity), and SQLite's file locks under
the app sweep's root (lx).

### The native sweep before the namespaces

The first run (art without the class loader namespaces) shows what stops
each app before its libraries matter, none of it native code:

| App | Reached | First failure |
| --- | --- | --- |
| RetroArch (NativeActivity) | onResume after the AudioSystem fix of this branch; NativeActivity created (its library loaded, `ANativeActivity_onCreate` ran) | `PowerManager` is null: the system server has no `power` service |
| GLXY (libGDX) | onCreate | `com.google.android.gles_jni.EGLImpl` natives are not built (the Java EGL10/EGL14 and GLES bindings that GLSurfaceView uses) |
| Sipdroid | onCreate | `android.net.wifi.WifiManager` class absent |
| KeePassDX | first frame | `SQLITE_IOERR_LOCK` on `PRAGMA journal_mode` |
| Port Authority | onCreate | `SQLITE_IOERR_LOCK` on `PRAGMA journal_mode` |

- arm64 libraries on x64 run through the translator (ADR 0118):
  `native-arm64.apk` (the test app with `lib/arm64-v8a` only,
  `build.py --arm64-only`) passes `native_app.rs` on x64 like the x86_64
  APKs (JNI_OnLoad, RegisterNatives, `Java_` lookup, namespace checks,
  NativeActivity with EGL and GLES, input queue). With main's farm outputs
  (2026-12-02, a loaded laptop): start to all events 2.93 s against
  3.05 s for `native.apk` and 3.52 s for `native-mapped.apk`. No native
  bridge is reported to ART.

### arm64-only F-Droid apps on x64

Six apps from F-Droid's main repository that ship native code for
arm64-v8a only, chosen from the signed `index-v1.jar` (its JAR signature
checked against the repository key, each APK's SHA-256 from the index),
are the second part of `tests/app-sweep/native-apps.toml`. They run on x64
through the arm64 translator (ADR 0118). `cargo xtask app-sweep --native
--stage interact` (2026-12-02, main's farm outputs, a loaded laptop):

| App | Native code | Opened by its class loader | onResume | First frame | Interact |
| --- | --- | --- | --- | --- | --- |
| Nikki (Compose) | androidx and SQLite JNI | `libsqliteJni.so` | 2638 ms (first app of the run) | 2736 ms | alive, typing accepted |
| MA Solitaire (Compose) | androidx | none at start (lazy) | 1027 ms | 1149 ms | alive |
| CClauncher (Compose) | androidx | none at start (lazy) | 1149 ms | 1211 ms | alive |
| HalfDot for Umami (Flutter) | `libflutter.so`, `libapp.so` | `libflutter.so` (the engine maps `libapp.so` itself) | 1853 ms | 3710 ms | alive; the Dart UI draws |
| Sokoban(g) (Kivy, Python 3.9) | CPython, libffi, OpenSSL, SQLite, SDL | all six of its libraries | 957 ms | 1031 ms | alive; typing redraws the window |
| TIC-80 (SDL, GLES 1) | `libtic80.so` | not loaded: `glBlendFuncSeparateOES` missing | 1157 ms | 1243 ms (drawn by its Java side) | alive |

The times count from the launch request; the first app of a run also
pays for starting the runtime. No tap reached the apps ("the task window
is not under its middle: not in front"): the sweep's desktop window was
behind other windows, a harness condition, not the apps'.

Fixed in the translator on the way: the Dart VM aborted
(`os_thread.cc: HasStackHeadroom()`) because `pthread_getattr_np` of the
calling thread described the host thread's stack while guest code runs
on the translator's guest stack. An override now reports the guest stack
for the calling thread (other threads keep the host answer);
`tests/xlate` checks the bounds on the main thread and a new thread.

Not fixed (graphics): the guest `libGLESv1_CM.so` lacks
`glBlendFuncSeparateOES` and `glBlendEquationSeparateOES` (ANGLE does not
export the OES names; they map to the GLES 2 core functions), and it
exports none of the GLES 1.x functions that ANGLE lists under GLES 2
(`glClear`, `glDrawArrays`, `glBlendFunc` and the like), so an app linked
against `libGLESv1_CM.so` alone fails to load. TIC-80 links both
libraries and fails on the OES names only.

Translated against native, same app: none of the six has an x86_64
build, so the comparison uses two dual-ABI apps of the list, GLXY (libGDX,
`libgdx.so` loaded at start) and RetroArch (NativeActivity,
`libretroarch-activity.so`, 21 MB), each as published (x86_64) and as a
local arm64-only copy (the other ABIs removed, re-signed). Three
alternating window-stage runs, KeePassDX first to absorb the runtime
start, cold translation cache each run:

| App | x86_64 first frame (3 runs) | arm64 translated first frame (3 runs) |
| --- | --- | --- |
| GLXY | 1013, 1055, 1299 ms | 1083, 1107, 1016 ms |
| RetroArch | 1122, 1158, 1506 ms | 1141, 1238, 1027 ms |

Medians 1055 against 1083 ms (GLXY) and 1158 against 1141 ms
(RetroArch): at start these apps run little native code before their
first frame, and the difference is inside the run-to-run spread of this
machine. The translator's cost shows in native-heavy work (ADR 0118's
benchmark), not in these starts.

## Not done

- Public libraries not shipped: libneuralnetworks, libOpenMAXAL, libRS (an
  app that needs one fails to load with "library not found").
  libjnigraphics came with ADR 0121, libmediandk, libsync, libamidi and
  libcamera2ndk with ADR 0198, libvulkan with ADR 0265.
- libandroid: AActivityManager is absent (AStorageManager, AObb, AThermal,
  APerformanceHint and ASharedMemory came with ADR 0198, the system fonts
  and APermissionManager with an amendment of ADR 0113); the NDK sensor
  manager has no sensors. AChoreographer,
  ASurfaceTexture, ASurfaceControl and ASurfaceTransaction came with ADR
  0121.
- The class loader's `uses-native-library` libraries are not linked.
- GLES 1 apps: the guest `libGLESv1_CM.so` gaps above (TIC-80).
- The arm64 runs of the tests (the farm run for both architectures was
  started; the guest linker test runs in art-arm64.yml).

See docs/plan/quality-debt.md for the entries.
