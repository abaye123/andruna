#!/usr/bin/env python3
"""Builds the system server's code, andruna-services.jar (ADR 0051, 0052).

1. The unsupported base of each implemented AIDL interface
   (tools/gen_unsupported.py) from the framework's generated AIDL sources.
2. javac of src/ and the bases against the boot class path and the
   framework's classes (aosp/framework/build.py).
3. d8 into a dex jar for /system/framework/andruna-services.jar.

Usage:
  python java/services/build.py [--framework-out DIR] [--out DIR]
  python java/services/build.py --test
      host tests of the parts that need no framework (the broker codec
      against crates/andruna-ipc/tests/golden/v1-broker.txt), with the host JDK
  python java/services/build.py --check-sources JAVAC_ARGS
      compile only, against the framework's sources as listed in the
      framework build's javac argument file (while framework classes are
      not built yet); nothing is packaged

Inputs (defaults): out/framework/framework-classes.jar (the interfaces'
methods are read from its classes), out/framework/boot-module (with
--check-sources, out/framework/gen/aidl), the boot jars and d8 of
spikes/s1/java/build_boot.py (out/s1).
Output: out/services/andruna-services.jar (and -classes.jar); with --stage, also
<ART root>/framework/andruna-services.jar, next to framework.jar (ADR 0024).
"""

import argparse
import os
import re
import shutil
import subprocess
import sys
import zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
sys.path.insert(0, str(HERE / "tools"))
sys.dont_write_bytecode = True
import gen_unsupported  # noqa: E402

INTERFACES = [
    "android.app.IActivityManager",
    "android.app.IActivityTaskManager",
    "android.app.IActivityClientController",
    "android.content.pm.IPackageManager",
    "android.content.pm.IPackageInstaller",
    "android.content.pm.IPackageInstallerSession",
    "android.view.IWindowManager",
    "android.view.IWindowSession",
    "android.hardware.display.IDisplayManager",
    "com.android.internal.view.IInputMethodManager",
    "android.hardware.input.IInputManager",
    "android.permission.IPermissionManager",
    "com.android.internal.app.IAppOpsService",
    "android.permission.IPermissionChecker",
    "android.os.IUserManager",
    "android.content.IContentService",
    "android.os.storage.IStorageManager",
    "android.net.IConnectivityManager",
    "android.net.INetworkStatsService",
    "android.net.INetworkStatsSession",
    "android.content.pm.IShortcutService",
    "android.app.admin.IDevicePolicyManager",
    "com.android.internal.appwidget.IAppWidgetService",
    "android.location.ILocationManager",
    "android.app.ISearchManager",
    "android.app.IWallpaperManager",
    "android.content.pm.ILauncherApps",
    "android.os.IPowerManager",
    "android.os.IThermalService",
    "android.app.usage.IStorageStatsManager",
    "android.content.IRestrictionsManager",
    "android.os.IDeviceIdleController",
    "android.app.job.IJobScheduler",
    "android.content.IClipboard",
    "android.app.IUriGrantsManager",
    "android.app.INotificationManager",
    "android.app.IAlarmManager",
    "android.net.wifi.IWifiManager",
    "android.system.keystore2.IKeystoreService",
    "android.system.keystore2.IKeystoreSecurityLevel",
    "android.system.keystore2.IKeystoreOperation",
    "android.accounts.IAccountManager",
    "android.media.session.ISessionManager",
    "android.media.session.ISession",
    "android.media.session.ISessionController",
    "android.bluetooth.IBluetoothManager",
    "android.bluetooth.IBluetooth",
    "android.bluetooth.IBluetoothScan",
    "android.bluetooth.IBluetoothGatt",
    "android.bluetooth.IBluetoothA2dp",
    "android.bluetooth.IBluetoothHeadset",
    "android.bluetooth.IBluetoothSocketManager",
    # The services apps ask for by name (ADR 0138).
    "android.app.IUiModeManager",
    "android.app.ILocaleManager",
    "android.view.accessibility.IAccessibilityManager",
    "android.print.IPrintManager",
    "com.android.internal.textservice.ITextServicesManager",
    "android.permission.ILegacyPermissionManager",
    "android.os.IVibratorManagerService",
    "android.os.IBatteryPropertiesRegistrar",
    "com.android.internal.app.IBatteryStats",
    "android.media.IMediaRouterService",
    "android.app.usage.IUsageStatsManager",
    "com.android.internal.telephony.ITelephony",
    "com.android.internal.telephony.ITelephonyRegistry",
    # What this device has nothing of (ADR 0139, EmptyServices).
    "android.content.pm.ICrossProfileApps",
    "android.hardware.ISensorPrivacyManager",
    "android.hardware.usb.IUsbManager",
    "android.net.IVpnManager",
    "android.app.IGameManagerService",
    "android.app.IGrammaticalInflectionManager",
    "com.android.internal.os.IDropBoxManagerService",
    "android.security.IFileIntegrityService",
    # The WebView provider (ADR 0144).
    "android.webkit.IWebViewUpdateService",
    "android.hardware.biometrics.IAuthService",
    # Passkeys on Windows' WebAuthn API (ADR 0177).
    "android.credentials.ICredentialManager",
    # Saved passwords (ADR 0208).
    "android.view.autofill.IAutoFillManager",
    # Network service discovery (ADR 0212).
    "android.net.nsd.INsdManager",
    "android.net.nsd.INsdServiceConnector",
    # Verified site links (ADR 0249).
    "android.content.pm.verify.domain.IDomainVerificationManager",
    # Contactless cards on a PC/SC reader (ADR 0230).
    "android.nfc.INfcAdapter",
    "android.nfc.INfcTag",
    # Text to speech with Windows' voices (ADR 0239).
    "android.speech.tts.ITextToSpeechManager",
    # Speech recognition by installed apps (ADR 0285).
    "android.speech.IRecognitionServiceManager",
]
# The phase 1 outputs (d8 and the boot jars); ANDRUNA_S1_OUT points to
# another checkout's out/s1.
S1 = Path(os.environ.get("ANDRUNA_S1_OUT", ROOT / "out" / "s1"))
D8_JAR = S1 / "tools" / "build-tools-37" / "android-37.0" / "lib" / "d8.jar"
BOOT_JARS = [S1 / "java" / f"{j}.jar" for j in ("core-oj", "core-libart", "core-icu4j")]


