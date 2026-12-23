package org.andruna.server;

import android.app.ContentProviderHolder;
import android.content.AttributionSource;
import android.content.ContentProviderNative;
import android.content.ClipDescription;
import android.content.ContentProviderOperation;
import android.content.ContentProviderResult;
import android.content.ContentResolver;
import android.content.ContentValues;
import android.content.Intent;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageManager;
import android.content.pm.ProviderInfo;
import android.content.res.AssetFileDescriptor;
import android.database.Cursor;
import android.database.MatrixCursor;
import android.net.Uri;
import android.os.Binder;
import android.os.Bundle;
import android.os.ICancellationSignal;
import android.os.ParcelFileDescriptor;
import android.os.Process;
import android.os.RemoteCallback;
import android.os.UserHandle;
import android.provider.BaseColumns;
import android.provider.MediaStore;
import android.webkit.MimeTypeMap;

import java.io.FileNotFoundException;
import java.io.IOException;
import java.util.ArrayList;
import java.util.Comparator;
import java.util.List;
import java.util.Locale;
import java.util.Map;

import org.andruna.server.MediaIndex.Row;

/**
 * The media store ({@code media}, MediaStore.AUTHORITY, ADR 0128 and its
 * amendment of 2026-12-03).
 *
 * <p>Each app's shared storage is a directory of its own data (ADR 0146),
 * so the store holds the items each app adds: an insert into
 * {@code images}, {@code video}, {@code audio}, {@code downloads} or
 * {@code file} gets a row and a file under the standard directory, in the
 * app's shared storage, as Android's MediaProvider gives. The app writes
 * and reads the file through {@code openFile} (sysd opens it in the app's
 * storage, {@code MEDIA_OPEN}); {@code IS_PENDING} hides the item from
 * queries until the app clears it; update and delete change the app's own
 * items. A file the app wrote itself is added with {@code scan_file}
 * (MediaScannerConnection). An app sees only its own items, as no other
 * app's files are in its storage. The items are kept across restarts
 * ({@link MediaIndex}); one whose file the app deleted itself goes when its
 * address is queried, or with the first query after a restart. Other calls
 * answer as a device with no other media.
 */
public final class MediaStoreProvider extends ContentProviderNative implements SystemProvider {
    private static final String TAG = "AndrunaMediaStore";
    private static final String PACKAGE = "com.android.providers.media.module";
    /** MediaStore.AUTHORITY, GET_VERSION_CALL and GET_GENERATION_CALL. */
    static final String AUTHORITY = "media";
    static final String GET_VERSION_CALL = "get_version";
    static final String GET_GENERATION_CALL = "get_generation";
    /** MediaStore.SCAN_FILE_CALL and SCAN_VOLUME_CALL. */
    static final String SCAN_FILE_CALL = "scan_file";
    static final String SCAN_VOLUME_CALL = "scan_volume";
    /** What MediaStore.getVersion returns. */
    static final String VERSION = "andruna-1";

    // MediaStore.Files.FileColumns.MEDIA_TYPE values.
    static final int TYPE_NONE = 0;
    static final int TYPE_IMAGE = 1;
    static final int TYPE_AUDIO = 2;
    static final int TYPE_VIDEO = 3;

    /** The collections an item can be inserted into. */
    enum Collection {
        IMAGES("images/media", TYPE_IMAGE, "image/", "Pictures", "DCIM", "Pictures"),
        VIDEO("video/media", TYPE_VIDEO, "video/", "Movies", "DCIM", "Movies", "Pictures"),
        AUDIO("audio/media", TYPE_AUDIO, "audio/", "Music", "Alarms", "Audiobooks", "Music",
                "Notifications", "Podcasts", "Recordings", "Ringtones"),
        DOWNLOADS("downloads", -1, null, "Download", "Download"),
        /** Any of Environment.STANDARD_DIRECTORIES. */
        FILES("file", -1, null, "Download", "Music", "Podcasts", "Ringtones", "Alarms",
                "Notifications", "Pictures", "Movies", "Download", "DCIM", "Documents",
                "Audiobooks", "Recordings");

        final String path;
        /** The media type of its items; -1 by MIME type. */
        final int mediaType;
        /** The MIME type prefix its items must have, or null. */
        final String mimePrefix;
        final String defaultDir;
        final String[] dirs;

        Collection(String path, int mediaType, String mimePrefix, String defaultDir,
                String... dirs) {
            this.path = path;
            this.mediaType = mediaType;
            this.mimePrefix = mimePrefix;
            this.defaultDir = defaultDir;
            this.dirs = dirs;
        }
    }

    /** A parsed {@code content://media/...} URI. */
    static final class Target {
        final String volume;
        final Collection collection;
        /** The item's id, or -1 for the collection. */
        final long id;

        Target(String volume, Collection collection, long id) {
            this.volume = volume;
            this.collection = collection;
            this.id = id;
        }
    }

    private final ContentProviderHolder mHolder;
    private final Control mControl;
    private final UriGrants mGrants;
    private final ContentService mContent;
    /** The items; also the lock of every {@link Row}. */
    private final MediaIndex mRows;

    public MediaStoreProvider(Control control, ContentService content, UriGrants grants,
            java.io.File index) {
        mRows = new MediaIndex(index);
        mControl = control;
        mGrants = grants;
        mContent = content;
        ApplicationInfo ai = new ApplicationInfo();
        ai.packageName = PACKAGE;
        ai.uid = Process.SYSTEM_UID;
        ai.processName = "system";
        ai.flags = ApplicationInfo.FLAG_SYSTEM;
        ProviderInfo pi = new ProviderInfo();
        pi.authority = AUTHORITY;
        pi.name = getClass().getName();
        pi.packageName = PACKAGE;
        pi.applicationInfo = ai;
        pi.exported = true;
        pi.grantUriPermissions = true;
        pi.multiprocess = false;
        mHolder = new ContentProviderHolder(pi);
        mHolder.provider = this;
        mHolder.noReleaseNeeded = true;
    }

    @Override
    public ContentProviderHolder holder() {
        return mHolder;
    }

    @Override
    public String authority() {
        return AUTHORITY;
    }

