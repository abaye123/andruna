package org.andruna.server;

import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.HexFormat;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Objects;

/**
 * The rows of the download manager's provider (ADR 0220), kept across runs
 * of the system server in a file of its data, as Android's DownloadProvider
 * keeps its database: one line per download.
 *
 * <pre>
 * andruna-downloads 1
 * &lt;id&gt; &lt;uid&gt; &lt;field&gt;... (strings as UTF-8 hex, "~" for none)
 * </pre>
 * The last four fields (the ETag, the failures, a 503's delay, the
 * broadcast that is due) came later; a line without them is read too.
 *
 * <p>The columns are Downloads.Impl's and DownloadManager's own names for
 * them ({@link Row#value}). Plain Java, so the host tests run it.
 */
public final class DownloadRows {
    private static final String HEADER = "andruna-downloads 1";
    /** The fields of a line, and of one written before downloads were resumed. */
    private static final int FIELDS = 29;
    private static final int FIELDS_BEFORE_RESUME = 25;
    /** How old the progress on disk may be (Constants.MIN_PROGRESS_TIME). */
    static final long PROGRESS_MS = 2_000;

    // Downloads.Impl's columns.
    static final String ID = "_id";
    static final String URI = "uri";
    static final String HINT = "hint";
    static final String DATA = "_data";
    static final String MIME_TYPE = "mimetype";
    static final String DESTINATION = "destination";
    static final String VISIBILITY = "visibility";
    static final String CONTROL = "control";
    static final String STATUS = "status";
    static final String LAST_MODIFICATION = "lastmod";
    static final String NOTIFICATION_PACKAGE = "notificationpackage";
    static final String NOTIFICATION_CLASS = "notificationclass";
    static final String TOTAL_BYTES = "total_bytes";
    static final String CURRENT_BYTES = "current_bytes";
    static final String UID = "uid";
    static final String TITLE = "title";
    static final String DESCRIPTION = "description";
    static final String IS_PUBLIC_API = "is_public_api";
    static final String ALLOWED_NETWORK_TYPES = "allowed_network_types";
    static final String ALLOW_ROAMING = "allow_roaming";
    static final String ALLOW_METERED = "allow_metered";
    static final String VISIBLE_IN_DOWNLOADS_UI = "is_visible_in_downloads_ui";
    static final String DELETED = "deleted";
    static final String MEDIAPROVIDER_URI = "mediaprovider_uri";
    static final String MEDIASTORE_URI = "mediastore_uri";
    static final String MEDIA_SCANNED = "scanned";
    static final String ALLOW_WRITE = "allow_write";
    static final String FLAGS = "flags";
    static final String ERROR_MSG = "errorMsg";
    // DownloadManager's names of the same columns (its UNDERLYING_COLUMNS).
    static final String MEDIA_TYPE = "media_type";
    static final String TOTAL_SIZE = "total_size";
    static final String LOCAL_URI = "local_uri";
    static final String LOCAL_FILENAME = "local_filename";
    static final String REASON = "reason";
    static final String BYTES_SO_FAR = "bytes_so_far";
    static final String LAST_MODIFIED_TIMESTAMP = "last_modified_timestamp";

    // Downloads.Impl.STATUS_*.
    static final int STATUS_PENDING = 190;
    static final int STATUS_RUNNING = 192;
    static final int STATUS_WAITING_TO_RETRY = 194;
    static final int STATUS_WAITING_FOR_NETWORK = 195;
    static final int STATUS_QUEUED_FOR_WIFI = 196;
    static final int STATUS_INSUFFICIENT_SPACE_ERROR = 198;
    static final int STATUS_SUCCESS = 200;
    static final int STATUS_UNKNOWN_ERROR = 491;

    // Downloads.Impl.DESTINATION_*.
    static final int DESTINATION_CACHE_PARTITION_PURGEABLE = 2;
    static final int DESTINATION_FILE_URI = 4;

    /** Where the cache's files are for the app (Android's provider's cache). */
    static final String CACHE_DIR = "/data/user/0/com.android.providers.downloads/cache/";