def run(cmd, **kw):
    cmd = [str(c) for c in cmd]
    line = " ".join(cmd)
    print("+ " + (line if len(line) < 400 else line[:400] + " ..."), flush=True)
    subprocess.run(cmd, check=True, **kw)


def javac_options(framework_out):
    """The module options of the framework build (boot class path as the
    java.base module, its exports)."""
    args = framework_out / "javac.args"
    opts = ["-encoding", "UTF-8", "-source", "21", "-target", "21", "--system=none",
            "--module-path", framework_out / "boot-module", "--add-modules", "java.base"]
    # The XML parser and serializer types (NotificationState), also without
    # the framework build's arguments (the farm's framework-java outputs).
    opts += ["--add-exports", "java.base/org.xmlpull.v1=ALL-UNNAMED"]
    if args.is_file():
        words = [w.strip().strip('"') for w in args.read_text(encoding="utf-8").split("\n")]
        for i, w in enumerate(words):
            if w == "--add-exports" and i + 1 < len(words):
                opts += ["--add-exports", words[i + 1]]
    return opts


def sourcepath_from(javac_args):
    """-sourcepath of a framework javac argument file, plus the roots of
    the files it lists."""
    words = [w.strip().strip('"') for w in Path(javac_args).read_text(encoding="utf-8").split("\n")]
    roots = []
    for i, w in enumerate(words):
        if w == "-sourcepath" and i + 1 < len(words):
            roots += words[i + 1].split(os.pathsep)
    pkg_re = re.compile(r"^\s*package\s+([\w.]+)\s*;", re.M)
    seen = set()
    for w in words:
        if not w.endswith(".java"):
            continue
        p = Path(w)
        if p.parent in seen:
            continue
        seen.add(p.parent)
        try:
            m = pkg_re.search(p.read_text(encoding="utf-8", errors="replace")[:20000])
        except OSError:
            continue
        if m:
            depth = len(m.group(1).split("."))
            if depth < len(p.parents):
                roots.append(str(p.parents[depth]))
    out = []
    for r in roots:
        if r and r not in out:
            out.append(r)
    return out