    @Override
    public String getProviderName() {
        return AUTHORITY;
    }

    // --- URIs and names --------------------------------------------------------

    /** The target of {@code uri}, or null for a URI with no items here. */
    static Target parse(Uri uri) {
        if (uri == null || !AUTHORITY.equals(uri.getAuthority())) {
            return null;
        }
        List<String> s = uri.getPathSegments();
        if (s.size() < 2) {
            return null;
        }
        String volume = s.get(0);
        if (!volume.equals(MediaStore.VOLUME_EXTERNAL)
                && !volume.equals(MediaStore.VOLUME_EXTERNAL_PRIMARY)) {
            return null;
        }
        String rest = String.join("/", s.subList(1, s.size()));
        for (Collection c : Collection.values()) {
            if (rest.equals(c.path)) {
                return new Target(volume, c, -1);
            }
            if (rest.startsWith(c.path + "/")) {
                String id = rest.substring(c.path.length() + 1);
                try {
                    return new Target(volume, c, Long.parseLong(id));
                } catch (NumberFormatException e) {
                    return null;
                }
            }
        }
        return null;
    }

    static Uri uriOf(String volume, Collection c, long id) {
        return Uri.parse("content://" + AUTHORITY + "/" + volume + "/" + c.path + "/" + id);
    }

    /** The collection URI an item's changes are announced under. */
    static Uri collectionUri(String volume, Collection c) {
        return Uri.parse("content://" + AUTHORITY + "/" + volume + "/" + c.path);
    }

    /** FileUtils.buildValidFatFilename, as MediaProvider cleans names. */
    static String fatName(String name) {
        StringBuilder b = new StringBuilder(name.length());
        for (int i = 0; i < name.length(); i++) {
            char c = name.charAt(i);
            if (c < 0x20 || c == 0x7f || "\"*/:<>?\\|".indexOf(c) >= 0) {
                b.append('_');
            } else {
                b.append(c);
            }
        }
        // Windows drops trailing dots and spaces: keep the name as stored.
        int end = b.length();
        while (end > 0 && (b.charAt(end - 1) == '.' || b.charAt(end - 1) == ' ')) {
            end--;
        }
        String out = b.substring(0, end);
        return out.isEmpty() ? "_" : out;
    }

    /** The extension of {@code name}, lower case, or "". */
    static String extension(String name) {
        int dot = name.lastIndexOf('.');
        return dot > 0 ? name.substring(dot + 1).toLowerCase(Locale.ROOT) : "";
    }

    static String mimeOf(String name) {
        String m = MimeTypeMap.getSingleton().getMimeTypeFromExtension(extension(name));
        return m != null ? m : "application/octet-stream";
    }

    static int mediaTypeOf(String mime) {
        if (mime.startsWith("image/")) {
            return TYPE_IMAGE;
        }
        if (mime.startsWith("video/")) {
            return TYPE_VIDEO;
        }
        if (mime.startsWith("audio/")) {
            return TYPE_AUDIO;
        }
        return TYPE_NONE;
    }

    /**
     * {@code RELATIVE_PATH} as MediaProvider keeps it ({@code DCIM/Camera/}):
     * its top folder one the collection allows, spelled as Android spells it.
     */
    static String relativePath(Collection c, String asked, Uri uri) {
        String p = asked == null || asked.isEmpty() ? c.defaultDir : asked;
        List<String> names = new ArrayList<>();
        for (String n : p.split("/")) {
            if (n.isEmpty() || n.equals(".")) {
                continue;
            }
            if (n.equals("..")) {
                throw new IllegalArgumentException("Invalid path " + asked);
            }
            names.add(fatName(n));
        }
        if (names.isEmpty()) {
            names.add(c.defaultDir);
        }
        String top = null;
        for (String d : c.dirs) {
            if (d.equalsIgnoreCase(names.get(0))) {
                top = d;
            }
        }
        if (top == null) {
            throw new IllegalArgumentException("Primary directory " + names.get(0)
                    + " not allowed for " + uri + "; allowed directories are "
                    + java.util.Arrays.toString(c.dirs));
        }
        names.set(0, top);
        return String.join("/", names) + "/";
    }

    /** "IMG (1).jpg" for "IMG.jpg" and 1. */
    static String numbered(String name, int n) {
        int dot = name.lastIndexOf('.');
        return dot > 0 ? name.substring(0, dot) + " (" + n + ")" + name.substring(dot)
                : name + " (" + n + ")";
    }

    // --- sysd ------------------------------------------------------------------

    private BrokerCodec.Caller caller(AttributionSource as) {
        return Broker.caller(mControl, as != null ? as.getPackageName() : null);
    }

    private static BrokerCodec.Message ask(BrokerCodec.Message call) throws IOException {
        Broker b = Broker.get(Broker.CALL_TIMEOUT_MS);
        if (b == null) {
            throw new IOException("sysd's broker channel is not connected");
        }
        return b.call(call, Broker.CALL_TIMEOUT_MS);
    }

    /** Opens the item's file in the caller's shared storage. */
    private static ParcelFileDescriptor open(BrokerCodec.Caller c, String path, String mode)
            throws FileNotFoundException {
        BrokerCodec.Message call = BrokerCodec.call(BrokerCodec.MEDIA_OPEN, c);
        call.uri = path;
        call.mode = mode;
        try {
            BrokerCodec.Message r = ask(call);
            if (r.kind != BrokerCodec.HANDLE) {
                throw new FileNotFoundException("sysd gave no file for " + path);
            }
            return Broker.adopt(r, mode);
        } catch (FileNotFoundException e) {
            throw e;
        } catch (IOException e) {
            FileNotFoundException f = new FileNotFoundException(e.getMessage());
            f.initCause(e);
            throw f;
        }
    }

    /** The size of the file at {@code path}, or -1 when there is none or it cannot be read. */
    private static long sizeOf(BrokerCodec.Caller c, String path) {
        try {
            return size(c, path);
        } catch (IOException | RuntimeException e) {
            return -1;
        }
    }