    /** Downloads.Impl.isStatusCompleted. */
    static boolean completed(int status) {
        return (status >= 200 && status < 300) || (status >= 400 && status < 600);
    }

    /** Whether a download with {@code status} has not ended and is to run. */
    static boolean unfinished(int status) {
        return status == STATUS_PENDING || status == STATUS_RUNNING || waiting(status);
    }

    /** Whether an attempt ended and the download goes on later. */
    static boolean waiting(int status) {
        return status == STATUS_WAITING_TO_RETRY || status == STATUS_WAITING_FOR_NETWORK
                || status == STATUS_QUEUED_FOR_WIFI;
    }

    /** One download. */
    public static final class Row {
        public final long id;
        public final int uid;
        public final String packageName;
        public String uri;
        public List<String> headers = new ArrayList<>();
        public int destination = DESTINATION_CACHE_PARTITION_PURGEABLE;
        /** The app's destination (a file URI), or null. */
        public String hint;
        public String title;
        public String description;
        /** The app's media type, then the response's when it set none. */
        public String mimeType;
        /** Whether the app set {@link #mimeType}. */
        public boolean appMimeType;
        public int visibility;
        public int allowedNetworkTypes = ~0;
        public boolean allowRoaming = true;
        public boolean allowMetered = true;
        public boolean visibleInDownloadsUi = true;
        public int mediaScanned;
        public int flags;
        public int status = STATUS_PENDING;
        public long currentBytes;
        public long totalBytes = -1;
        /** {@link BrokerCodec#AREA_SHARED} or {@link BrokerCodec#AREA_CACHE}. */
        public int area = 1;
        /** The file relative to its area once sysd named it, or null. */
        public String path;
        /** The app's path of its shared storage ({@code /sdcard/}). */
        public String sharedRoot = "/sdcard/";
        public long lastModified;
        /** The ETag of what the file holds, or null: then it is not resumed. */
        public String etag;
        /** Attempts that failed since the last one that got data. */
        public int failed;
        /** Seconds the last 503 asked to wait; 0 before one. */
        public int retryAfter;
        /** Whether ACTION_DOWNLOAD_COMPLETE is still to be sent. */
        public boolean announce;
        /** When the next attempt is due, by the monotonic clock (ms); not kept. */
        long retryAt;
        /** When the row was last kept, by the monotonic clock (ms); not kept. */
        private long mKeptAt;

        public Row(long id, int uid, String packageName) {
            this.id = id;
            this.uid = uid;
            this.packageName = packageName;
        }

        /** Whether {@code o} names the same file, as Windows compares names. */
        boolean sameFile(Row o) {
            return path != null && path.equalsIgnoreCase(o.path) && area == o.area
                    && packageName.equals(o.packageName);
        }

        /** The file as the app names it (Downloads.Impl._DATA), or null. */
        public String data() {
            if (path == null || path.isEmpty()) {
                return null;
            }
            return (area == 0 ? sharedRoot : CACHE_DIR) + path;
        }

        /**
         * Takes what sysd told of the download at {@code now} (the wall
         * clock), with {@code status} for its status; whether the row is to
         * be kept now ({@code ms}: the monotonic clock). Progress is kept
         * every {@link #PROGRESS_MS}: a restart goes on from what is kept.
         */
        boolean apply(BrokerCodec.Message m, int status, long now, long ms) {
            String newPath = m.path.isEmpty() ? null : m.path;
            String newTag = m.etag.isEmpty() ? null : m.etag;
            boolean keep = status != STATUS_RUNNING || this.status != status
                    || !Objects.equals(path, newPath) || !Objects.equals(etag, newTag)
                    || m.bytes < currentBytes || ms - mKeptAt >= PROGRESS_MS;
            this.status = status;
            currentBytes = m.bytes;
            totalBytes = m.total;
            path = newPath;
            etag = newTag;
            failed = m.failed;
            if (m.retryAfter > 0) {
                retryAfter = m.retryAfter;
            }
            if (!m.uri.isEmpty()) {
                uri = m.uri;
            }
            if (!appMimeType && !m.mimeType.isEmpty()) {
                mimeType = m.mimeType;
            }
            lastModified = now;
            announce = completed(status);
            if (keep) {
                mKeptAt = ms;
            }
            return keep;
        }