# What a class that keeps a file is compiled with.
STATE = ["org/andruna/server/StateFile.java", "org/andruna/server/StateWriter.java",
         "org/andruna/server/StateSettler.java"]
HOST_TESTS = [("org.andruna.server.BrokerCodecTest", ["org/andruna/server/BrokerCodec.java"],
               ROOT / "crates" / "andruna-ipc" / "tests" / "golden" / "v1-broker.txt"),
              ("org.andruna.server.DragTargetsTest", ["org/andruna/server/DragTargets.java"], None),
              ("org.andruna.server.MicrophoneMuteTest",
               ["org/andruna/server/MicrophoneMute.java"], None),
              ("org.andruna.server.PendingCallsTest",
               ["org/andruna/server/PendingCalls.java", "org/andruna/server/BrokerCodec.java",
                "org/andruna/server/SpeechWire.java"], ""),
              ("org.andruna.server.ObserverMatchTest", ["org/andruna/server/ObserverMatch.java"], ""),
              ("org.andruna.server.KeystoreWireTest",
               ["org/andruna/server/KeystoreWire.java"],
               ROOT / "crates" / "andruna-keystore" / "tests" / "golden" / "v1-wire.txt"),
              ("org.andruna.server.NotificationCodecTest",
               ["org/andruna/server/NotificationCodec.java"],
               ROOT / "crates" / "andruna-sysd" / "tests" / "golden" / "v1-notify.txt"),
              # Its files go to a directory of the host test output.
              ("org.andruna.server.NotificationStoreTest",
               [*STATE, "org/andruna/server/KeptIntent.java",
                "org/andruna/server/NotificationStore.java",
                "org/andruna/server/NotificationText.java"], "notifications"),
              ("org.andruna.server.StateWriterTest", STATE, "state-writer"),
              ("org.andruna.server.SlowDiskTest",
               [*STATE, *[f"org/andruna/server/{n}.java" for n in (
                   "ControlLines", "Launches", "InstallerSources", "ComponentStates",
                   "AppLocales", "ExitRecords", "UriGrantTable", "ShortcutStore",
                   "ProcessKey", "ProcessRun")]],
               "slow-disk"),
              ("org.andruna.server.StartedOpsTest", ["org/andruna/server/StartedOps.java"], None),
              ("org.andruna.server.ModeWatchersTest", ["org/andruna/server/ModeWatchers.java"],
               None),
              ("org.andruna.server.ServedAppsTest", ["org/andruna/server/ServedApps.java"], None),
              ("org.andruna.server.ToastQueueTest", ["org/andruna/server/ToastQueue.java"], None),
              ("org.andruna.server.CalendarEventsTest",
               ["org/andruna/server/CalendarEvents.java"], None),
              ("org.andruna.server.AlarmQueueTest",
               ["org/andruna/server/AlarmQueue.java", "org/andruna/server/ExactAlarms.java"],
               None),
              ("org.andruna.server.AlarmStoreTest",
               [*STATE, "org/andruna/server/KeptIntent.java",
                "org/andruna/server/AlarmStore.java"], "alarms"),
              ("org.andruna.server.NativeAbiTest", ["org/andruna/server/NativeAbi.java"], None),
              ("org.andruna.server.ProviderOrderTest", ["org/andruna/server/ProviderOrder.java"],
               None),
              ("org.andruna.server.BiometricRulesTest",
               ["org/andruna/server/BiometricRules.java", "org/andruna/server/BrokerCodec.java"],
               os.environ.get("ANDRUNA_HELLO_STATE")),
              ("org.andruna.server.AccessibilityWireTest",
               ["org/andruna/server/AccessibilityWire.java"],
               ROOT / "crates" / "andruna-ipc" / "tests" / "golden" / "v1-accessibility.txt"),
              ("org.andruna.server.PasswordsWireTest", ["org/andruna/server/PasswordsWire.java"],
               ROOT / "crates" / "andruna-ipc" / "tests" / "golden" / "v1-passwords-broker.txt"),
              ("org.andruna.server.SignInFormTest", ["org/andruna/server/SignInForm.java"], None),
              ("org.andruna.server.PasskeyRulesTest", ["org/andruna/server/PasskeyRules.java"],
               None),
              ("org.andruna.server.CredentialRulesTest",
               ["org/andruna/server/CredentialRules.java", "org/andruna/server/PasskeyRules.java"],
               None),
              ("org.andruna.server.SharedLibrariesTest", ["org/andruna/server/SharedLibraries.java"],
               None),
              # Its files go to a directory of the host test output.
              ("org.andruna.server.ComponentStatesTest",
               [*STATE, "org/andruna/server/ComponentStates.java"], "component-states"),
              ("org.andruna.server.AppLocalesTest",
               [*STATE, "org/andruna/server/AppLocales.java"], "app-locales"),
              ("org.andruna.server.SizeHoldTest", ["org/andruna/server/SizeHold.java"], None),
              ("org.andruna.server.WebViewVersionTest", ["org/andruna/server/WebViewVersion.java"],
               None),
              ("org.andruna.server.CaptionColorsTest", ["org/andruna/server/CaptionColors.java"],
               None),
              ("org.andruna.server.TouchKeyboardTest",
               ["org/andruna/server/TouchKeyboard.java", "org/andruna/server/ProcessRun.java",
                "org/andruna/server/ProcessKey.java"], None),
              ("org.andruna.server.ActivityOrderTest", ["org/andruna/server/ActivityOrder.java"],
               None),
              ("org.andruna.server.InputFocusTest",
               ["org/andruna/server/InputFocus.java", "org/andruna/server/ProcessRun.java",
                "org/andruna/server/ProcessKey.java"], None),
              ("org.andruna.server.TouchModeTest",
               ["org/andruna/server/TouchMode.java", "org/andruna/server/ProcessRun.java",
                "org/andruna/server/ProcessKey.java"], None),
              ("org.andruna.server.SecureWindowsTest", ["org/andruna/server/SecureWindows.java"],
               None),
              ("org.andruna.server.BroadcastRulesTest", ["org/andruna/server/BroadcastRules.java"],
               None),
              ("org.andruna.server.ProcessRankingTest",
               ["org/andruna/server/ProcessRanking.java",
                "org/andruna/server/ServiceRules.java"], None),
              ("org.andruna.server.WhileInUseTest",
               ["org/andruna/server/WhileInUse.java",
                "org/andruna/server/ProcessRanking.java"], None),
              ("org.andruna.server.DomainRulesTest", ["org/andruna/server/DomainRules.java"],
               None),
              ("org.andruna.server.ProcessTableTest",
               ["org/andruna/server/ProcessKey.java", "org/andruna/server/ProcessRun.java",
                "org/andruna/server/ProcessTable.java", "org/andruna/server/ProcessRuns.java"],
               None),
              ("org.andruna.server.EarlyListenersTest",
               ["org/andruna/server/ProcessKey.java", "org/andruna/server/ProcessRun.java",
                "org/andruna/server/EarlyListeners.java"],
               None),
              ("org.andruna.server.ProviderPlaceTest",
               ["org/andruna/server/ProcessKey.java", "org/andruna/server/ProviderPlace.java"],
               None),
              ("org.andruna.server.BroadcastQueuesTest",
               ["org/andruna/server/BroadcastQueues.java"], None),
              ("org.andruna.server.ReceiverIndexTest",
               [*STATE, "org/andruna/server/ReceiverIndex.java"], "receivers"),
              ("org.andruna.server.ServiceRestartTest",
               ["org/andruna/server/ServiceRestart.java"], None),
              ("org.andruna.server.ServiceNamesTest", ["org/andruna/server/ServiceNames.java"],
               None),
              ("org.andruna.server.ServiceStopsTest", ["org/andruna/server/ServiceStops.java"],
               None),
              ("org.andruna.server.ServiceRulesTest", ["org/andruna/server/ServiceRules.java"],
               None),
              ("org.andruna.server.JobsTest", ["org/andruna/server/JobConstraints.java",
                                               "org/andruna/server/JobStore.java", *STATE],
               "jobs"),
              ("org.andruna.server.ContentTriggerTest",
               ["org/andruna/server/ContentTrigger.java"], None),
              ("org.andruna.server.ExitRecordsTest",
               [*STATE, "org/andruna/server/ExitRecords.java",
                "org/andruna/server/ProcessKey.java", "org/andruna/server/ProcessRun.java"],
               "exit-records"),
              ("org.andruna.server.PackageChangesTest",
               ["org/andruna/server/PackageChanges.java"], None),
              ("org.andruna.server.ShortcutStoreTest",
               [*STATE, "org/andruna/server/ShortcutStore.java"],
               "shortcuts"),
              ("org.andruna.server.InstallerSourcesTest",
               [*STATE, "org/andruna/server/InstallerSources.java",
                "org/andruna/server/InstallerAllowlist.java"], "installer-sources"),
              ("org.andruna.server.ActivityLifeTest", ["org/andruna/server/ActivityLife.java"],
               None),
              ("org.andruna.server.LifecycleTest",
               ["org/andruna/server/Lifecycle.java", "org/andruna/server/ActivityLife.java"], None),
              ("org.andruna.server.TasksTest",
               ["org/andruna/server/Tasks.java", "org/andruna/server/ActivityStarts.java",
                "org/andruna/server/AppWindows.java", "org/andruna/server/ProcessKey.java"],
               None),
              ("org.andruna.server.OpenOperationsTest",
               ["org/andruna/server/OpenOperations.java"], None),
              ("org.andruna.server.FormSessionsTest",
               ["org/andruna/server/FormSessions.java"], None),
              ("org.andruna.server.WhenReadyTest", ["org/andruna/server/WhenReady.java"], None),
              ("org.andruna.server.ShareRulesTest", ["org/andruna/server/ShareRules.java"], ""),
              ("org.andruna.server.ChooserRulesTest", ["org/andruna/server/ChooserRules.java"],
               None),
              ("org.andruna.server.InstallRulesTest", ["org/andruna/server/InstallRules.java"],
               None),
              ("org.andruna.server.InstallSessionsTest",
               [*STATE, "org/andruna/server/InstallSessions.java"], "install-sessions"),
              ("org.andruna.server.PermissionRulesTest",
               ["org/andruna/server/PermissionRules.java"], None),
              ("org.andruna.server.ActivityStartsTest",
               ["org/andruna/server/ActivityStarts.java", "org/andruna/server/Tasks.java",
                "org/andruna/server/AppWindows.java", "org/andruna/server/ProcessKey.java"],
               None),
              ("org.andruna.server.AppWindowsTest",
               ["org/andruna/server/AppWindows.java", "org/andruna/server/ActivityStarts.java",
                "org/andruna/server/Tasks.java", "org/andruna/server/TaskTitles.java",
                "org/andruna/server/ProcessKey.java", "org/andruna/server/ProcessRun.java"],
               None),
              ("org.andruna.server.LaunchesTest", ["org/andruna/server/Launches.java"], None),
              ("org.andruna.server.OrderedCallsTest", ["org/andruna/server/OrderedCalls.java"],
               None),
              ("org.andruna.server.PackageStopsTest",
               ["org/andruna/server/PackageStops.java"], None),
              ("org.andruna.server.AppStoragePathsTest",
               ["org/andruna/server/AppStoragePaths.java"], None),
              ("org.andruna.server.ProviderConnectionsTest",
               ["org/andruna/server/ProviderConnections.java",
                "org/andruna/server/ProcessRanking.java"], None),
              ("org.andruna.server.UriGrantTableTest", [*STATE, "org/andruna/server/UriGrantTable.java"],
               "uri-grants"),
              ("org.andruna.server.AndroidIdsTest",
               [*STATE, "org/andruna/server/AndroidIds.java"],
               "android-ids"),
              ("org.andruna.server.SystemSettingsTest", [*STATE, "org/andruna/server/SystemSettings.java"],
               "system-settings"),
              ("org.andruna.server.DeviceSettingsTest", ["org/andruna/server/DeviceSettings.java"],
               None),
              ("org.andruna.server.MediaIndexTest",
               [*STATE, "org/andruna/server/MediaWire.java", "org/andruna/server/MediaIndex.java"],
               "media-index"),
              # sysd's index of the apps' files, and the queries over it (ADR
              # 0256).
              ("org.andruna.server.MediaWireTest", ["org/andruna/server/MediaWire.java"],
               ROOT / "crates" / "andruna-ipc" / "tests" / "golden" / "v1-media-broker.txt"),
              ("org.andruna.server.MediaSelectionTest",
               ["org/andruna/server/MediaSelection.java"], None),
              ("org.andruna.server.MediaChangesTest",
               ["org/andruna/server/MediaChanges.java"], None),
              # The download manager's rows and queries (ADR 0220).
              ("org.andruna.server.DownloadRowsTest",
               [*STATE, "org/andruna/server/DownloadRows.java",
                "org/andruna/server/DownloadQuery.java",
                "org/andruna/server/BrokerCodec.java"], "downloads"),
              # When a download is tried again and what is kept of it.
              ("org.andruna.server.DownloadRetryTest",
               [*STATE, "org/andruna/server/DownloadRetry.java",
                "org/andruna/server/DownloadRows.java",
                "org/andruna/server/BrokerCodec.java",
                "org/andruna/server/NetworkState.java"], "download-retry"),
              # The contacts provider's addresses and columns, sysd's contacts
              # and the rows made of them (ADR 0231).
              ("org.andruna.server.ContactsTablesTest",
               ["org/andruna/server/ContactsTables.java"], None),
              ("org.andruna.server.ContactsBookTest",
               ["org/andruna/server/ContactsWire.java", "org/andruna/server/ContactsBook.java"],
               ROOT / "crates" / "andruna-ipc" / "tests" / "golden" / "v1-contacts-broker.txt"),
              ("org.andruna.server.SpeechVoicesTest",
               ["org/andruna/server/SpeechWire.java", "org/andruna/server/SpeechVoices.java"],
               ROOT / "crates" / "andruna-ipc" / "tests" / "golden" / "v1-speech-broker.txt"),
              ("org.andruna.server.BluetoothWireTest", ["org/andruna/server/BluetoothWire.java"],
               ROOT / "crates" / "andruna-bluetooth" / "tests" / "golden" / "v1-bluetooth.txt"),
              ("org.andruna.server.NsdWireTest", ["org/andruna/server/NsdWire.java"],
               ROOT / "crates" / "andruna-nsd" / "tests" / "golden" / "v1-nsd.txt"),
              ("org.andruna.server.WifiWireTest",
               ["org/andruna/server/WifiWire.java", "org/andruna/server/WifiRules.java"],
               ROOT / "crates" / "andruna-wifi" / "tests" / "golden" / "v1-wifi.txt"),
              ("org.andruna.server.NfcWireTest",
               ["org/andruna/server/NfcWire.java", "org/andruna/server/NfcRules.java"],
               ROOT / "crates" / "andruna-nfc" / "tests" / "golden" / "v1-nfc.txt"),
              ("org.andruna.server.SensorWireTest", ["org/andruna/server/SensorWire.java"],
               ROOT / "crates" / "andruna-sensors" / "tests" / "golden" / "v1-sensors.txt"),
              ("org.andruna.server.MicrogSignatureTest",
               ["org/andruna/server/MicrogSignature.java"], ROOT / "microg.json"),
              ("org.andruna.server.NetworkCallbacksTest",
               ["org/andruna/server/NetworkCallbacks.java",
                "org/andruna/server/NetworkState.java"], None),
              ("org.andruna.server.AccountWireTest", ["org/andruna/server/AccountWire.java"],
               ROOT / "crates" / "andruna-ipc" / "tests" / "golden" / "v1-account.txt"),
              ("org.andruna.server.CustomTokensTest",
               ["org/andruna/server/AccountWire.java", "org/andruna/server/CustomTokens.java"],
               None),
              ("org.andruna.server.SyncEngineTest",
               ["org/andruna/server/AccountWire.java", "org/andruna/server/JobStore.java",
                "org/andruna/server/SyncEngine.java", *STATE], None)]


