# Phase 2: building the Android framework

Status of the framework build (frameworks/base at android-17.0.0_r1) and of
running Java code with it in an app process. Design decisions: [ADR
0023](../../decisions/0023-framework-java-build.md) (how framework.jar is
built), [ADR 0024](../../decisions/0024-framework-start-in-app-processes.md)
(how an app process starts the framework before system_server), [ADR
0026](../../decisions/0026-aidl-compiler-build-tool.md) (the AIDL compiler).

## Building

```
cargo xtask fetch && cargo xtask patch
python aosp/tools/build_host.py                       # out/host/<arch>/bin/aidl.exe
python spikes/s1/java/build_boot.py                   # boot class path jars
python aosp/tools/build_guest.py --arch x64           # sysroot, bionic, libc++, ...
python aosp/tools/build_guest.py --arch x64 art binder
python aosp/framework/build.py                        # out/framework: jars, framework-res.apk
python aosp/tools/build_guest.py --arch x64 framework # natives, staged into the ART root
cargo build -p andruna-app --release
andruna-app --art-root out\guest\x64\art-root --compile-boot  # boot image
andruna-app --art-root out\guest\x64\art-root --framework --compile-boot
                                                      # its framework extension
python tests/framework/build.py                       # out/framework-tests/frameworkbasics.dex
andruna-app --art-root out\guest\x64\art-root --framework ^
    --classpath out\framework-tests\frameworkbasics.dex FrameworkBasics
```

Instead of building the stages locally, `cargo xtask fetch-guest --stage
framework` installs the guest farm's outputs (ADR 0059): the farm stages
`framework-java` (out/framework: the jars, framework-res.apk, the classes
jars, boot-module, report.json, TrafficStats' JNI sources;
out/framework-tests/frameworkbasics.dex) and `framework` (the natives,
the binder stage's libraries and the jars staged into the ART root; fetch
it after art, whose tree replaces the ART root).

CI: `.github/workflows/framework.yml` runs the farm for `framework` and
`boot-image` on x64 and arm64 (building or reusing each stage by its input
key; the arm64 natives are cross-built), then, on windows-latest for x64
and natively on windows-11-arm for arm64, builds andruna-app, compiles the
boot image extension and runs the framework tests of andruna-app with
`ANDRUNA_REQUIRE_FRAMEWORK=1`.

## Host tools

| Tool | How | Notes |
| --- | --- | --- |
| aidl | built from system/tools/aidl as a Windows program with llvm-mingw (`aosp/host`, `build_host.py`), with the Windows variants of libbase, liblog, fmtlib and gtest | bison and flex from `ANDRUNA_BISON`/`ANDRUNA_FLEX`, PATH or MSYS2, else a checksummed win_flex_bison download; shared with the binder stage |
| aapt2, d8 | the Android SDK build-tools 37 binaries build_boot.py downloads (build-time only) | to be replaced by builds from frameworks/base/tools/aapt2 and R8 |
| protoc-gen-javastream | `gen_javastream.py`: parses the .proto files and writes the same Java | no protoc needed |
| stats-log-api-gen (Java) | `gen_statslog.py` | without per-field annotations (ADR 0023) |
| sysprop_java | `gen_sysprop.py` | same output as JavaGen.cpp |
| javanano | `gen_nano.py` | messages, enums, repeated and packed fields; no maps, groups, extensions |
| aconfig (Java) | `gen_aconfig.py` | every flag disabled |
| logtags | `gen_logtags.py` | |
| xsdc | `gen_xsd.py` | elements with attributes and references; `enums_only` schemas |
| hidl-gen (Java) | `gen_hidl.py` | declarations and constants, no hwbinder transport: `getService` throws NoSuchElementException as without the service |
| safeparcel-annotation-processor | the processor's own sources, run by javac | `processor/` stands in for the template engine and the two helpers it uses |

## What is built

