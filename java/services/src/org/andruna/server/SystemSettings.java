package org.andruna.server;

import java.io.BufferedReader;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStreamReader;
import java.io.OutputStreamWriter;
import java.io.Writer;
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
 * {@link SettingsProvider}.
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

    private final File mFile;
    private final Map<String, Entry> mValues = new TreeMap<>();

    /** Values kept in {@code file} (null: in memory only), read from it now. */
    public SystemSettings(File file) {
        mFile = file;
        load();
    }

    public synchronized String get(String name) {
        Entry e = mValues.get(name);
        return e != null ? e.value : null;
    }

    /**
     * {@code pkg} sets {@code name} to {@code value} (null: no value);
     * whether that changed it. Throws when the change cannot be kept.
     */
    public synchronized boolean put(String pkg, String name, String value) throws IOException {
        Entry before = mValues.get(name);
        if (before == null ? value == null : before.value.equals(value)) {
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
        try {
            save();
        } catch (IOException e) {
            if (before == null) {
                mValues.remove(name);
            } else {
                mValues.put(name, before);
            }
            throw e;
        }
        return true;
    }

    private void load() {
        if (mFile == null || !mFile.isFile()) {
            return;
        }
        try (BufferedReader r = new BufferedReader(new InputStreamReader(
                new FileInputStream(mFile), StandardCharsets.UTF_8))) {
            if (!HEADER.equals(r.readLine())) {
                return;
            }
            for (String l = r.readLine(); l != null; l = r.readLine()) {
                String[] w = l.split(" ", -1);
                if (w.length == 3) {
                    mValues.put(decode(w[0]), new Entry(w[1], decode(w[2])));
                }
            }
        } catch (IOException | IllegalArgumentException e) {
            // What was read until then stays: a setting without a value is
            // what every reader must expect.
        }
    }

    private void save() throws IOException {
        if (mFile == null) {
            return;
        }
        File tmp = new File(mFile.getPath() + ".new");
        try (Writer w = new OutputStreamWriter(new FileOutputStream(tmp),
                StandardCharsets.UTF_8)) {
            w.write(HEADER + "\n");
            for (Map.Entry<String, Entry> e : mValues.entrySet()) {
                w.write(encode(e.getKey()) + " " + e.getValue().pkg + " "
                        + encode(e.getValue().value) + "\n");
            }
        }
        if (!tmp.renameTo(mFile)) {
            // The host tests' Windows does not rename over a file.
            mFile.delete();
            if (!tmp.renameTo(mFile)) {
                throw new IOException("cannot replace " + mFile);
            }
        }
    }

    private static String encode(String s) {
        return URLEncoder.encode(s, StandardCharsets.UTF_8);
    }

    private static String decode(String s) {
        return URLDecoder.decode(s, StandardCharsets.UTF_8);
    }
}