    /** The size of the file at {@code path}; FileNotFoundException only when sysd has none. */
    private static long size(BrokerCodec.Caller c, String path) throws IOException {
        BrokerCodec.Message call = BrokerCodec.call(BrokerCodec.MEDIA_OPEN, c);
        call.uri = path;
        call.mode = "r";
        BrokerCodec.Message r = ask(call);
        if (r.kind != BrokerCodec.HANDLE) {
            throw new IOException("sysd gave no file for " + path);
        }
        try (ParcelFileDescriptor pfd = Broker.adopt(r, "r")) {
            return pfd.getStatSize();
        }
    }

    /**
     * Reads the size of {@code r}'s file again when it may have changed; an
     * item whose file is gone goes too, as on Android, where the store sees
     * an app delete a file.
     */
    private boolean fresh(BrokerCodec.Caller c, Row r) {
        String path;
        synchronized (mRows) {
            if (!r.dirty) {
                return true;
            }
            path = r.path();
        }
        try {
            long size = size(c, path);
            synchronized (mRows) {
                r.dirty = false;
                if (r.size != size) {
                    r.size = size;
                    mRows.put(r);
                }
            }
            return true;
        } catch (FileNotFoundException e) {
            synchronized (mRows) {
                if (!r.pending) {
                    mRows.remove(r.id);
                    return false;
                }
            }
            return true;
        } catch (IOException | RuntimeException e) {
            // Not known now: as it was, and read again the next time.
            return true;
        }
    }

    /** A package listener: {@code pkg} was removed or its data cleared, its files with it. */
    Map<String, Integer> forgetPackage(String pkg) {
        int n = mRows.forget(pkg);
        return n > 0 ? Map.of("media-items", n) : Map.of();
    }

    private static void deleteFile(BrokerCodec.Caller c, String path) {
        BrokerCodec.Message call = BrokerCodec.call(BrokerCodec.MEDIA_DELETE, c);
        call.uri = path;
        try {
            ask(call);
        } catch (IOException | RuntimeException e) {
            android.util.Log.w(TAG, "cannot delete " + path + ": " + e);
        }
    }

    private void notify(Uri... uris) {
        try {
            mContent.notifyChange(uris, null, true, 0, UserHandle.USER_ALL, 0, PACKAGE);
        } catch (RuntimeException e) {
            android.util.Log.w(TAG, "notifyChange: " + e);
        }
    }

    // --- rows ------------------------------------------------------------------

    private static long now() {
        return System.currentTimeMillis() / 1000;
    }

    /** Whether the caller's item {@code r} belongs to target {@code t}. */
    private static boolean in(Row r, Target t) {
        switch (t.collection) {
            case IMAGES:
                return r.mediaType == TYPE_IMAGE;
            case VIDEO:
                return r.mediaType == TYPE_VIDEO;
            case AUDIO:
                return r.mediaType == TYPE_AUDIO;
            case DOWNLOADS:
                return r.relativePath.startsWith("Download/");
            default:
                return true;
        }
    }

    /** The caller's rows of {@code t}, matching {@code where}. */
    private List<Row> rows(int uid, Target t, Where where, int pending, int trashed) {
        List<Row> out = new ArrayList<>();
        synchronized (mRows) {
            for (Row r : mRows.rows()) {
                if (r.uid != uid || !in(r, t) || (t.id >= 0 && r.id != t.id)) {
                    continue;
                }
                if (!match(r.pending, pending) || !match(r.trashed, trashed)) {
                    continue;
                }
                if (where != null && !where.test(this, r)) {
                    continue;
                }
                out.add(r);
            }
        }
        return out;
    }

    /** MediaStore.MATCH_DEFAULT (0) and MATCH_EXCLUDE (2): not set; INCLUDE (1); ONLY (3). */
    private static boolean match(boolean flag, int mode) {
        switch (mode) {
            case MediaStore.MATCH_INCLUDE:
                return true;
            case MediaStore.MATCH_ONLY:
                return flag;
            default:
                return !flag;
        }
    }

    /** A column's value in {@code r}. */
    Object value(Row r, String column) {
        String path = StorageManagerService.volumeRoot() + "/" + r.path();
        switch (column) {
            case BaseColumns._ID:
                return r.id;
            case MediaStore.MediaColumns.DISPLAY_NAME:
                return r.displayName;
            case MediaStore.MediaColumns.MIME_TYPE:
                return r.mimeType;
            case MediaStore.MediaColumns.RELATIVE_PATH:
                return r.relativePath;
            case MediaStore.MediaColumns.DATA:
                return path;
            case MediaStore.MediaColumns.SIZE:
                return r.size;
            case MediaStore.MediaColumns.DATE_ADDED:
                return r.dateAdded;
            case MediaStore.MediaColumns.DATE_MODIFIED:
                return r.dateModified;
            case MediaStore.MediaColumns.DATE_TAKEN: {
                Object t = r.extra.get(column);
                return t instanceof Long ? t : r.dateAdded * 1000;
            }
            case MediaStore.MediaColumns.IS_PENDING:
                return r.pending ? 1 : 0;
            case MediaStore.MediaColumns.IS_TRASHED:
                return r.trashed ? 1 : 0;
            case MediaStore.MediaColumns.IS_FAVORITE:
                return r.favorite ? 1 : 0;
            case MediaStore.MediaColumns.OWNER_PACKAGE_NAME:
                return r.packageName;
            case MediaStore.MediaColumns.VOLUME_NAME:
                return MediaStore.VOLUME_EXTERNAL_PRIMARY;
            case MediaStore.Files.FileColumns.MEDIA_TYPE:
                return r.mediaType;
            case MediaStore.MediaColumns.BUCKET_DISPLAY_NAME: {
                String[] dirs = r.relativePath.split("/");
                return dirs[dirs.length - 1];
            }
            case MediaStore.MediaColumns.BUCKET_ID:
                return (long) r.relativePath.substring(0, r.relativePath.length() - 1)
                        .toLowerCase(Locale.ROOT).hashCode();
            case MediaStore.MediaColumns.TITLE: {
                Object t = r.extra.get(column);
                if (t != null) {
                    return t.toString();
                }
                int dot = r.displayName.lastIndexOf('.');
                return dot > 0 ? r.displayName.substring(0, dot) : r.displayName;
            }
            case MediaStore.MediaColumns.GENERATION_ADDED:
                return r.generationAdded;
            case MediaStore.MediaColumns.GENERATION_MODIFIED:
                return r.generationModified;
            case MediaStore.MediaColumns.IS_DOWNLOAD:
                return r.relativePath.startsWith("Download/") ? 1 : 0;
            default:
                return r.extra.get(column);
        }
    }