def host_tests(out):
    """Compiles each host test with the sources it needs and runs it."""
    if out.is_dir():
        shutil.rmtree(out)
    out.mkdir(parents=True)
    for cls, srcs, arg in HOST_TESTS:
        test = HERE / "test" / (cls.replace(".", "/") + ".java")
        run(["javac", "-encoding", "UTF-8", "--release", "21", "-d", out, test,
             *[HERE / "src" / s for s in srcs]])
        if arg in ("alarms", "component-states", "app-locales", "jobs", "shortcuts", "installer-sources",
                   "state-writer", "slow-disk", "uri-grants",
                   "android-ids", "exit-records", "receivers", "notifications",
                   "system-settings", "media-index", "downloads", "download-retry",
                   "install-sessions"):
            arg = out / arg
        extra = []
        if cls == "org.andruna.server.InstallerSourcesTest":
            # The curated list shipped in the repository must parse.
            extra = [ROOT / "installer-allowlist.json"]
        run(["java", "-cp", out, cls, *([arg] if arg else []), *extra])
    compat_host_test(out / "compat")


def compat_host_test(out):
    """Compat with a table gen_compat.py reads from a compiled fixture (the
    framework's annotation stubs, CLASS retention, as in the framework)."""
    import gen_compat  # noqa: E402
    stubs = ROOT / "aosp" / "framework" / "stubs" / "android" / "compat" / "annotation"
    fixture = out / "fixture"
    run(["javac", "-encoding", "UTF-8", "--release", "21", "-d", fixture,
         HERE / "test" / "org" / "andruna" / "server" / "CompatFixture.java",
         *[stubs / f"{n}.java" for n in ("ChangeId", "Disabled", "EnabledAfter", "EnabledSince")]])
    gen = out / "gen"
    gen_compat.write_java(gen_compat.collect([], [fixture / "org"]), gen)
    classes = out / "classes"
    run(["javac", "-encoding", "UTF-8", "--release", "21", "-d", classes,
         HERE / "test" / "org" / "andruna" / "server" / "CompatTest.java",
         HERE / "src" / "org" / "andruna" / "server" / "Compat.java",
         gen / "org" / "andruna" / "server" / "gen" / "CompatTable.java"])
    run(["java", "-cp", classes, "org.andruna.server.CompatTest"])


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--framework-out", type=Path, default=ROOT / "out" / "framework")
    ap.add_argument("--out", type=Path, default=ROOT / "out" / "services")
    ap.add_argument("--check-sources", type=Path, metavar="JAVAC_ARGS")
    ap.add_argument("--stage", type=Path, metavar="ART_ROOT",
                    help="also copy the jar to ART_ROOT/framework (out/guest/<arch>/art-root)")
    ap.add_argument("--test", action="store_true",
                    help="run the host tests (test/) and exit")
    a = ap.parse_args()
    if a.test:
        host_tests(a.out / "host-test")
        return
    fw = a.framework_out
    out = a.out
    gen = out / "gen"
    if gen.is_dir():
        shutil.rmtree(gen)
    classes_jar = fw / "framework-classes.jar"
    if a.check_sources:
        # Against the framework's sources: the bases from its generated
        # AIDL sources, or the framework build's repaired copy of an
        # interface (methods whose types are not built yet removed).
        gen_aidl = fw / "gen" / "aidl"
        if not gen_aidl.is_dir():
            sys.exit(f"missing {gen_aidl}; run aosp/framework/build.py")
        repaired = fw / "repaired"
        for i in INTERFACES:
            rel = i.replace(".", "/") + ".java"
            src = repaired if (repaired / rel).is_file() else gen_aidl
            gen_unsupported.generate(src, gen, i)
    else:
        # From the compiled classes: what framework.jar holds, the
        # framework build's repairs included (the framework-java farm stage
        # has the classes, not the generated sources).
        if not classes_jar.is_file():
            sys.exit(f"missing {classes_jar}; run aosp/framework/build.py, "
                     "cargo xtask fetch-guest --stage framework-java, or use --check-sources")
        # The framework modules' jars too (ILocationManager is in
        # framework-location).
        framework_classes = gen_unsupported.Classes(
            [classes_jar] + sorted(fw.glob("framework-*-classes.jar")))
        for i in INTERFACES:
            gen_unsupported.generate(framework_classes, gen, i)
    # The framework's compatibility changes (gen_compat.py): from the
    # classes, as Android's build writes its compat config.
    import gen_compat  # noqa: E402
    if not classes_jar.is_file():
        sys.exit(f"missing {classes_jar} (the compat changes are read from it)")
    n = gen_compat.write_java(gen_compat.collect(
        [classes_jar] + sorted(fw.glob("framework-*-classes.jar")),
        [fw / "boot-module"]), gen)
    print(f"compat changes: {n}")
    sources = sorted((HERE / "src").rglob("*.java")) + sorted(gen.rglob("*.java"))
    classes = out / "classes"
    if classes.is_dir():
        shutil.rmtree(classes)
    classes.mkdir(parents=True)
    opts = javac_options(fw)
    if a.check_sources:
        sp = sourcepath_from(a.check_sources)
        listing = out / "sources.args"
        listing.write_text("\n".join(f'"{s.as_posix()}"' for s in sources), encoding="utf-8")
        run(["javac", *opts, "-proc:none", "-implicit:none", "-nowarn", "-Xmaxerrs", "1000",
             "-sourcepath", os.pathsep.join(sp), "-d", classes, f"@{listing}"])
        print("compiled against the framework sources (not packaged)")
        return
    cp = [classes_jar] + sorted(fw.glob("framework-*-classes.jar"))
    listing = out / "sources.args"
    listing.write_text("\n".join(f'"{s.as_posix()}"' for s in sources), encoding="utf-8")
    run(["javac", *opts, "-proc:none", "-nowarn", "-XDstringConcat=inline", "-classpath",
         os.pathsep.join(str(c) for c in cp), "-d", classes, f"@{listing}"])
    import check_oneway  # noqa: E402
    problems = check_oneway.check(classes, cp)
    if problems:
        sys.exit("\n".join(problems))
    cj = out / "andruna-services-classes.jar"
    with zipfile.ZipFile(cj, "w") as z:
        for f in sorted(classes.rglob("*.class")):
            z.write(f, f.relative_to(classes).as_posix())
    tmp = out / "d8"
    if tmp.is_dir():
        shutil.rmtree(tmp)
    tmp.mkdir()
    if not D8_JAR.is_file() and "ANDRUNA_S1_OUT" not in os.environ:
        # The pinned, checksummed build-tools download of build_boot.py (the
        # guest farm's java stage comes without it), as the framework build.
        sys.path.insert(0, str(ROOT / "spikes" / "s1" / "java"))
        import build_boot  # noqa: E402
        build_boot.ensure_build_tools()
    cmd = ["java", "-cp", D8_JAR, "com.android.tools.r8.D8", "--release", "--min-api", "36",
           "--output", tmp]
    for j in BOOT_JARS:
        cmd += ["--lib", j]
    for c in cp:
        cmd += ["--lib", c]
    run(cmd + [cj])
    jar = out / "andruna-services.jar"
    with zipfile.ZipFile(jar, "w", zipfile.ZIP_STORED) as z:
        for d in sorted(tmp.glob("classes*.dex")):
            # Stored and 4-byte aligned (as zipalign does), so ART maps the
            # dex files in place instead of extracting them.
            info = zipfile.ZipInfo(d.name, date_time=(1980, 1, 1, 0, 0, 0))
            info.compress_type = zipfile.ZIP_STORED
            start = z.fp.tell() + 30 + len(info.filename.encode("utf-8"))
            info.extra = bytes(1) * ((4 - start % 4) % 4)
            z.writestr(info, d.read_bytes())
    print(f"wrote {jar}")
    if a.stage:
        dest = a.stage / "framework" / jar.name
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(jar, dest)
        print(f"staged {dest}")


if __name__ == "__main__":
    main()
