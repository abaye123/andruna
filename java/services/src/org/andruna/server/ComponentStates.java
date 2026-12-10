package org.andruna.server;

import java.io.BufferedReader;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStreamReader;
import java.io.OutputStreamWriter;
import java.io.Writer;
import java.nio.charset.StandardCharsets;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.TreeMap;

/**
 * The enabled states apps set for components and whole packages
 * (PackageManager's setComponentEnabledSetting and
 * setApplicationEnabledSetting), per user, kept in a file of the system
 * server's data, as Android keeps them in its package restrictions: one
 * line per component or package that is not in its manifest's state.
 *
 * <pre>
 * andruna-component-states 1
 * &lt;user&gt; &lt;package&gt; &lt;class|-&gt; &lt;state&gt;
 * </pre>
 *
 * <p>The class {@code -} is the package itself. States are
 * PackageManager's: {@link #ENABLED} or {@link #DISABLED}, for a package
 * also {@link #DISABLED_USER} and {@link #DISABLED_UNTIL_USED};
 * {@link #DEFAULT} (the manifest's) is not stored. Plain Java, so the host
 * tests run it.
 */
public final class ComponentStates {
    /** PackageManager.COMPONENT_ENABLED_STATE_DEFAULT. */
    public static final int DEFAULT = 0;
    /** PackageManager.COMPONENT_ENABLED_STATE_ENABLED. */
    public static final int ENABLED = 1;
    /** PackageManager.COMPONENT_ENABLED_STATE_DISABLED. */
    public static final int DISABLED = 2;
    /** PackageManager.COMPONENT_ENABLED_STATE_DISABLED_USER (packages only). */
    public static final int DISABLED_USER = 3;
    /** PackageManager.COMPONENT_ENABLED_STATE_DISABLED_UNTIL_USED (packages only). */
    public static final int DISABLED_UNTIL_USED = 4;
    /** The class of a package's own state; no Java class has this name. */
    private static final String WHOLE = "-";
    private static final String HEADER = "andruna-component-states 1";

    private final File mFile;
    /** "user package" to class to state. */
    private final Map<String, Map<String, Integer>> mStates = new HashMap<>();

    /** States kept in {@code file} (null: in memory only), read from it now. */
    public ComponentStates(File file) {
        mFile = file;
        load();
    }

    /** A state to set: of {@code cls}, or of the whole package when it is null. */
    public static final class Change {
        final String pkg;
        final String cls;
        final int state;

        public Change(String pkg, String cls, int state) {
            this.pkg = pkg;
            this.cls = cls != null ? cls : WHOLE;
            this.state = state;
        }

        private boolean valid() {
            return state >= DEFAULT
                    && state <= (cls.equals(WHOLE) ? DISABLED_UNTIL_USED : DISABLED);
        }

        @Override
        public boolean equals(Object o) {
            return o instanceof Change && ((Change) o).pkg.equals(pkg)
                    && ((Change) o).cls.equals(cls) && ((Change) o).state == state;
        }

        @Override
        public int hashCode() {
            return java.util.Objects.hash(pkg, cls, state);
        }
    }

    private static String key(int user, String pkg) {
        return user + " " + pkg;
    }

    /** The state of {@code pkg}/{@code cls} for {@code user}: DEFAULT when none was set. */
    public synchronized int get(int user, String pkg, String cls) {
        Map<String, Integer> m = mStates.get(key(user, pkg));
        Integer s = m != null ? m.get(cls) : null;
        return s != null ? s : DEFAULT;
    }

    /** The state of the whole package {@code pkg}: DEFAULT when none was set. */
    public int getPackage(int user, String pkg) {
        return get(user, pkg, WHOLE);
    }

    /**
     * Sets the state of a component; DEFAULT restores the manifest's. True
     * when the state changed (then it is written to the file), false for
     * the same state, as Android's PackageSetting answers.
     */
    public boolean set(int user, String pkg, String cls, int state) throws IOException {
        return !setAll(user, List.of(new Change(pkg, cls, state))).isEmpty();
    }

