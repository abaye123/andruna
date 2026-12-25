package org.andruna.server;

import android.Manifest;
import android.app.ContentProviderHolder;
import android.app.DownloadManager;
import android.content.AttributionSource;
import android.content.ContentProviderNative;
import android.content.ContentProviderOperation;
import android.content.ContentProviderResult;
import android.content.ContentResolver;
import android.content.ContentUris;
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
import android.os.Build;
import android.os.Bundle;
import android.os.ICancellationSignal;
import android.os.ParcelFileDescriptor;
import android.os.Process;
import android.os.RemoteCallback;
import android.os.UserHandle;
import android.provider.Downloads;
import android.util.Slog;

import java.io.File;
import java.io.FileNotFoundException;
import java.io.IOException;
import java.util.ArrayList;
import java.util.Comparator;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Set;
import java.util.TreeMap;
import java.util.concurrent.Executors;
import java.util.concurrent.ScheduledExecutorService;
import java.util.concurrent.ScheduledFuture;
import java.util.concurrent.TimeUnit;
import java.util.function.Consumer;
import java.util.function.Function;

/**
 * The download manager's provider ({@code downloads}, ADR 0139, ADR 0220):
 * Android's DownloadProvider, which DownloadManager writes requests to
 * and queries.
 *
 * <p>The rows are kept here, across runs ({@link DownloadRows}); sysd
 * fetches each download outside the app (crates/andruna-sysd
 * {@code downloads}), so it goes on when the app ends, and tells how it
 * goes ({@code DOWNLOAD_EVENT}). As Android's provider:
 * <ul>
 * <li>{@code insert} (enqueue) needs {@code INTERNET}; the destination is
 * the app's shared storage (a {@code file://} URI below its own app
 * directories or a standard public directory; an app before Android 10
 * may name any with {@code WRITE_EXTERNAL_STORAGE}) or, by default, the
 * provider's own cache; {@code VISIBILITY_HIDDEN} needs
 * {@code DOWNLOAD_WITHOUT_NOTIFICATION}. A download that wants an
 * unmetered network (Wi-Fi only, or not metered) or no roaming waits,
 * pending, until the PC's network is such.</li>
 * <li>{@code query} answers the caller's own downloads with
 * DownloadManager's selections and orders ({@link DownloadQuery}); the
 * status, bytes, total, file and media type are sysd's; DownloadManager
 * works out the reason and local URI from them.</li>
 * <li>{@code delete} (remove) stops the download and deletes its file.</li>
 * <li>{@code openFile} opens the finished (or partial) file for its app,
 * or an app it was granted to; {@link #openFor} for the package
 * installer.</li>
 * <li>{@code ACTION_DOWNLOAD_COMPLETE} goes to the app when a download
 * completed (succeeded or failed); a click on its notification (sysd's)
 * opens a finished file, or sends {@code ACTION_NOTIFICATION_CLICKED}.</li>
 * </ul>
 * sysd makes one attempt at a time. One that lost its connection or got a
 * 500 or 503 is followed by another after Android's delay
 * ({@link DownloadRetry}), up to five without data; one that may not use
 * the network that came is paused. Downloads that did not end when the
 * system server stopped go on when it starts: from the bytes on disk with
 * an ETag, else from the beginning.
 */
public final class DownloadsProvider extends ContentProviderNative implements SystemProvider {
    private static final String TAG = "AndrunaDownloads";
    private static final String PACKAGE = "com.android.providers.downloads";
    static final String AUTHORITY = Downloads.Impl.AUTHORITY;
    /** The tag of sysd's download notifications (crates/andruna-sysd downloads). */
    static final String NOTIFICATION_TAG = "andruna.download";
    /** Lets an app hide a download's notification (VISIBILITY_HIDDEN). */
    static final String DOWNLOAD_WITHOUT_NOTIFICATION =
            "android.permission.DOWNLOAD_WITHOUT_NOTIFICATION";
    /** Before sysd is asked again when a call to it failed. */
    private static final long ASK_AGAIN_MS = 5_000;
    /** Environment.STANDARD_DIRECTORIES, the public directories a download may go to. */
    private static final Set<String> PUBLIC_DIRS = Set.of("Music", "Podcasts", "Ringtones",
            "Alarms", "Notifications", "Pictures", "Movies", "Download", "DCIM", "Documents",
            "Audiobooks", "Recordings");

    /** Starts an activity for the user on behalf of an app (a finished download's click). */
    public interface Opener {
        int open(int uid, String packageName, Intent intent, String resolvedType);
    }