    /** The columns a query without a projection returns. */
    static final String[] DEFAULT_COLUMNS = {BaseColumns._ID,
            MediaStore.MediaColumns.DISPLAY_NAME, MediaStore.MediaColumns.MIME_TYPE,
            MediaStore.MediaColumns.RELATIVE_PATH, MediaStore.MediaColumns.DATA,
            MediaStore.MediaColumns.SIZE, MediaStore.MediaColumns.DATE_ADDED,
            MediaStore.MediaColumns.DATE_MODIFIED, MediaStore.MediaColumns.DATE_TAKEN,
            MediaStore.MediaColumns.IS_PENDING, MediaStore.MediaColumns.TITLE,
            MediaStore.MediaColumns.OWNER_PACKAGE_NAME,
            MediaStore.Files.FileColumns.MEDIA_TYPE};

    /** The empty result of a query: the asked columns, no rows. */
    static Cursor empty(String[] projection) {
        return new MatrixCursor(projection != null && projection.length > 0
                ? projection : new String[] {BaseColumns._ID});
    }

    // --- the provider ----------------------------------------------------------

    @Override
    public Cursor query(AttributionSource as, Uri uri, String[] projection, Bundle queryArgs,
            ICancellationSignal signal) {
        Target t = parse(uri);
        if (t == null) {
            return empty(projection);
        }
        Bundle a = queryArgs != null ? queryArgs : Bundle.EMPTY;
        Where where;
        try {
            where = Where.parse(a.getString(ContentResolver.QUERY_ARG_SQL_SELECTION),
                    a.getStringArray(ContentResolver.QUERY_ARG_SQL_SELECTION_ARGS));
        } catch (IllegalArgumentException e) {
            Missing.count(Binder.getCallingUid(), "media.selection");
            return empty(projection);
        }
        String[] cols = projection != null && projection.length > 0 ? projection
                : DEFAULT_COLUMNS;
        List<Row> rows = rows(uidFor(uri, t, Intent.FLAG_GRANT_READ_URI_PERMISSION), t, where,
                a.getInt(MediaStore.QUERY_ARG_MATCH_PENDING, MediaStore.MATCH_DEFAULT),
                a.getInt(MediaStore.QUERY_ARG_MATCH_TRASHED, MediaStore.MATCH_DEFAULT));
        if (t.id >= 0) {
            // Asked for by its address: the app may have deleted or written
            // the file itself. A list does not look at every file.
            synchronized (mRows) {
                rows.forEach(r -> r.dirty = true);
            }
        }
        if (rows.stream().anyMatch(r -> r.dirty)) {
            BrokerCodec.Caller c = mGrants.via(caller(as), uri,
                    Intent.FLAG_GRANT_READ_URI_PERMISSION);
            rows.removeIf(r -> !fresh(c, r));
        }
        String sort = a.getString(ContentResolver.QUERY_ARG_SQL_SORT_ORDER);
        int limit = a.getInt(ContentResolver.QUERY_ARG_LIMIT, -1);
        if (sort != null) {
            String[] s = sort.split("(?i)\\s+limit\\s+");
            sort = s[0];
            if (s.length > 1) {
                try {
                    limit = Integer.parseInt(s[1].trim());
                } catch (NumberFormatException e) {
                    limit = -1;
                }
            }
            Comparator<Row> cmp = order(sort);
            if (cmp != null) {
                rows.sort(cmp);
            }
        }
        int offset = Math.max(a.getInt(ContentResolver.QUERY_ARG_OFFSET, 0), 0);
        MatrixCursor out = new MatrixCursor(cols);
        for (int i = offset; i < rows.size() && (limit < 0 || i - offset < limit); i++) {
            Row r = rows.get(i);
            Object[] v = new Object[cols.length];
            for (int k = 0; k < cols.length; k++) {
                v[k] = value(r, cols[k]);
            }
            out.addRow(v);
        }
        return out;
    }

    /** An SQL ORDER BY of columns with ASC or DESC, or null. */
    private Comparator<Row> order(String sort) {
        Comparator<Row> all = null;
        for (String term : sort.split(",")) {
            String[] w = term.trim().split("\\s+");
            if (w.length == 0 || w[0].isEmpty()) {
                continue;
            }
            String col = w[0];
            boolean desc = w.length > 1 && w[1].equalsIgnoreCase("DESC");
            Comparator<Row> one = (x, y) -> compare(value(x, col), value(y, col));
            if (desc) {
                one = one.reversed();
            }
            all = all == null ? one : all.thenComparing(one);
        }
        return all;
    }

    @SuppressWarnings({"unchecked", "rawtypes"})
    static int compare(Object x, Object y) {
        if (x == null || y == null) {
            return x == null ? (y == null ? 0 : -1) : 1;
        }
        if (x instanceof Number && y instanceof Number) {
            return Double.compare(((Number) x).doubleValue(), ((Number) y).doubleValue());
        }
        return x.toString().compareToIgnoreCase(y.toString());
    }

    @Override
    public Bundle call(AttributionSource as, String authority, String method, String arg,
            Bundle extras) {
        Bundle out = new Bundle();
        switch (method) {
            case GET_VERSION_CALL:
                out.putString(Intent.EXTRA_TEXT, VERSION);
                return out;
            case GET_GENERATION_CALL:
                synchronized (mRows) {
                    out.putLong(Intent.EXTRA_INDEX, mRows.generation());
                }
                return out;
            case SCAN_FILE_CALL: {
                Uri file = extras != null ? extras.getParcelable(Intent.EXTRA_STREAM, Uri.class)
                        : null;
                out.putParcelable(Intent.EXTRA_STREAM, file != null ? scan(as, file) : null);
                return out;
            }
            case SCAN_VOLUME_CALL:
                return out;
            default:
                Missing.count(Binder.getCallingUid(), "media.call." + method);
                return null;
        }
    }

