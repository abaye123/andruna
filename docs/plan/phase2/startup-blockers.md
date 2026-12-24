# Phase 2: startup blockers found by the framework audit

**Status:** 2026-12-01. The list below is the audit of p2-startup-audit's
farm run 46640044570 (framework-java and framework stages), hwui of run
46541865171, the ART jars of run 46617745900: 247 candidates, 170 natives
in 18 classes, 19 methods not built, 13 classes, 45 services. The first
audit of p2-headless-activity (3287fa2) had 383: 295 natives in 50
classes, 33 not built, 11 classes, 44 services.

## Natives registered since the first audit

- p2-headless-activity: ClassLoaderFactory, SharedMemory, MemoryIntArray,
  StrictJarFile, PropertyValuesHolder, VirtualRefBasePtr.
- p2-startup-audit (aosp/guest/jni, aosp/modules/sqlite.cmake):
  - the Perfetto SDK classes (com.android.internal.dev.perfetto.sdk,
    android.tracing.perfetto) with tracing disabled: no category or data
    source is ever enabled, the Java side's native objects are real
    allocations with a real finalizer;
  - android.os.Debug: native heap, PSS, RSS, /proc/meminfo, the binder
    object counts; dmabuf, GPU and CMA counters unavailable (-1), as AOSP
    answers when they cannot be read;
  - DebugStore (nothing recorded), PerformanceHintManager (no power HAL:
    the service is not found), IncrementalManager (no incremental file
    system), VerityUtils (no fs-verity), ProtoLogNative (no tracing
    service), DisplayManagerGlobal.nSignalNativeCallbacks (no NDK
    callbacks), SystemSensorManager (no sensors), AudioSystem's static
    limits (FCC_LIMIT, sample rate bounds of system/audio.h);
  - android.database: SQLiteConnection, SQLiteGlobal, SQLiteDebug,
    SQLiteRawStatement and CursorWindow on libsqlite (ADR 0093).

## What is left, and who has it

- View, surface and input natives (SurfaceControl, Surface,
  DisplayEventReceiver, BLASTBufferQueue, SyncFence, ScreenCaptureInternal,
  InputTransferToken, InputChannel, InputEventReceiver/Sender, InputQueue,
  MotionEvent, KeyEvent, KeyCharacterMap, VelocityTracker): the phase 3
  window and input work (p3-window-surfaces, p3-input-java). They need the
  compositor: libgui's DisplayEventReceiver waits for SurfaceFlinger's
  service, so registering it without one would hang Choreographer.
- HardwareBuffer: no HardwareBuffer can be made in an app process yet
  (nCreateHardwareBuffer needs gralloc through libui, nIsSupported asks
  the composer service), so the parcel and getter natives have nothing to
  act on; they belong with the graphics JNI (ADR 0076). Built since ADR 0278.
- Debug.dumpNativeHeap, dumpNativeMallocInfo, getUnreachableMemory
  (debuggerd and libmemunreachable are not built); OverlayConfig.createIdmap
  (zygote only).
- Methods not built (the framework build): none left on the path. Built
  on p2-startup-audit since this list: telecom's initializer, MediaRouter,
  MediaSessionManager and AudioManager (IAudioService and ISessionManager),
  AudioPlaybackConfiguration, AconfigFlags (DeviceProtos), expresslog's
  Counter (MetricIds, StatsExpressLog), Linkify's phone numbers
  (libphonenumber), Html.fromHtml (tagsoup); the build's not_built went
  from 2293 to 1575. A local audit of that build lists 2 methods not built
  (expresslog, since fixed) and 11 classes, the list below predates it.
- Classes of mainline modules that are not on the boot class path (open):
  - framework-connectivity: compiled into framework.jar when referenced
    (ConnectivityManager, Network, ProxyInfo, InetAddresses); of its
    initializer's registrations only `connectivity` is kept
    (sources.toml `services`). Open: the `connectivity` service itself
    (handleBindApplication asks it for the default proxy when it is
    registered), Network.openConnection (libcore.net.http's
    HttpURLConnectionFactory is not on the compile class path).
  - framework-statsd: compiled into framework.jar when referenced
    (StatsEvent, StatsLog; ViewRootImpl's first traversal logs its color
    mode through HwuiStatsLog). libstats_jni.so (framework stage,
    aosp/guest/stats_jni_dropped.cpp) registers StatsLog.writeImpl, which
    drops the atom: no statsd, metrics are not collected. stats_manager is
    not registered. FrameworkConnectivityStatsLog is generated
    (sources.toml `statslog`). Not built: StatsLog.logStart/logStop/
    logEvent (StatsdStatsLog, IStatsd) and StatsManager's service calls.
    The audit after this (the draw phase seeded with reportDrawFinished
    and ThreadedRenderer/HardwareRenderer too) lists no class missing on
    the draw path; the classes left are BluetoothDevice and MediaStore
    below.
  - framework-media: compiled into framework.jar when referenced
    (MediaCommunicationManager, which MediaSessionManager's constructor
    asks for); media_communication and media_transcoding are not
    registered. android.os.ext.SdkExtensions is compiled in (levels from
    build.version.extensions.*, 0 when unset).
  - framework-bluetooth (BluetoothDevice in `Intent.prepareToEnterProcess`
    for Bluetooth intents) and framework-mediaprovider (MediaStore in
    `Intent.migrateExtraStreamToClipData` for file URIs): conditions a
    normal start does not meet.



## The tool

`python aosp/tools/framework_audit.py` reads the built boot class path (the
ART jars and the framework jars, as dex) and the built guest libraries (the
ART root's `lib64`, the hwui stage's `hwui/out`) and lists what can stop an
app process between `ActivityThread.main` and its first traversal:

- **native**: a `native` method on the path that no built library
  registers. Registrations are read from the libraries themselves: every
  JNINativeMethod array (`{name, signature, fnPtr}` triples in relocated
  data, Android's packed and RELR relocations decoded) and the `Java_...`
  exports. A class's method counts as registered when an array that holds
  it also holds the class's other natives.
- **not_built**: a method on the path whose body the framework build's
  repair step replaced (its `Andruna: not built: <reason>` exception,
  found in the dex).
- **class**: a class or method referenced on the path that is not on the
  boot class path, and classes the native libraries look up that are not
  built.
- **service**: a system service the path looks up by name
  (`ServiceManager.get*`, `getSystemService` through
  SystemServiceRegistry's fetchers) that neither the system server
  (`java/services`) nor andruna_inputd registers.

Reachability is a rapid type analysis over the dex code: static and direct
calls go to their target, virtual and interface calls to the overrides in
the classes instantiated so far, a class reference runs its `<clinit>`. The
walk starts with the classes the native libraries look up at registration
(`FindClass`, `GetMethodID`: they initialize the class), then the phases
main, bind, launch, resume and draw. Findings are ordered by phase, static
initializers first, then by the order the walk met them, each with the
shortest call chain (`--json`). The analysis does not evaluate conditions,
so a finding is a candidate; its chain says which condition guards it.

```
python aosp/tools/framework_audit.py --md out/startup-blockers.md --json out/startup-blockers.json
```

Defaults: `out/guest/x64/art-root` (javalib, framework, lib64) and
`out/guest/x64/hwui/out`, as `cargo xtask fetch-guest --stage framework
--stage hwui` leaves them. `--jar` and `--lib-dir` choose other builds.

## Validation on an older build

Run 46269407374 (framework, framework-java and hwui stages before the
GraphicsEnvironment, SurfaceControl.Transaction and OverlayProperties
fixes), with the current ART jars. The tool flags each blocker the runs met
since, in the order the runs met them:

| Rank | Finding | Fixed by |
| ---: | --- | --- |
| 2 | `SurfaceControl.nativeGetNativeTransactionFinalizer` from `SurfaceControl$Transaction.<clinit>`, at registration (libhwui looks the class up) | 48c1b4d |
| 3 | `SystemServiceRegistry.registerServices` not built (TelecomDependencies) | 11df657, 02f5c44 |
| 4 | `OverlayProperties.nGetDestructor` from its `<clinit>` | 1e41cfd |
| 5 | `PackageManager.maybeGetSdkFeatureIndex` not built (SystemFeaturesMetadata) | 8928882 |
| 9 | `UnboundedSdkLevel.setOf` not built (SdkLevel lost its methods) | 064e79a |
| 20 | `GraphicsEnvironment.isDebuggable` and the other GraphicsEnvironment natives | bb84b4a, e24e64b |

The same run lists 356 candidates (304 natives, 26 not built, 11 classes,
15 services).

## Reading the list

The walk over-approximates virtual calls (any instantiated subclass), so
some chains are not taken on Andruna: a `HashMap.put` that reaches
`KeyCharacterMap.equals`, a Parcelable read the path never receives. Each
chain says which. The candidates the runs are most likely to meet next,
from their chains:

- `ClassLoaderFactory.createClassloaderNamespace` (rank 22): every
  `LoadedApk.makeApplicationInner` creates the app's class loader through
  it (the classloader namespace JNI of libandroid_runtime,
  com_android_internal_os_ClassLoaderFactory.cpp, on libnativeloader).
- `PerfettoTrace$Category.native_is_enabled` and `PerfettoTrackEventExtra`
  (ranks 5, 24, 25): `MessageQueue.enqueueMessage` traces message counts
  when its flag is on.
- `DisplayEventReceiver` (rank 7) when Choreographer is first created
  (ViewRootImpl, and any app that animates), `SurfaceControl`,
  `Surface`, `InputChannel`, `InputEventReceiver`, `BLASTBufferQueue` at
  the decor view (resume).
- `UserManager.isUserUnlocked` (rank 21, not built) on
  `ActivityThread.acquireProvider`'s failure path, `StorageManager`,
  `MediaSessionManager` and `AudioManager` not built for apps that use them.
- SystemServiceRegistry's connectivity and telecom initializers (ranks 3
  and 4) are not built and throw inside the registry's static
  initializer.

## The list

Generated by `framework_audit.py --md` (`--top 40`).

### register: native registration: classes the runtime's libraries look up

1. **native** `android.view.SurfaceControl.nativeGetNativeSurfaceControlFinalizer()J` (static initializer): no registration in the built libraries.
   Path: `android.view.SurfaceControl$Transaction.<clinit>()V` > `android.view.SurfaceControl.<clinit>()V` > `android.view.SurfaceControl.nativeGetNativeSurfaceControlFinalizer()J`
   Fix: register its natives: build `android_view_SurfaceControl.cpp` (or the JNI file that registers `android.view.SurfaceControl`) into libandroid_runtime/libhwui, or an honest stub registered under ANDRUNA if its library is not built.
2. **native** `android.view.SurfaceControl.nativeGetNativeTransactionFinalizer()J` (static initializer): no registration in the built libraries.
   Path: `android.view.SurfaceControl$Transaction.<clinit>()V` > `android.view.SurfaceControl.-$$Nest$smnativeGetNativeTransactionFinalizer()J` > `android.view.SurfaceControl.nativeGetNativeTransactionFinalizer()J`
   Fix: register its natives: build `android_view_SurfaceControl.cpp` (or the JNI file that registers `android.view.SurfaceControl`) into libandroid_runtime/libhwui, or an honest stub registered under ANDRUNA if its library is not built.

### main: ActivityThread.main, attach, the main looper prepared

3. **not_built** `android.telecom.TelecomFrameworkInitializer.registerServiceWrapper()V` (static initializer): constructor TelecomManager in class TelecomManager cannot be applied to given types;.
   Path: `android.app.ActivityThread.main([Ljava/lang/String;)V` > `android.app.ActivityThread.attach(ZJ)V` > ... > `android.app.SystemServiceRegistry.registerServices()V` > `com.android.internal.telecom.TelecomDependencies.registerServiceWrapper()V` > `com.android.internal.telecom.DependencyAdapter.registerServiceWrapper()V` > `android.telecom.TelecomFrameworkInitializer.registerServiceWrapper()V`
   Fix: fix the compile error the repair step worked around (report.json lists it).
4. **native** `android.view.DisplayEventReceiver.nativeGetDisplayEventReceiverFinalizer()J` (static initializer): no registration in the built libraries.
   Path: `java.io.Console.<clinit>()V` > `java.nio.charset.Charset.forName(Ljava/lang/String;)Ljava/nio/charset/Charset;` > ... > `android.view.Choreographer.<init>(Landroid/os/Looper;)V` > `android.view.Choreographer.<init>(Landroid/os/Looper;J)V` > `android.view.DisplayEventReceiver.<clinit>()V` > `android.view.DisplayEventReceiver.nativeGetDisplayEventReceiverFinalizer()J`
   Fix: register its natives: build `android_view_DisplayEventReceiver.cpp` (or the JNI file that registers `android.view.DisplayEventReceiver`) into libandroid_runtime/libhwui, or an honest stub registered under ANDRUNA if its library is not built.
5. **native** `android.view.KeyCharacterMap.nativeEquals(JJ)Z` (static initializer): no registration in the built libraries.
   Path: `dalvik.system.VMDebug.<clinit>()V` > `java.util.HashMap.put(Ljava/lang/Object;Ljava/lang/Object;)Ljava/lang/Object;` > `java.util.HashMap.putVal(ILjava/lang/Object;Ljava/lang/Object;ZZ)Ljava/lang/Object;` > `android.view.KeyCharacterMap.equals(Ljava/lang/Object;)Z` > `android.view.KeyCharacterMap.nativeEquals(JJ)Z`
   Fix: register its natives: build `android_view_KeyCharacterMap.cpp` (or the JNI file that registers `android.view.KeyCharacterMap`) into libandroid_runtime/libhwui, or an honest stub registered under ANDRUNA if its library is not built.
6. **native** `android.window.ScreenCaptureInternal.getNativeListenerFinalizer()J` (static initializer): no registration in the built libraries.
   Path: `android.graphics.Typeface.<clinit>()V` > `android.graphics.Typeface.staticInitializer()V` > ... > `android.view.accessibility.IAccessibilityInteractionConnection$Stub.onTransact(ILandroid/os/Parcel;Landroid/os/Parcel;I)Z` > `android.window.ScreenCaptureInternal$ScreenCaptureListener.<clinit>()V` > `android.window.ScreenCaptureInternal.-$$Nest$smgetNativeListenerFinalizer()J` > `android.window.ScreenCaptureInternal.getNativeListenerFinalizer()J`
   Fix: register its natives: build `android_window_ScreenCaptureInternal.cpp` (or the JNI file that registers `android.window.ScreenCaptureInternal`) into libandroid_runtime/libhwui, or an honest stub registered under ANDRUNA if its library is not built.
7. **native** `android.hardware.SyncFence.nGetDestructor()J` (static initializer): no registration in the built libraries.
   Path: `android.media.AudioSystem.<clinit>()V` > `java.util.Collections$SynchronizedCollection.addAll(Ljava/util/Collection;)Z` > ... > `android.view.ViewRootImpl$5.accept(Landroid/view/SurfaceControl$TransactionStats;)V` > `android.view.SurfaceControl$TransactionStats.getPresentFence()Landroid/hardware/SyncFence;` > `android.hardware.SyncFence.<clinit>()V` > `android.hardware.SyncFence.nGetDestructor()J`
   Fix: register its natives: build `android_hardware_SyncFence.cpp` (or the JNI file that registers `android.hardware.SyncFence`) into libandroid_runtime/libhwui, or an honest stub registered under ANDRUNA if its library is not built.
8. **native** `android.view.SurfaceControl.nativeGetJankDataListenerWrapperFinalizer()J` (static initializer): no registration in the built libraries.
   Path: `java.lang.VMClassLoader.<clinit>()V` > `java.lang.VMClassLoader.createBootClassPathUrlHandlers()[Llibcore/io/ClassPathURLStreamHandler;` > ... > `android.view.SurfaceControl.addOnJankDataListener(Landroid/view/SurfaceControl$OnJankDataListener;)Landroid/view/SurfaceControl$OnJankDataListenerRegistration;` > `android.view.SurfaceControl$OnJankDataListenerRegistration.<clinit>()V` > `android.view.SurfaceControl.-$$Nest$smnativeGetJankDataListenerWrapperFinalizer()J` > `android.view.SurfaceControl.nativeGetJankDataListenerWrapperFinalizer()J`
   Fix: register its natives: build `android_view_SurfaceControl.cpp` (or the JNI file that registers `android.view.SurfaceControl`) into libandroid_runtime/libhwui, or an honest stub registered under ANDRUNA if its library is not built.
9. **native** `android.window.InputTransferToken.nativeGetNativeInputTransferTokenFinalizer()J` (static initializer): no registration in the built libraries.
   Path: `android.os.ServiceManager.<clinit>()V` > `android.util.ArrayMap.<init>()V` > ... > `android.view.SurfaceControlViewHost$SurfacePackage.writeToParcel(Landroid/os/Parcel;I)V` > `android.window.InputTransferToken.writeToParcel(Landroid/os/Parcel;I)V` > `android.window.InputTransferToken.<clinit>()V` > `android.window.InputTransferToken.nativeGetNativeInputTransferTokenFinalizer()J`
   Fix: register its natives: build `android_window_InputTransferToken.cpp` (or the JNI file that registers `android.window.InputTransferToken`) into libandroid_runtime/libhwui, or an honest stub registered under ANDRUNA if its library is not built.
10. **native** `android.window.InputTransferToken.nativeEquals(JJ)Z` (static initializer): no registration in the built libraries.
   Path: `dalvik.system.VMDebug.<clinit>()V` > `java.util.HashMap.put(Ljava/lang/Object;Ljava/lang/Object;)Ljava/lang/Object;` > `java.util.HashMap.putVal(ILjava/lang/Object;Ljava/lang/Object;ZZ)Ljava/lang/Object;` > `android.window.InputTransferToken.equals(Ljava/lang/Object;)Z` > `android.window.InputTransferToken.nativeEquals(JJ)Z`
   Fix: register its natives: build `android_window_InputTransferToken.cpp` (or the JNI file that registers `android.window.InputTransferToken`) into libandroid_runtime/libhwui, or an honest stub registered under ANDRUNA if its library is not built.
11. **native** `android.window.InputTransferToken.nativeGetBinderTokenRef(J)J` (static initializer): no registration in the built libraries.
   Path: `dalvik.system.VMDebug.<clinit>()V` > `java.util.HashMap.put(Ljava/lang/Object;Ljava/lang/Object;)Ljava/lang/Object;` > `java.util.HashMap.hash(Ljava/lang/Object;)I` > `android.window.InputTransferToken.hashCode()I` > `android.window.InputTransferToken.nativeGetBinderTokenRef(J)J`
   Fix: register its natives: build `android_window_InputTransferToken.cpp` (or the JNI file that registers `android.window.InputTransferToken`) into libandroid_runtime/libhwui, or an honest stub registered under ANDRUNA if its library is not built.
12. **native** `com.android.internal.content.om.OverlayConfig.createIdmap(Ljava/lang/String;[Ljava/lang/String;[Ljava/lang/String;Z)[Ljava/lang/String;`: no registration in the built libraries.
   Path: `android.app.ActivityThread.main([Ljava/lang/String;)V` > `android.app.ActivityThread.attach(ZJ)V` > ... > `android.content.res.AssetManager.getSystem()Landroid/content/res/AssetManager;` > `android.content.res.AssetManager.createSystemAssetsInZygoteLocked(ZLjava/lang/String;)V` > `com.android.internal.content.om.OverlayConfig.createImmutableFrameworkIdmapsInZygote()[Ljava/lang/String;` > `com.android.internal.content.om.OverlayConfig.createIdmap(Ljava/lang/String;[Ljava/lang/String;[Ljava/lang/String;Z)[Ljava/lang/String;`
   Fix: register its natives: build `com_android_internal_content_om_OverlayConfig.cpp` (or the JNI file that registers `com.android.internal.content.om.OverlayConfig`) into libandroid_runtime/libhwui, or an honest stub registered under ANDRUNA if its library is not built.
13. **native** `android.view.Surface.nativeReadFromParcel(JLandroid/os/Parcel;)J`: no registration in the built libraries.
   Path: `android.graphics.Typeface.<clinit>()V` > `android.graphics.Typeface.staticInitializer()V` > ... > `android.view.Surface$1.createFromParcel(Landroid/os/Parcel;)Ljava/lang/Object;` > `android.view.Surface$1.createFromParcel(Landroid/os/Parcel;)Landroid/view/Surface;` > `android.view.Surface.readFromParcel(Landroid/os/Parcel;)V` > `android.view.Surface.nativeReadFromParcel(JLandroid/os/Parcel;)J`
   Fix: register its natives: build `android_view_Surface.cpp` (or the JNI file that registers `android.view.Surface`) into libandroid_runtime/libhwui, or an honest stub registered under ANDRUNA if its library is not built.
14. **native** `android.os.Debug.getUnreachableMemory(IZ)Ljava/lang/String;`: no registration in the built libraries.
   Path: `android.graphics.Typeface.<clinit>()V` > `android.graphics.Typeface.staticInitializer()V` > ... > `android.app.IApplicationThread$Stub.onTransact(ILandroid/os/Parcel;Landroid/os/Parcel;I)Z` > `android.app.ActivityThread$ApplicationThread.dumpMemInfoProto(Landroid/os/ParcelFileDescriptor;Landroid/os/Debug$MemoryInfo;ZZZZ[Ljava/lang/String;)V` > `android.app.ActivityThread$ApplicationThread.dumpMemInfo(Landroid/util/proto/ProtoOutputStream;Landroid/os/Debug$MemoryInfo;ZZZZ)V` > `android.os.Debug.getUnreachableMemory(IZ)Ljava/lang/String;`
   Fix: register its natives: build `android_os_Debug.cpp` (or the JNI file that registers `android.os.Debug`) into libandroid_runtime/libhwui, or an honest stub registered under ANDRUNA if its library is not built.
15. **native** `android.view.Surface.nativeWriteToParcel(JLandroid/os/Parcel;)V`: no registration in the built libraries.
   Path: `android.os.ServiceManager.<clinit>()V` > `android.util.ArrayMap.<init>()V` > ... > `android.app.IActivityManager$_Parcel.-$$Nest$smwriteTypedObject(Landroid/os/Parcel;Landroid/os/Parcelable;I)V` > `android.app.IActivityManager$_Parcel.writeTypedObject(Landroid/os/Parcel;Landroid/os/Parcelable;I)V` > `android.view.Surface.writeToParcel(Landroid/os/Parcel;I)V` > `android.view.Surface.nativeWriteToParcel(JLandroid/os/Parcel;)V`
   Fix: register its natives: build `android_view_Surface.cpp` (or the JNI file that registers `android.view.Surface`) into libandroid_runtime/libhwui, or an honest stub registered under ANDRUNA if its library is not built.
16. **native** `android.view.SurfaceControl.nativeWriteTransactionToParcel(JLandroid/os/Parcel;)V`: no registration in the built libraries.
   Path: `android.os.ServiceManager.<clinit>()V` > `android.util.ArrayMap.<init>()V` > ... > `android.app.IActivityManager$_Parcel.writeTypedObject(Landroid/os/Parcel;Landroid/os/Parcelable;I)V` > `android.view.SurfaceControl$Transaction.writeToParcel(Landroid/os/Parcel;I)V` > `android.view.SurfaceControl.-$$Nest$smnativeWriteTransactionToParcel(JLandroid/os/Parcel;)V` > `android.view.SurfaceControl.nativeWriteTransactionToParcel(JLandroid/os/Parcel;)V`
   Fix: register its natives: build `android_view_SurfaceControl.cpp` (or the JNI file that registers `android.view.SurfaceControl`) into libandroid_runtime/libhwui, or an honest stub registered under ANDRUNA if its library is not built.
17. **native** `android.view.SurfaceControl.nativeClearTransaction(J)V`: no registration in the built libraries.
   Path: `android.os.ServiceManager.<clinit>()V` > `android.util.ArrayMap.<init>()V` > ... > `android.app.IActivityManager$_Parcel.writeTypedObject(Landroid/os/Parcel;Landroid/os/Parcelable;I)V` > `android.view.SurfaceControl$Transaction.writeToParcel(Landroid/os/Parcel;I)V` > `android.view.SurfaceControl.-$$Nest$smnativeClearTransaction(J)V` > `android.view.SurfaceControl.nativeClearTransaction(J)V`
   Fix: register its natives: build `android_view_SurfaceControl.cpp` (or the JNI file that registers `android.view.SurfaceControl`) into libandroid_runtime/libhwui, or an honest stub registered under ANDRUNA if its library is not built.
18. **native** `android.view.Surface.nativeRelease(J)V`: no registration in the built libraries.
   Path: `android.os.ServiceManager.<clinit>()V` > `android.util.ArrayMap.<init>()V` > ... > `android.app.IActivityManager$_Parcel.writeTypedObject(Landroid/os/Parcel;Landroid/os/Parcelable;I)V` > `android.view.Surface.writeToParcel(Landroid/os/Parcel;I)V` > `android.view.Surface.release()V` > `android.view.Surface.nativeRelease(J)V`
   Fix: register its natives: build `android_view_Surface.cpp` (or the JNI file that registers `android.view.Surface`) into libandroid_runtime/libhwui, or an honest stub registered under ANDRUNA if its library is not built.
19. **native** `android.view.SurfaceControl.nativeReadFromParcel(Landroid/os/Parcel;)J`: no registration in the built libraries.
   Path: `android.graphics.Typeface.<clinit>()V` > `android.graphics.Typeface.staticInitializer()V` > ... > `android.view.SurfaceControl.<init>(Landroid/os/Parcel;Landroid/view/SurfaceControl-IA;)V` > `android.view.SurfaceControl.<init>(Landroid/os/Parcel;)V` > `android.view.SurfaceControl.readFromParcel(Landroid/os/Parcel;)V` > `android.view.SurfaceControl.nativeReadFromParcel(Landroid/os/Parcel;)J`
   Fix: register its natives: build `android_view_SurfaceControl.cpp` (or the JNI file that registers `android.view.SurfaceControl`) into libandroid_runtime/libhwui, or an honest stub registered under ANDRUNA if its library is not built.
20. **native** `android.view.SurfaceControl.nativeReadTransactionFromParcel(Landroid/os/Parcel;)J`: no registration in the built libraries.
   Path: `android.graphics.Typeface.<clinit>()V` > `android.graphics.Typeface.staticInitializer()V` > ... > `android.view.SurfaceControl$Transaction.<init>(Landroid/os/Parcel;)V` > `android.view.SurfaceControl$Transaction.readFromParcel(Landroid/os/Parcel;)V` > `android.view.SurfaceControl.-$$Nest$smnativeReadTransactionFromParcel(Landroid/os/Parcel;)J` > `android.view.SurfaceControl.nativeReadTransactionFromParcel(Landroid/os/Parcel;)J`
   Fix: register its natives: build `android_view_SurfaceControl.cpp` (or the JNI file that registers `android.view.SurfaceControl`) into libandroid_runtime/libhwui, or an honest stub registered under ANDRUNA if its library is not built.
21. **not_built** `android.media.MediaRouter$Static.<init>(Landroid/content/Context;)V`: package IAudioService does not exist.
   Path: `android.app.ActivityThread.main([Ljava/lang/String;)V` > `android.app.ActivityThread.attach(ZJ)V` > ... > `android.app.SystemServiceRegistry$11.createService(Landroid/app/ContextImpl;)Ljava/lang/Object;` > `android.app.SystemServiceRegistry$11.createService(Landroid/app/ContextImpl;)Landroid/media/MediaRouter;` > `android.media.MediaRouter.<init>(Landroid/content/Context;)V` > `android.media.MediaRouter$Static.<init>(Landroid/content/Context;)V`
   Fix: fix the compile error the repair step worked around (report.json lists it).
22. **not_built** `android.media.MediaRouter$Static.startMonitoringRoutes(Landroid/content/Context;)V`: cannot find symbol (variable mAudioService, class Static).
   Path: `android.app.ActivityThread.main([Ljava/lang/String;)V` > `android.app.ActivityThread.attach(ZJ)V` > ... > `android.app.SystemServiceRegistry$11.createService(Landroid/app/ContextImpl;)Ljava/lang/Object;` > `android.app.SystemServiceRegistry$11.createService(Landroid/app/ContextImpl;)Landroid/media/MediaRouter;` > `android.media.MediaRouter.<init>(Landroid/content/Context;)V` > `android.media.MediaRouter$Static.startMonitoringRoutes(Landroid/content/Context;)V`
   Fix: fix the compile error the repair step worked around (report.json lists it).
23. **not_built** `com.android.internal.telecom.DependencyAdapter.createTelecomManager(Landroid/content/Context;)Landroid/telecom/TelecomManager;`: constructor TelecomManager in class TelecomManager cannot be applied to given types;.
   Path: `android.app.ActivityThread.main([Ljava/lang/String;)V` > `android.app.ActivityThread.attach(ZJ)V` > ... > `android.app.SystemServiceRegistry$52.createService(Landroid/app/ContextImpl;)Ljava/lang/Object;` > `android.app.SystemServiceRegistry$52.createService(Landroid/app/ContextImpl;)Landroid/telecom/TelecomManager;` > `com.android.internal.telecom.TelecomDependencies.createTelecomManager(Landroid/content/Context;)Landroid/telecom/TelecomManager;` > `com.android.internal.telecom.DependencyAdapter.createTelecomManager(Landroid/content/Context;)Landroid/telecom/TelecomManager;`
   Fix: fix the compile error the repair step worked around (report.json lists it).
24. **not_built** `android.media.session.MediaSessionManager.<init>(Landroid/content/Context;)V`: package ISessionManager does not exist.
   Path: `android.app.ActivityThread.main([Ljava/lang/String;)V` > `android.app.ActivityThread.attach(ZJ)V` > ... > `android.app.SystemServiceRegistry$164.createService(Landroid/app/ContextImpl;)Ljava/lang/Object;` > `android.media.MediaFrameworkPlatformInitializer$0.createService(Landroid/content/Context;)Ljava/lang/Object;` > `android.media.MediaFrameworkPlatformInitializer.lambda$registerServiceWrappers$0(Landroid/content/Context;)Landroid/media/session/MediaSessionManager;` > `android.media.session.MediaSessionManager.<init>(Landroid/content/Context;)V`
   Fix: fix the compile error the repair step worked around (report.json lists it).
25. **native** `android.view.SurfaceControl.nativeGetHandle(J)J`: no registration in the built libraries.
   Path: `android.graphics.Typeface.<clinit>()V` > `android.graphics.Typeface.staticInitializer()V` > ... > `android.view.SurfaceControl.readFromParcel(Landroid/os/Parcel;)V` > `android.view.SurfaceControl.assignNativeObject(JLjava/lang/String;)V` > `android.view.SurfaceControl.getNativeProperties(J)Landroid/view/SurfaceControl$NativeProperties;` > `android.view.SurfaceControl.nativeGetHandle(J)J`
   Fix: register its natives: build `android_view_SurfaceControl.cpp` (or the JNI file that registers `android.view.SurfaceControl`) into libandroid_runtime/libhwui, or an honest stub registered under ANDRUNA if its library is not built.
26. **native** `android.view.SurfaceControl.nativeGetLayerId(J)I`: no registration in the built libraries.
   Path: `android.graphics.Typeface.<clinit>()V` > `android.graphics.Typeface.staticInitializer()V` > ... > `android.view.SurfaceControl.readFromParcel(Landroid/os/Parcel;)V` > `android.view.SurfaceControl.assignNativeObject(JLjava/lang/String;)V` > `android.view.SurfaceControl.getNativeProperties(J)Landroid/view/SurfaceControl$NativeProperties;` > `android.view.SurfaceControl.nativeGetLayerId(J)I`
   Fix: register its natives: build `android_view_SurfaceControl.cpp` (or the JNI file that registers `android.view.SurfaceControl`) into libandroid_runtime/libhwui, or an honest stub registered under ANDRUNA if its library is not built.
27. **native** `android.view.Surface.nativeIsValid(J)Z`: no registration in the built libraries.
   Path: `android.graphics.Typeface.<clinit>()V` > `android.graphics.Typeface.staticInitializer()V` > ... > `android.view.Surface$HwuiContext.updateSurface()V` > `android.graphics.HardwareRenderer.setSurface(Landroid/view/Surface;Z)V` > `android.view.Surface.isValid()Z` > `android.view.Surface.nativeIsValid(J)Z`
   Fix: register its natives: build `android_view_Surface.cpp` (or the JNI file that registers `android.view.Surface`) into libandroid_runtime/libhwui, or an honest stub registered under ANDRUNA if its library is not built.
28. **native** `android.hardware.HardwareBuffer.nGetUsage(J)J`: no registration in the built libraries.
   Path: `android.graphics.Typeface.<clinit>()V` > `android.graphics.Typeface.staticInitializer()V` > ... > `android.app.ActivityOptions.<init>(Landroid/os/Bundle;)V` > `android.graphics.Bitmap.wrapHardwareBuffer(Landroid/hardware/HardwareBuffer;Landroid/graphics/ColorSpace;)Landroid/graphics/Bitmap;` > `android.hardware.HardwareBuffer.getUsage()J` > `android.hardware.HardwareBuffer.nGetUsage(J)J`
   Fix: register its natives: build `android_hardware_HardwareBuffer.cpp` (or the JNI file that registers `android.hardware.HardwareBuffer`) into libandroid_runtime/libhwui, or an honest stub registered under ANDRUNA if its library is not built.
29. **native** `android.view.SurfaceControl.nativeGetTransactionId(J)J`: no registration in the built libraries.
   Path: `android.os.ServiceManager.<clinit>()V` > `android.util.ArrayMap.<init>()V` > ... > `android.view.SurfaceControlRegistry.checkCallStackDebugging(Ljava/lang/String;Landroid/view/SurfaceControl$Transaction;Landroid/view/SurfaceControl;Ljava/lang/String;)V` > `android.view.SurfaceControl$Transaction.getId()J` > `android.view.SurfaceControl.-$$Nest$smnativeGetTransactionId(J)J` > `android.view.SurfaceControl.nativeGetTransactionId(J)J`
   Fix: register its natives: build `android_view_SurfaceControl.cpp` (or the JNI file that registers `android.view.SurfaceControl`) into libandroid_runtime/libhwui, or an honest stub registered under ANDRUNA if its library is not built.
30. **native** `android.view.DisplayEventReceiver.nativeScheduleVsync(J)V`: no registration in the built libraries.
   Path: `android.graphics.Typeface.<clinit>()V` > `android.graphics.Typeface.staticInitializer()V` > ... > `android.view.Choreographer.scheduleFrameLocked(J)V` > `android.view.Choreographer.scheduleVsyncLocked()V` > `android.view.DisplayEventReceiver.scheduleVsync()V` > `android.view.DisplayEventReceiver.nativeScheduleVsync(J)V`
   Fix: register its natives: build `android_view_DisplayEventReceiver.cpp` (or the JNI file that registers `android.view.DisplayEventReceiver`) into libandroid_runtime/libhwui, or an honest stub registered under ANDRUNA if its library is not built.
31. **native** `android.view.DisplayEventReceiver.nativeInit(Ljava/lang/ref/WeakReference;Ljava/lang/ref/WeakReference;Landroid/os/MessageQueue;IJ)J`: no registration in the built libraries.
   Path: `java.io.Console.<clinit>()V` > `java.nio.charset.Charset.forName(Ljava/lang/String;)Ljava/nio/charset/Charset;` > ... > `android.view.Choreographer.<init>(Landroid/os/Looper;J)V` > `android.view.Choreographer$FrameDisplayEventReceiver.<init>(Landroid/view/Choreographer;Landroid/os/Looper;J)V` > `android.view.DisplayEventReceiver.<init>(Landroid/os/Looper;IJ)V` > `android.view.DisplayEventReceiver.nativeInit(Ljava/lang/ref/WeakReference;Ljava/lang/ref/WeakReference;Landroid/os/MessageQueue;IJ)J`
   Fix: register its natives: build `android_view_DisplayEventReceiver.cpp` (or the JNI file that registers `android.view.DisplayEventReceiver`) into libandroid_runtime/libhwui, or an honest stub registered under ANDRUNA if its library is not built.
32. **not_built** `android.media.AudioPlaybackConfiguration.writeToParcel(Landroid/os/Parcel;I)V`: cannot find symbol (method getIPlayer(), variable ips of type IPlayerShell).
   Path: `android.os.ServiceManager.<clinit>()V` > `android.util.ArrayMap.<init>()V` > ... > `android.app.IActivityManager$Stub$Proxy.handleApplicationWtf(Landroid/os/IBinder;Ljava/lang/String;ZLandroid/app/ApplicationErrorReport$ParcelableCrashInfo;I)Z` > `android.app.IActivityManager$_Parcel.-$$Nest$smwriteTypedObject(Landroid/os/Parcel;Landroid/os/Parcelable;I)V` > `android.app.IActivityManager$_Parcel.writeTypedObject(Landroid/os/Parcel;Landroid/os/Parcelable;I)V` > `android.media.AudioPlaybackConfiguration.writeToParcel(Landroid/os/Parcel;I)V`
   Fix: fix the compile error the repair step worked around (report.json lists it).
33. **not_built** `com.android.internal.pm.pkg.component.AconfigFlags.<init>()V`: cannot find symbol (variable DeviceProtos, class AconfigFlags).
   Path: `android.os.ServiceManager.<clinit>()V` > `android.util.ArrayMap.<init>()V` > ... > `com.android.internal.pm.pkg.component.AconfigFlags$1.create()Ljava/lang/Object;` > `com.android.internal.pm.pkg.component.AconfigFlags$1.create()Lcom/android/internal/pm/pkg/component/AconfigFlags;` > `com.android.internal.pm.pkg.component.AconfigFlags.<init>(Lcom/android/internal/pm/pkg/component/AconfigFlags-IA;)V` > `com.android.internal.pm.pkg.component.AconfigFlags.<init>()V`
   Fix: fix the compile error the repair step worked around (report.json lists it).
34. **native** `android.hardware.HardwareBuffer.nReadHardwareBufferFromParcel(Landroid/os/Parcel;)J`: no registration in the built libraries.
   Path: `android.graphics.Typeface.<clinit>()V` > `android.graphics.Typeface.staticInitializer()V` > ... > `android.hardware.HardwareBuffer$1.createFromParcel(Landroid/os/Parcel;)Ljava/lang/Object;` > `android.hardware.HardwareBuffer$1.createFromParcel(Landroid/os/Parcel;)Landroid/hardware/HardwareBuffer;` > `android.hardware.HardwareBuffer.-$$Nest$smnReadHardwareBufferFromParcel(Landroid/os/Parcel;)J` > `android.hardware.HardwareBuffer.nReadHardwareBufferFromParcel(Landroid/os/Parcel;)J`
   Fix: register its natives: build `android_hardware_HardwareBuffer.cpp` (or the JNI file that registers `android.hardware.HardwareBuffer`) into libandroid_runtime/libhwui, or an honest stub registered under ANDRUNA if its library is not built.
35. **native** `android.hardware.HardwareBuffer.nWriteHardwareBufferToParcel(JLandroid/os/Parcel;)V`: no registration in the built libraries.
   Path: `android.os.ServiceManager.<clinit>()V` > `android.util.ArrayMap.<init>()V` > ... > `android.app.IActivityManager$_Parcel.-$$Nest$smwriteTypedObject(Landroid/os/Parcel;Landroid/os/Parcelable;I)V` > `android.app.IActivityManager$_Parcel.writeTypedObject(Landroid/os/Parcel;Landroid/os/Parcelable;I)V` > `android.hardware.HardwareBuffer.writeToParcel(Landroid/os/Parcel;I)V` > `android.hardware.HardwareBuffer.nWriteHardwareBufferToParcel(JLandroid/os/Parcel;)V`
   Fix: register its natives: build `android_hardware_HardwareBuffer.cpp` (or the JNI file that registers `android.hardware.HardwareBuffer`) into libandroid_runtime/libhwui, or an honest stub registered under ANDRUNA if its library is not built.
36. **not_built** `android.media.AudioPlaybackConfiguration.<init>(Landroid/os/Parcel;)V`: cannot find symbol (class IPlayer, class AudioPlaybackConfiguration).
   Path: `android.graphics.Typeface.<clinit>()V` > `android.graphics.Typeface.staticInitializer()V` > ... > `android.media.AudioPlaybackConfiguration$1.createFromParcel(Landroid/os/Parcel;)Ljava/lang/Object;` > `android.media.AudioPlaybackConfiguration$1.createFromParcel(Landroid/os/Parcel;)Landroid/media/AudioPlaybackConfiguration;` > `android.media.AudioPlaybackConfiguration.<init>(Landroid/os/Parcel;Landroid/media/AudioPlaybackConfiguration-IA;)V` > `android.media.AudioPlaybackConfiguration.<init>(Landroid/os/Parcel;)V`
   Fix: fix the compile error the repair step worked around (report.json lists it).
37. **native** `android.view.InputChannel.nativeWriteToParcel(Landroid/os/Parcel;J)V`: no registration in the built libraries.
   Path: `android.os.ServiceManager.<clinit>()V` > `android.util.ArrayMap.<init>()V` > ... > `android.app.IActivityManager$_Parcel.-$$Nest$smwriteTypedObject(Landroid/os/Parcel;Landroid/os/Parcelable;I)V` > `android.app.IActivityManager$_Parcel.writeTypedObject(Landroid/os/Parcel;Landroid/os/Parcelable;I)V` > `android.view.InputChannel.writeToParcel(Landroid/os/Parcel;I)V` > `android.view.InputChannel.nativeWriteToParcel(Landroid/os/Parcel;J)V`
   Fix: register its natives: build `android_view_InputChannel.cpp` (or the JNI file that registers `android.view.InputChannel`) into libandroid_runtime/libhwui, or an honest stub registered under ANDRUNA if its library is not built.
38. **native** `android.view.InputChannel.nativeReadFromParcel(Landroid/os/Parcel;)J`: no registration in the built libraries.
   Path: `android.graphics.Typeface.<clinit>()V` > `android.graphics.Typeface.staticInitializer()V` > ... > `android.view.InputChannel$1.createFromParcel(Landroid/os/Parcel;)Ljava/lang/Object;` > `android.view.InputChannel$1.createFromParcel(Landroid/os/Parcel;)Landroid/view/InputChannel;` > `android.view.InputChannel.readFromParcel(Landroid/os/Parcel;)V` > `android.view.InputChannel.nativeReadFromParcel(Landroid/os/Parcel;)J`
   Fix: register its natives: build `android_view_InputChannel.cpp` (or the JNI file that registers `android.view.InputChannel`) into libandroid_runtime/libhwui, or an honest stub registered under ANDRUNA if its library is not built.
39. **native** `android.view.DisplayEventReceiver.nativeGetLatestVsyncEventData(J)Landroid/view/DisplayEventReceiver$VsyncEventData;`: no registration in the built libraries.
   Path: `java.lang.VMClassLoader.<clinit>()V` > `java.lang.VMClassLoader.createBootClassPathUrlHandlers()[Llibcore/io/ClassPathURLStreamHandler;` > ... > `android.view.Choreographer.doFrame(JILandroid/view/DisplayEventReceiver$VsyncEventData;)V` > `android.view.Choreographer$FrameData.update(JLandroid/view/DisplayEventReceiver;J)Landroid/view/Choreographer$FrameTimeline;` > `android.view.DisplayEventReceiver.getLatestVsyncEventData()Landroid/view/DisplayEventReceiver$VsyncEventData;` > `android.view.DisplayEventReceiver.nativeGetLatestVsyncEventData(J)Landroid/view/DisplayEventReceiver$VsyncEventData;`
   Fix: register its natives: build `android_view_DisplayEventReceiver.cpp` (or the JNI file that registers `android.view.DisplayEventReceiver`) into libandroid_runtime/libhwui, or an honest stub registered under ANDRUNA if its library is not built.
40. **native** `android.hardware.HardwareBuffer.nEstimateSize(J)J`: no registration in the built libraries.
   Path: `android.graphics.Typeface.<clinit>()V` > `android.graphics.Typeface.staticInitializer()V` > ... > `android.hardware.HardwareBuffer$1.createFromParcel(Landroid/os/Parcel;)Landroid/hardware/HardwareBuffer;` > `android.hardware.HardwareBuffer.<init>(JLandroid/hardware/HardwareBuffer-IA;)V` > `android.hardware.HardwareBuffer.<init>(J)V` > `android.hardware.HardwareBuffer.nEstimateSize(J)J`
   Fix: register its natives: build `android_hardware_HardwareBuffer.cpp` (or the JNI file that registers `android.hardware.HardwareBuffer`) into libandroid_runtime/libhwui, or an honest stub registered under ANDRUNA if its library is not built.

### Every unregistered native on the path, by class

| First rank | Phase | Class | Natives | Methods |
| ---: | --- | --- | ---: | --- |
| 1 | register, clinit | `android.view.SurfaceControl` | 53 | nativeAddTransactionCommittedListener, nativeAddTransactionCompletedListener, nativeApplyTransaction, nativeClearTransaction, nativeCopyFromSurfaceControl, nativeCreate, nativeCreateJankDataListenerWrapper, nativeCreateTransaction, ... (45 more) |
| 4 | main, clinit | `android.view.DisplayEventReceiver` | 4 | nativeGetDisplayEventReceiverFinalizer, nativeGetLatestVsyncEventData, nativeInit, nativeScheduleVsync |
| 5 | main, clinit | `android.view.KeyCharacterMap` | 9 | nativeEquals, nativeGetCharacter, nativeGetDisplayLabel, nativeGetEvents, nativeGetFallbackAction, nativeGetKeyboardType, nativeGetMatch, nativeGetNumber, ... (1 more) |
| 6 | main, clinit | `android.window.ScreenCaptureInternal` | 4 | getNativeListenerFinalizer, nativeCaptureLayers, nativeReadListenerFromParcel, nativeWriteListenerToParcel |
| 7 | main, clinit | `android.hardware.SyncFence` | 6 | nCreate, nGetDestructor, nGetFd, nGetSignalTime, nIncRef, nWait |
| 9 | main, clinit | `android.window.InputTransferToken` | 6 | nativeCreate, nativeEquals, nativeGetBinderTokenRef, nativeGetNativeInputTransferTokenFinalizer, nativeReadFromParcel, nativeWriteToParcel |
| 12 | main | `com.android.internal.content.om.OverlayConfig` | 1 | createIdmap |
| 13 | main | `android.view.Surface` | 10 | nativeDestroy, nativeForceScopedDisconnect, nativeGetFromBlastBufferQueue, nativeGetFromSurfaceControl, nativeIsValid, nativeLockCanvas, nativeReadFromParcel, nativeRelease, ... (2 more) |
| 14 | main | `android.os.Debug` | 3 | dumpNativeHeap, dumpNativeMallocInfo, getUnreachableMemory |
| 28 | main | `android.hardware.HardwareBuffer` | 4 | nEstimateSize, nGetUsage, nReadHardwareBufferFromParcel, nWriteHardwareBufferToParcel |
| 37 | main | `android.view.InputChannel` | 4 | nativeGetToken, nativeIsValid, nativeReadFromParcel, nativeWriteToParcel |
| 41 | main | `android.view.MotionEvent` | 35 | nativeAxisToString, nativeCopy, nativeFindPointerIndex, nativeGetAction, nativeGetActionButton, nativeGetAxisValue, nativeGetButtonState, nativeGetClassification, ... (27 more) |
| 43 | main | `android.view.KeyEvent` | 2 | nativeKeyCodeToString, nativeNextId |
| 67 | main | `android.view.InputEventReceiver` | 7 | nativeConsumeBatchedInputEvents, nativeDispose, nativeDump, nativeFinishInputEvent, nativeGetFrameMetricsObserver, nativeGetToken, nativeInit |
| 73 | main | `android.graphics.BLASTBufferQueue` | 9 | nativeCreate, nativeDestroy, nativeGetSurface, nativeIsSameSurfaceControl, nativeSetApplyToken, nativeSetTransactionHangCallback, nativeStopContinuousSyncTransaction, nativeSyncNextTransaction, ... (1 more) |
| 74 | main | `android.view.InputQueue` | 4 | nativeDispose, nativeInit, nativeSendKeyEvent, nativeSendMotionEvent |
| 118 | main | `android.view.VelocityTracker` | 4 | nativeAddMovement, nativeComputeCurrentVelocity, nativeGetVelocity, nativeInitialize |
| 164 | main | `android.view.InputEventSender` | 5 | nativeDispose, nativeGetToken, nativeInit, nativeSendKeyEvent, nativeSendMotionEvent |

### Methods not built on the path

| Rank | Phase | What | Why |
| ---: | --- | --- | --- |
| 3 | main | `android.telecom.TelecomFrameworkInitializer.registerServiceWrapper()V` | constructor TelecomManager in class TelecomManager cannot be applied to given types; |
| 21 | main | `android.media.MediaRouter$Static.<init>(Landroid/content/Context;)V` | package IAudioService does not exist |
| 22 | main | `android.media.MediaRouter$Static.startMonitoringRoutes(Landroid/content/Context;)V` | cannot find symbol (variable mAudioService, class Static) |
| 23 | main | `com.android.internal.telecom.DependencyAdapter.createTelecomManager(Landroid/content/Context;)Landroid/telecom/TelecomManager;` | constructor TelecomManager in class TelecomManager cannot be applied to given types; |
| 24 | main | `android.media.session.MediaSessionManager.<init>(Landroid/content/Context;)V` | package ISessionManager does not exist |
| 32 | main | `android.media.AudioPlaybackConfiguration.writeToParcel(Landroid/os/Parcel;I)V` | cannot find symbol (method getIPlayer(), variable ips of type IPlayerShell) |
| 33 | main | `com.android.internal.pm.pkg.component.AconfigFlags.<init>()V` | cannot find symbol (variable DeviceProtos, class AconfigFlags) |
| 36 | main | `android.media.AudioPlaybackConfiguration.<init>(Landroid/os/Parcel;)V` | cannot find symbol (class IPlayer, class AudioPlaybackConfiguration) |
| 69 | main | `com.android.modules.expresslog.Counter.logIncrementWithUid(Ljava/lang/String;IJ)V` | cannot find symbol (variable MetricIds, class Counter) |
| 77 | main | `com.android.modules.expresslog.Counter.logIncrement(Ljava/lang/String;J)V` | cannot find symbol (variable MetricIds, class Counter) |
| 122 | main | `android.media.AudioManager.adjustSuggestedStreamVolume(III)V` | cannot find symbol (class IAudioService, class AudioManager) |
| 128 | main | `android.media.AudioManager.areNavigationRepeatSoundEffectsEnabled()Z` | cannot find symbol (method getService(), class AudioManager) |
| 129 | main | `android.media.AudioManager.playSoundEffect(II)V` | cannot find symbol (class IAudioService, class AudioManager) |
| 136 | main | `android.media.session.MediaSessionManager.dispatchVolumeKeyEventInternal(Landroid/view/KeyEvent;IZZ)V` | cannot find symbol (variable mService, class MediaSessionManager) |
| 137 | main | `android.media.session.MediaSessionManager.dispatchMediaKeyEventInternal(Landroid/view/KeyEvent;ZZ)V` | cannot find symbol (variable mService, class MediaSessionManager) |
| 138 | main | `android.text.util.Linkify.gatherTelLinks(Ljava/util/ArrayList;Landroid/text/Spannable;Landroid/content/Context;)V` | cannot find symbol (class PhoneNumberUtil, class Linkify) |
| 154 | main | `android.text.Html.fromHtml(Ljava/lang/String;ILandroid/text/Html$ImageGetter;Landroid/text/Html$TagHandler;)Landroid/text/Spanned;` | cannot find symbol (class Parser, class Html) |
| 169 | main | `android.media.session.MediaSessionManager.dispatchVolumeKeyEventToSessionAsSystemService(Landroid/view/KeyEvent;Landroid/media/session/MediaSession$Token;)V` | cannot find symbol (variable mService, class MediaSessionManager) |
| 170 | main | `android.media.session.MediaSessionManager.dispatchMediaKeyEventToSessionAsSystemService(Landroid/view/KeyEvent;Landroid/media/session/MediaSession$Token;)Z` | cannot find symbol (variable mService, class MediaSessionManager) |

### Classes and methods missing on the path

| Rank | Phase | What | Why |
| ---: | --- | --- | --- |
| 190 | main | `android.provider.DeviceConfig` | call of getBoolean |
| 191 | main | `android.net.ConnectivityManager` | type reference |
| 192 | main | `android.net.ProxyInfo` | call of getHost |
| 193 | main | `android.net.ConnectivityThread` | call of getInstanceLooper |
| 194 | main | `android.net.InetAddresses` | call of parseNumericAddress |
| 195 | main | `android.os.flagging.AconfigPackage` | type reference |
| 196 | main | `android.bluetooth.BluetoothDevice` | type reference |
| 197 | main | `android.net.Network` | type reference |
| 198 | main | `android.util.StatsEvent` | call of newBuilder |
| 199 | main | `android.util.StatsEvent$Builder` | call of setAtomId |
| 200 | main | `android.util.StatsLog` | call of write |
| 201 | main | `android.provider.MediaStore` | call of scanFile |
| 202 | main | `android.provider.DeviceConfig$Properties` | call of getInt |

### Services looked up that nothing registers

| Rank | Phase | What | Why |
| ---: | --- | --- | --- |
| 203 | main | `mount` | ServiceManager.getService |
| 204 | main | `network_management` | ServiceManager.getService |
| 205 | main | `platform_compat` | ServiceManager.getService |
| 206 | main | `com.android.net.IProxyService` | ServiceManager.getService |
| 207 | main | `clipboard` | ServiceManager.getServiceOrThrow |
| 208 | main | `trust` | ServiceManager.getServiceOrThrow |
| 209 | main | `notification` | ServiceManager.getServiceOrThrow |
| 210 | main | `people` | ServiceManager.getServiceOrThrow |
| 211 | main | `search` | ServiceManager.getServiceOrThrow |
| 212 | main | `system_config` | ServiceManager.getService |
| 213 | main | `telephony.registry` | ServiceManager.getService |
| 214 | main | `uimode` | ServiceManager.getServiceOrThrow |
| 215 | main | `vibrator_manager` | ServiceManager.getService |
| 216 | main | `multisensory_manager` | ServiceManager.getService |
| 217 | main | `theme` | ServiceManager.getServiceOrThrow |
| 218 | main | `launcherapps` | ServiceManager.getService |
| 219 | main | `consumer_ir` | ServiceManager.getServiceOrThrow |
| 220 | main | `network_score` | ServiceManager.getServiceOrThrow |
| 221 | main | `media_projection` | ServiceManager.getService |
| 222 | main | `broadcastradio` | ServiceManager.getServiceOrThrow |
| 223 | main | `contextual_search` | ServiceManager.getService |
| 224 | main | `slice` | ServiceManager.getServiceOrThrow |
| 225 | main | `time_detector` | ServiceManager.getServiceOrThrow |
| 226 | main | `time_zone_detector` | ServiceManager.getServiceOrThrow |
| 227 | main | `legacy_permission` | ServiceManager.getServiceOrThrow |
| 228 | main | `permission_checker` | ServiceManager.getServiceOrThrow |
| 229 | main | `lights` | ServiceManager.getServiceOrThrow |
| 230 | main | `app_hibernation` | ServiceManager.getService |
| 231 | main | `dreams` | ServiceManager.getServiceOrThrow |
| 232 | main | `color_display` | ServiceManager.getServiceOrThrow |
| 233 | main | `textservices` | ServiceManager.getServiceOrThrow |
| 234 | main | `device_state` | ServiceManager.getService |
| 235 | main | `accessibility` | ServiceManager.getService |
| 236 | main | `uri_grants` | ServiceManager.getService |
| 237 | main | `location` | ServiceManager.getServiceOrThrow |
| 238 | main | `lock_settings` | ServiceManager.getService |
| 239 | main | `account` | ServiceManager.getService |
| 240 | main | `content` | ServiceManager.getService |
| 241 | main | `protolog_configuration` | ServiceManager.getService |
| 242 | main | `sensitive_content_protection_service` | ServiceManager.getService |
| 243 | main | `graphicsstats` | ServiceManager.getService |
| 244 | main | `textclassification` | ServiceManager.getServiceOrThrow |
| 245 | main | `content_capture` | ServiceManager.getService |
| 246 | main | `connectivity` | ServiceManager.getService |
| 247 | main | `voiceinteraction` | ServiceManager.getService |
