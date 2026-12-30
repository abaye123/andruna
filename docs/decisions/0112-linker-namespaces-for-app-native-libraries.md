# 0112 - Linker namespaces for app native libraries

**Status:** proposed, 2026-12-02

## Context
Phase 5 runs apps that ship native libraries. On Android, libnativeloader
gives every app class loader a linker namespace: the app's libraries load
from its own directories, their dependencies resolve there first, and the
system is visible only through Android's public libraries (libc, liblog,
libandroid, libEGL, libGLESv2, ...). Without namespaces, Andruna's linker
had one namespace for the process and libnativeloader's host variant
opened a library by path: a library's own dependencies in the app's
directory were not found (`libnativedep.so not found needed by
libnativetest.so`, the test app's first run), an app library with the
name of a system library (libcrypto.so, libssl.so, libc++_shared.so)
would have resolved to the system's, and an app could open any private
system library. An APK with `extractNativeLibs="false"` keeps its
libraries in the APK, and the class loader's path names
`base.apk!/lib/<abi>`.

## Decision
- **andruna-linker implements bionic's namespaces** (`crate::namespace`):
  `android_create_namespace` (isolated, shared, exempt list, also used as
  anonymous), `android_link_namespaces` with a list of shared library
  names (or all of them), `android_init_anonymous_namespace`, and
  `android_dlopen_ext` with `ANDROID_DLEXT_USE_NAMESPACE`. A name resolves
  in the namespace of the object that needs it (or the caller of
  `dlopen`): a loaded object of the namespace, its library paths (an
  isolated namespace opens a path only inside its library paths or under a
  permitted path), then linked namespaces by shared name, then bionic's
  exempt list for apps that target API 23 or lower. A namespace's global
  group is the executable and the parent's `RTLD_GLOBAL` libraries, as in
  bionic, so an app library binds its own dependencies first. The default
  namespace keeps its behavior.
- **Local groups end at a namespace boundary (amended 2026-12-30).** A
  library loaded for a library of another namespace is the root of its own
  local group, as in bionic. Before, it joined the group of the `dlopen`
  that loaded it, so a system library the app's library was the first to
  need could bind to the app's symbols: libz.so bound `deflateInit2_` and
  `deflateReset` to the zlib an app's library exports, while the rest of
  libz.so stayed its own, and the two disagree on the layout of the
  deflate state.
- **Archive paths.** A path `zip!/entry` maps the entry from the archive,
  as bionic does: stored and page aligned (andruna-pkg already refuses
  other APKs with `extractNativeLibs="false"`), file-backed through lx.
- **Class loader namespaces in libnativeloader.** Andruna keeps
  libnativeloader's host variant (Android's target variant reads the
  linker configuration, the APEX layout and partition lists, which Andruna
  does not have) and, under `ANDRUNA`, opens a class loader's libraries
  through `nativeloader_andruna.cpp` (patches/art/0006): one namespace per
  class loader (`clns-<n>`), isolated, its library path the class loader's,
  `/data` and `/mnt/expand` permitted, linked to the default namespace with
  Android's public library list, the main class loader's namespace also
  the anonymous namespace. Created by CreateClassLoaderNamespace or on the
  class loader's first library. Libraries are opened in the namespace;
  successes are logged at info level, failures at warning level (tag
  nativeloader).
- **The app's ABI.** andruna-pkg extracts native libraries to
  `lib/<instruction set>` (`lib/arm64` for `arm64-v8a`), as Android does.
  The system server's packages give `primaryCpuAbi` from the APKs (x86_64
  first, arm64-v8a on x64 recorded for translation; null without native
  code) and `nativeLibraryDir`, so LoadedApk puts the extracted directory
  and `<apk>!/lib/<abi>` on the class loader's path. arm64 libraries on x64
  load in the class loader's namespace like any other and run through the
  arm64 translator (ADR 0118: the linker hands aarch64 objects to
  andruna-xlate); no native bridge is reported, none is needed.
- **Splits (amended 2026-12-10).** The system server parses a package's
  code directory, the base APK with every installed split, not `base.apk`
  alone. Until 0.1.0-alpha.3 it parsed only the base, so the splits andruna-pkg
  installed were invisible: an app whose libraries are in its ABI config
  split got `primaryCpuAbi` null, `nativeLibraryDir` `lib/x86_64` whatever
  the ABI, and no `split_config.<abi>.apk!/lib/<abi>` on its class
  loader's path. The split's libraries were then not found when they were
  mapped from the APK or were arm64. What the system server read from a
  package's APKs is dropped when sysd installs, updates or removes it (the
  `package-changed` and `package-reset` control lines).
- **A translated ABI is always extracted (amended 2026-12-18).** With
  `extractNativeLibs="false"`, andruna-pkg still extracts the libraries
  when their ABI is not the machine's first (arm64-v8a on x64). Loaders
  that read the APK themselves look under `Build.SUPPORTED_ABIS[0]`
  (SoLoader's `<apk>!/lib/x86_64`), so an arm64 app's libraries left in
  the APK were found only by the class loader: React Native's
  `libreactnative.so` was not found at all (issue 111), its
  `nativeLibraryDir` not existing. Extracted, they are where every loader
  looks, as on a phone whose first ABI is the app's. The app's flag
  (`FLAG_EXTRACT_NATIVE_LIBS`) stays as it declared; the class loader's
  path still names `<apk>!/lib/<abi>` after `nativeLibraryDir`. The
  machine's own ABI is still mapped from the APK. Cost: the libraries'
  size on disk once more.
  A package installed before this (Andruna up to 0.1.0-alpha.4) gets
  its libraries extracted from its installed APKs when the store opens
  after the update, so the fix reaches it without an install again.

## Consequences
- An app's JNI libraries load with their dependencies, isolated from the
  system's private libraries (`dlopen("libart.so")` from app code fails as
  on Android), from extracted files or from the APK.
- libz.so and libstdc++.so (bionic's) are built as shared objects in the
  art stage: three of the five apps of the native sweep need libstdc++.so
  and RetroArch needs libz.so. libEGL, libGLESv1_CM, libGLESv2 and
  libGLESv3 are andruna-gles' guest libraries; libOpenSLES.so and
  libaaudio.so play through WASAPI (ADR 0114).
- Public libraries Andruna does not ship yet (libvulkan and
  libneuralnetworks; libjnigraphics came with ADR 0121, libmediandk, libsync,
  libamidi and libcamera2ndk with ADR 0198, libRS with ADR 0222) are not found: the app gets Android's own failure for a
  missing library, never a stand-in.
- Not done: the class loader's `uses-native-library` shared libraries
  (sonameList); native bridge. ClassLoaderFactory makes the namespace since
  ADR 0198; a class loader an app makes itself gets one on its first library. The other options of
  `android_dlopen_ext` came with ADR 0198.
- Tests: andruna-linker unit tests (archive entries, namespace paths and
  links) and the guest test `namespace_test` (same name in two namespaces,
  dependencies from the namespace's directory, isolation, links, the
  global group, `dlopen` in the caller's namespace, a library path inside
  a zip); `crates/andruna-sysd/tests/native_app.rs` with the test APKs of
  `tests/native-app` (extracted and mapped from the APK, and as a base
  APK with an ABI config split).
