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
import java.util.ArrayList;
import java.util.Collection;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.TreeMap;

/**
 * The media store's items across runs of the system server (ADR 0128,
 * amendment of 2026-12-11): a file in its data to which every change is
 * appended, so adding an item costs one line however many there are. It is
 * written anew when it is read and has more old lines than items.
 *
 * <pre>
 * andruna-media-index 1
 * next &lt;first id not given yet&gt; &lt;generation&gt;
 * row &lt;id&gt; &lt;uid&gt; &lt;package&gt; &lt;type&gt; &lt;flags&gt; &lt;added&gt; &lt;modified&gt; &lt;size&gt;
 *     &lt;generation added&gt; &lt;generation modified&gt; &lt;path&gt; &lt;name&gt; &lt;type&gt; [&lt;column&gt;=&lt;s|n&gt;&lt;value&gt;]...
 * del &lt;id&gt; &lt;generation&gt;
 * </pre>
 *
 * (a row is one line; texts are URL-encoded). A later row of an id replaces
 * the earlier one. An id is never given twice: an address an app kept never
 * means another item. A last line cut short by the end of the process is
 * ignored.
 *
 * <p>Plain Java, so the host tests run it. The caller locks.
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

    private final File mFile;
    private final Map<Long, Row> mRows = new LinkedHashMap<>();
    private long mNextId = 1;
    private long mGeneration;

    /** The items kept in {@code file} (null: in memory only), read from it now. */
    MediaIndex(File file) {
        mFile = file;
        if (file == null) {
            return;
        }
        int lines = load();
        if (lines != 0 && (lines < 0 || lines > 2 * mRows.size() + 100)) {
            try {
                rewrite();
            } catch (IOException e) {
                // The old file still says the same.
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
    Row create(int uid, String packageName) {
        return new Row(mNextId++, uid, packageName);
    }

    /** Keeps {@code r} as it is now; a change apps can ask for since a generation. */
    void put(Row r) throws IOException {
        mGeneration++;
        if (r.generationAdded == 0) {
            r.generationAdded = mGeneration;
        }
        r.generationModified = mGeneration;
        mRows.put(r.id, r);
        append(line(r));
    }

    /** Whether there was such an item. */
    boolean remove(long id) throws IOException {
        if (mRows.remove(id) == null) {
            return false;
        }
        mGeneration++;
        append("del " + id + " " + mGeneration + "\n");
        return true;
    }

    /** Forgets every item of {@code packageName}; how many there were. */
    int forget(String packageName) throws IOException {
        int before = mRows.size();
        mRows.values().removeIf(r -> r.packageName.equals(packageName));
        int n = before - mRows.size();
        if (n > 0) {
            mGeneration++;
            rewrite();
        }
        return n;
    }

    // --- the file --------------------------------------------------------------

    /** The lines read; 0 without a file, -1 for one that must be written anew. */
    private int load() {
        if (!mFile.isFile()) {
            return 0;
        }
        int n = 0;
        try (BufferedReader r = new BufferedReader(new InputStreamReader(
                new FileInputStream(mFile), StandardCharsets.UTF_8))) {
            if (!HEADER.equals(r.readLine())) {
                return -1;
            }
            boolean bad = false;
            for (String l = r.readLine(); l != null; l = r.readLine(), n++) {
                try {
                    apply(l.split(" ", -1));
                } catch (RuntimeException e) {
                    // Cut short; a new line must not be appended to it.
                    bad = true;
                }
            }
            return bad ? -1 : n;
        } catch (IOException e) {
            return -1;
        }
    }

    private void apply(String[] w) {
        switch (w[0]) {
            case "next":
                mNextId = Math.max(mNextId, Long.parseLong(w[1]));
                mGeneration = Math.max(mGeneration, Long.parseLong(w[2]));
                break;
            case "del":
                mGeneration = Math.max(mGeneration, Long.parseLong(w[2]));
                mRows.remove(Long.parseLong(w[1]));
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
                if (!w[w.length - 1].equals(".")) {
                    throw new IllegalArgumentException("no end");
                }
                for (int i = 14; i < w.length - 1; i++) {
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
        // The end of a whole line.
        return b.append(" .\n").toString();
    }

    private void append(String line) throws IOException {
        if (mFile == null) {
            return;
        }
        if (!mFile.isFile()) {
            rewrite();
            return;
        }
        try (Writer w = new OutputStreamWriter(new FileOutputStream(mFile, true),
                StandardCharsets.UTF_8)) {
            w.write(line);
        }
    }

    private void rewrite() throws IOException {
        if (mFile == null) {
            return;
        }
        List<String> out = new ArrayList<>();
        out.add(HEADER + "\n");
        out.add("next " + mNextId + " " + mGeneration + "\n");
        for (Row r : mRows.values()) {
            out.add(line(r));
        }
        File tmp = new File(mFile.getPath() + ".new");
        try (Writer w = new OutputStreamWriter(new FileOutputStream(tmp),
                StandardCharsets.UTF_8)) {
            for (String l : out) {
                w.write(l);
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
