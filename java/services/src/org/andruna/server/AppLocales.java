package org.andruna.server;

import java.io.File;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.TreeMap;

/**
 * The locales apps set for themselves ({@code
 * LocaleManager.setApplicationLocales}, Android 13's per-app language), by
 * package, kept in a file of the system server's data as Android keeps
 * them with the package's configuration: one line per package that has
 * its own locales, as BCP 47 language tags.
 *
 * <pre>
 * andruna-app-locales 1
 * &lt;package&gt; &lt;tags, comma separated&gt;
 * </pre>
 *
 * <p>Plain Java, so the host tests run it.
 */
public final class AppLocales {
    private static final String HEADER = "andruna-app-locales 1";

    private final StateFile mFile;
    /** Package to its language tags, comma separated. */
    private final Map<String, String> mTags = new HashMap<>();

    /** Locales kept in {@code file} (null: in memory only), read from it now. */
    public AppLocales(File file) {
        mFile = new StateFile(file);
        load();
    }

    /** The package's own locales as language tags; empty when it has none. */
    public synchronized String get(String pkg) {
        String t = mTags.get(pkg);
        return t != null ? t : "";
    }

    /**
     * Sets the package's own locales (empty: the system's). True when they
     * changed (then the file follows).
     */
    public boolean set(String pkg, String tags) {
        if (pkg.isEmpty() || pkg.indexOf(' ') >= 0) {
            throw new IllegalArgumentException("not a package name: " + pkg);
        }
        String t = normalize(tags);
        synchronized (this) {
            if (get(pkg).equals(t)) {
                return false;
            }
            if (t.isEmpty()) {
                mTags.remove(pkg);
            } else {
                mTags.put(pkg, t);
            }
            mFile.write(this::bytes);
            return true;
        }
    }

    /** Forgets the package's locales (uninstalled or data cleared); the number dropped. */
    public synchronized int forgetPackage(String pkg) {
        if (mTags.remove(pkg) == null) {
            return 0;
        }
        mFile.write(this::bytes);
        return 1;
    }

    /**
     * The locales an app with its own locales runs with: its own first,
     * then the system's without those already listed, as Android's
     * LocaleOverlayHelper combines them. {@code app} empty: the system's.
     */
    public static String combine(String app, String system) {
        String a = normalize(app);
        if (a.isEmpty()) {
            return normalize(system);
        }
        List<String> out = new ArrayList<>();
        for (String list : new String[] {a, normalize(system)}) {
            for (String t : list.split(",")) {
                if (!t.isEmpty() && !out.contains(t)) {
                    out.add(t);
                }
            }
        }
        return String.join(",", out);
    }

    /**
     * Tags in their well-formed form, comma separated, without empty or
     * repeated ones (LocaleList's form of the list).
     */
    static String normalize(String tags) {
        List<String> out = new ArrayList<>();
        if (tags != null) {
            for (String t : tags.split(",")) {
                String s = t.trim();
                if (s.isEmpty()) {
                    continue;
                }
                String n = Locale.forLanguageTag(s).toLanguageTag();
                if (!"und".equals(n) && !out.contains(n)) {
                    out.add(n);
                }
            }
        }
        return String.join(",", out);
    }

    private void load() {
        String[] lines = mFile.readLines();
        if (lines == null) {
            return;
        }
        if (!HEADER.equals(lines[0])) {
            System.err.println(mFile + ": not an app locales file; ignored");
            return;
        }
        for (int i = 1; i < lines.length; i++) {
            String[] w = lines[i].split(" ");
            if (w.length != 2) {
                // A damaged line: the package follows the system's locales.
                continue;
            }
            String t = normalize(w[1]);
            if (!t.isEmpty()) {
                mTags.put(w[0], t);
            }
        }
    }

    private synchronized byte[] bytes() {
        StringBuilder s = new StringBuilder();
        s.append(HEADER + "\n");
        for (Map.Entry<String, String> e : new TreeMap<>(mTags).entrySet()) {
            s.append(e.getKey() + " " + e.getValue() + "\n");
        }
        return s.toString().getBytes(StandardCharsets.UTF_8);
    }
}