    private final ContentProviderHolder mHolder;
    private final Control mControl;
    private final ContentService mContent;
    private final UriGrants mGrants;
    private final Packages mPackages;
    private final DownloadRows mRows;
    /** The downloads sysd makes an attempt at now; {@link #mWork}'s. */
    private final Set<Long> mHanded = new HashSet<>();
    /** Asked for without an answer: sysd may run them; {@link #mWork}'s. */
    private final Set<Long> mAsked = new HashSet<>();
    /** Removed while sysd ran them: their last events say which file is left; {@link #mWork}'s. */
    private final Map<Long, DownloadRows.Row> mDropped = new HashMap<>();
    /** Calls to sysd and its events, in order and off the Binder threads. */
    private final ScheduledExecutorService mWork =
            Executors.newSingleThreadScheduledExecutor(r -> {
                Thread t = new Thread(r, "AndrunaDownloads");
                t.setDaemon(true);
                return t;
            });
    /** The next look for a download whose delay ended; {@link #mWork}'s. */
    private ScheduledFuture<?> mNextLook;
    private volatile Consumer<Intent> mBroadcaster;
    private volatile Opener mOpener;
    private Broker mNoticeSource;

    public DownloadsProvider(Control control, ContentService content, UriGrants grants,
            Packages packages, File rows) {
        mControl = control;
        mContent = content;
        mGrants = grants;
        mPackages = packages;
        mRows = new DownloadRows(rows);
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
        work(this::resume);
        control.addNetworkListener(n -> work(() -> {
            pauseRefused();
            startWaiting();
        }));
    }

    /** Runs {@code r} after what was asked before; its failure ends nothing else. */
    private void work(Runnable r) {
        mWork.execute(guarded(r));
    }

    private static Runnable guarded(Runnable r) {
        return () -> {
            try {
                r.run();
            } catch (RuntimeException e) {
                Slog.e(TAG, "a download step failed", e);
            }
        };
    }

    /**
     * Where {@code ACTION_DOWNLOAD_COMPLETE} goes (the activity manager's
     * broadcasts); set once the services are registered, since what an
     * earlier run did not come to is sent at once.
     */
    void setBroadcaster(Consumer<Intent> broadcaster) {
        mBroadcaster = broadcaster;
        for (DownloadRows.Row r : mRows.all()) {
            work(() -> completed(r));
        }
    }

