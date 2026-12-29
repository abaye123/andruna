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
import android.os.SystemClock;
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

    /**
     * Opens the item's file in the shared storage of {@code c} for {@code
     * reader}, which is another app when {@code c} granted it the item: sysd
     * leaves out where it was taken when the reader may not know it.
     */
    private static ParcelFileDescriptor open(BrokerCodec.Caller c, String path, String mode,
            BrokerCodec.Caller reader) throws FileNotFoundException {
        BrokerCodec.Message call = BrokerCodec.call(BrokerCodec.MEDIA_OPEN, c);
        call.uri = path;
        call.mode = mode;
        call.name = reader.packageName;
        try {
            BrokerCodec.Message r = WhenReady.ask(() -> ask(call), SystemClock::sleep);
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

    // --- the files of all apps (ADR 0255, ADR 0256) -----------------------------

    /**
     * The directories that are in the user's folders, where sysd's index sees
     * them (user_folders.rs, MAPPED).
     */
    private static final java.util.Set<String> INDEXED = java.util.Set.of("Download",
            "Pictures", "Movies", "Music", "Documents", "DCIM", "Recordings");
    /** The columns a selection may name. */
    private static final java.util.Set<String> COLUMNS = columns();

    private static java.util.Set<String> columns() {
        java.util.Set<String> out = new java.util.HashSet<>();
        for (Class<?> c : new Class<?>[] {MediaStore.Images.ImageColumns.class,
                MediaStore.Video.VideoColumns.class, MediaStore.Audio.AudioColumns.class,
                MediaStore.Files.FileColumns.class, MediaStore.DownloadColumns.class}) {
            for (java.lang.reflect.Field f : c.getFields()) {
                try {
                    if (f.getType() == String.class) {
                        out.add(((String) f.get(null)).toLowerCase(Locale.ROOT));
                    }
                } catch (IllegalAccessException | RuntimeException e) {
                    // No column.
                }
            }
        }
        return out;
    }

    /** Below an app's shared storage: the folders of all apps. */
    private static final String TREE = "Andruna/";
    /** Serializes the questions to sysd's index and the renames beside them. */
    private final Object mSync = new Object();
    private Broker mNoticeSource;
    /**
     * The items of other apps that the user let an app change ({@code
     * MediaStore.create*Request}).
     */
    private final MediaChanges.Allowed mAllowed = new MediaChanges.Allowed();

    /** An app that asks, and what it may do with other apps' items. */
    private static final class Viewer {
        final BrokerCodec.Caller app;
        final int access;
        /** Another app that it granted the item asks. */
        final boolean granted;

        Viewer(BrokerCodec.Caller app, int access, boolean granted) {
            this.app = app;
            this.access = access;
            this.granted = granted;
        }

        boolean owns(Row r) {
            return r.uid == app.uid;
        }

        /** Whether the app sees {@code r}, as sysd shows it the file. */
        boolean sees(Row r) {
            if (owns(r)) {
                return true;
            }
            if (r.folder.isEmpty() || r.file == null || r.pending) {
                return false;
            }
            int bit = switch (r.file.kind) {
                case TYPE_IMAGE -> MediaWire.IMAGES;
                case TYPE_VIDEO -> MediaWire.VIDEO;
                case TYPE_AUDIO -> MediaWire.AUDIO;
                default -> MediaWire.OTHER;
            };
            return (access & bit) != 0;
        }

        /** Where sysd finds the file of {@code r} for this app. */
        String path(Row r) {
            return owns(r) ? r.path() : TREE + r.folder + "/" + r.path();
        }
    }

    private MediaWire.Response media(BrokerCodec.Caller c, byte[] request, long timeoutMs)
            throws IOException {
        Broker b = Broker.get(Broker.CALL_TIMEOUT_MS);
        if (b == null) {
            throw new IOException("sysd's broker channel is not connected");
        }
        synchronized (this) {
            if (mNoticeSource != b) {
                mNoticeSource = b;
                b.addNoticeListener(m -> {
                    if (m.kind == BrokerCodec.MEDIA_CHANGED) {
                        changed();
                    }
                });
            }
        }
        BrokerCodec.Message call = BrokerCodec.call(BrokerCodec.MEDIA, c);
        call.data = request;
        BrokerCodec.Message r = b.call(call, timeoutMs);
        if (r.kind != BrokerCodec.MEDIA_REPLY) {
            throw new IOException("no media answer");
        }
        try {
            return MediaWire.decode(r.data);
        } catch (MediaWire.DecodeException e) {
            throw new IOException(e);
        }
    }

    /**
     * The app {@code c} as sysd says now; what sysd does not say, the app
     * may not do.
     */
    private Viewer viewer(BrokerCodec.Caller c) {
        return viewer(c, c);
    }

    /** {@link #viewer(BrokerCodec.Caller)} of {@code c}, for {@code own} that asks. */
    private Viewer viewer(BrokerCodec.Caller own, BrokerCodec.Caller c) {
        int access = 0;
        try {
            access = media(c, MediaWire.access(), Broker.CALL_TIMEOUT_MS).access;
        } catch (IOException | RuntimeException e) {
            android.util.Log.w(TAG, "access of " + c.packageName + ": " + e);
        }
        return new Viewer(c, access, own.uid != c.uid);
    }

    /** Asks sysd's index for what changed. Without it the items stay as they were. */
    private void sync(BrokerCodec.Caller c) {
        synchronized (mSync) {
            try {
                MediaWire.Response r;
                do {
                    r = media(c, MediaWire.sync(mRows.session(), mRows.upto()),
                            Broker.CALL_TIMEOUT_MS);
                    if (r.kind != MediaWire.ITEMS) {
                        throw new IOException("no items");
                    }
                    mRows.merge(r);
                } while (r.more);
                look();
            } catch (IOException | RuntimeException e) {
                // From the beginning the next time: a part may be missing.
                mRows.resync();
                android.util.Log.w(TAG, "the media index: " + e);
            }
        }
    }

    /** The most files that one question of an app has sysd asked for. */
    private static final int LOOK_AT = 100;

    /**
     * Asks sysd for the files of items that its index does not have any more:
     * those that apps deleted by their paths go, however many, a few with each
     * question. On a thread of its own: a drive that does not answer must not
     * stop the questions of all apps.
     */
    private void look() {
        if (mRows.lost(1).isEmpty() || !mLooking.compareAndSet(false, true)) {
            return;
        }
        Thread t = new Thread(() -> {
            try {
                lookNow();
            } finally {
                mLooking.set(false);
            }
        }, "andruna-media-lost");
        t.setDaemon(true);
        t.start();
    }

    private final java.util.concurrent.atomic.AtomicBoolean mLooking =
            new java.util.concurrent.atomic.AtomicBoolean();

    private void lookNow() {
        for (Row r : mRows.lost(LOOK_AT)) {
            BrokerCodec.Caller owner;
            String path;
            synchronized (mRows) {
                owner = new BrokerCodec.Caller(r.uid, r.packageName);
                path = r.path();
            }
            Boolean there = null;
            try {
                size(owner, path);
                there = true;
            } catch (FileNotFoundException e) {
                there = false;
            } catch (IOException | RuntimeException e) {
                // Its drive is away, or it is in use: another time.
            }
            mRows.looked(r, path, there);
            if (there == null) {
                // The others are perhaps on the same drive.
                break;
            }
        }
    }

    /** Files changed: who watches a collection looks again. */
    private void changed() {
        List<Uri> all = new ArrayList<>();
        for (String volume : new String[] {MediaStore.VOLUME_EXTERNAL,
                MediaStore.VOLUME_EXTERNAL_PRIMARY}) {
            for (Collection c : Collection.values()) {
                all.add(collectionUri(volume, c));
            }
        }
        notify(all.toArray(new Uri[0]));
    }

    /** The app's process ended, or it is gone: what the user allowed it ends. */
    @Override
    public void appEnded(int uid) {
        mAllowed.ended(uid);
    }

    /** Whether {@code v} may change {@code r} without a question. */
    private boolean writes(Viewer v, Row r) {
        return v.owns(r) || v.sees(r) && ((v.access & MediaWire.WRITE) != 0
                || mAllowed.has(v.app.uid, r.id));
    }

    /** What an app gets that may not change {@code uri}: the way to ask the user. */
    private SecurityException ask(Viewer v, Uri uri) {
        // Not in the name of the app that granted the item: the user would
        // allow that one.
        android.app.PendingIntent request = mRequests != null && !v.granted
                ? mRequests.refusal(v.app, uri) : null;
        String message = v.app.packageName + " has no access to " + uri;
        if (request == null) {
            return new SecurityException(message);
        }
        android.app.RemoteAction action = new android.app.RemoteAction(
                android.graphics.drawable.Icon.createWithResource("android",
                        android.R.drawable.ic_menu_edit), "", "", request);
        return new android.app.RecoverableSecurityException(new SecurityException(message),
                "", action);
    }

    private MediaRequests mRequests;

    /** The requests an app makes for other apps' items; set once, at the start. */
    void setRequests(MediaRequests requests) {
        mRequests = requests;
    }

    /**
     * The user is asked whether the app {@code c} may do {@code action} with
     * the items {@code uris}, and it is done; waits for the answer.
     */
    boolean request(BrokerCodec.Caller c, int action, List<Uri> uris, boolean on)
            throws IOException {
        int process = mAllowed.process(c.uid);
        sync(c);
        Viewer v = viewer(c);
        // Each once, however often the app names it.
        java.util.Map<Row, Uri> rows = new java.util.LinkedHashMap<>();
        List<String> foreign = new ArrayList<>();
        for (Uri u : uris) {
            Target t = parse(u);
            Row r = t != null && t.id >= 0 ? find(t) : null;
            if (r == null || !v.sees(r)) {
                throw new FileNotFoundException("no media item " + u);
            }
            if (rows.put(r, u) == null && !writes(v, r)) {
                foreign.add(v.path(r));
            }
        }
        // As long as the user takes.
        if (!foreign.isEmpty() && !media(c, MediaWire.ask(wireAction(action, on), foreign), 0)
                .answer) {
            return false;
        }
        switch (action) {
            case MediaRequests.WRITE:
                List<Long> ids = new ArrayList<>();
                rows.keySet().forEach(r -> ids.add(r.id));
                if (!mAllowed.add(c.uid, process, ids)) {
                    return false;
                }
                break;
            case MediaRequests.DELETE:
                List<Row> done = MediaChanges.each(rows.keySet(), r -> remove(v, r), (r, e) ->
                        android.util.Log.w(TAG, "cannot delete a file: " + e.getClass().getSimpleName()));
                if (!done.isEmpty()) {
                    List<Uri> gone = new ArrayList<>();
                    done.forEach(r -> gone.add(rows.get(r)));
                    notify(gone.toArray(new Uri[0]));
                }
                return done.size() == rows.size();
            default:
                synchronized (mRows) {
                    for (Row r : rows.keySet()) {
                        if (action == MediaRequests.TRASH) {
                            r.trashed = on;
                        } else {
                            r.favorite = on;
                        }
                        mRows.change(r);
                    }
                }
        }
        notify(uris.toArray(new Uri[0]));
        return true;
    }

    private static int wireAction(int action, boolean on) {
        return switch (action) {
            case MediaRequests.DELETE -> MediaWire.ACTION_DELETE;
            case MediaRequests.TRASH -> on ? MediaWire.ACTION_TRASH : MediaWire.ACTION_UNTRASH;
            case MediaRequests.FAVORITE -> on ? MediaWire.ACTION_FAVORITE
                    : MediaWire.ACTION_UNFAVORITE;
            default -> MediaWire.ACTION_WRITE;
        };
    }

    private Row find(Target t) {
        synchronized (mRows) {
            Row r = mRows.get(t.id);
            return r != null && in(r, t) ? r : null;
        }
    }

    /** Deletes the file of {@code r} and, once it is gone, the item. */
    private void remove(Viewer v, Row r) throws IOException {
        BrokerCodec.Message call = BrokerCodec.call(BrokerCodec.MEDIA_DELETE, v.app);
        call.uri = v.path(r);
        try {
            ask(call);
        } catch (FileNotFoundException e) {
            if (!v.owns(r)) {
                // Gone, or not this app's to see any more: the index tells.
                throw e;
            }
        } catch (SecurityException e) {
            if (v.owns(r)) {
                throw new IOException(e);
            }
            throw e;
        }
        synchronized (mRows) {
            mRows.gone(r);
            mRows.remove(r.id);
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
        call.name = c.packageName;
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
    private boolean fresh(Viewer v, Row r) {
        BrokerCodec.Caller c = v.app;
        String path;
        synchronized (mRows) {
            if (!r.dirty) {
                return true;
            }
            path = v.path(r);
        }
        try {
            long size = size(c, path);
            synchronized (mRows) {
                r.dirty = false;
                if (r.size != size) {
                    r.size = size;
                    mRows.change(r);
                }
            }
            return true;
        } catch (FileNotFoundException e) {
            synchronized (mRows) {
                if (!v.owns(r)) {
                    // Perhaps only for this app.
                    return false;
                }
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

    /**
     * A package listener: {@code pkg} was removed or its data cleared, its
     * files with it but for those in the user's folders.
     */
    Map<String, Integer> forgetPackage(String pkg) {
        int n = mRows.forget(pkg);
        return n > 0 ? Map.of("media-items", n) : Map.of();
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

    /**
     * The rows of {@code t} that {@code v} sees, matching {@code where} and
     * the {@code MATCH_*} arguments {@code a}. As on Android, items that are
     * pending or in the trash belong to it only when they are asked for, and
     * an item's own address always means it.
     */
    private List<Row> rows(Viewer v, Target t, MediaSelection where, Bundle a) {
        if (where != null && where.uses(MediaStore.MediaColumns.SIZE)) {
            // The size of a file written since is not known before it is read.
            List<Row> written = new ArrayList<>();
            for (Row r : rows(v, t, null, a)) {
                if (r.dirty) {
                    written.add(r);
                }
            }
            written.forEach(r -> fresh(v, r));
        }
        int all = MediaStore.MATCH_INCLUDE;
        int pending = t.id >= 0 ? all : a.getInt(MediaStore.QUERY_ARG_MATCH_PENDING,
                MediaStore.MATCH_DEFAULT);
        int trashed = t.id >= 0 ? all : a.getInt(MediaStore.QUERY_ARG_MATCH_TRASHED,
                MediaStore.MATCH_DEFAULT);
        // Favorites are taken with the others by default.
        int favorite = a.getInt(MediaStore.QUERY_ARG_MATCH_FAVORITE, MediaStore.MATCH_DEFAULT);
        if (t.id >= 0 || favorite == MediaStore.MATCH_DEFAULT) {
            favorite = all;
        }
        List<Row> out = new ArrayList<>();
        synchronized (mRows) {
            for (Row r : mRows.rows()) {
                if (!v.sees(r) || !in(r, t) || (t.id >= 0 && r.id != t.id)) {
                    continue;
                }
                if (!match(r.pending, pending) || !match(r.trashed, trashed)
                        || !match(r.favorite, favorite)) {
                    continue;
                }
                if (where != null && !where.test(c -> value(v, r, c))) {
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
    private Object value(Viewer v, Row r, String column) {
        MediaWire.Item f = r.file;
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
                return StorageManagerService.volumeRoot() + "/" + v.path(r);
            case MediaStore.MediaColumns.SIZE:
                return r.size;
            case MediaStore.MediaColumns.DATE_ADDED:
                return r.dateAdded;
            case MediaStore.MediaColumns.DATE_MODIFIED:
                return r.dateModified;
            case MediaStore.MediaColumns.DATE_TAKEN: {
                Object t = r.extra.get(column);
                if (t instanceof Long) {
                    return t;
                }
                return f != null && f.takenMs != 0 ? f.takenMs : r.dateAdded * 1000;
            }
            case MediaStore.MediaColumns.IS_PENDING:
                return r.pending ? 1 : 0;
            case MediaStore.MediaColumns.IS_TRASHED:
                return r.trashed ? 1 : 0;
            case MediaStore.MediaColumns.IS_FAVORITE:
                return r.favorite ? 1 : 0;
            case MediaStore.MediaColumns.OWNER_PACKAGE_NAME:
                // As Android for an app it hides from the asking one.
                return v.owns(r) ? r.packageName : null;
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
                if (f != null && !f.title.isEmpty()) {
                    return f.title;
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
            case MediaStore.MediaColumns.WIDTH:
                return f != null && f.width > 0 ? (Object) (long) f.width : r.extra.get(column);
            case MediaStore.MediaColumns.HEIGHT:
                return f != null && f.height > 0 ? (Object) (long) f.height
                        : r.extra.get(column);
            case MediaStore.MediaColumns.RESOLUTION:
                return f != null && f.width > 0 ? f.width + "\u00d7" + f.height
                        : r.extra.get(column);
            case MediaStore.MediaColumns.ORIENTATION:
                return f != null && f.width > 0 ? (Object) (long) f.orientation
                        : r.extra.get(column);
            case MediaStore.MediaColumns.DURATION:
                return f != null && f.durationMs > 0 ? (Object) f.durationMs
                        : r.extra.get(column);
            case MediaStore.MediaColumns.ARTIST:
                return named(r, column, f != null ? f.artist : "", MediaStore.UNKNOWN_STRING);
            case MediaStore.MediaColumns.ALBUM: {
                String[] dirs = r.relativePath.split("/");
                return named(r, column, f != null ? f.album : "", dirs[dirs.length - 1]);
            }
            case MediaStore.Audio.AudioColumns.IS_MUSIC:
                return r.mediaType == TYPE_AUDIO && r.relativePath.startsWith("Music/") ? 1 : 0;
            default:
                return r.extra.get(column);
        }
    }

    /** An audio or video file's artist or album: the app's, the file's, or {@code other}. */
    private static Object named(Row r, String column, String file, String other) {
        Object set = r.extra.get(column);
        if (set != null || r.mediaType != TYPE_AUDIO && r.mediaType != TYPE_VIDEO) {
            return set;
        }
        return file.isEmpty() ? other : file;
    }

    /** The columns a query without a projection returns. */
    static final String[] DEFAULT_COLUMNS = {BaseColumns._ID,
            MediaStore.MediaColumns.DISPLAY_NAME, MediaStore.MediaColumns.MIME_TYPE,
            MediaStore.MediaColumns.RELATIVE_PATH, MediaStore.MediaColumns.DATA,
            MediaStore.MediaColumns.SIZE, MediaStore.MediaColumns.DATE_ADDED,
            MediaStore.MediaColumns.DATE_MODIFIED, MediaStore.MediaColumns.DATE_TAKEN,
            MediaStore.MediaColumns.IS_PENDING, MediaStore.MediaColumns.TITLE,
            MediaStore.MediaColumns.OWNER_PACKAGE_NAME, MediaStore.MediaColumns.WIDTH,
            MediaStore.MediaColumns.HEIGHT, MediaStore.MediaColumns.ORIENTATION,
            MediaStore.MediaColumns.DURATION, MediaStore.MediaColumns.BUCKET_ID,
            MediaStore.MediaColumns.BUCKET_DISPLAY_NAME,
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
        MediaSelection where;
        MediaSelection.Order order;
        String[] groups;
        try {
            where = MediaSelection.parse(a.getString(ContentResolver.QUERY_ARG_SQL_SELECTION),
                    a.getStringArray(ContentResolver.QUERY_ARG_SQL_SELECTION_ARGS),
                    COLUMNS::contains, false);
            order = MediaSelection.order(sortOf(a));
            String group = a.getString(ContentResolver.QUERY_ARG_SQL_GROUP_BY);
            groups = group != null ? group.split("\\s*,\\s*") : a.getStringArray(
                    ContentResolver.QUERY_ARG_GROUP_COLUMNS);
            if (a.getString(ContentResolver.QUERY_ARG_SQL_HAVING) != null) {
                throw new IllegalArgumentException("HAVING");
            }
        } catch (IllegalArgumentException e) {
            Missing.count(Binder.getCallingUid(), "media.selection");
            return empty(projection);
        }
        String[] cols = projection != null && projection.length > 0 ? projection
                : DEFAULT_COLUMNS;
        BrokerCodec.Caller own = caller(as);
        sync(own);
        Viewer v = viewer(own, t.id < 0 ? own : via(own, uri,
                Intent.FLAG_GRANT_READ_URI_PERMISSION));
        List<Row> rows = rows(v, t, where, a);
        if (t.id >= 0) {
            // Asked for by its address: the app may have deleted or written
            // the file itself. A list does not look at every file.
            synchronized (mRows) {
                rows.forEach(r -> r.dirty = true);
            }
        }
        rows.removeIf(r -> r.dirty && !fresh(v, r));
        // The rows as they are now: another call may change them meanwhile.
        List<java.util.Map<String, Object>> now = new ArrayList<>(rows.size());
        synchronized (mRows) {
            for (Row r : rows) {
                now.add(new Snapshot(c -> value(v, r, c)));
            }
            if (order.by != null) {
                now.sort((x, y) -> order.by.compare(x::get, y::get));
            }
            if (groups != null && groups.length > 0) {
                java.util.Set<List<Object>> seen = new java.util.HashSet<>();
                now.removeIf(r -> {
                    List<Object> k = new ArrayList<>();
                    for (String g : groups) {
                        k.add(r.get(g));
                    }
                    return !seen.add(k);
                });
            }
            int limit = a.getInt(ContentResolver.QUERY_ARG_LIMIT, order.limit);
            int offset = Math.max(a.getInt(ContentResolver.QUERY_ARG_OFFSET, order.offset), 0);
            int from = Math.min(offset, now.size());
            int to = limit < 0 ? now.size() : (int) Math.min((long) from + limit, now.size());
            MatrixCursor out = new MatrixCursor(cols, to - from);
            for (java.util.Map<String, Object> r : now.subList(from, to)) {
                Object[] values = new Object[cols.length];
                for (int k = 0; k < cols.length; k++) {
                    values[k] = r.get(cols[k]);
                }
                out.addRow(values);
            }
            out.setExtras(honored(a, now.size()));
            return out;
        }
    }

    /** The values of a row, each read once. */
    private static final class Snapshot extends java.util.HashMap<String, Object> {
        private final transient MediaSelection.Columns mRow;

        Snapshot(MediaSelection.Columns row) {
            mRow = row;
        }

        @Override
        public Object get(Object column) {
            if (!containsKey(column)) {
                put((String) column, mRow.apply((String) column));
            }
            return super.get(column);
        }
    }

    /** The SQL sort order, or one of the sort columns and their direction. */
    private static String sortOf(Bundle a) {
        String sort = a.getString(ContentResolver.QUERY_ARG_SQL_SORT_ORDER);
        String[] columns = a.getStringArray(ContentResolver.QUERY_ARG_SORT_COLUMNS);
        if (sort != null || columns == null || columns.length == 0) {
            return sort;
        }
        String way = a.getInt(ContentResolver.QUERY_ARG_SORT_DIRECTION,
                ContentResolver.QUERY_SORT_DIRECTION_ASCENDING)
                == ContentResolver.QUERY_SORT_DIRECTION_DESCENDING ? " DESC" : " ASC";
        return String.join(way + ",", columns) + way;
    }

    /** Which of the arguments that have a structure were followed. */
    private static Bundle honored(Bundle a, int total) {
        List<String> followed = new ArrayList<>();
        for (String k : new String[] {ContentResolver.QUERY_ARG_SORT_COLUMNS,
                ContentResolver.QUERY_ARG_SORT_DIRECTION, ContentResolver.QUERY_ARG_LIMIT,
                ContentResolver.QUERY_ARG_OFFSET, ContentResolver.QUERY_ARG_GROUP_COLUMNS}) {
            if (a.containsKey(k)) {
                followed.add(k);
            }
        }
        Bundle b = new Bundle();
        if (!followed.isEmpty()) {
            b.putStringArray(ContentResolver.EXTRA_HONORED_ARGS,
                    followed.toArray(new String[0]));
            b.putInt(ContentResolver.EXTRA_TOTAL_COUNT, total);
        }
        return b;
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
            case MediaRequests.WRITE_CALL:
            case MediaRequests.TRASH_CALL:
            case MediaRequests.FAVORITE_CALL:
            case MediaRequests.DELETE_CALL:
                if (mRequests == null) {
                    return null;
                }
                out.putParcelable(MediaRequests.EXTRA_RESULT,
                        mRequests.create(caller(as), method, extras));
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
        if (rel.regionMatches(true, 0, TREE, 0, TREE.length())) {
            return scanned(c, rel);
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

    /** The item of another app's file, which sysd's index knows or finds soon. */
    private Uri scanned(BrokerCodec.Caller c, String rel) {
        sync(c);
        Viewer v = viewer(c);
        synchronized (mRows) {
            for (Row r : mRows.rows()) {
                if (!r.folder.isEmpty() && (TREE + r.folder + "/" + r.path())
                        .equalsIgnoreCase(rel) && v.sees(r)) {
                    return uriOf(MediaStore.VOLUME_EXTERNAL_PRIMARY, Collection.FILES, r.id);
                }
            }
        }
        return null;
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
        if (legacy != null && sizeOf(c, dir + name) >= 0) {
            // The app wrote the file and now tells of it: its item.
            Uri known = scan(as, Uri.fromFile(new java.io.File(data)));
            Target k = parse(known);
            if (k != null) {
                Uri item = uriOf(t.volume, t.collection, k.id);
                v.remove(MediaStore.MediaColumns.DISPLAY_NAME);
                v.remove(MediaStore.MediaColumns.RELATIVE_PATH);
                v.remove(MediaStore.MediaColumns.MIME_TYPE);
                if (!v.isEmpty()) {
                    update(as, item, v, null);
                }
                return item;
            }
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
            try (ParcelFileDescriptor pfd = open(c, row.path(), legacy != null ? "rw" : "w", c)) {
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
        Row row = null;
        synchronized (mRows) {
            for (Row r : mRows.rows()) {
                if (r.uid == c.uid && r.path().equalsIgnoreCase(path)) {
                    row = r;
                }
            }
        }
        // An item whose file the app deleted itself does not count.
        return row != null && (!row.dirty || fresh(new Viewer(c, 0, false), row))
                || sizeOf(c, path) >= 0;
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

    /** The arguments of an update or delete that are followed, or change nothing. */
    private static final java.util.Set<String> CHANGE_ARGS = java.util.Set.of(
            ContentResolver.QUERY_ARG_SQL_SELECTION, ContentResolver.QUERY_ARG_SQL_SELECTION_ARGS,
            MediaStore.QUERY_ARG_MATCH_PENDING, MediaStore.QUERY_ARG_MATCH_TRASHED,
            MediaStore.QUERY_ARG_MATCH_FAVORITE, MediaStore.QUERY_ARG_RELATED_URI);

    /**
     * The rows an update or delete applies to, chosen as by a query. An
     * item asked for by its address that the app may see but not change
     * throws the way to ask the user, as on Android; of a collection, only
     * what the app may change is meant. A selection or an argument that
     * cannot be followed throws: it would be other items than the app means.
     */
    private List<Row> targets(Viewer v, Uri uri, Target t, Bundle extras) {
        if (t == null) {
            return new ArrayList<>();
        }
        Bundle a = extras != null ? extras : Bundle.EMPTY;
        MediaSelection where;
        try {
            for (String k : a.keySet()) {
                if (k != null && k.startsWith("android:query-arg") && !CHANGE_ARGS.contains(k)) {
                    throw new IllegalArgumentException(k + " in an update or delete");
                }
            }
            where = MediaSelection.parse(a.getString(ContentResolver.QUERY_ARG_SQL_SELECTION),
                    a.getStringArray(ContentResolver.QUERY_ARG_SQL_SELECTION_ARGS),
                    COLUMNS::contains, true);
        } catch (IllegalArgumentException e) {
            Missing.count(v.app.uid, "media.selection");
            throw e;
        }
        List<Row> rows = rows(v, t, where, a);
        if (t.id >= 0 && !rows.isEmpty() && !writes(v, rows.get(0))) {
            throw ask(v, uri);
        }
        rows.removeIf(r -> !writes(v, r));
        return rows;
    }

    /**
     * Who changes {@code uri}: the caller, or the app that granted it the
     * item for writing.
     */
    private Viewer writer(AttributionSource as, Uri uri, Target t) {
        BrokerCodec.Caller own = caller(as);
        sync(own);
        return viewer(own, t == null || t.id < 0 ? own : via(own, uri,
                Intent.FLAG_GRANT_WRITE_URI_PERMISSION));
    }

    @Override
    public int delete(AttributionSource as, Uri uri, Bundle extras) {
        Target t = parse(uri);
        Viewer v = writer(as, uri, t);
        int n = MediaChanges.each(targets(v, uri, t, extras), r -> remove(v, r), (r, e) -> {
            if (t.id >= 0 && e instanceof SecurityException) {
                // The user's answer was for another file, or is over.
                throw ask(v, uri);
            }
            android.util.Log.w(TAG, "cannot delete a file: " + e.getClass().getSimpleName());
        }).size();
        if (n > 0) {
            notify(uri);
        }
        return n;
    }

    @Override
    public int update(AttributionSource as, Uri uri, ContentValues values, Bundle extras) {
        Target t = parse(uri);
        Viewer v = writer(as, uri, t);
        List<Row> rows = targets(v, uri, t, extras);
        if (rows.isEmpty() || values == null) {
            return 0;
        }
        int n = 0;
        try {
            for (Row r : rows) {
                if (values.containsKey(MediaStore.MediaColumns.DISPLAY_NAME)
                        || values.containsKey(MediaStore.MediaColumns.RELATIVE_PATH)) {
                    rename(v, r, uri, values);
                }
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
                            case MediaStore.MediaColumns.DISPLAY_NAME:
                            case MediaStore.MediaColumns.RELATIVE_PATH:
                                break;
                            case MediaStore.MediaColumns.MIME_TYPE: {
                                // Of the same sort: the item stays in its collections.
                                String m = values.getAsString(k);
                                if (m != null && mediaTypeOf(m) == r.mediaType) {
                                    r.mimeType = m.toLowerCase(Locale.ROOT);
                                } else {
                                    Missing.count(v.app.uid, "media.update." + k);
                                }
                                break;
                            }
                            case MediaStore.MediaColumns.DATA:
                                Missing.count(v.app.uid, "media.update." + k);
                                break;
                            case BaseColumns._ID:
                            case MediaStore.MediaColumns.SIZE:
                            case MediaStore.MediaColumns.OWNER_PACKAGE_NAME:
                                // The store's own.
                                break;
                            default:
                                extra(r, k, values);
                        }
                    }
                    r.dateModified = now();
                    mRows.change(r);
                }
                if (wasPending && !r.pending) {
                    // Published: the file is final, as MediaProvider rescans it.
                    synchronized (mRows) {
                        r.dirty = true;
                    }
                    fresh(v, r);
                }
                n++;
            }
        } finally {
            // Also when one of them could not be renamed.
            if (n > 0) {
                notify(uri);
            }
        }
        return n;
    }

    /**
     * Moves the file of {@code r} to the name and folder of {@code values};
     * a name that is taken gets a number, as MediaProvider does.
     */
    private void rename(Viewer v, Row r, Uri uri, ContentValues values) {
        String name = values.getAsString(MediaStore.MediaColumns.DISPLAY_NAME);
        String dir = values.getAsString(MediaStore.MediaColumns.RELATIVE_PATH);
        Collection c = switch (r.mediaType) {
            case TYPE_IMAGE -> Collection.IMAGES;
            case TYPE_VIDEO -> Collection.VIDEO;
            case TYPE_AUDIO -> Collection.AUDIO;
            default -> Collection.FILES;
        };
        String toDir = dir == null ? r.relativePath : relativePath(
                r.relativePath.startsWith("Download/") ? Collection.FILES : c, dir, uri);
        String toName = name == null || name.isEmpty() ? r.displayName : fatName(name);
        if (mediaTypeOf(mimeOf(toName)) != r.mediaType) {
            // As MediaProvider: the name keeps the extension of its type.
            String ext = extension(r.displayName);
            toName = ext.isEmpty() ? toName : toName + "." + ext;
        }
        if (toDir.equals(r.relativePath) && toName.equals(r.displayName)) {
            return;
        }
        String before = v.owns(r) ? "" : TREE + r.folder + "/";
        String free = toName;
        synchronized (mSync) {
            String path = r.path();
            for (int n = 1; !path.equalsIgnoreCase(toDir + free)
                    && sizeOf(v.app, before + toDir + free) >= 0 && n < 1000; n++) {
                free = numbered(toName, n);
            }
            try {
                media(v.app, MediaWire.move(before + path, before + toDir + free),
                        Broker.CALL_TIMEOUT_MS);
            } catch (SecurityException e) {
                throw ask(v, uri);
            } catch (IOException e) {
                throw new IllegalStateException("Failed to rename " + path + " to " + toDir + free
                        + ": " + e.getMessage(), e);
            }
            synchronized (mRows) {
                mRows.gone(r);
                r.relativePath = toDir;
                r.displayName = free;
                if (!INDEXED.contains(toDir.substring(0, toDir.indexOf('/')))) {
                    // The app's own from now on.
                    r.folder = "";
                    r.file = null;
                }
                mRows.change(r);
            }
        }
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
            ArrayList<ContentProviderOperation> operations)
            throws android.content.OperationApplicationException {
        // The operation itself knows its selection and the count it expects.
        Local local = new Local(as);
        ContentProviderResult[] out = new ContentProviderResult[operations.size()];
        for (int i = 0; i < out.length; i++) {
            out[i] = operations.get(i).apply(local, out, i);
        }
        return out;
    }

    /** This store as ContentProviderOperation.apply calls it, for one app. */
    private final class Local extends android.content.ContentProvider {
        private final AttributionSource mAs;

        Local(AttributionSource as) {
            mAs = as;
        }

        @Override
        public boolean onCreate() {
            return true;
        }

        @Override
        public Cursor query(Uri uri, String[] projection, String selection, String[] args,
                String sort) {
            return MediaStoreProvider.this.query(mAs, uri, projection,
                    ContentResolver.createSqlQueryBundle(selection, args, sort), null);
        }

        @Override
        public String getType(Uri uri) {
            return MediaStoreProvider.this.getType(mAs, uri);
        }

        @Override
        public Uri insert(Uri uri, ContentValues values) {
            return MediaStoreProvider.this.insert(mAs, uri, values, null);
        }

        @Override
        public int delete(Uri uri, Bundle extras) {
            return MediaStoreProvider.this.delete(mAs, uri, extras);
        }

        @Override
        public int delete(Uri uri, String selection, String[] args) {
            return delete(uri, ContentResolver.createSqlQueryBundle(selection, args));
        }

        @Override
        public int update(Uri uri, ContentValues values, Bundle extras) {
            return MediaStoreProvider.this.update(mAs, uri, values, extras);
        }

        @Override
        public int update(Uri uri, ContentValues values, String selection, String[] args) {
            return update(uri, values, ContentResolver.createSqlQueryBundle(selection, args));
        }

        @Override
        public Bundle call(String authority, String method, String arg, Bundle extras) {
            return MediaStoreProvider.this.call(mAs, authority, method, arg, extras);
        }
    }

    /**
     * As whom the app {@code own} reaches the item {@code uri}: itself, or the
     * app that granted it the address.
     */
    private BrokerCodec.Caller via(BrokerCodec.Caller own, Uri uri, int modeFlags) {
        return mGrants.via(own, uri, modeFlags);
    }

    /**
     * Whether the app may know where other apps' pictures were taken, by
     * sysd's rule for what it gives ({@code permissions::sees_locations}).
     */
    private boolean seesLocations(BrokerCodec.Caller c) {
        return Permissions.check(android.Manifest.permission.ACCESS_MEDIA_LOCATION, c.uid)
                == PackageManager.PERMISSION_GRANTED
                || (viewer(c).access & MediaWire.OTHER) != 0;
    }

    private static FileNotFoundException none(Uri uri) {
        return new FileNotFoundException("no media item " + uri);
    }

    /** The app that reaches {@code uri} for the caller, as {@link #via}. */
    private Viewer reader(BrokerCodec.Caller own, Uri uri, int modeFlags)
            throws FileNotFoundException {
        Target t = parse(uri);
        if (t == null || t.id < 0) {
            throw none(uri);
        }
        Row r;
        synchronized (mRows) {
            r = mRows.get(t.id);
        }
        if (r == null || !r.folder.isEmpty() && r.uid != own.uid) {
            sync(own);
        }
        return viewer(own, via(own, uri, modeFlags));
    }

    /** The item {@code uri} as {@code v} sees it. */
    private Row row(Uri uri, Viewer v) throws FileNotFoundException {
        List<Row> rows = rows(v, parse(uri), null, Bundle.EMPTY);
        if (rows.isEmpty()) {
            throw none(uri);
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
            return row(uri, reader(caller(as), uri,
                    Intent.FLAG_GRANT_READ_URI_PERMISSION)).mimeType;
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
        return openFor(caller(as), uri, mode == null || mode.isEmpty() ? "r" : mode);
    }

    @Override
    public ParcelFileDescriptor openFor(BrokerCodec.Caller caller, Uri asked, String mode)
            throws FileNotFoundException {
        boolean original = MediaStore.getRequireOriginal(asked);
        // The item's own address, which grants are for.
        Uri uri = asked.buildUpon().clearQuery().build();
        Viewer v = reader(caller, uri, UriGrants.modeFlags(mode));
        Row r = row(uri, v);
        if (original && r.uid != caller.uid && !seesLocations(caller)) {
            // As Android's MediaProvider: never a redacted file in its place.
            throw new UnsupportedOperationException("Caller must hold ACCESS_MEDIA_LOCATION"
                    + " permission to access original");
        }
        boolean write = !mode.equals("r");
        if (write && !writes(v, r)) {
            throw ask(v, uri);
        }
        ParcelFileDescriptor pfd;
        try {
            pfd = open(v.app, v.path(r), mode, caller);
        } catch (SecurityException e) {
            // The user's answer was for another file, or is over.
            throw ask(v, uri);
        }
        if (write) {
            // Opened to be written: it has changed.
            synchronized (mRows) {
                r.dirty = true;
                r.written = true;
                r.dateModified = now();
            }
        }
        return pfd;
    }

    @Override
    public String[] describeFor(BrokerCodec.Caller caller, Uri uri) {
        Target t = parse(uri);
        if (t != null && t.id >= 0) {
            try {
                Row r = row(uri, reader(caller, uri, Intent.FLAG_GRANT_READ_URI_PERMISSION));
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
        Row r = row(uri, reader(caller(as), uri, Intent.FLAG_GRANT_READ_URI_PERMISSION));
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

    /** An app has the items it made, and those the user lets it have. */
    @Override
    public boolean holds(Uri uri, int uid, int modeFlags) {
        Target t = parse(uri);
        Row r = t != null && t.id >= 0 ? find(t) : null;
        if (r == null) {
            return false;
        }
        if (r.uid == uid) {
            return true;
        }
        List<Control.Pkg> pkgs = mControl.packagesForUid(uid);
        if (r.folder.isEmpty() || pkgs.isEmpty()) {
            return false;
        }
        Viewer v = viewer(new BrokerCodec.Caller(uid, pkgs.get(0).name));
        return (modeFlags & Intent.FLAG_GRANT_WRITE_URI_PERMISSION) != 0 ? writes(v, r)
                : v.sees(r);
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
}