| Output | From | Notes |
| --- | --- | --- |
| framework.jar | `framework-non-updatable-sources` (6172 Java and 2368 AIDL files of frameworks/base and frameworks/native), its generated sources and static libraries | see "Not built" |
| framework-location.jar, framework-telecom.jar | location/java, telecomm/framework/java | their own jars on the boot class path, as on Android |
| framework-connectivity-t.jar | packages/modules/Connectivity framework-t/src (TrafficStats, NetworkStats, ...) | a module jar on the boot class path, because RuntimeInit.commonInit uses TrafficStats; the other module APIs stay compile-only |
| framework-res.apk | core/res with aapt2 (`--private-symbols com.android.internal`, `-x`, sparse encoding), the remote color resources | R.java and Manifest.java for framework.jar |
| libandroidfw.so | libs/androidfw | without the PNG, backup and CursorWindow sources |
| libandroid_runtime.so | AndroidRuntime.cpp and the JNI sources listed in `aosp/modules/framework_natives.cmake` | links the binder stage's libutils, libcutils and libbinder |
| andruna_app_process | `aosp/guest/andruna_app_process.cpp` | `--runtime-init` (andruna-app always passes it): AndroidRuntime::start of RuntimeInit, then the main class from onStarted, as app_process outside the zygote; `--application`: the Binder thread pool first (ADR 0024) |
| libframework-connectivity-tiramisu-jni.so | Connectivity framework-t/jni (fetched by build.py) | TrafficStats' natives; socket tagging fails with ENOSYS (no netd, `aosp/guest/socket_tagging_unavailable.cpp`) |
| boot image extension | `andruna-app --framework --compile-boot`: dex2oat with `--boot-image` (the ART module's primary image) over the framework jars, filter `speed`, into the ART root's `framework/<isa>/boot-framework*.{art,oat,vdex}` | loaded after the primary image (`-Ximage:<primary>:/system/framework/boot-framework.art`) when it exists; `build_guest.py framework` deletes it when it stages new jars |

The boot class path of a run with the framework is the ART module's jars,
then framework.jar, framework-location.jar, framework-telecom.jar and
framework-connectivity-t.jar (BOOTCLASSPATH and `-Xbootclasspath`, in
Android's order). javac compiles the framework against Conscrypt's and
Bouncy Castle's classes (out/s1/java/classes), which are on the boot class
path, so the framework's uses of com.android.org.conscrypt
(TrustedCertificateStore in ActivityThread.main, KeyChain,
NetworkSecurityConfig, ...) are built instead of left out. mimemap
(DefaultMimeMapFactory) is compiled into framework.jar with its resources
(res/android.mime.types, res/vendor.mime.types and Debian's mime.types,
minimized as the mimemap genrules do).

## Natives registered

android.os.SystemClock, SystemProperties, MessageQueue, Trace (on atrace,
which reports tracing off), android.util.Log, EventLog, CharsetUtils,
android.content.res.AssetManager, ApkAssets, StringBlock, XmlBlock,
ResourceTimer, Configuration, android.os.Binder, Parcel, ServiceManager,
ServiceManagerNative (on the binder stage's libbinder; hwbinder is two
functions that report no hwbinder thread, `aosp/guest/hwbinder_minimal.cpp`),
com.android.internal.os.RuntimeInit, ZygoteInit.nativeZygoteInit,
com.android.internal.os.ApplicationSharedMemory,
android.app.PropertyInvalidatedCache, android.os.Process (thread
priorities, uids, setArgV0 and the /proc readers are AOSP's code; cgroup
operations fail with ENOSYS because the guest has no cgroups,
`aosp/guest/processgroup_unavailable.cpp`; getFreeMemory and
getAvailableMemory read /proc/meminfo with `aosp/guest/sysmeminfo_proc.cpp`
and throw where the guest has none; getPss and getRss use libmeminfo's
ProcMemInfo). Every other class with natives (graphics, views, database,
media, camera, ...) throws UnsatisfiedLinkError when a native is called.

android.os.Looper calls Binder.clearCallingIdentity, so a process that runs
the framework needs `/dev/binder`: sysd's broker in production, a broker
the test starts in `crates/andruna-app/tests/run.rs`.

## Not built (stubs and left-out parts)

- Module APIs: the modules of `sources.toml` with `implicit` roots are
  compiled into framework.jar when referenced, and every public API class
  of theirs is compiled ("api roots"). After the jars are written,
  `api_check.py` compares the public SDK API (the API signature files of
  `api.toml`: every module on the public SDK's boot class path) with the
  classes of the jars and the core libraries, and the build fails on a
  missing public class that `api-absent.txt` does not list with its
  reason (`out/framework/api-check.json`). Then `api_members.py` checks
  the members of those classes: a public method whose body the repair step
  replaced, a missing member or a constant without its value fails the
  build unless `api-stubbed.txt` lists it with its reason. Every method
  that is not built, public or not, is in `out/framework/stubbed.json`.
- `repair.py` lists in `out/framework/report.json` ("not_built") every
  method, field initializer, member or type it left out because a
  dependency is missing; such methods throw
  `UnsupportedOperationException("Andruna: not built: ...")`.
- HIDL interfaces, the perfetto SDK natives, HWUI and every graphics
  native.

## Numbers

Development machine (Core Ultra 7 258V, 8 threads, 32 GB; several other
builds running at the same time, memory at times below 3 GB free), x64,
2026-11-28.

| | |
| --- | --- |
| framework.jar | 27,963 classes, 14.3 MB (dex) |
| framework-location.jar, framework-telecom.jar | 444 classes, 178 KB; 371 classes, 182 KB |
| framework-res.apk | 37.5 MB |
| Sources compiled | 6,172 Java and 2,368 AIDL files of the universe, plus generated sources: 28,778 classes before the split into jars |
| AIDL | 2,368 framework files and the HAL/service AIDL of sources.toml, all compiled (0 skipped) |
| javac | 6 rounds (5 repair rounds), 336 s in all; whole Java build without framework-res and AIDL generation 468 s |
| Left out (`repair.py`, report.json "not_built") | 2,762 changes: 2,222 in the three jars (195 classes of framework.jar; 1,376 methods, constructors or types), 540 in compile-only stubs |
| aconfig | every flag disabled; 37 flag packages of projects not fetched, from their uses |
| libandroid_runtime.so, libandroidfw.so, andruna_app_process | 3.9 MB, 10.8 MB, 44 KB (with DWARF) |
| aidl.exe (host) | 4.8 MB |
| FrameworkBasics run (start, the checks, exit) | about 0.9 s per run, interpreter or JIT (two test runs in 1.7 to 1.9 s with the Binder broker) |

Boot image extension (same machine, x64, 2026-11-29): dex2oat in 12.8 s
(wall clock, `-Xmx512m`; a larger heap does not fit, its region space is
reserved below 4 GB at twice the heap size). Files: boot-framework.art
36.8 MB, .oat 82.8 MB, .vdex 39.2 MB; boot-framework-location 0.5, 0.9 and
0.5 MB; boot-framework-telecom 0.5, 1.5 and 0.5 MB (124 MB in all).
FrameworkBasics under the JIT, six interleaved runs each (test time with
the Binder broker): 0.55 to 0.73 s, median 0.59 s with the extension;
0.64 to 1.19 s, median 0.66 s without it. The gain for this small program
is small; app start-up with a boot profile is the measurement that
matters (next steps).

## Verification

`cargo test -p andruna-app --release --test run framework` with
`ANDRUNA_REQUIRE_FRAMEWORK=1`: `framework_basics_in_the_interpreter`,
`framework_basics_with_the_jit_and_the_boot_image` and
`framework_basics_ahead_of_time_with_the_framework_boot_image`.

State on 2026-11-29 (x64, the farm's ART root, main at 08c0348): the
three tests pass in the interpreter, under the JIT and with AOT code,
ApplicationSharedMemory included (lx's /dev/ashmem<boot id>), and 12 of
12 integration tests of andruna-app pass.
Each runs `tests/framework/src/FrameworkBasics.java` under
`andruna-app --framework`: SystemClock.uptimeMillis and elapsedRealtime,
SystemProperties.get/getInt (`ro.build.version.sdk` = 37) and a missing
property's default, Log.println and Log.isLoggable (the line reaches the
logd stand-in on stderr), Looper.prepare, Handler.sendMessage and
postDelayed (delivered after 52 to 71 ms for 50 ms), and from
Resources.getSystem() (framework-res.apk): android.R.string.ok ("OK"),
cancel ("Cancel"), com.android.internal.R.integer.config_shortAnimTime
(200), the Configuration and DisplayMetrics; after RuntimeInit, the
default uncaught exception handler (RuntimeInit$KillApplicationHandler)
and http.agent, MimeTypeMap (png is image/png), Process.myPid, setArgV0,
getThreadPriority, getElapsedCpuTime and getTotalMemory, and
ApplicationSharedMemory (create, a value written and read back through a
read-only descriptor). The program also prints the
file that holds the AOT code of Handler.dispatchMessage (VMDebug): "none"
in the interpreter without an image, and
`/system/framework/x86_64/boot-framework.oat` under the JIT and in AOT
mode with the extension, which the AOT test checks. The rest of andruna-app's
tests pass (11 of 11 integration tests).

### arm64 (CI, 2026-11-29)

framework.yml run 46241335589 (branch p4-arm64-e2e): the farm's
`framework` stage for arm64 (natives cross-built on x64) with the arm64
ART root and boot image, run natively on windows-11-arm (Microsoft
Cobalt 100, 4 cores). No arm64-only change was needed.

| | arm64 (windows-11-arm) | x64 (windows-latest, Xeon 6973P-C, 4 cores) |
| --- | ---: | ---: |
| Boot image extension (`--framework --compile-boot`, CI step time) | about 9 s | about 8 s |
| boot-framework.art / .oat / .vdex | 36.8 / 69.1 / 39.2 MB | 36.8 / 82.8 / 39.2 MB |
| The three FrameworkBasics tests (interpreter, JIT, AOT) | 3 of 3 pass, 1.43 s | 3 of 3 pass, 1.50 s |
| Handler.postDelayed (50 ms requested) | 54 to 63 ms | |

On arm64 the AOT and JIT runs report the AOT code of
Handler.dispatchMessage in `/system/framework/arm64/boot-framework.oat`,
the interpreter run "none", as on x64.

## Next steps toward system_server

1. Run Java Binder between two andruna-app processes
   (aosp/guest/binder/java/BinderEchoTest.java) with sysd's broker and
   servicemanager.
2. Build the other module jars the framework needs at run time
   (framework-connectivity, framework-statsd, framework-configinfrastructure).
3. A boot profile (frameworks/base/config/boot-image-profile.txt through
   profman) and preloaded classes for the extension, filter speed-profile,
   for its size and app start-up time.
4. services.jar: the same build over frameworks/base/services, with the
   repair list reviewed per service.
5. Replace the SDK's aapt2 and d8 with tools built from source.
