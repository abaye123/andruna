package org.andruna.nativeapp;

import android.app.Activity;
import android.app.NativeActivity;
import android.content.Intent;
import android.content.pm.ApplicationInfo;
import android.os.Bundle;
import android.util.Log;

/**
 * App native libraries (ADR 0112): loads libnativetest.so with
 * System.loadLibrary, which needs libnativedep.so from the app and liblog.so
 * from the system, then checks JNI_OnLoad and RegisterNatives, a native
 * method found by name, the library's path, a public system library and a
 * private one from the library's namespace, and a missing library. Then it
 * starts the NativeActivity (libnativeactivity.so). Before that the NDK's
 * media library and android_dlopen_ext (libnativendk.so, ADR 0198).
 *
 * Each event is logged as a warning ("native-app: ..."), which sysd's log
 * keeps; crates/andruna-sysd/tests/native_app.rs reads it.
 */
public class MainActivity extends Activity {
    static final String TAG = "NativeApp";

    /**
     * An interface call on a null receiver inside the boot image's compiled
     * code (ArrayList's copy constructor calls c.toArray()): ART checks it
     * implicitly, by the fault of the access, and its fault handler turns
     * the SIGSEGV into a NullPointerException.
     */
    static String nullCheck(java.util.Collection<String> c) {
        try {
            return "size " + new java.util.ArrayList<String>(c).size();
        } catch (NullPointerException e) {
            return "threw NullPointerException";
        }
    }

    static void event(String s) {
        Log.w(TAG, "native-app: " + s);
    }

    /** The checks of libnativendk.so, which links to libmediandk.so. */
    private void ndk() {
        try (android.content.res.AssetFileDescriptor clip = getAssets().openFd("clip.mp4")) {
            System.loadLibrary("nativendk");
            String lines = Native.ndk(clip.getParcelFileDescriptor().getFd(),
                    clip.getStartOffset(), clip.getLength());
            for (String line : lines.split("\n")) {
                event(line);
            }
        } catch (java.io.IOException | UnsatisfiedLinkError e) {
            event("ndk failed " + e);
        }
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        ApplicationInfo ai = getApplicationInfo();
        event("extract "
                + ((ai.flags & ApplicationInfo.FLAG_EXTRACT_NATIVE_LIBS) != 0)
                + " dir " + ai.nativeLibraryDir);
        try {
            System.loadLibrary("nativetest");
            event("loaded");
        } catch (UnsatisfiedLinkError e) {
            event("load failed " + e.getMessage());
            // The NativeActivity is checked on its own.
            startActivity(new Intent(this, NativeActivity.class));
            finish();
            return;
        }
        event("onload " + Native.onLoadCount());
        event("add " + Native.add(2, 3));
        event("dep " + Native.depValue());
        event("path " + Native.where());
        event("public " + Native.probe("liblog.so"));
        event("private " + Native.probe("libart.so"));
        try {
            System.loadLibrary("absent");
            event("absent loaded");
        } catch (UnsatisfiedLinkError e) {
            event("absent refused");
        }
        // Loading it again is the same library: JNI_OnLoad does not run again.
        System.loadLibrary("nativetest");
        event("onload again " + Native.onLoadCount());
        // The power service (ADR 0123): a partial wake lock keeps the PC
        // awake while held.
        android.os.PowerManager pm = getSystemService(android.os.PowerManager.class);
        event("power interactive " + pm.isInteractive() + " partial supported "
                + pm.isWakeLockLevelSupported(android.os.PowerManager.PARTIAL_WAKE_LOCK)
                + " proximity supported " + pm.isWakeLockLevelSupported(
                        android.os.PowerManager.PROXIMITY_SCREEN_OFF_WAKE_LOCK));
        android.os.PowerManager.WakeLock wl =
                pm.newWakeLock(android.os.PowerManager.PARTIAL_WAKE_LOCK, "nativeapp:test");
        wl.acquire();
        event("wake lock held " + wl.isHeld());
        wl.release();
        event("wake lock released");
        // The wifi service (ADR 0124): the PC's adapter, and a Wi-Fi lock.
        android.net.wifi.WifiManager wm =
                getSystemService(android.net.wifi.WifiManager.class);
        int ip = wm.getConnectionInfo().getIpAddress();
        event("wifi state " + wm.getWifiState() + " ip " + (ip & 0xff) + "."
                + (ip >> 8 & 0xff) + "." + (ip >> 16 & 0xff) + "." + (ip >>> 24));
        android.net.wifi.WifiManager.WifiLock lock = wm.createWifiLock(
                android.net.wifi.WifiManager.WIFI_MODE_FULL_HIGH_PERF, "nativeapp:test");
        lock.acquire();
        event("wifi lock held " + lock.isHeld());
        lock.release();
        event("wifi lock released " + !lock.isHeld());
        // Bluetooth (ADR 0131): the classes link; no adapter, as on a device
        // without Bluetooth.
        android.bluetooth.BluetoothManager bm =
                getSystemService(android.bluetooth.BluetoothManager.class);
        android.content.pm.PackageManager pkm = getPackageManager();
        event("bluetooth default adapter " + android.bluetooth.BluetoothAdapter.getDefaultAdapter()
                + " manager " + (bm != null) + " adapter " + (bm != null ? bm.getAdapter() : null)
                + " feature " + pkm.hasSystemFeature(
                        android.content.pm.PackageManager.FEATURE_BLUETOOTH)
                + " le " + pkm.hasSystemFeature(
                        android.content.pm.PackageManager.FEATURE_BLUETOOTH_LE));
        ndk();
        // A crash reporter's SIGSEGV handler does not take ART's implicit
        // null checks: the null access below is a NullPointerException.
        event("segv handler installed " + Native.installSegvHandler());
        event("null check " + nullCheck(null));
        event("checks done");
        startActivity(new Intent(this, NativeActivity.class));
        finish();
    }
}