    /** The path of a file in shared storage relative to it, or null. */
    static String sharedPath(String path) {
        if (path == null) {
            return null;
        }
        String[] roots = {StorageManagerService.volumeRoot() + "/", "/storage/emulated/0/",
                "/storage/self/primary/", "/sdcard/"};
        for (String root : roots) {
            if (path.startsWith(root) && path.length() > root.length()) {
                return path.substring(root.length());
            }
        }
        return null;
    }

    /**
     * MediaStore.scanFile: the item of a file the app wrote in its shared
     * storage, added or updated; null when there is no such file.
     */
    private Uri scan(AttributionSource as, Uri file) {
        String rel = sharedPath(file.getPath());
        int slash = rel != null ? rel.lastIndexOf('/') : -1;
        if (slash <= 0) {
            return null;
        }
        BrokerCodec.Caller c = caller(as);
        long size = sizeOf(c, rel);
        if (size < 0) {
            return null;
        }
        String dir = rel.substring(0, slash + 1);
        String name = rel.substring(slash + 1);
        String mime = mimeOf(name);
        int type = mediaTypeOf(mime);
        Collection coll = type == TYPE_IMAGE ? Collection.IMAGES : type == TYPE_VIDEO
                ? Collection.VIDEO : type == TYPE_AUDIO ? Collection.AUDIO : Collection.FILES;
        Row row;
        synchronized (mRows) {
            row = null;
            for (Row r : mRows.rows()) {
                if (r.uid == c.uid && r.path().equalsIgnoreCase(rel)) {
                    row = r;
                }
            }
            if (row == null) {
                row = mRows.create(c.uid, c.packageName);
                row.relativePath = dir;
                row.displayName = name;
                row.dateAdded = now();
            }
            row.mimeType = mime;
            row.mediaType = type;
            row.size = size;
            row.dirty = false;
            row.dateModified = now();
            mRows.put(row);
        }
        Uri item = uriOf(MediaStore.VOLUME_EXTERNAL_PRIMARY, coll, row.id);
        notify(item);
        return item;
    }

    @Override
    public Uri insert(AttributionSource as, Uri uri, ContentValues values, Bundle extras) {
        Target t = parse(uri);
        if (t == null || t.id >= 0) {
            // Thumbnails, playlists and the internal volume: not kept.
            Missing.count(Binder.getCallingUid(), "media.insert");
            return null;
        }
        ContentValues v = values != null ? new ContentValues(values) : new ContentValues();
        BrokerCodec.Caller c = caller(as);
        // A legacy app names the file by its path.
        String data = v.getAsString(MediaStore.MediaColumns.DATA);
        v.remove(MediaStore.MediaColumns.DATA);
        String askedDir = v.getAsString(MediaStore.MediaColumns.RELATIVE_PATH);
        String name = v.getAsString(MediaStore.MediaColumns.DISPLAY_NAME);
        String legacy = sharedPath(data);
        if (legacy != null && legacy.lastIndexOf('/') > 0) {
            askedDir = legacy.substring(0, legacy.lastIndexOf('/') + 1);
            name = legacy.substring(legacy.lastIndexOf('/') + 1);
        } else if (data != null) {
            throw new IllegalArgumentException("Invalid path " + data);
        }
        String mime = v.getAsString(MediaStore.MediaColumns.MIME_TYPE);
        if (name == null || name.isEmpty()) {
            name = String.valueOf(System.currentTimeMillis());
        }
        name = fatName(name);
        if (mime == null || mime.isEmpty()) {
            mime = mimeOf(name);
        } else {
            mime = mime.toLowerCase(Locale.ROOT);
            // As MediaProvider: the name gets the extension of its type.
            String ext = MimeTypeMap.getSingleton().getExtensionFromMimeType(mime);
            String named = MimeTypeMap.getSingleton().getMimeTypeFromExtension(extension(name));
            if (ext != null && !mime.equals(named) && legacy == null) {
                name = name + "." + ext;
            }
        }
        if (t.collection.mimePrefix != null && !mime.startsWith(t.collection.mimePrefix)) {
            throw new IllegalArgumentException("MIME type " + mime + " cannot be inserted into "
                    + uri + "; expected MIME type under " + t.collection.mimePrefix + "*");
        }
        Collection forDir = t.collection;
        if (forDir == Collection.FILES && askedDir == null) {
            int type = mediaTypeOf(mime);
            forDir = type == TYPE_IMAGE ? Collection.IMAGES : type == TYPE_VIDEO
                    ? Collection.VIDEO : type == TYPE_AUDIO ? Collection.AUDIO : Collection.FILES;
        }
        String dir = relativePath(forDir, askedDir, uri);
        if (forDir != t.collection) {
            dir = relativePath(t.collection, dir, uri);
        }
        // A free name: not an item's, not a file's.
        String free = name;
        for (int n = 1; taken(c, dir + free) && n < 1000; n++) {
            free = numbered(name, n);
        }
        Row row;
        synchronized (mRows) {
            row = mRows.create(c.uid, c.packageName);
            row.relativePath = dir;
            row.displayName = free;
            row.mimeType = mime;
            row.mediaType = t.collection.mediaType >= 0 ? t.collection.mediaType
                    : mediaTypeOf(mime);
            Integer pending = v.getAsInteger(MediaStore.MediaColumns.IS_PENDING);
            row.pending = pending != null && pending != 0;
            Integer favorite = v.getAsInteger(MediaStore.MediaColumns.IS_FAVORITE);
            row.favorite = favorite != null && favorite != 0;
            row.dateAdded = now();
            row.dateModified = row.dateAdded;
            for (String k : new String[] {MediaStore.MediaColumns.DISPLAY_NAME,
                    MediaStore.MediaColumns.MIME_TYPE, MediaStore.MediaColumns.RELATIVE_PATH,
                    MediaStore.MediaColumns.IS_PENDING, MediaStore.MediaColumns.IS_FAVORITE,
                    BaseColumns._ID, MediaStore.MediaColumns.SIZE,
                    MediaStore.MediaColumns.DATE_ADDED, MediaStore.MediaColumns.OWNER_PACKAGE_NAME,
                    MediaStore.Files.FileColumns.MEDIA_TYPE}) {
                v.remove(k);
            }
            for (String k : v.keySet()) {
                extra(row, k, v);
            }
            mRows.put(row);
        }
        // The file exists from the insert, as on Android.
        long size = legacy != null ? sizeOf(c, row.path()) : -1;
        if (size < 0) {
            try (ParcelFileDescriptor pfd = open(c, row.path(), legacy != null ? "rw" : "w")) {
                size = 0;
            } catch (IOException | RuntimeException e) {
                mRows.remove(row.id);
                throw new IllegalStateException("Failed to create " + row.path() + ": "
                        + e.getMessage(), e);
            }
        }
        synchronized (mRows) {
            if (row.size != size) {
                row.size = size;
                mRows.put(row);
            }
        }
        Uri item = uriOf(t.volume, t.collection, row.id);
        if (!row.pending) {
            notify(item, collectionUri(t.volume, t.collection));
        }
        return item;
    }

