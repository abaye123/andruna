package org.andruna.server;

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
import android.os.Bundle;
import android.os.ICancellationSignal;
import android.os.ParcelFileDescriptor;
import android.os.Process;
import android.os.RemoteCallback;
import android.provider.Downloads;

import java.io.FileNotFoundException;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.function.Consumer;

/**
 * The download manager's provider ({@code downloads}, ADR 0139), which
 * DownloadManager writes requests to and queries. Andruna has no download
 * service yet: a request is recorded and fails at once, honestly, with
 * Android's "unknown error" status ({@code STATUS_FAILED},
 * {@code ERROR_UNKNOWN}), and the app is told with
 * {@code ACTION_DOWNLOAD_COMPLETE}, as when a download fails. Queries list
 * the caller's own requests (by uid); removing them deletes them. Files
 * are never opened (there is none). A real download through sysd into the
 * app's storage is recorded as quality debt.
 */
public final class DownloadsProvider extends ContentProviderNative implements SystemProvider {
    private static final String PACKAGE = "com.android.providers.downloads";
    static final String AUTHORITY = Downloads.Impl.AUTHORITY;

    private final ContentProviderHolder mHolder;
    private final Map<Long, Row> mRows = new LinkedHashMap<>();
    private long mNextId = 1;
    private volatile Consumer<Intent> mBroadcaster;

    /** A request: its owner and what it asked. */
    private static final class Row {
        final long id;
        final int uid;
        final String packageName;
        final ContentValues values;
        final long time;

        Row(long id, int uid, String packageName, ContentValues values) {
            this.id = id;
            this.uid = uid;
            this.packageName = packageName;
            this.values = values;
            this.time = System.currentTimeMillis();
        }
    }

