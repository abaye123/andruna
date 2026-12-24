package org.andruna.server;

import android.content.pm.FeatureInfo;
import android.content.pm.PackageManager;
import android.util.ArrayMap;

/**
 * The features the system declares: only those Andruna backs
 * (docs/spec/06-compatibility-policy.md, rule 3). The same list fills the
 * system features cache apps map ({@link ActivityManagerService}) and
 * answers {@link PackageManagerService#hasSystemFeature}.
 *
 * <ul>
 *   <li>{@code android.software.autofill}: the {@code autofill} service
 *       with the user's saved passwords (docs/decisions/0208).
 *   <li>{@code android.software.webview}: WebView on WebView2
 *       (docs/decisions/0116).
 *   <li>{@code android.software.print}: printing through Windows' print
 *       dialog (docs/decisions/0242).
 *   <li>{@code android.hardware.wifi}: when the PC has a Wi-Fi adapter
 *       (sysd's {@code wifi} line; the wifi service, ADR 0124) at the
 *       system server's start: features do not change while Android runs,
 *       and app processes cache them. Without one it is not declared, as
 *       on a device without Wi-Fi; WifiManager still exists and says that
 *       Wi-Fi is disabled.
 *   <li>{@code android.hardware.location} and
 *       {@code android.hardware.location.network}: the location service
 *       serves Windows' position, or a location chosen by hand
 *       (docs/decisions/0136). {@code android.hardware.location.gps} is
 *       not declared: the features are read once per process, and a GNSS
 *       device is rare on a PC (the {@code gps} provider exists on every
 *       PC and serves satellite fixes only with one, ADR 0210); sysd's
 *       {@code features} line adds it when Windows reports a GNSS device
 *       at the system server's start.
 *   <li>sysd's {@code features} line (docs/decisions/0138): touchscreen
 *       and multitouch by the touch points, else faketouch; the
 *       microphone; GNSS; {@code android.hardware.type.pc};
 *       {@code android.hardware.vulkan.*}, with versions, when apps have
 *       Vulkan (docs/decisions/0265);
 *       {@code android.hardware.nfc} with a contactless card reader at
 *       the system server's start (docs/decisions/0230).
 * </ul>
 */
final class SystemFeatures {
    private SystemFeatures() {}

    private static final String[] ALWAYS = {
        PackageManager.FEATURE_AUTOFILL,
        PackageManager.FEATURE_WEBVIEW,
        PackageManager.FEATURE_PRINTING,
        PackageManager.FEATURE_LOCATION,
        PackageManager.FEATURE_LOCATION_NETWORK,
    };

    private static volatile Control sControl;

    /** Whether there was a Wi-Fi adapter when first asked; null before. */
    private static Boolean sWifi;

    /** Reads the hardware the PC has from sysd's lines. */
    static void init(Control control) {
        sControl = control;
    }

    private static synchronized boolean wifi(Control c) {
        if (sWifi == null) {
            Control.WifiSpec w = c.wifi();
            sWifi = w != null && !w.link.equals("absent");
        }
        return sWifi;
    }

    private static java.util.List<String> names() {
        java.util.List<String> names = new java.util.ArrayList<>(java.util.Arrays.asList(ALWAYS));
        Control c = sControl;
        if (c != null && wifi(c)) {
            names.add(PackageManager.FEATURE_WIFI);
        }
        // Touch (or faketouch), the microphone, GNSS, type.pc: what sysd
        // measured on this PC (ADR 0138).
        if (c != null) {
            for (String f : c.features()) {
                if (!names.contains(f)) {
                    names.add(f);
                }
            }
        }
        Control.BluetoothSpec b = c != null ? c.bluetooth() : null;
        if (b != null && b.present()) {
            if (b.classic) {
                names.add(PackageManager.FEATURE_BLUETOOTH);
            }
            if (b.lowEnergy) {
                names.add(PackageManager.FEATURE_BLUETOOTH_LE);
            }
        }
        return names;
    }

    /**
     * The touchscreen of the global configuration, as the task windows' own
     * says it (ADR 0031): finger, or none. Undefined only before sysd's
     * {@code features} line. An app that asks before it has a window (a
     * store that describes the device, a service) gets this one.
     */
    static int touchscreen() {
        Control c = sControl;
        java.util.List<String> known = c != null ? c.features() : java.util.List.of();
        if (known.isEmpty()) {
            return android.content.res.Configuration.TOUCHSCREEN_UNDEFINED;
        }
        return known.contains(PackageManager.FEATURE_TOUCHSCREEN)
                ? android.content.res.Configuration.TOUCHSCREEN_FINGER
                : android.content.res.Configuration.TOUCHSCREEN_NOTOUCH;
    }

    static ArrayMap<String, FeatureInfo> declared() {
        ArrayMap<String, FeatureInfo> m = new ArrayMap<>();
        for (String name : names()) {
            FeatureInfo f = new FeatureInfo();
            f.name = nameOf(name);
            f.version = versionOf(name);
            m.put(f.name, f);
        }
        return m;
    }

    static boolean has(String name, int version) {
        for (String d : names()) {
            if (nameOf(d).equals(name)) return version <= versionOf(d);
        }
        return false;
    }

    /** The name in {@code name} or {@code name=version}. */
    private static String nameOf(String feature) {
        int i = feature.indexOf('=');
        return i < 0 ? feature : feature.substring(0, i);
    }

    private static int versionOf(String feature) {
        int i = feature.indexOf('=');
        return i < 0 ? 0 : Integer.parseInt(feature.substring(i + 1));
    }
}