    /** Whether {@code path} is an item's or a file's of the caller. */
    private boolean taken(BrokerCodec.Caller c, String path) {
        synchronized (mRows) {
            for (Row r : mRows.rows()) {
                if (r.uid == c.uid && r.path().equalsIgnoreCase(path)) {
                    return true;
                }
            }
        }
        return sizeOf(c, path) >= 0;
    }

    @Override
    public int bulkInsert(AttributionSource as, Uri uri, ContentValues[] values) {
        int n = 0;
        for (ContentValues v : values) {
            if (insert(as, uri, v, null) != null) {
                n++;
            }
        }
        return n;
    }

    /** The caller's rows an update or delete applies to (pending and trashed too). */
    private List<Row> targets(Uri uri, Bundle extras) {
        Target t = parse(uri);
        if (t == null) {
            return new ArrayList<>();
        }
        Bundle a = extras != null ? extras : Bundle.EMPTY;
        Where where;
        try {
            where = Where.parse(a.getString(ContentResolver.QUERY_ARG_SQL_SELECTION),
                    a.getStringArray(ContentResolver.QUERY_ARG_SQL_SELECTION_ARGS));
        } catch (IllegalArgumentException e) {
            // A selection this store cannot read changes nothing.
            Missing.count(Binder.getCallingUid(), "media.selection");
            return new ArrayList<>();
        }
        return rows(Binder.getCallingUid(), t, where, MediaStore.MATCH_INCLUDE,
                MediaStore.MATCH_INCLUDE);
    }

    @Override
    public int delete(AttributionSource as, Uri uri, Bundle extras) {
        List<Row> rows = targets(uri, extras);
        if (rows.isEmpty()) {
            return 0;
        }
        BrokerCodec.Caller c = caller(as);
        for (Row r : rows) {
            mRows.remove(r.id);
            deleteFile(c, r.path());
        }
        notify(uri);
        return rows.size();
    }

    @Override
    public int update(AttributionSource as, Uri uri, ContentValues values, Bundle extras) {
        List<Row> rows = targets(uri, extras);
        if (rows.isEmpty() || values == null) {
            return 0;
        }
        BrokerCodec.Caller c = null;
        for (Row r : rows) {
            boolean wasPending;
            synchronized (mRows) {
                wasPending = r.pending;
                for (String k : values.keySet()) {
                    switch (k) {
                        case MediaStore.MediaColumns.IS_PENDING: {
                            Integer p = values.getAsInteger(k);
                            r.pending = p != null && p != 0;
                            break;
                        }
                        case MediaStore.MediaColumns.IS_TRASHED: {
                            Integer p = values.getAsInteger(k);
                            r.trashed = p != null && p != 0;
                            break;
                        }
                        case MediaStore.MediaColumns.IS_FAVORITE: {
                            Integer p = values.getAsInteger(k);
                            r.favorite = p != null && p != 0;
                            break;
                        }
                        case MediaStore.MediaColumns.MIME_TYPE:
                        case MediaStore.MediaColumns.DISPLAY_NAME:
                        case MediaStore.MediaColumns.RELATIVE_PATH:
                        case MediaStore.MediaColumns.DATA:
                        case BaseColumns._ID:
                        case MediaStore.MediaColumns.SIZE:
                        case MediaStore.MediaColumns.OWNER_PACKAGE_NAME:
                            // Moving or renaming the file: not done.
                            Missing.count(r.uid, "media.update." + k);
                            break;
                        default:
                            extra(r, k, values);
                    }
                }
                r.dateModified = now();
                mRows.put(r);
            }
            if (wasPending && !r.pending) {
                // Published: the file is final, as MediaProvider rescans it.
                if (c == null) {
                    c = caller(as);
                }
                synchronized (mRows) {
                    r.dirty = true;
                }
                fresh(c, r);
            }
        }
        notify(uri);
        return rows.size();
    }

    /** Another column of the app: a number or a text. */
    private static void extra(Row r, String column, ContentValues v) {
        Object x = v.get(column);
        if (x == null) {
            r.extra.remove(column);
        } else if (x instanceof Number || x instanceof Boolean) {
            r.extra.put(column, v.getAsLong(column) != null ? v.getAsLong(column)
                    : Boolean.TRUE.equals(x) ? 1L : 0L);
        } else {
            r.extra.put(column, v.getAsString(column));
        }
    }

    @Override
    public ContentProviderResult[] applyBatch(AttributionSource as, String authority,
            ArrayList<ContentProviderOperation> operations) {
        ContentProviderResult[] out = new ContentProviderResult[operations.size()];
        for (int i = 0; i < out.length; i++) {
            ContentProviderOperation op = operations.get(i);
            Uri uri = op.getUri();
            if (op.isInsert()) {
                out[i] = new ContentProviderResult(insert(as, uri,
                        op.resolveValueBackReferences(out, i), null));
            } else if (op.isUpdate()) {
                out[i] = new ContentProviderResult(update(as, uri,
                        op.resolveValueBackReferences(out, i), selection(op, out, i)));
            } else if (op.isDelete()) {
                out[i] = new ContentProviderResult(delete(as, uri, selection(op, out, i)));
            } else {
                out[i] = new ContentProviderResult(0);
            }
        }
        return out;
    }