    public DownloadsProvider() {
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

    /** Where {@code ACTION_DOWNLOAD_COMPLETE} goes (the activity manager's broadcasts). */
    void setBroadcaster(Consumer<Intent> broadcaster) {
        mBroadcaster = broadcaster;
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

    /** A column of a row, as DownloadManager's underlying columns name them. */
    private static Object value(Row r, String column) {
        switch (column) {
            case DownloadManager.COLUMN_ID:
                return r.id;
            case DownloadManager.COLUMN_TITLE:
                return r.values.getAsString(Downloads.Impl.COLUMN_TITLE);
            case DownloadManager.COLUMN_DESCRIPTION:
                return r.values.getAsString(Downloads.Impl.COLUMN_DESCRIPTION);
            case DownloadManager.COLUMN_URI:
                return r.values.getAsString(Downloads.Impl.COLUMN_URI);
            case DownloadManager.COLUMN_MEDIA_TYPE:
                return r.values.getAsString(Downloads.Impl.COLUMN_MIME_TYPE);
            case DownloadManager.COLUMN_STATUS:
                return Downloads.Impl.STATUS_UNKNOWN_ERROR;
            case DownloadManager.COLUMN_TOTAL_SIZE_BYTES:
                return -1L;
            case DownloadManager.COLUMN_BYTES_DOWNLOADED_SO_FAR:
                return 0L;
            case DownloadManager.COLUMN_LAST_MODIFIED_TIMESTAMP:
                return r.time;
            case DownloadManager.COLUMN_DESTINATION:
                return r.values.getAsInteger(Downloads.Impl.COLUMN_DESTINATION);
            case DownloadManager.COLUMN_FILE_NAME_HINT:
                return r.values.getAsString(Downloads.Impl.COLUMN_FILE_NAME_HINT);
            case DownloadManager.COLUMN_ALLOW_WRITE:
                return 0;
            default:
                return null;
        }
    }

    private static long idOf(Uri uri) {
        try {
            return ContentUris.parseId(uri);
        } catch (RuntimeException e) {
            return -1;
        }
    }

    @Override
    public Cursor query(AttributionSource as, Uri uri, String[] projection, Bundle queryArgs,
            ICancellationSignal signal) {
        String[] cols = projection != null && projection.length > 0 ? projection
                : DownloadManager.UNDERLYING_COLUMNS;
        MatrixCursor c = new MatrixCursor(cols);
        int uid = Binder.getCallingUid();
        long only = idOf(uri);
        List<Row> rows;
        synchronized (mRows) {
            rows = new ArrayList<>(mRows.values());
        }
        for (Row r : rows) {
            if (r.uid != uid || (only >= 0 && r.id != only)) {
                continue;
            }
            Object[] v = new Object[cols.length];
            for (int i = 0; i < cols.length; i++) {
                v[i] = value(r, cols[i]);
            }
            c.addRow(v);
        }
        return c;
    }

    @Override
    public Uri insert(AttributionSource as, Uri uri, ContentValues values, Bundle extras) {
        int uid = Binder.getCallingUid();
        String pkg = values.getAsString(Downloads.Impl.COLUMN_NOTIFICATION_PACKAGE);
        if (pkg == null && as != null) {
            pkg = as.getPackageName();
        }
        Row r;
        synchronized (mRows) {
            r = new Row(mNextId++, uid, pkg, new ContentValues(values));
            mRows.put(r.id, r);
        }
        Consumer<Intent> b = mBroadcaster;
        if (b != null && pkg != null) {
            Intent done = new Intent(DownloadManager.ACTION_DOWNLOAD_COMPLETE);
            done.setPackage(pkg);
            done.putExtra(DownloadManager.EXTRA_DOWNLOAD_ID, r.id);
            b.accept(done);
        }
        return ContentUris.withAppendedId(Downloads.Impl.CONTENT_URI, r.id);
    }

    @Override
    public Bundle call(AttributionSource as, String authority, String method, String arg,
            Bundle extras) {
        Missing.count(Binder.getCallingUid(), "downloads.call." + method);
        return null;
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

    @Override
    public int delete(AttributionSource as, Uri uri, Bundle extras) {
        int uid = Binder.getCallingUid();
        long only = idOf(uri);
        int n = 0;
        synchronized (mRows) {
            for (var it = mRows.values().iterator(); it.hasNext(); ) {
                Row r = it.next();
                if (r.uid == uid && (only < 0 || r.id == only)) {
                    it.remove();
                    n++;
                }
            }
        }
        return n;
    }

    @Override
    public int update(AttributionSource as, Uri uri, ContentValues values, Bundle extras) {
        // DownloadManager.remove marks rows deleted with an update.
        if (values != null && Integer.valueOf(1).equals(values.getAsInteger(Downloads.Impl.COLUMN_DELETED))) {
            return delete(as, uri, extras);
        }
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
        return null;
    }

    @Override
    public void getTypeAsync(AttributionSource as, Uri uri, RemoteCallback callback) {
        Bundle b = new Bundle();
        b.putString(ContentResolver.REMOTE_CALLBACK_RESULT, null);
        callback.sendResult(b);
    }

    @Override
    public void getTypeAnonymousAsync(Uri uri, RemoteCallback callback) {
        getTypeAsync(null, uri, callback);
    }

    @Override
    public String[] getStreamTypes(AttributionSource as, Uri uri, String mimeTypeFilter) {
        return null;
    }

    @Override
    public ParcelFileDescriptor openFile(AttributionSource as, Uri uri, String mode,
            ICancellationSignal signal) throws FileNotFoundException {
        throw new FileNotFoundException("download " + uri + " has no file");
    }

    @Override
    public AssetFileDescriptor openAssetFile(AttributionSource as, Uri uri, String mode,
            ICancellationSignal signal) throws FileNotFoundException {
        throw new FileNotFoundException("download " + uri + " has no file");
    }

    @Override
    public AssetFileDescriptor openTypedAssetFile(AttributionSource as, Uri uri,
            String mimeTypeFilter, Bundle opts, ICancellationSignal signal)
            throws FileNotFoundException {
        throw new FileNotFoundException("download " + uri + " has no file");
    }

    @Override
    public int checkUriPermission(AttributionSource as, Uri uri, int uid, int modeFlags) {
        return holds(uri, uid, modeFlags) ? PackageManager.PERMISSION_GRANTED
                : PackageManager.PERMISSION_DENIED;
    }

    /** No download has a file (see the class documentation). */
    @Override
    public ParcelFileDescriptor openFor(BrokerCodec.Caller caller, Uri uri)
            throws FileNotFoundException {
        throw new FileNotFoundException("download " + uri + " has no file");
    }

    /** An app has its own requests. */
    @Override
    public boolean holds(Uri uri, int uid, int modeFlags) {
        long id = idOf(uri);
        synchronized (mRows) {
            Row r = id >= 0 ? mRows.get(id) : null;
            return r != null && r.uid == uid;
        }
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