    /**
     * Sets every state of {@code changes} and writes the file once; those
     * that changed something. Nothing is set when one is not a state.
     */
    public Set<Change> setAll(int user, List<Change> changes) throws IOException {
        for (Change c : changes) {
            if (!c.valid()) {
                throw new IllegalArgumentException("not a component state: " + c.state);
            }
        }
        Set<Change> changed = new HashSet<>();
        synchronized (this) {
            for (Change c : changes) {
                if (get(user, c.pkg, c.cls) == c.state) {
                    continue;
                }
                String k = key(user, c.pkg);
                if (c.state == DEFAULT) {
                    Map<String, Integer> m = mStates.get(k);
                    m.remove(c.cls);
                    if (m.isEmpty()) {
                        mStates.remove(k);
                    }
                } else {
                    mStates.computeIfAbsent(k, x -> new HashMap<>()).put(c.cls, c.state);
                }
                changed.add(c);
            }
            if (!changed.isEmpty()) {
                save();
            }
        }
        return changed;
    }

    /** The classes of {@code pkg} set to {@code state} for {@code user}. */
    public synchronized Set<String> classes(int user, String pkg, int state) {
        Set<String> out = new HashSet<>();
        Map<String, Integer> m = mStates.get(key(user, pkg));
        if (m != null) {
            for (Map.Entry<String, Integer> e : m.entrySet()) {
                if (e.getValue() == state && !e.getKey().equals(WHOLE)) {
                    out.add(e.getKey());
                }
            }
        }
        return out;
    }

    /** Forgets every state of {@code pkg} (it was uninstalled); the number dropped. */
    public synchronized int forgetPackage(String pkg) {
        int n = 0;
        for (java.util.Iterator<Map.Entry<String, Map<String, Integer>>> it =
                mStates.entrySet().iterator(); it.hasNext();) {
            Map.Entry<String, Map<String, Integer>> e = it.next();
            String k = e.getKey();
            if (k.substring(k.indexOf(' ') + 1).equals(pkg)) {
                n += e.getValue().size();
                it.remove();
            }
        }
        if (n > 0) {
            try {
                save();
            } catch (IOException e) {
                System.err.println("cannot write " + mFile + ": " + e);
            }
        }
        return n;
    }

    private void load() {
        if (mFile == null || !mFile.isFile()) {
            return;
        }
        try (BufferedReader r = new BufferedReader(new InputStreamReader(
                new FileInputStream(mFile), StandardCharsets.UTF_8))) {
            String line = r.readLine();
            if (!HEADER.equals(line)) {
                System.err.println(mFile + ": not a component state file; ignored");
                return;
            }
            while ((line = r.readLine()) != null) {
                String[] w = line.split(" ");
                if (w.length != 4) {
                    continue;
                }
                try {
                    int user = Integer.parseInt(w[0]);
                    int state = Integer.parseInt(w[3]);
                    if (state != DEFAULT && new Change(w[1], w[2], state).valid()) {
                        mStates.computeIfAbsent(key(user, w[1]), x -> new HashMap<>())
                                .put(w[2], state);
                    }
                } catch (NumberFormatException e) {
                    // A damaged line: the component keeps its manifest's state.
                }
            }
        } catch (IOException e) {
            System.err.println("cannot read " + mFile + ": " + e);
        }
    }

    /** Writes the states: a new file renamed over the old one. */
    private void save() throws IOException {
        if (mFile == null) {
            return;
        }
        File parent = mFile.getParentFile();
        if (parent != null) {
            parent.mkdirs();
        }
        File tmp = new File(mFile.getPath() + ".new");
        try (Writer w = new OutputStreamWriter(new FileOutputStream(tmp),
                StandardCharsets.UTF_8)) {
            w.write(HEADER + "\n");
            for (Map.Entry<String, Map<String, Integer>> e : new TreeMap<>(mStates).entrySet()) {
                for (Map.Entry<String, Integer> c : new TreeMap<>(e.getValue()).entrySet()) {
                    w.write(e.getKey() + " " + c.getKey() + " " + c.getValue() + "\n");
                }
            }
        }
        if (!tmp.renameTo(mFile)) {
            mFile.delete();
            if (!tmp.renameTo(mFile)) {
                throw new IOException("cannot replace " + mFile);
            }
        }
    }
}