        /** The column {@code column}, by Downloads.Impl's or DownloadManager's name. */
        public Object value(String column) {
            switch (column) {
                case ID:
                    return id;
                case URI:
                    return uri;
                case HINT:
                    return hint;
                case DATA:
                case LOCAL_FILENAME:
                    return data();
                case MIME_TYPE:
                case MEDIA_TYPE:
                    return mimeType;
                case DESTINATION:
                    return destination;
                case VISIBILITY:
                    return visibility;
                case CONTROL:
                    return 0;
                case STATUS:
                    return status;
                case LAST_MODIFICATION:
                case LAST_MODIFIED_TIMESTAMP:
                    return lastModified;
                case NOTIFICATION_PACKAGE:
                    return packageName;
                case TOTAL_BYTES:
                case TOTAL_SIZE:
                    return totalBytes;
                case CURRENT_BYTES:
                case BYTES_SO_FAR:
                    return currentBytes;
                case UID:
                    return uid;
                case TITLE:
                    return title;
                case DESCRIPTION:
                    return description;
                case IS_PUBLIC_API:
                    return 1;
                case ALLOWED_NETWORK_TYPES:
                    return allowedNetworkTypes;
                case ALLOW_ROAMING:
                    return allowRoaming ? 1 : 0;
                case ALLOW_METERED:
                    return allowMetered ? 1 : 0;
                case VISIBLE_IN_DOWNLOADS_UI:
                    return visibleInDownloadsUi ? 1 : 0;
                case DELETED:
                    return 0;
                case MEDIA_SCANNED:
                    return mediaScanned;
                case ALLOW_WRITE:
                    return 0;
                case FLAGS:
                    return flags;
                // DownloadManager's CursorTranslator works these out from
                // the others; the provider gives placeholders, as Android's.
                case LOCAL_URI:
                case REASON:
                    return "placeholder";
                default:
                    return null;
            }
        }
    }

    private final StateFile mFile;
    private final Map<Long, Row> mRows = new LinkedHashMap<>();
    private long mNextId = 1;

    /** The rows kept in {@code file} (null: in memory only), read from it now. */
    public DownloadRows(File file) {
        mFile = new StateFile(file);
        String[] lines = mFile.readLines();
        if (lines == null || lines.length == 0 || !HEADER.equals(lines[0])) {
            return;
        }
        for (int i = 1; i < lines.length; i++) {
            try {
                Row r = parse(lines[i]);
                mRows.put(r.id, r);
                mNextId = Math.max(mNextId, r.id + 1);
            } catch (RuntimeException e) {
                // A row that does not parse is dropped.
            }
        }
    }

    public synchronized List<Row> all() {
        return new ArrayList<>(mRows.values());
    }

    public synchronized Row get(long id) {
        return mRows.get(id);
    }

    /** A new row, kept once it is given to {@link #put}. */
    public synchronized Row create(int uid, String packageName) {
        return new Row(mNextId++, uid, packageName);
    }

    /** Keeps {@code r} as it is now. */
    public synchronized void put(Row r) {
        mRows.put(r.id, r);
        mFile.write(this::bytes);
    }

    /** Waits until the rows are on disk. Not called with this locked. */
    void sync() throws IOException {
        mFile.sync();
    }

    /** Whether there was such a row. */
    public synchronized boolean remove(long id) {
        if (mRows.remove(id) == null) {
            return false;
        }
        mFile.write(this::bytes);
        return true;
    }

    /** Removes the rows of {@code packageName}; them. */
    public synchronized List<Row> forget(String packageName) {
        List<Row> gone = new ArrayList<>();
        for (Row r : mRows.values()) {
            if (r.packageName.equals(packageName)) {
                gone.add(r);
            }
        }
        if (!gone.isEmpty()) {
            for (Row r : gone) {
                mRows.remove(r.id);
            }
            mFile.write(this::bytes);
        }
        return gone;
    }