    /** What opens a finished download for the user. */
    void setOpener(Opener opener) {
        mOpener = opener;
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

    private static long idOf(Uri uri) {
        try {
            return ContentUris.parseId(uri);
        } catch (RuntimeException e) {
            return -1;
        }
    }

    private static Uri myUri(long id) {
        return ContentUris.withAppendedId(Downloads.Impl.CONTENT_URI, id);
    }

    private static Uri allUri(long id) {
        return ContentUris.withAppendedId(Downloads.Impl.ALL_DOWNLOADS_CONTENT_URI, id);
    }

    private static long now() {
        return System.currentTimeMillis();
    }

    // --- sysd --------------------------------------------------------------------------

    /** The channel, with this provider listening to its events; null without one. */
    private Broker broker() {
        Broker b = Broker.get(Broker.CALL_TIMEOUT_MS);
        if (b != null) {
            synchronized (this) {
                if (mNoticeSource != b) {
                    mNoticeSource = b;
                    b.addNoticeListener(m -> {
                        if (m.kind == BrokerCodec.DOWNLOAD_EVENT) {
                            work(() -> onEvent(m));
                        }
                    });
                }
            }
        }
        return b;
    }

    private BrokerCodec.Message ask(BrokerCodec.Message call) throws IOException {
        Broker b = broker();
        if (b == null) {
            throw new IOException("sysd's broker channel is not connected");
        }
        return b.call(call, Broker.CALL_TIMEOUT_MS);
    }

    private static BrokerCodec.Caller owner(DownloadRows.Row r) {
        return new BrokerCodec.Caller(r.uid, r.packageName);
    }

    /** The path the app asked for, relative to its shared storage; null for the cache. */
    private static String requested(DownloadRows.Row r) {
        if (r.area != BrokerCodec.AREA_SHARED || r.hint == null) {
            return null;
        }
        return MediaStoreProvider.sharedPath(Uri.parse(r.hint).getPath());
    }

    /** Milliseconds of a clock nobody sets. */
    private static long ticks() {
        return System.nanoTime() / 1_000_000;
    }

    /** The downloads of the run before that did not end go on. */
    private void resume() {
        broker();
        long wall = now();
        long ticks = ticks();
        for (DownloadRows.Row r : mRows.all()) {
            synchronized (mRows) {
                if (r.status == DownloadRows.STATUS_RUNNING) {
                    r.status = DownloadRows.STATUS_PENDING;
                }
                r.retryAt = ticks + DownloadRetry.latency(r, wall, Math.random());
            }
        }
        startWaiting();
    }

    private NetworkState network() {
        return NetworkCallbacks.systemDefault(mControl.networks());
    }

    /**
     * Hands each download that waits to sysd, once its delay ended and the
     * PC's network is one it may use; looks again when the next is due.
     */
    private void startWaiting() {
        NetworkState n = network();
        long now = ticks();
        long next = Long.MAX_VALUE;
        for (DownloadRows.Row r : mRows.all()) {
            if (!DownloadRows.unfinished(r.status) || mHanded.contains(r.id)) {
                continue;
            }
            if (r.retryAt > now) {
                next = Math.min(next, r.retryAt - now);
            } else if (DownloadRetry.allows(r, n) && !hand(r)) {
                next = Math.min(next, ASK_AGAIN_MS);
            }
        }
        if (mNextLook != null) {
            mNextLook.cancel(false);
            mNextLook = null;
        }
        if (next != Long.MAX_VALUE) {
            mNextLook = mWork.schedule(guarded(this::startWaiting), next, TimeUnit.MILLISECONDS);
        }
    }

    /**
     * Stops the downloads that may not use the network that came, as
     * DownloadThread.checkConnectivity does; their files stay. Without a
     * network the connection ends by itself, or lives through it.
     */
    private void pauseRefused() {
        NetworkState n = network();
        if (n == null) {
            return;
        }
        for (DownloadRows.Row r : mRows.all()) {
            if (mHanded.contains(r.id) && !DownloadRetry.allows(r, n)) {
                stop(r, DownloadRetry.waiting(r, DownloadRows.STATUS_WAITING_FOR_NETWORK, true));
            }
        }
    }

    /** Asks sysd for an attempt at {@code r}; false when it could not be asked. */
    private boolean hand(DownloadRows.Row r) {
        BrokerCodec.Message call = BrokerCodec.call(BrokerCodec.DOWNLOAD_START, owner(r));
        call.downloadId = r.id;
        call.uri = r.uri;
        call.headers = new ArrayList<>(r.headers);
        call.area = r.area;
        String path = requested(r);
        // A file another row names too was taken over from one of them.
        boolean mine = r.path != null && !shared(r);
        call.path = path != null ? path : "";
        call.title = r.title != null ? r.title : "";
        call.visibility = r.visibility;
        call.mimeType = r.appMimeType && r.mimeType != null ? r.mimeType : "";
        call.part = mine ? r.path : "";
        call.bytes = mine ? r.currentBytes : 0;
        call.total = mine ? r.totalBytes : -1;
        call.etag = mine && r.etag != null ? r.etag : "";
        call.failed = r.failed;
        try {
            ask(call);
            mAsked.remove(r.id);
            mHanded.add(r.id);
            return true;
        } catch (IllegalArgumentException | UnsupportedOperationException e) {
            // It would be refused again.
            Slog.w(TAG, r.packageName + ": download " + r.id + " refused: " + e.getMessage());
            finish(r, DownloadRows.STATUS_UNKNOWN_ERROR);
            return true;
        } catch (IOException | RuntimeException e) {
            // Maybe sysd took it: then its events come, or it says so when
            // asked again.
            mAsked.add(r.id);
            Slog.w(TAG, r.packageName + ": download " + r.id + " not started: " + e);
            return false;
        }
    }

    private void finish(DownloadRows.Row r, int status) {
        String left;
        synchronized (mRows) {
            if (mRows.get(r.id) != r) {
                return;
            }
            left = r.path;
            r.path = null;
            r.status = status;
            r.lastModified = now();
            r.announce = DownloadRows.completed(status);
            mRows.put(r);
        }
        if (left != null) {
            deleteFile(r, left);
        }
        changed(r.id);
        completed(r);
    }

    /**
     * {@code ACTION_DOWNLOAD_COMPLETE} to the app, as Android's DownloadInfo
     * sends it, once: that it is due is on disk before it is sent, so a
     * system server that ends in between sends it when it starts again, and
     * a download that ended is not made again.
     */
    private void completed(DownloadRows.Row r) {
        Consumer<Intent> b = mBroadcaster;
        if (!r.announce || b == null || mRows.get(r.id) != r) {
            return;
        }
        try {
            mRows.sync();
        } catch (IOException e) {
            Slog.w(TAG, "the end of download " + r.id + " is not on disk: " + e);
        }
        Intent done = new Intent(DownloadManager.ACTION_DOWNLOAD_COMPLETE);
        done.setPackage(r.packageName);
        done.putExtra(DownloadManager.EXTRA_DOWNLOAD_ID, r.id);
        b.accept(done);
        synchronized (mRows) {
            r.announce = false;
            if (mRows.get(r.id) == r) {
                mRows.put(r);
            }
        }
    }

    private void onEvent(BrokerCodec.Message m) {
        DownloadRows.Row gone = mDropped.get(m.downloadId);
        if (gone != null) {
            gone.path = m.path.isEmpty() ? null : m.path;
            return;
        }
        DownloadRows.Row r = mRows.get(m.downloadId);
        if (r == null || !r.packageName.equals(m.name)) {
            return;
        }
        if (mAsked.remove(r.id)) {
            mHanded.add(r.id);
        }
        if (!mHanded.contains(r.id)) {
            return;
        }
        int status = DownloadRetry.waiting(r, m.status, network() != null);
        synchronized (mRows) {
            // Removed meanwhile: it does not come back.
            if (mRows.get(r.id) != r) {
                return;
            }
            boolean keep = r.apply(m, status, now(), ticks());
            r.retryAt = ticks() + DownloadRetry.latency(r, r.lastModified, Math.random());
            if (keep) {
                mRows.put(r);
            }
        }
        changed(r.id);
        if (DownloadRows.waiting(status)) {
            mHanded.remove(r.id);
            startWaiting();
        } else if (status != DownloadRows.STATUS_RUNNING
                && status != DownloadRows.STATUS_PENDING) {
            mHanded.remove(r.id);
            completed(r);
        }
    }

    /** Whether another download of the app names the file of {@code r}. */
    private boolean shared(DownloadRows.Row r) {
        for (DownloadRows.Row o : mRows.all()) {
            if (o.id != r.id && o.sameFile(r)) {
                return true;
            }
        }
        return false;
    }

    private void deleteFile(DownloadRows.Row r, String path) {
        BrokerCodec.Message call = BrokerCodec.call(BrokerCodec.DOWNLOAD_DELETE, owner(r));
        call.area = r.area;
        call.path = path;
        try {
            ask(call);
        } catch (IOException | RuntimeException e) {
            Slog.w(TAG, "cannot delete a file: " + e.getClass().getSimpleName());
        }
    }

    /**
     * Stops sysd's attempt at {@code r}: for good with {@code pause} 0,
     * which deletes its file, else until it is handed again.
     */
    private void stop(DownloadRows.Row r, int pause) {
        BrokerCodec.Message call = BrokerCodec.call(BrokerCodec.DOWNLOAD_CANCEL, owner(r));
        call.downloadId = r.id;
        call.status = pause;
        try {
            ask(call);
        } catch (IOException | RuntimeException e) {
            Slog.w(TAG, "cannot stop download " + r.id + ": " + e);
        }
    }

    /** Stops and forgets {@code rows}: their transfers, files and notifications. */
    private void drop(List<DownloadRows.Row> rows) {
        work(() -> {
            for (DownloadRows.Row r : rows) {
                mDropped.put(r.id, r);
                stop(r, 0);
                // After the events sysd sent before it answered.
                work(() -> {
                    mDropped.remove(r.id);
                    mHanded.remove(r.id);
                    mAsked.remove(r.id);
                    if (r.path != null && !shared(r)) {
                        deleteFile(r, r.path);
                    }
                });
            }
        });
    }

    private void changed(long id) {
        try {
            mContent.notifyChange(new Uri[] {myUri(id), allUri(id)}, null, true, 0,
                    UserHandle.USER_ALL, 0, PACKAGE);
        } catch (RuntimeException e) {
            Slog.w(TAG, "notifyChange: " + e);
        }
    }

    // --- the provider -------------------------------------------------------------------

    private static boolean granted(String permission, int uid) {
        return Permissions.check(permission, uid) == PackageManager.PERMISSION_GRANTED;
    }

    private int targetSdk(String pkg) {
        try {
            ApplicationInfo ai = mPackages.applicationInfo(pkg, 0);
            return ai != null ? ai.targetSdkVersion : Build.VERSION.SDK_INT;
        } catch (RuntimeException e) {
            return Build.VERSION.SDK_INT;
        }
    }

    /**
     * Whether {@code pkg} may download to {@code rel} in its shared storage,
     * as Android's DownloadProvider.checkFileUriDestination: its own app
     * directories; a standard public directory; anywhere before Android 10
     * with WRITE_EXTERNAL_STORAGE.
     */
    private boolean destinationAllowed(String pkg, int uid, String rel) {
        String[] w = rel.split("/", -1);
        for (String part : w) {
            if (part.isEmpty() || part.equals(".") || part.equals("..")) {
                return false;
            }
        }
        if (w.length >= 4 && w[0].equalsIgnoreCase("Android")
                && Set.of("data", "media", "obb").contains(w[1].toLowerCase(Locale.ROOT))) {
            return w[2].equals(pkg);
        }
        if (w.length >= 2 && PUBLIC_DIRS.contains(w[0])) {
            return true;
        }
        return targetSdk(pkg) < Build.VERSION_CODES.Q
                && granted(Manifest.permission.WRITE_EXTERNAL_STORAGE, uid)
                && !(w.length >= 1 && w[0].equalsIgnoreCase("Android"));
    }

    private static String defaultUserAgent() {
        return "AndroidDownloadManager/" + Build.VERSION.RELEASE + " (Linux; U; Android "
                + Build.VERSION.RELEASE + ")";
    }

    @Override
    public Uri insert(AttributionSource as, Uri uri, ContentValues values, Bundle extras) {
        int uid = Binder.getCallingUid();
        String pkg = values.getAsString(Downloads.Impl.COLUMN_NOTIFICATION_PACKAGE);
        if (pkg == null && as != null) {
            pkg = as.getPackageName();
        }
        BrokerCodec.Caller caller = Broker.caller(mControl, pkg);
        pkg = caller.packageName;
        if (!granted(Manifest.permission.INTERNET, uid)) {
            throw new SecurityException("Permission Denial: writing " + AUTHORITY + " uri " + uri
                    + " from uid=" + uid + " requires " + Manifest.permission.INTERNET);
        }
        String url = values.getAsString(Downloads.Impl.COLUMN_URI);
        String scheme = url != null ? Uri.parse(url).getScheme() : null;
        if (scheme == null || !(scheme.equalsIgnoreCase("http")
                || scheme.equalsIgnoreCase("https"))) {
            throw new IllegalArgumentException("Can only download HTTP/HTTPS URIs: " + url);
        }
        Integer visibility = values.getAsInteger(Downloads.Impl.COLUMN_VISIBILITY);
        int vis = visibility != null ? visibility
                : DownloadManager.Request.VISIBILITY_VISIBLE;
        if (vis == DownloadManager.Request.VISIBILITY_HIDDEN
                && !granted(DOWNLOAD_WITHOUT_NOTIFICATION, uid)) {
            throw new SecurityException("Invalid value for visibility: " + vis);
        }
        Integer destination = values.getAsInteger(Downloads.Impl.COLUMN_DESTINATION);
        int dest = destination != null ? destination
                : Downloads.Impl.DESTINATION_CACHE_PARTITION_PURGEABLE;
        DownloadRows.Row r = mRows.create(uid, pkg);
        r.uri = url;
        r.destination = dest;
        if (dest == Downloads.Impl.DESTINATION_FILE_URI) {
            String hint = values.getAsString(Downloads.Impl.COLUMN_FILE_NAME_HINT);
            Uri file = hint != null ? Uri.parse(hint) : null;
            if (file == null || !"file".equals(file.getScheme()) || file.getPath() == null) {
                throw new IllegalArgumentException("Not a file URI: " + hint);
            }
            String path = file.getPath();
            String rel = MediaStoreProvider.sharedPath(path);
            if (rel == null || rel.endsWith("/") || !destinationAllowed(pkg, uid, rel)) {
                throw new SecurityException("Unsupported path " + path);
            }
            r.hint = hint;
            r.area = BrokerCodec.AREA_SHARED;
            r.sharedRoot = path.substring(0, path.length() - rel.length());
        } else if (dest == Downloads.Impl.DESTINATION_CACHE_PARTITION_PURGEABLE) {
            r.area = BrokerCodec.AREA_CACHE;
        } else {
            throw new SecurityException("Destination " + dest + " is not one an app may ask for");
        }
        TreeMap<Integer, String> headers = new TreeMap<>();
        for (String k : values.keySet()) {
            if (k.startsWith(Downloads.Impl.RequestHeaders.INSERT_KEY_PREFIX)) {
                try {
                    int i = Integer.parseInt(k.substring(
                            Downloads.Impl.RequestHeaders.INSERT_KEY_PREFIX.length()));
                    String h = values.getAsString(k);
                    if (h == null || h.indexOf(':') <= 0 || h.indexOf('\n') >= 0
                            || h.indexOf('\r') >= 0) {
                        throw new IllegalArgumentException("Invalid HTTP header line: " + h);
                    }
                    headers.put(i, h);
                } catch (NumberFormatException e) {
                    throw new IllegalArgumentException("Invalid header key " + k);
                }
            }
        }
        r.headers.addAll(headers.values());
        String cookie = values.getAsString(Downloads.Impl.COLUMN_COOKIE_DATA);
        if (cookie != null) {
            r.headers.add("Cookie: " + cookie);
        }
        String referer = values.getAsString(Downloads.Impl.COLUMN_REFERER);
        if (referer != null) {
            r.headers.add("Referer: " + referer);
        }
        String agent = values.getAsString(Downloads.Impl.COLUMN_USER_AGENT);
        boolean hasAgent = false;
        for (String h : r.headers) {
            hasAgent |= h.regionMatches(true, 0, "User-Agent:", 0, 11);
        }
        if (!hasAgent) {
            r.headers.add("User-Agent: " + (agent != null ? agent : defaultUserAgent()));
        }
        r.title = values.getAsString(Downloads.Impl.COLUMN_TITLE);
        r.description = values.getAsString(Downloads.Impl.COLUMN_DESCRIPTION);
        String mime = values.getAsString(Downloads.Impl.COLUMN_MIME_TYPE);
        if (mime != null) {
            r.mimeType = Intent.normalizeMimeType(mime);
            r.appMimeType = true;
        }
        r.visibility = vis;
        Integer types = values.getAsInteger(Downloads.Impl.COLUMN_ALLOWED_NETWORK_TYPES);
        r.allowedNetworkTypes = types != null ? types : ~0;
        Boolean roaming = values.getAsBoolean(Downloads.Impl.COLUMN_ALLOW_ROAMING);
        r.allowRoaming = roaming == null || roaming;
        Boolean metered = values.getAsBoolean(Downloads.Impl.COLUMN_ALLOW_METERED);
        r.allowMetered = metered == null || metered;
        Boolean visible = values.getAsBoolean(Downloads.Impl.COLUMN_IS_VISIBLE_IN_DOWNLOADS_UI);
        r.visibleInDownloadsUi = visible == null || visible;
        Integer scanned = values.getAsInteger(Downloads.Impl.COLUMN_MEDIA_SCANNED);
        r.mediaScanned = scanned != null ? scanned : 0;
        Integer flags = values.getAsInteger(Downloads.Impl.COLUMN_FLAGS);
        r.flags = flags != null ? flags : 0;
        r.status = DownloadRows.STATUS_PENDING;
        r.lastModified = now();
        mRows.put(r);
        Slog.i(TAG, pkg + ": download " + r.id + " queued");
        changed(r.id);
        work(this::startWaiting);
        return myUri(r.id);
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

    /**
     * The rows {@code uid} may see at {@code uri}: its own, and for one
     * download's address the one it was granted.
     */
    private List<DownloadRows.Row> visible(Uri uri, int uid, String pkg, Bundle args) {
        long only = idOf(uri);
        DownloadQuery.Selection s = args != null
                ? DownloadQuery.parse(args.getString(ContentResolver.QUERY_ARG_SQL_SELECTION),
                        args.getStringArray(ContentResolver.QUERY_ARG_SQL_SELECTION_ARGS))
                : DownloadQuery.parse(null, null);
        List<DownloadRows.Row> out = new ArrayList<>();
        synchronized (mRows) {
            for (DownloadRows.Row r : mRows.all()) {
                if (only >= 0 && r.id != only) {
                    continue;
                }
                boolean mine = r.uid == uid || uid < Process.FIRST_APPLICATION_UID
                        || (only >= 0 && grantedTo(uri, uid, pkg, r,
                                android.content.Intent.FLAG_GRANT_READ_URI_PERMISSION));
                if (mine && s.matches(r::value)) {
                    out.add(r);
                }
            }
        }
        return out;
    }

    /** Whether {@code uid} holds a grant of {@code r}'s app for {@code uri}. */
    private boolean grantedTo(Uri uri, int uid, String pkg, DownloadRows.Row r, int flags) {
        try {
            return mGrants != null
                    && mGrants.via(new BrokerCodec.Caller(uid, pkg), uri, flags).uid == r.uid;
        } catch (RuntimeException e) {
            return false;
        }
    }

    @Override
    public Cursor query(AttributionSource as, Uri uri, String[] projection, Bundle queryArgs,
            ICancellationSignal signal) {
        String[] cols = projection != null && projection.length > 0 ? projection
                : DownloadManager.UNDERLYING_COLUMNS;
        int uid = Binder.getCallingUid();
        List<DownloadRows.Row> rows = visible(uri, uid,
                as != null ? as.getPackageName() : null, queryArgs);
        Comparator<Function<String, Object>> order = DownloadQuery.order(queryArgs != null
                ? queryArgs.getString(ContentResolver.QUERY_ARG_SQL_SORT_ORDER) : null);
        MatrixCursor c = new MatrixCursor(cols);
        synchronized (mRows) {
            rows.sort((a, b) -> order.compare(a::value, b::value));
            for (DownloadRows.Row r : rows) {
                Object[] v = new Object[cols.length];
                for (int i = 0; i < cols.length; i++) {
                    v[i] = r.value(cols[i]);
                }
                c.addRow(v);
            }
        }
        return c;
    }

    @Override
    public Bundle call(AttributionSource as, String authority, String method, String arg,
            Bundle extras) {
        Missing.count(Binder.getCallingUid(), "downloads.call." + method);
        return null;
    }

    @Override
    public int delete(AttributionSource as, Uri uri, Bundle extras) {
        int uid = Binder.getCallingUid();
        List<DownloadRows.Row> gone = new ArrayList<>();
        synchronized (mRows) {
            for (DownloadRows.Row r : visible(uri, uid, null, extras)) {
                if (r.uid == uid && mRows.remove(r.id)) {
                    gone.add(r);
                }
            }
        }
        if (!gone.isEmpty()) {
            drop(gone);
            for (DownloadRows.Row r : gone) {
                changed(r.id);
            }
        }
        return gone.size();
    }

    @Override
    public int update(AttributionSource as, Uri uri, ContentValues values, Bundle extras) {
        // DownloadManager marks rows deleted with an update in some versions.
        if (values != null && Integer.valueOf(1).equals(
                values.getAsInteger(Downloads.Impl.COLUMN_DELETED))) {
            return delete(as, uri, extras);
        }
        Missing.count(Binder.getCallingUid(), "downloads.update");
        return 0;
    }

    @Override
    public ContentProviderResult[] applyBatch(AttributionSource as, String authority,
            ArrayList<ContentProviderOperation> operations) {
        ContentProviderResult[] out = new ContentProviderResult[operations.size()];
        for (int i = 0; i < out.length; i++) {
            out[i] = new ContentProviderResult(0);
        }
        return out;
    }

    @Override
    public String getType(AttributionSource as, Uri uri) {
        long id = idOf(uri);
        if (id < 0) {
            return "vnd.android.cursor.dir/download";
        }
        DownloadRows.Row r = mRows.get(id);
        if (r == null) {
            return null;
        }
        return r.mimeType != null ? r.mimeType : "vnd.android.cursor.item/download";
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
        String t = getType(as, uri);
        if (t == null || t.startsWith("vnd.android.cursor.")) {
            return null;
        }
        return mimeTypeFilter == null
                || android.content.ClipDescription.compareMimeTypes(t, mimeTypeFilter)
                ? new String[] {t} : null;
    }

    /** Opens the file of {@code r} for reading, as its own app. */
    private ParcelFileDescriptor open(DownloadRows.Row r) throws FileNotFoundException {
        String path;
        int area;
        synchronized (mRows) {
            path = r.path;
            area = r.area;
        }
        if (path == null) {
            throw new FileNotFoundException("download " + r.id + " has no file yet");
        }
        BrokerCodec.Message call = BrokerCodec.call(BrokerCodec.DOWNLOAD_OPEN, owner(r));
        call.area = area;
        call.path = path;
        call.mode = "r";
        try {
            BrokerCodec.Message reply = ask(call);
            if (reply.kind != BrokerCodec.HANDLE) {
                throw new FileNotFoundException("sysd gave no file for download " + r.id
                        + ": " + reply.errorMessage);
            }
            return Broker.adopt(reply, "r");
        } catch (FileNotFoundException e) {
            throw e;
        } catch (IOException e) {
            FileNotFoundException f = new FileNotFoundException(e.getMessage());
            f.initCause(e);
            throw f;
        }
    }

    @Override
    public ParcelFileDescriptor openFile(AttributionSource as, Uri uri, String mode,
            ICancellationSignal signal) throws FileNotFoundException {
        int uid = Binder.getCallingUid();
        DownloadRows.Row r = mRows.get(idOf(uri));
        if (r == null) {
            throw new FileNotFoundException("no download " + uri);
        }
        if (r.uid != uid && uid >= Process.FIRST_APPLICATION_UID && !grantedTo(uri, uid,
                as != null ? as.getPackageName() : null, r,
                Intent.FLAG_GRANT_READ_URI_PERMISSION)) {
            throw new SecurityException("uid " + uid + " has no access to " + uri);
        }
        if (!"r".equals(mode)) {
            throw new SecurityException("downloads are opened for reading only: " + mode);
        }
        return open(r);
    }

    @Override
    public AssetFileDescriptor openAssetFile(AttributionSource as, Uri uri, String mode,
            ICancellationSignal signal) throws FileNotFoundException {
        ParcelFileDescriptor pfd = openFile(as, uri, mode, signal);
        return new AssetFileDescriptor(pfd, 0, AssetFileDescriptor.UNKNOWN_LENGTH);
    }

    @Override
    public AssetFileDescriptor openTypedAssetFile(AttributionSource as, Uri uri,
            String mimeTypeFilter, Bundle opts, ICancellationSignal signal)
            throws FileNotFoundException {
        return openAssetFile(as, uri, "r", signal);
    }

    @Override
    public int checkUriPermission(AttributionSource as, Uri uri, int uid, int modeFlags) {
        return holds(uri, uid, modeFlags) ? PackageManager.PERMISSION_GRANTED
                : PackageManager.PERMISSION_DENIED;
    }

    /** The download's file for the package installer; the caller's access was checked. */
    @Override
    public ParcelFileDescriptor openFor(BrokerCodec.Caller caller, Uri uri, String mode)
            throws FileNotFoundException {
        if (!mode.equals("r")) {
            throw new FileNotFoundException("downloads are only read: " + uri);
        }
        DownloadRows.Row r = mRows.get(idOf(uri));
        if (r == null) {
            throw new FileNotFoundException("no download " + uri);
        }
        return open(r);
    }

    @Override
    public String[] describeFor(BrokerCodec.Caller caller, Uri uri) {
        DownloadRows.Row r = mRows.get(idOf(uri));
        return r == null ? new String[2]
                : new String[] {ShareRules.name(null, r.path), r.mimeType};
    }

    /** An app has its own downloads. */
    @Override
    public boolean holds(Uri uri, int uid, int modeFlags) {
        DownloadRows.Row r = mRows.get(idOf(uri));
        return r != null && r.uid == uid;
    }

    // --- notifications and packages --------------------------------------------------

    /**
     * The user clicked the notification sysd shows for download {@code id}
     * of {@code pkg}: a finished download is opened, as Android's
     * DownloadReceiver opens it; for one that runs or failed the app gets
     * {@code ACTION_NOTIFICATION_CLICKED}.
     */
    void notificationClicked(String pkg, int id) {
        work(() -> {
            DownloadRows.Row r = mRows.get(id);
            if (r == null || !r.packageName.equals(pkg)) {
                Slog.i(TAG, pkg + ": click on download " + id + ", which is not known");
                return;
            }
            Opener o = mOpener;
            if (r.status == DownloadRows.STATUS_SUCCESS && o != null) {
                Intent view = new Intent(Intent.ACTION_VIEW)
                        .setDataAndType(allUri(r.id), r.mimeType)
                        .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK
                                | Intent.FLAG_GRANT_READ_URI_PERMISSION);
                int result;
                try {
                    result = o.open(r.uid, r.packageName, view, r.mimeType);
                } catch (RuntimeException e) {
                    result = -1;
                    Slog.w(TAG, "cannot open download " + r.id + ": " + e);
                }
                Slog.i(TAG, pkg + ": download " + r.id + " opened (" + result + ")");
                return;
            }
            Consumer<Intent> b = mBroadcaster;
            if (b != null) {
                Intent clicked = new Intent(DownloadManager.ACTION_NOTIFICATION_CLICKED);
                clicked.setPackage(r.packageName);
                clicked.putExtra(DownloadManager.EXTRA_NOTIFICATION_CLICK_DOWNLOAD_IDS,
                        new long[] {r.id});
                b.accept(clicked);
            }
        });
    }

    /** A package listener: {@code pkg} was removed or its data cleared, its downloads with it. */
    Map<String, Integer> forgetPackage(String pkg) {
        List<DownloadRows.Row> gone = mRows.forget(pkg);
        if (gone.isEmpty()) {
            return Map.of();
        }
        drop(gone);
        return Map.of("downloads", gone.size());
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
