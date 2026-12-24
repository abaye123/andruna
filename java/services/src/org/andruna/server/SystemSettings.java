package org.andruna.server;

import java.io.File;
import java.net.URLDecoder;
import java.net.URLEncoder;
import java.nio.charset.StandardCharsets;
import java.util.Map;
import java.util.Set;
import java.util.TreeMap;

/**
 * The values of {@code Settings.System} apps wrote (ADR 0203), one table
 * for all apps as on Android, kept across runs in a file of the system
 * server's data:
 *
 * <pre>
 * andruna-system-settings 1
 * &lt;name&gt; &lt;package that wrote it&gt; &lt;value&gt;
 * </pre>
 *
 * Name and value are URL-encoded. Who may write what is decided by
 * {@link SettingsProvider}. A setting nobody wrote has the value a device
 * has from its first start ({@link #INITIAL}), or none.
 *
 * <p>Plain Java, so the host tests run it.
 */
public final class SystemSettings {
    private static final String HEADER = "andruna-system-settings 1";
    /** As Android's SettingsState.MAX_BYTES_PER_APP_PACKAGE_LIMITED, in characters. */
    static final int MAX_PER_PACKAGE = 40_000;

    /** Settings that are 0 or 1. */
    private static final Set<String> SWITCHES = Set.of("accelerometer_rotation", "auto_caps",
            "auto_punctuate", "auto_replace", "dim_screen", "dtmf_tone",
            "haptic_feedback_enabled", "screen_brightness_mode", "setup_wizard_has_run",
            "show_password", "sound_effects_enabled", "vibrate_on", "vibrate_when_ringing");

    /**
     * The platform's defaults (frameworks/base,
     * packages/SettingsProvider/res/values/defaults.xml). Touch sounds are
     * off, not on: Andruna plays none.
     */
    private static final Map<String, String> INITIAL = Map.ofEntries(
            Map.entry("accelerometer_rotation", "0"),
            Map.entry("dim_screen", "1"),
            Map.entry("dtmf_tone", "1"),
            Map.entry("font_scale", "1.0"),
            Map.entry("haptic_feedback_enabled", "1"),
            Map.entry("screen_brightness", "102"),
            Map.entry("screen_brightness_mode", "0"),
            Map.entry("screen_off_timeout", "60000"),
            Map.entry("sound_effects_enabled", "0"),
            Map.entry("user_rotation", "0"),
            Map.entry("vibrate_when_ringing", "0"));

    /**
     * Whether Android takes {@code value} for the public setting
     * {@code name}: it refuses what its own code could not read.
     */
    static boolean valid(String name, String value) {
        if (value == null) {
            return true;
        }
        if (SWITCHES.contains(name)) {
            return value.equals("0") || value.equals("1");
        }
        try {
            switch (name) {
                case "screen_off_timeout":
                    return Integer.parseInt(value) >= 0;
                case "user_rotation": {
                    int r = Integer.parseInt(value);
                    return r >= 0 && r <= 3;
                }
                case "font_scale": {
                    float f = Float.parseFloat(value);
                    return f >= 0.25f && f <= 5.0f;
                }
                case "time_12_24":
                    return value.equals("12") || value.equals("24");
                default:
                    return true;
            }
        } catch (NumberFormatException e) {
            return false;
        }
    }

    /** A value and the package that wrote it. */
    private static final class Entry {
        final String pkg;
        final String value;

        Entry(String pkg, String value) {
            this.pkg = pkg;
            this.value = value;
        }
    }

    private static final String CLOCK = "time_12_24";

    private final StateFile mFile;
    private String mClock;
    private final Map<String, Entry> mValues = new TreeMap<>();

    /** Values kept in {@code file} (null: in memory only), read from it now. */
    public SystemSettings(File file) {
        mFile = new StateFile(file);
        load();
    }

    public synchronized String get(String name) {
        Entry e = mValues.get(name);
        return e != null ? e.value : CLOCK.equals(name) ? mClock : INITIAL.get(name);
    }

    /**
     * The hours of Windows' clock ("12" or "24", null: unknown), the value
     * of {@code time_12_24} while no app wrote one; whether the setting
     * changed with it.
     */
    synchronized boolean setClock(String hours) {
        String before = get(CLOCK);
        mClock = "12".equals(hours) || "24".equals(hours) ? hours : null;
        return !java.util.Objects.equals(before, get(CLOCK));
    }

    /**
     * {@code pkg} sets {@code name} to {@code value} (null: as if nobody
     * wrote it); whether that changed it.
     */
    public synchronized boolean put(String pkg, String name, String value) {
        Entry before = mValues.get(name);
        String first = INITIAL.get(name);
        if (before != null ? before.value.equals(value)
                : value == null || value.equals(first)) {
            return false;
        }
        if (value == null) {
            mValues.remove(name);
        } else {
            long used = (long) name.length() + value.length();
            for (Map.Entry<String, Entry> e : mValues.entrySet()) {
                if (e.getValue().pkg.equals(pkg) && !e.getKey().equals(name)) {
                    used += e.getKey().length() + e.getValue().value.length();
                }
            }
            if (used > MAX_PER_PACKAGE) {
                throw new IllegalStateException("You are adding too many system settings. "
                        + "You should stop using system settings for app specific data"
                        + " package: " + pkg);
            }
            mValues.put(name, new Entry(pkg, value));
        }
        mFile.write(this::bytes);
        return true;
    }

    private void load() {
        String[] lines = mFile.readLines();
        if (lines == null || !HEADER.equals(lines[0])) {
            return;
        }
        for (String l : lines) {
            String[] w = l.split(" ", -1);
            if (w.length != 3) {
                continue;
            }
            try {
                mValues.put(decode(w[0]), new Entry(w[1], decode(w[2])));
            } catch (IllegalArgumentException e) {
                // Without a value, which every reader must expect.
            }
        }
    }

    private synchronized byte[] bytes() {
        StringBuilder b = new StringBuilder(HEADER + "\n");
        for (Map.Entry<String, Entry> e : mValues.entrySet()) {
            b.append(encode(e.getKey())).append(' ').append(e.getValue().pkg).append(' ')
                    .append(encode(e.getValue().value)).append('\n');
        }
        return b.toString().getBytes(StandardCharsets.UTF_8);
    }

    private static String encode(String s) {
        return URLEncoder.encode(s, StandardCharsets.UTF_8);
    }

    private static String decode(String s) {
        return URLDecoder.decode(s, StandardCharsets.UTF_8);
    }
}
