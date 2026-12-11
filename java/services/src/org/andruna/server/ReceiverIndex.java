package org.andruna.server;

import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.util.HashMap;
import java.util.HashSet;
import java.util.Map;
import java.util.Set;
import java.util.TreeMap;
import java.util.TreeSet;

/**
 * Which actions the manifest receivers of each package take, so that an
 * implicit broadcast reads only the APKs of packages that may have a
 * receiver for it (ADR 0187, stage 7). A package is read once for each
 * state of its files; what was read is kept in a file of the system
 * server's data. Plain Java, so the host tests run it.
 *
 * <p>The file has one line for each package: its name, the stamp of its
 * files and the actions, separated by tabs. A file that is missing, cut or
 * of another version is read as empty: the packages are read again.
 */
final class ReceiverIndex {
    private static final String HEADER = "receivers 1";
    private static final String END = "end";

    /** Where the packages' state comes from. */
    interface Source {
        /** Identifies the package's files as they are now; null when they cannot be read. */
        String stamp(String packageName);

        /** The actions of the package's receivers, from its manifest; null when unreadable. */
        Set<String> actions(String packageName);
    }

    private static final class Entry {
        final String stamp;
        final Set<String> actions;

        Entry(String stamp, Set<String> actions) {
            this.stamp = stamp;
            this.actions = actions;
        }
    }

    private final File mFile;
    private final Source mSource;
    private final Map<String, Entry> mEntries;
    /** The packages whose stamp was compared since the start or their last change. */
    private final Set<String> mChecked = new HashSet<>();
    private boolean mDirty;

    /** The index kept in {@code file}; null keeps it in memory only. */
    ReceiverIndex(File file, Source source) {
        mFile = file;
        mSource = source;
        mEntries = load(file);
    }

    /**
     * Whether a manifest receiver of {@code packageName} may take a
     * broadcast of {@code action}; its filters decide. Every receiver may
     * take one without an action.
     */
    synchronized boolean mayReceive(String packageName, String action) {
        Entry e = mEntries.get(packageName);
        if (e == null || !mChecked.contains(packageName)) {
            String stamp = mSource.stamp(packageName);
            if (stamp == null) {
                return true;
            }
            if (e == null || !e.stamp.equals(stamp)) {
                Set<String> actions = mSource.actions(packageName);
                if (actions == null) {
                    return true;
                }
                e = new Entry(stamp, actions);
                mEntries.put(packageName, e);
                mDirty = true;
            }
            mChecked.add(packageName);
        }
        return action == null ? !e.actions.isEmpty() : e.actions.contains(action);
    }

    /** The package's files changed, or it was removed. */
    synchronized void forget(String packageName) {
        mChecked.remove(packageName);
        // Compared again when it is asked for; a removed one goes at once.
        if (mSource.stamp(packageName) == null && mEntries.remove(packageName) != null) {
            mDirty = true;
        }
    }

    /** Writes the file when something changed since the last time. */
    synchronized void save() throws IOException {
        if (mFile == null || !mDirty) {
            return;
        }
        mDirty = false;
        StringBuilder b = new StringBuilder(HEADER).append('\n');
        new TreeMap<>(mEntries).forEach((name, e) -> {
            b.append(name).append('\t').append(e.stamp);
            for (String a : new TreeSet<>(e.actions)) {
                if (a.indexOf('\t') < 0 && a.indexOf('\n') < 0) {
                    b.append('\t').append(a);
                }
            }
            b.append('\n');
        });
        b.append(END).append('\n');
        File dir = mFile.getParentFile();
        if (dir != null) {
            dir.mkdirs();
        }
        File tmp = new File(mFile.getPath() + ".new");
        try (FileOutputStream f = new FileOutputStream(tmp)) {
            f.write(b.toString().getBytes(StandardCharsets.UTF_8));
            f.getFD().sync();
        }
        if (!tmp.renameTo(mFile)) {
            // Windows-backed directories refuse a rename over a file. A
            // missing file only costs reading the packages again.
            mFile.delete();
            if (!tmp.renameTo(mFile)) {
                throw new IOException("cannot replace " + mFile);
            }
        }
    }

    private static Map<String, Entry> load(File file) {
        Map<String, Entry> out = new HashMap<>();
        if (file == null || !file.isFile()) {
            return out;
        }
        try {
            String[] lines = new String(Files.readAllBytes(file.toPath()),
                    StandardCharsets.UTF_8).split("\n");
            if (!lines[0].equals(HEADER) || !lines[lines.length - 1].equals(END)) {
                return out;
            }
            for (int i = 1; i < lines.length - 1; i++) {
                String[] w = lines[i].split("\t");
                if (w.length < 2) {
                    return new HashMap<>();
                }
                Set<String> actions = new HashSet<>();
                for (int a = 2; a < w.length; a++) {
                    actions.add(w[a]);
                }
                out.put(w[0], new Entry(w[1], actions));
            }
        } catch (IOException e) {
            return new HashMap<>();
        }
        return out;
    }
}
