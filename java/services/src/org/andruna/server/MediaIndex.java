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
 * (a row is one line; texts are URL-encoded; with the flag 8 the app's
 * folder follows the type, with 16 the item is {@link Row#lost}, and a file
 * without an app has the package "-"). The address an app kept must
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
        /** The app whose item it is; -1 and "" for a file without one. */
        int uid;
        String packageName;
        /**
         * The app's folder it is in, as sysd's index has it (ADR 0256); ""
         * while it has not told of the file, and for one that only the app
         * itself can reach.
         */
        String folder = "";
        /** What sysd said last of the file; null in this run so far. */
        MediaWire.Item file;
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
        /**
         * Opened for writing in this run: what the index says of its size may
         * be from before.
         */
        boolean written;
        /**
         * An app's item that sysd's index does not have any more: sysd is
         * still to be asked for the file itself ({@link #lost(int)}).
         */
        boolean lost;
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

    /** The most lost items that wait to be looked for; the oldest go. */
    static final int MAX_LOST = 50_000;

    /** How many ids a run may give beyond the ones that are on disk. */
    static final int SPARE = 1000;

    private final StateFile mFile;
    private final Map<Long, Row> mRows = new LinkedHashMap<>();
    /** The rows that are {@link Row#lost}, the longest first. */
    private final java.util.LinkedHashSet<Long> mLost = new java.util.LinkedHashSet<>();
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

    // --- sysd's index -------------------------------------------------------------

    /** Where the next question to sysd's index begins. */
    private long mSession;
    private long mUpto;
    /** While everything is told again: what was told so far. */
    private java.util.Set<Long> mTold;

    synchronized long session() {
        return mSession;
    }

    synchronized long upto() {
        return mUpto;
    }

    /** The next question asks for everything. */
    synchronized void resync() {
        mSession = 0;
        mUpto = 0;
    }

    private static String key(String place, String path) {
        return (place + "/" + path).toLowerCase(java.util.Locale.ROOT);
    }

    /**
     * Takes over a part of what sysd's index says ({@link MediaWire#ITEMS}).
     * A file the app made an item of keeps its id and what the app said of
     * it. An app's item that the index does not have (any more) is looked for
     * ({@link #lost(int)}).
     */
    synchronized void merge(MediaWire.Response r) {
        if (r.reset) {
            mTold = new java.util.HashSet<>();
        }
        mSession = r.session;
        mUpto = r.upto;
        long before = mGeneration;
        if (!r.items.isEmpty() || !r.removed.isEmpty()) {
            Map<String, Row> byFolder = new java.util.HashMap<>();
            Map<String, Row> byApp = new java.util.HashMap<>();
            for (Row x : mRows.values()) {
                if (x.folder.isEmpty()) {
                    byApp.put(key(String.valueOf(x.uid), x.path()), x);
                } else {
                    byFolder.put(key(x.folder, x.path()), x);
                }
            }
            for (String[] gone : r.removed) {
                Row x = byFolder.get(key(gone[0], gone[1]));
                if (x != null) {
                    lose(x);
                }
            }
            for (MediaWire.Item i : r.items) {
                Row x = byFolder.get(key(i.folder, i.path));
                if (x == null && !i.owner.isEmpty()) {
                    x = byApp.get(key(String.valueOf(i.ownerUid), i.path));
                }
                x = take(x, i);
                if (x != null && mTold != null) {
                    mTold.add(x.id);
                }
            }
        }
        if (!r.more && mTold != null) {
            for (Row x : new java.util.ArrayList<>(mRows.values())) {
                if (!x.folder.isEmpty() && !mTold.contains(x.id)) {
                    lose(x);
                }
            }
            mTold = null;
        }
        if (mGeneration != before) {
            mFile.write(this::bytes);
        }
    }

    /**
     * sysd's index does not have the file of {@code x} (any more). That does
     * not say that it is gone: the index has a limit, a drive can be away, and
     * an older change can be told of a file that is there again. An app's
     * item is only its own from now on, and stays until sysd, asked for the
     * file itself, has none.
     */
    private void lose(Row x) {
        if (x.uid >= 0) {
            x.folder = "";
            x.file = null;
            x.dirty = true;
            x.lost = true;
            mLost.add(x.id);
            while (mLost.size() > MAX_LOST) {
                long oldest = mLost.iterator().next();
                mLost.remove(oldest);
                Row r = mRows.get(oldest);
                if (r != null && r.pending) {
                    r.lost = false;
                } else {
                    mRows.remove(oldest);
                }
            }
            mGeneration++;
        } else {
            mRows.remove(x.id);
            mGeneration++;
        }
    }

    /** Up to {@code most} lost items, to ask sysd for their files. */
    synchronized java.util.List<Row> lost(int most) {
        java.util.List<Row> out = new java.util.ArrayList<>();
        for (Long id : mLost) {
            if (out.size() == most) {
                break;
            }
            out.add(mRows.get(id));
        }
        return out;
    }

    /**
     * What sysd said of the file {@code path} of the lost item {@code r}:
     * {@code there}, or not, or null when it could not say. Then, or when the
     * item was renamed meanwhile, it waits behind the others. One without a
     * file goes, unless it is still pending.
     */
    synchronized void looked(Row r, String path, Boolean there) {
        if (!r.lost || !mLost.remove(r.id)) {
            return;
        }
        if (there == null || !r.path().equals(path)) {
            mLost.add(r.id);
            return;
        }
        r.lost = false;
        if (there || r.pending) {
            mFile.write(this::bytes);
        } else {
            remove(r.id);
        }
    }

    private void found(Row r) {
        r.lost = false;
        mLost.remove(r.id);
    }

    private Row take(Row x, MediaWire.Item i) {
        int slash = i.path.lastIndexOf('/');
        if (slash <= 0 || i.folder.isEmpty()) {
            return null;
        }
        int uid = i.owner.isEmpty() ? -1 : i.ownerUid;
        boolean added = x == null;
        if (added) {
            x = new Row(mNextId++, uid, i.owner);
            x.dateAdded = i.modifiedMs / 1000;
            x.mimeType = i.mimeType;
            x.mediaType = i.kind;
        } else if (x.uid == uid && x.folder.equals(i.folder) && i.same(x.file)) {
            return x;
        }
        // After a start nothing is known of the file: then it is not new.
        boolean known = !added && x.file == null && x.size == i.size
                && x.dateModified == i.modifiedMs / 1000 && x.uid == uid;
        x.uid = uid;
        x.packageName = i.owner;
        x.folder = i.folder;
        found(x);
        x.relativePath = i.path.substring(0, slash + 1);
        x.displayName = i.path.substring(slash + 1);
        if (x.written) {
            x.dateModified = Math.max(x.dateModified, i.modifiedMs / 1000);
        } else {
            x.size = i.size;
            x.dateModified = i.modifiedMs / 1000;
        }
        // Media or not can change with the folder (.nomedia). The app may
        // have said another type than the name does; that stays.
        if (x.mimeType.equals(i.mimeType) || x.file != null && x.file.kind != i.kind) {
            x.mediaType = i.kind;
        }
        x.file = i;
        // The index may tell of a file that was deleted or renamed since.
        x.dirty = x.written || added && (mGone.contains(key(i.folder, i.path))
                || mGone.contains(key(String.valueOf(uid), i.path)));
        if (!known) {
            x.generationModified = ++mGeneration;
            if (added) {
                x.generationAdded = mGeneration;
            }
        }
        mRows.put(x.id, x);
        return x;
    }

    /** Files deleted or renamed here, which sysd's index may not know yet. */
    private final java.util.LinkedHashSet<String> mGone = new java.util.LinkedHashSet<>();

    /** The file of {@code r} was deleted, or gets another name now. */
    synchronized void gone(Row r) {
        mGone.add(key(String.valueOf(r.uid), r.path()));
        if (!r.folder.isEmpty()) {
            mGone.add(key(r.folder, r.path()));
        }
        while (mGone.size() > 10_000) {
            mGone.remove(mGone.iterator().next());
        }
    }

    /** {@link #put} for an item that is still there; whether it is. */
    synchronized boolean change(Row r) {
        if (mRows.get(r.id) != r) {
            return false;
        }
        put(r);
        return true;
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
        mLost.remove(id);
        mGeneration++;
        mFile.write(this::bytes);
        return true;
    }

    /**
     * Forgets the items of {@code packageName}, whose files went with its
     * data; how many there were.
     */
    synchronized int forget(String packageName) {
        int before = mRows.size();
        mRows.values().removeIf(r -> r.packageName.equals(packageName) && r.folder.isEmpty());
        mLost.removeIf(id -> !mRows.containsKey(id));
        int n = before - mRows.size();
        boolean left = false;
        for (Row r : mRows.values()) {
            if (r.packageName.equals(packageName)) {
                // The file is in the user's folder and stays (ADR 0236);
                // whose it is now, sysd says.
                r.uid = -1;
                r.packageName = "";
                left = true;
            }
        }
        if (left) {
            resync();
        }
        if (n > 0 || left) {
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
                Row r = new Row(Long.parseLong(w[1]), Integer.parseInt(w[2]),
                        w[3].equals("-") ? "" : w[3]);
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
                int extras = 14;
                if ((flags & 8) != 0) {
                    r.folder = decode(w[extras++]);
                }
                if ((flags & 16) != 0) {
                    r.lost = true;
                    mLost.add(r.id);
                }
                // Nobody told of what happened to the file since.
                r.dirty = true;
                for (int i = extras; i < w.length; i++) {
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
                .append(' ').append(r.packageName.isEmpty() ? "-" : r.packageName)
                .append(' ').append(r.mediaType).append(' ')
                .append((r.pending ? 1 : 0) | (r.trashed ? 2 : 0) | (r.favorite ? 4 : 0)
                        | (r.folder.isEmpty() ? 0 : 8) | (r.lost ? 16 : 0))
                .append(' ').append(r.dateAdded).append(' ').append(r.dateModified).append(' ')
                .append(r.size).append(' ').append(r.generationAdded).append(' ')
                .append(r.generationModified).append(' ').append(encode(r.relativePath))
                .append(' ').append(encode(r.displayName)).append(' ')
                .append(encode(r.mimeType));
        if (!r.folder.isEmpty()) {
            b.append(' ').append(encode(r.folder));
        }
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