    private static Bundle selection(ContentProviderOperation op, ContentProviderResult[] back,
            int i) {
        return op.resolveExtrasBackReferences(back, i);
    }

    /** Whose items the caller sees at {@code uri}: its own, or those of the app that granted it. */
    private int uidFor(Uri uri, Target t, int modeFlags) {
        int uid = Binder.getCallingUid();
        return t.id < 0 ? uid : mGrants.via(new BrokerCodec.Caller(uid, null), uri, modeFlags).uid;
    }

    private Row row(Uri uri, int modeFlags) throws FileNotFoundException {
        Target t = parse(uri);
        if (t == null || t.id < 0) {
            throw new FileNotFoundException("no media item " + uri);
        }
        return row(uri, t, uidFor(uri, t, modeFlags));
    }

    /** The item {@code t} of {@code uri} as the app {@code uid} sees it. */
    private Row row(Uri uri, Target t, int uid) throws FileNotFoundException {
        List<Row> rows = rows(uid, t, null, MediaStore.MATCH_INCLUDE,
                MediaStore.MATCH_INCLUDE);
        if (rows.isEmpty()) {
            throw new FileNotFoundException("no media item " + uri);
        }
        return rows.get(0);
    }

    @Override
    public String getType(AttributionSource as, Uri uri) {
        Target t = parse(uri);
        if (t == null) {
            return null;
        }
        if (t.id < 0) {
            switch (t.collection) {
                case IMAGES:
                    return "vnd.android.cursor.dir/image";
                case VIDEO:
                    return "vnd.android.cursor.dir/video";
                case AUDIO:
                    return "vnd.android.cursor.dir/audio";
                default:
                    return null;
            }
        }
        try {
            return row(uri, Intent.FLAG_GRANT_READ_URI_PERMISSION).mimeType;
        } catch (FileNotFoundException e) {
            return null;
        }
    }

    @Override
    public void getTypeAsync(AttributionSource as, Uri uri, RemoteCallback callback) {
        Bundle b = new Bundle();
        b.putString(ContentResolver.REMOTE_CALLBACK_RESULT, getType(as, uri));
        callback.sendResult(b);
    }

    @Override
    public void getTypeAnonymousAsync(Uri uri, RemoteCallback callback) {
        getTypeAsync(null, uri, callback);
    }

    @Override
    public String[] getStreamTypes(AttributionSource as, Uri uri, String mimeTypeFilter) {
        String type = getType(as, uri);
        if (type == null || type.startsWith("vnd.android.cursor.")) {
            return null;
        }
        return ClipDescription.compareMimeTypes(type, mimeTypeFilter) ? new String[] {type} : null;
    }

    @Override
    public ParcelFileDescriptor openFile(AttributionSource as, Uri uri, String mode,
            ICancellationSignal signal) throws FileNotFoundException {
        String m = mode == null || mode.isEmpty() ? "r" : mode;
        int flags = UriGrants.modeFlags(m);
        return open(mGrants.via(caller(as), uri, flags), row(uri, flags), m);
    }

    /** Opens the file of {@code r} in mode {@code m}; one opened to be written has changed. */
    private ParcelFileDescriptor open(BrokerCodec.Caller c, Row r, String m)
            throws FileNotFoundException {
        ParcelFileDescriptor pfd = open(c, r.path(), m);
        if (!m.equals("r")) {
            synchronized (mRows) {
                r.dirty = true;
                r.dateModified = now();
            }
        }
        return pfd;
    }

    @Override
    public ParcelFileDescriptor openFor(BrokerCodec.Caller caller, Uri uri, String mode)
            throws FileNotFoundException {
        Target t = parse(uri);
        if (t == null || t.id < 0) {
            throw new FileNotFoundException("no media item " + uri);
        }
        BrokerCodec.Caller c = mGrants.via(caller, uri, UriGrants.modeFlags(mode));
        return open(c, row(uri, t, c.uid), mode);
    }

    @Override
    public String[] describeFor(BrokerCodec.Caller caller, Uri uri) {
        Target t = parse(uri);
        if (t != null && t.id >= 0) {
            try {
                Row r = row(uri, t, mGrants.via(caller, uri,
                        Intent.FLAG_GRANT_READ_URI_PERMISSION).uid);
                return new String[] {r.displayName, r.mimeType};
            } catch (FileNotFoundException e) {
                // openFor fails the same way, and says so.
            }
        }
        return new String[2];
    }

    @Override
    public AssetFileDescriptor openAssetFile(AttributionSource as, Uri uri, String mode,
            ICancellationSignal signal) throws FileNotFoundException {
        ParcelFileDescriptor pfd = openFile(as, uri, mode, signal);
        return new AssetFileDescriptor(pfd, 0, AssetFileDescriptor.UNKNOWN_LENGTH);
    }

    /** The item itself for a type it has (no thumbnails are made). */
    @Override
    public AssetFileDescriptor openTypedAssetFile(AttributionSource as, Uri uri,
            String mimeTypeFilter, Bundle opts, ICancellationSignal signal)
            throws FileNotFoundException {
        Row r = row(uri, Intent.FLAG_GRANT_READ_URI_PERMISSION);
        if (!ClipDescription.compareMimeTypes(r.mimeType, mimeTypeFilter)) {
            throw new FileNotFoundException("no " + mimeTypeFilter + " for " + uri);
        }
        return openAssetFile(as, uri, "r", signal);
    }

    @Override
    public int checkUriPermission(AttributionSource as, Uri uri, int uid, int modeFlags) {
        return holds(uri, uid, modeFlags) ? PackageManager.PERMISSION_GRANTED
                : PackageManager.PERMISSION_DENIED;
    }

    /** An app has the items it made. */
    @Override
    public boolean holds(Uri uri, int uid, int modeFlags) {
        Target t = parse(uri);
        if (t != null && t.id >= 0) {
            synchronized (mRows) {
                Row r = mRows.get(t.id);
                if (r != null && r.uid == uid) {
                    return true;
                }
            }
        }
        return false;
    }

    @Override
    public ICancellationSignal createCancellationSignal() {
        // Never null: ContentProviderNative sends its binder. Queries here
        // are short, so a cancelled one just finishes.
        return android.os.CancellationSignal.createTransport();
    }

