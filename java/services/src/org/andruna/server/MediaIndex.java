package org.andruna.server;

import java.io.File;
import java.net.URLDecoder;
import java.net.URLEncoder;
import java.nio.charset.StandardCharsets;
import java.util.Collection;
import java.util.LinkedHashMap;
import java.util.Map;
import java.util.TreeMap;

/**
 * The media store's items across runs of the system server (ADR 0128,
 * amendment of 2026-12-11), in a file in its data ({@link StateFile}):
 *
 * <pre>
 * andruna-media-index 1
 * next &lt;first id of the next run&gt; &lt;generation&gt;
 * row &lt;id&gt; &lt;uid&gt; &lt;package&gt; &lt;type&gt; &lt;flags&gt; &lt;added&gt; &lt;modified&gt; &lt;size&gt;
 *     &lt;generation added&gt; &lt;generation modified&gt; &lt;path&gt; &lt;name&gt; &lt;type&gt; [&lt;column&gt;=&lt;s|n&gt;&lt;value&gt;]...
 * </pre>
 *
 * (a row is one line; texts are URL-encoded). The address an app kept must
 * never mean another item, also when the process ended before the last
 * change was written: the next run begins {@link #SPARE} ids further on.
 *
 * <p>Plain Java, so the host tests run it. Its monitor guards the
 * {@link Row}s too: who changes one holds it.
 */
final class MediaIndex {
    private static final String HEADER = "andruna-media-index 1";

    /** One item. */
    static final class Row {
        final long id;
        final int uid;
        final String packageName;
        int mediaType;
        /** Relative to the app's shared storage, with a slash at its end. */
        String relativePath;
        String displayName;
        String mimeType;
        boolean pending;
        boolean trashed;
        boolean favorite;
        long dateAdded;
        long dateModified;
        long size;
        long generationAdded;
        long generationModified;
        /**
         * Its size is to be read from the file again: opened for writing
         * since, or read from the index.
         */
        boolean dirty;
        /** Other columns the app set: String or Long. */
        final Map<String, Object> extra = new TreeMap<>();

        Row(long id, int uid, String packageName) {
            this.id = id;
            this.uid = uid;
            this.packageName = packageName;
        }

        /** The path relative to shared storage. */
        String path() {
            return relativePath + displayName;
        }
    }

    /** How many ids a run may give beyond the ones that are on disk. */
    static final int SPARE = 1000;

    private final StateFile mFile;
    private final Map<Long, Row> mRows = new LinkedHashMap<>();
    private long mNextId = 1;
    private long mGeneration;

    /** The items kept in {@code file} (null: in memory only), read from it now. */
    MediaIndex(File file) {
        mFile = new StateFile(file);
        String[] lines = mFile.readLines();
        if (lines == null || !HEADER.equals(lines[0])) {
            return;
        }
        for (String l : lines) {
            try {
                apply(l.split(" ", -1));
            } catch (RuntimeException e) {
                // No item.
            }
        }
    }

    Collection<Row> rows() {
        return mRows.values();
    }

    Row get(long id) {
        return mRows.get(id);
    }

    long generation() {
        return mGeneration;
    }

    /** A new item, kept once it is given to {@link #put}. */
    synchronized Row create(int uid, String packageName) {
        return new Row(mNextId++, uid, packageName);
    }

    /** Keeps {@code r} as it is now; a change apps can ask for since a generation. */
    synchronized void put(Row r) {
        mGeneration++;
        if (r.generationAdded == 0) {
            r.generationAdded = mGeneration;
        }
        r.generationModified = mGeneration;
        mRows.put(r.id, r);
        mFile.write(this::bytes);
    }

    /** Whether there was such an item. */
    synchronized boolean remove(long id) {
        if (mRows.remove(id) == null) {
            return false;
        }
        mGeneration++;
        mFile.write(this::bytes);
        return true;
    }

    /** Forgets every item of {@code packageName}; how many there were. */
    synchronized int forget(String packageName) {
        int before = mRows.size();
        mRows.values().removeIf(r -> r.packageName.equals(packageName));
        int n = before - mRows.size();
        if (n > 0) {
            mGeneration++;
            mFile.write(this::bytes);
        }
        return n;
    }

    // --- the file --------------------------------------------------------------

    private synchronized byte[] bytes() {
        StringBuilder b = new StringBuilder(HEADER + "\n");
        b.append("next ").append(mNextId + SPARE).append(' ').append(mGeneration).append('\n');
        for (Row r : mRows.values()) {
            b.append(line(r));
        }
        return b.toString().getBytes(StandardCharsets.UTF_8);
    }

    private void apply(String[] w) {
        switch (w[0]) {
            case "next":
                mNextId = Math.max(mNextId, Long.parseLong(w[1]));
                mGeneration = Math.max(mGeneration, Long.parseLong(w[2]));
                break;
            case "row": {
                Row r = new Row(Long.parseLong(w[1]), Integer.parseInt(w[2]), w[3]);
                r.mediaType = Integer.parseInt(w[4]);
                int flags = Integer.parseInt(w[5]);
                r.pending = (flags & 1) != 0;
                r.trashed = (flags & 2) != 0;
                r.favorite = (flags & 4) != 0;
                r.dateAdded = Long.parseLong(w[6]);
                r.dateModified = Long.parseLong(w[7]);
                r.size = Long.parseLong(w[8]);
                r.generationAdded = Long.parseLong(w[9]);
                r.generationModified = Long.parseLong(w[10]);
                r.relativePath = decode(w[11]);
                r.displayName = decode(w[12]);
                r.mimeType = decode(w[13]);
                // Nobody told of what happened to the file since.
                r.dirty = true;
                for (int i = 14; i < w.length; i++) {
                    int eq = w[i].indexOf('=');
                    String v = decode(w[i].substring(eq + 2));
                    r.extra.put(decode(w[i].substring(0, eq)),
                            w[i].charAt(eq + 1) == 'n' ? (Object) Long.valueOf(v) : v);
                }
                mRows.put(r.id, r);
                mNextId = Math.max(mNextId, r.id + 1);
                mGeneration = Math.max(mGeneration, r.generationModified);
                break;
            }
            default:
                throw new IllegalArgumentException(w[0]);
        }
    }

    private static String line(Row r) {
        StringBuilder b = new StringBuilder("row ").append(r.id).append(' ').append(r.uid)
                .append(' ').append(r.packageName).append(' ').append(r.mediaType).append(' ')
                .append((r.pending ? 1 : 0) | (r.trashed ? 2 : 0) | (r.favorite ? 4 : 0))
                .append(' ').append(r.dateAdded).append(' ').append(r.dateModified).append(' ')
                .append(r.size).append(' ').append(r.generationAdded).append(' ')
                .append(r.generationModified).append(' ').append(encode(r.relativePath))
                .append(' ').append(encode(r.displayName)).append(' ')
                .append(encode(r.mimeType));
        for (Map.Entry<String, Object> e : r.extra.entrySet()) {
            if (e.getValue() != null) {
                b.append(' ').append(encode(e.getKey())).append('=')
                        .append(e.getValue() instanceof Long ? 'n' : 's')
                        .append(encode(e.getValue().toString()));
            }
        }
        return b.append('\n').toString();
    }

    private static String encode(String s) {
        return URLEncoder.encode(s, StandardCharsets.UTF_8);
    }

    private static String decode(String s) {
        return URLDecoder.decode(s, StandardCharsets.UTF_8);
    }
}