    // --- the file -----------------------------------------------------------------

    private static final HexFormat HEX = HexFormat.of();

    private static String enc(String s) {
        return s == null ? "~" : s.isEmpty() ? "" : HEX.formatHex(s.getBytes(StandardCharsets.UTF_8));
    }

    private static String dec(String s) {
        return s.equals("~") ? null : new String(HEX.parseHex(s), StandardCharsets.UTF_8);
    }

    private static String line(Row r) {
        return String.join(" ", Long.toString(r.id), Integer.toString(r.uid),
                enc(r.packageName), enc(r.uri), enc(String.join("\n", r.headers)),
                Integer.toString(r.destination), enc(r.hint), enc(r.title), enc(r.description),
                enc(r.mimeType), r.appMimeType ? "1" : "0", Integer.toString(r.visibility),
                Integer.toString(r.allowedNetworkTypes), r.allowRoaming ? "1" : "0",
                r.allowMetered ? "1" : "0", r.visibleInDownloadsUi ? "1" : "0",
                Integer.toString(r.mediaScanned), Integer.toString(r.flags),
                Integer.toString(r.status), Long.toString(r.currentBytes),
                Long.toString(r.totalBytes), Integer.toString(r.area), enc(r.path),
                enc(r.sharedRoot), Long.toString(r.lastModified), enc(r.etag),
                Integer.toString(r.failed), Integer.toString(r.retryAfter),
                r.announce ? "1" : "0");
    }

    static Row parse(String line) {
        String[] w = line.split(" ", -1);
        if (w.length != FIELDS && w.length != FIELDS_BEFORE_RESUME) {
            throw new IllegalArgumentException("a download has " + FIELDS + " fields");
        }
        Row r = new Row(Long.parseLong(w[0]), Integer.parseInt(w[1]), dec(w[2]));
        r.uri = dec(w[3]);
        String h = dec(w[4]);
        r.headers = h == null || h.isEmpty() ? new ArrayList<>()
                : new ArrayList<>(Arrays.asList(h.split("\n")));
        r.destination = Integer.parseInt(w[5]);
        r.hint = dec(w[6]);
        r.title = dec(w[7]);
        r.description = dec(w[8]);
        r.mimeType = dec(w[9]);
        r.appMimeType = w[10].equals("1");
        r.visibility = Integer.parseInt(w[11]);
        r.allowedNetworkTypes = Integer.parseInt(w[12]);
        r.allowRoaming = w[13].equals("1");
        r.allowMetered = w[14].equals("1");
        r.visibleInDownloadsUi = w[15].equals("1");
        r.mediaScanned = Integer.parseInt(w[16]);
        r.flags = Integer.parseInt(w[17]);
        r.status = Integer.parseInt(w[18]);
        r.currentBytes = Long.parseLong(w[19]);
        r.totalBytes = Long.parseLong(w[20]);
        r.area = Integer.parseInt(w[21]);
        r.path = dec(w[22]);
        r.sharedRoot = dec(w[23]);
        r.lastModified = Long.parseLong(w[24]);
        if (w.length == FIELDS) {
            r.etag = dec(w[25]);
            r.failed = Integer.parseInt(w[26]);
            r.retryAfter = Integer.parseInt(w[27]);
            r.announce = w[28].equals("1");
        }
        if (r.packageName == null || r.uri == null || r.sharedRoot == null) {
            throw new IllegalArgumentException("a download without its package or URI");
        }
        return r;
    }

    private synchronized byte[] bytes() {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        StringBuilder b = new StringBuilder(HEADER).append('\n');
        for (Row r : mRows.values()) {
            b.append(line(r)).append('\n');
        }
        byte[] s = b.toString().getBytes(StandardCharsets.UTF_8);
        out.write(s, 0, s.length);
        return out.toByteArray();
    }

    /** Only for the test: the rows as they are written. */
    static List<String> lines(List<Row> rows) {
        List<String> out = new ArrayList<>();
        for (Row r : rows) {
            out.add(line(r));
        }
        return Collections.unmodifiableList(out);
    }
}