    @Override
    public Uri canonicalize(AttributionSource as, Uri uri) {
        return null;
    }

    @Override
    public void canonicalizeAsync(AttributionSource as, Uri uri, RemoteCallback callback) {
        Bundle b = new Bundle();
        b.putParcelable(ContentResolver.REMOTE_CALLBACK_RESULT, null);
        callback.sendResult(b);
    }

    @Override
    public Uri uncanonicalize(AttributionSource as, Uri uri) {
        return uri;
    }

    @Override
    public void uncanonicalizeAsync(AttributionSource as, Uri uri, RemoteCallback callback) {
        Bundle b = new Bundle();
        b.putParcelable(ContentResolver.REMOTE_CALLBACK_RESULT, uri);
        callback.sendResult(b);
    }

    @Override
    public boolean refresh(AttributionSource as, Uri uri, Bundle extras,
            ICancellationSignal signal) {
        return false;
    }

    /**
     * The SQL selections apps pass to the media store, evaluated on rows:
     * terms joined by AND, each {@code column = ?}, {@code !=}, {@code <},
     * {@code >}, {@code <=}, {@code >=}, {@code LIKE ?}, {@code IN (?, ?)},
     * {@code IS NULL} or {@code IS NOT NULL}, with {@code ?} or a literal.
     * Anything else throws {@code IllegalArgumentException}.
     */
    static final class Where {
        private final List<String[]> mTerms = new ArrayList<>();
        private final List<Object[]> mArgs = new ArrayList<>();

        private static final java.util.regex.Pattern TERM = java.util.regex.Pattern.compile(
                "(?i)\\s*\\(?\\s*([A-Za-z_][A-Za-z0-9_]*)\\s*(=|==|!=|<>|<=|>=|<|>|LIKE|NOT LIKE"
                + "|IN|IS NOT NULL|IS NULL)\\s*(.*?)\\s*\\)?\\s*");

        static Where parse(String selection, String[] args) {
            if (selection == null || selection.isBlank()) {
                return null;
            }
            Where w = new Where();
            int next = 0;
            for (String term : selection.split("(?i)\\s+AND\\s+")) {
                java.util.regex.Matcher m = TERM.matcher(term);
                if (!m.matches()) {
                    throw new IllegalArgumentException("selection " + selection);
                }
                String col = m.group(1);
                String op = m.group(2).toUpperCase(Locale.ROOT).replaceAll("\\s+", " ");
                String rhs = m.group(3);
                List<Object> vals = new ArrayList<>();
                if (op.equals("IN")) {
                    String in = rhs.replaceAll("^\\(|\\)$", "");
                    for (String x : in.split(",")) {
                        Object[] one = literal(x.trim(), args, next);
                        if (one[1] != null) {
                            next++;
                        }
                        vals.add(one[0]);
                    }
                } else if (!op.startsWith("IS")) {
                    Object[] one = literal(rhs, args, next);
                    if (one[1] != null) {
                        next++;
                    }
                    vals.add(one[0]);
                } else if (!rhs.isEmpty()) {
                    throw new IllegalArgumentException("selection " + selection);
                }
                w.mTerms.add(new String[] {col, op});
                w.mArgs.add(vals.toArray());
            }
            return w;
        }

        /** {value, non-null when it used an argument}. */
        private static Object[] literal(String s, String[] args, int next) {
            if (s.equals("?")) {
                if (args == null || next >= args.length) {
                    throw new IllegalArgumentException("too few selection arguments");
                }
                return new Object[] {args[next], Boolean.TRUE};
            }
            if (s.length() >= 2 && s.startsWith("'") && s.endsWith("'")) {
                return new Object[] {s.substring(1, s.length() - 1).replace("''", "'"), null};
            }
            try {
                return new Object[] {Long.parseLong(s), null};
            } catch (NumberFormatException e) {
                throw new IllegalArgumentException("selection value " + s);
            }
        }

        boolean test(MediaStoreProvider p, Row r) {
            for (int i = 0; i < mTerms.size(); i++) {
                String col = mTerms.get(i)[0];
                String op = mTerms.get(i)[1];
                Object have = p.value(r, col);
                Object[] want = mArgs.get(i);
                boolean ok;
                switch (op) {
                    case "IS NULL":
                        ok = have == null;
                        break;
                    case "IS NOT NULL":
                        ok = have != null;
                        break;
                    case "IN":
                        ok = false;
                        for (Object x : want) {
                            ok |= have != null && same(have, x);
                        }
                        break;
                    case "LIKE":
                    case "NOT LIKE":
                        ok = have != null && like(have.toString(), want[0].toString());
                        if (op.equals("NOT LIKE")) {
                            ok = have != null && !ok;
                        }
                        break;
                    default: {
                        if (have == null) {
                            ok = false;
                            break;
                        }
                        int c = cmp(have, want[0]);
                        ok = switch (op) {
                            case "=", "==" -> c == 0;
                            case "!=", "<>" -> c != 0;
                            case "<" -> c < 0;
                            case ">" -> c > 0;
                            case "<=" -> c <= 0;
                            default -> c >= 0;
                        };
                    }
                }
                if (!ok) {
                    return false;
                }
            }
            return true;
        }

        private static int cmp(Object have, Object want) {
            if (have instanceof Number) {
                try {
                    return Double.compare(((Number) have).doubleValue(),
                            Double.parseDouble(want.toString()));
                } catch (NumberFormatException e) {
                    return have.toString().compareTo(want.toString());
                }
            }
            return have.toString().compareTo(want.toString());
        }

        private static boolean same(Object have, Object want) {
            return cmp(have, want) == 0;
        }

        /** SQLite's LIKE: % and _, ASCII case folded. */
        static boolean like(String s, String pattern) {
            StringBuilder re = new StringBuilder("(?is)");
            for (char ch : pattern.toCharArray()) {
                if (ch == '%') {
                    re.append(".*");
                } else if (ch == '_') {
                    re.append('.');
                } else {
                    re.append(java.util.regex.Pattern.quote(String.valueOf(ch)));
                }
            }
            return s.matches(re.toString());
        }
    }
}
