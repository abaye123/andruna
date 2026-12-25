package org.andruna.server;

import android.app.ContentProviderHolder;
import android.content.AttributionSource;
import android.content.ClipDescription;
import android.content.ContentProviderNative;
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
import android.net.Uri;
import android.os.Binder;
import android.os.Bundle;
import android.os.ICancellationSignal;
import android.os.ParcelFileDescriptor;
import android.os.Process;
import android.os.RemoteCallback;
import android.provider.DocumentsContract;
import android.util.Slog;

import java.io.FileNotFoundException;
import java.io.IOException;
import java.util.ArrayList;

/**
 * The content providers whose data sysd holds (ADR 0073, ADR 0074), served
 * from the system server as Android's own providers are:
 *
 * <ul>
 * <li>{@code org.andruna.documents}: documents the user granted through a
 *     picker ({@link Pickers}). Opening one asks sysd ({@code DocOpen}),
 *     which checks the grant for the calling package and opens the file;
 *     the handle it duplicates into this process becomes the call's
 *     {@link ParcelFileDescriptor} ({@link Broker#adopt}), which Binder
 *     carries to the app. {@code createDocument} and {@code deleteDocument}
 *     (DocumentsContract's {@code call} methods) create and delete in a
 *     granted tree.</li>
 * <li>{@code org.andruna.clipboard}: images that came from the Windows
 *     clipboard, opened read-only ({@code ClipOpen}).</li>
 * </ul>
 *
 * <p>The provider is an {@code IContentProvider} of its own rather than a
 * {@code ContentProvider}: there is no Context in the system server for the
 * framework's permission checks, and sysd's grants are the check (by
 * package; no Android URI grant is involved). Queries ({@code query}, and
 * so {@code DocumentsContract} columns) need the CursorWindow natives,
 * which are not built yet: they throw {@code UnsupportedOperationException}
 * and are counted, as are the other methods a document provider does not
 * have.
 */
public final class BrokerProvider extends ContentProviderNative implements SystemProvider {
    private static final String TAG = "AndrunaBrokerProvider";
    private static final String PACKAGE = "org.andruna.system";

    /** The document flags that say it can be written. */
    private static final int WRITABLE = DocumentsContract.Document.FLAG_SUPPORTS_WRITE
            | DocumentsContract.Document.FLAG_DIR_SUPPORTS_CREATE
            | DocumentsContract.Document.FLAG_SUPPORTS_DELETE;

    private final String mAuthority;
    private final Control mControl;
    private final ContentProviderHolder mHolder;
    private volatile UriGrants mGrants;

    public BrokerProvider(String authority, Control control) {
        mAuthority = authority;
        mControl = control;
        ApplicationInfo ai = new ApplicationInfo();
        ai.packageName = PACKAGE;
        ai.uid = Process.SYSTEM_UID;
        ai.processName = "system";
        ai.flags = ApplicationInfo.FLAG_SYSTEM;
        ProviderInfo pi = new ProviderInfo();
        pi.authority = authority;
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
        return mAuthority;
    }

    @Override
    public String getProviderName() {
        return mAuthority;
    }

    private boolean documents() {
        return BrokerCodec.DOCUMENTS_AUTHORITY.equals(mAuthority);
    }

    /** Where apps' grants of documents to other apps are kept (ADR 0196). */
    void setGrants(UriGrants grants) {
        mGrants = grants;
    }

    private BrokerCodec.Caller caller(AttributionSource as) {
        return Broker.caller(mControl, as != null ? as.getPackageName() : null);
    }

    /** The caller, or the app whose access to the document {@code uri} it was granted. */
    private BrokerCodec.Caller caller(AttributionSource as, Uri uri, int modeFlags) {
        UriGrants grants = mGrants;
        return grants != null ? grants.via(caller(as), uri, modeFlags) : caller(as);
    }

    /** sysd's grants of documents, by package; its clipboard is guarded there per call. */
    @Override
    public boolean holds(Uri uri, int uid, int modeFlags) {
        if (!documents()) {
            return (modeFlags & Intent.FLAG_GRANT_WRITE_URI_PERMISSION) == 0;
        }
        java.util.List<Control.Pkg> pkgs = mControl.packagesForUid(uid);
        if (pkgs.isEmpty()) {
            return false;
        }
        BrokerCodec.Message call = BrokerCodec.call(BrokerCodec.DOC_QUERY,
                new BrokerCodec.Caller(uid, pkgs.get(0).name));
        call.uri = uri.toString();
        try {
            BrokerCodec.Message r = ask(call);
            return (modeFlags & Intent.FLAG_GRANT_WRITE_URI_PERMISSION) == 0
                    || (r.docs != null && !r.docs.isEmpty() && (r.docs.get(0).flags & WRITABLE) != 0);
        } catch (FileNotFoundException e) {
            // A granted document that is gone: the grant is still there.
            return true;
        } catch (IOException | RuntimeException e) {
            return false;
        }
    }

    private Uri checked(Uri uri) throws FileNotFoundException {
        if (uri == null || !ContentResolver.SCHEME_CONTENT.equals(uri.getScheme())
                || !mAuthority.equals(uri.getAuthority())) {
            throw new FileNotFoundException("not a document of " + mAuthority + ": " + uri);
        }
        return uri;
    }

    private static BrokerCodec.Message ask(BrokerCodec.Message call) throws IOException {
        Broker b = Broker.get(Broker.CALL_TIMEOUT_MS);
        if (b == null) {
            throw new FileNotFoundException("sysd's broker channel is not connected");
        }
        return b.call(call, Broker.CALL_TIMEOUT_MS);
    }

    private UnsupportedOperationException unsupported(String method) {
        Missing.count(Binder.getCallingUid(), mAuthority + "." + method);
        return new UnsupportedOperationException(mAuthority + " has no " + method);
    }

    // --- files ----------------------------------------------------------------

    @Override
    public ParcelFileDescriptor openFile(AttributionSource as, Uri uri, String mode,
            ICancellationSignal signal) throws FileNotFoundException {
        checked(uri);
        String m = mode == null || mode.isEmpty() ? "r" : mode;
        return open(documents() ? caller(as, uri, UriGrants.modeFlags(m)) : caller(as), uri, m);
    }

    @Override
    public ParcelFileDescriptor openFor(BrokerCodec.Caller caller, Uri uri, String mode)
            throws FileNotFoundException {
        checked(uri);
        UriGrants grants = mGrants;
        BrokerCodec.Caller c = documents() && grants != null
                ? grants.via(caller, uri, UriGrants.modeFlags(mode)) : caller;
        return open(c, uri, mode);
    }

    @Override
    public String[] describeFor(BrokerCodec.Caller caller, Uri uri) {
        UriGrants grants = mGrants;
        if (!documents() || grants == null) {
            return new String[] {"image.png", "image/png"};
        }
        try {
            checked(uri);
            BrokerCodec.Message call = BrokerCodec.call(BrokerCodec.DOC_QUERY,
                    grants.via(caller, uri, Intent.FLAG_GRANT_READ_URI_PERMISSION));
            call.uri = uri.toString();
            BrokerCodec.Message r = ask(call);
            if (r.docs != null && !r.docs.isEmpty()) {
                return new String[] {r.docs.get(0).displayName, r.docs.get(0).mimeType};
            }
        } catch (IOException | RuntimeException e) {
            Slog.w(TAG, "no name of a document: " + e.getClass().getSimpleName());
        }
        return new String[2];
    }

    /** Opens the document or clipboard item {@code uri} as {@code c} in mode {@code m}. */
    private ParcelFileDescriptor open(BrokerCodec.Caller c, Uri uri, String m)
            throws FileNotFoundException {
        BrokerCodec.Message call;
        if (documents()) {
            call = BrokerCodec.call(BrokerCodec.DOC_OPEN, c);
            call.uri = uri.toString();
            call.mode = m;
        } else {
            if (!m.equals("r")) {
                throw new FileNotFoundException("clipboard content is read-only");
            }
            call = BrokerCodec.call(BrokerCodec.CLIP_OPEN, c);
            call.uri = uri.toString();
        }
        try {
            BrokerCodec.Message r = ask(call);
            if (r.kind != BrokerCodec.HANDLE) {
                throw new FileNotFoundException("sysd gave no file for " + uri);
            }
            return Broker.adopt(r, m);
        } catch (FileNotFoundException e) {
            throw e;
        } catch (IOException e) {
            FileNotFoundException f = new FileNotFoundException(e.getMessage());
            f.initCause(e);
            throw f;
        }
    }

    @Override
    public AssetFileDescriptor openAssetFile(AttributionSource as, Uri uri, String mode,
            ICancellationSignal signal) throws FileNotFoundException {
        return new AssetFileDescriptor(openFile(as, uri, mode, signal), 0,
                AssetFileDescriptor.UNKNOWN_LENGTH);
    }

    @Override
    public AssetFileDescriptor openTypedAssetFile(AttributionSource as, Uri uri,
            String mimeTypeFilter, Bundle opts, ICancellationSignal signal)
            throws FileNotFoundException {
        if (mimeTypeFilter != null && !mimeTypeFilter.equals("*/*")) {
            String type = getType(as, uri);
            if (type != null && !ClipDescription.compareMimeTypes(type, mimeTypeFilter)) {
                throw new FileNotFoundException("Can't open " + uri + " as type "
                        + mimeTypeFilter);
            }
        }
        return openAssetFile(as, uri, "r", signal);
    }

    // --- types ----------------------------------------------------------------

    @Override
    public String getType(AttributionSource as, Uri uri) {
        if (!documents()) {
            return uri != null && uri.getPath() != null && uri.getPath().startsWith("/image/")
                    ? "image/png" : null;
        }
        try {
            checked(uri);
            BrokerCodec.Message call = BrokerCodec.call(BrokerCodec.DOC_QUERY,
                    caller(as, uri, Intent.FLAG_GRANT_READ_URI_PERMISSION));
            call.uri = uri.toString();
            BrokerCodec.Message r = ask(call);
            return r.docs != null && !r.docs.isEmpty() ? r.docs.get(0).mimeType : null;
        } catch (IOException | RuntimeException e) {
            // Android's providers answer null for a document they cannot
            // describe to this caller.
            Slog.w(TAG, "no type of a document: " + e.getClass().getSimpleName());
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
        Bundle b = new Bundle();
        b.putString(ContentResolver.REMOTE_CALLBACK_RESULT, null);
        callback.sendResult(b);
    }

    @Override
    public String[] getStreamTypes(AttributionSource as, Uri uri, String mimeTypeFilter) {
        String type = getType(as, uri);
        if (type == null || (mimeTypeFilter != null
                && !ClipDescription.compareMimeTypes(type, mimeTypeFilter))) {
            return null;
        }
        return new String[] {type};
    }

    // --- DocumentsContract calls -------------------------------------------------

    @Override
    public Bundle call(AttributionSource as, String authority, String method, String arg,
            Bundle extras) {
        if (!documents() || extras == null) {
            throw unsupported("call." + method);
        }
        Uri uri = extras.getParcelable(DocumentsContract.EXTRA_URI, Uri.class);
        try {
            checked(uri);
            switch (method) {
                case DocumentsContract.METHOD_CREATE_DOCUMENT: {
                    BrokerCodec.Message c = BrokerCodec.call(BrokerCodec.DOC_CREATE, caller(as));
                    c.uri = uri.toString();
                    c.mimeType = extras.getString(DocumentsContract.Document.COLUMN_MIME_TYPE);
                    c.name = extras.getString(DocumentsContract.Document.COLUMN_DISPLAY_NAME);
                    if (c.mimeType == null || c.name == null) {
                        throw new IllegalArgumentException("a type and a name are needed");
                    }
                    BrokerCodec.Message r = ask(c);
                    Bundle out = new Bundle();
                    out.putParcelable(DocumentsContract.EXTRA_URI,
                            Uri.parse(r.docs.get(0).uri));
                    return out;
                }
                case DocumentsContract.METHOD_DELETE_DOCUMENT: {
                    BrokerCodec.Message c = BrokerCodec.call(BrokerCodec.DOC_DELETE, caller(as));
                    c.uri = uri.toString();
                    ask(c);
                    return new Bundle();
                }
                default:
                    throw unsupported("call." + method);
            }
        } catch (IOException e) {
            // DocumentsContract turns a failed call into an exception.
            throw new IllegalStateException(e.getMessage(), e);
        }
    }

    // --- what a document provider of sysd's does not have --------------------------

    @Override
    public Cursor query(AttributionSource as, Uri uri, String[] projection, Bundle queryArgs,
            ICancellationSignal signal) {
        throw unsupported("query");
    }

    @Override
    public Uri insert(AttributionSource as, Uri uri, ContentValues values, Bundle extras) {
        throw unsupported("insert");
    }

    @Override
    public int bulkInsert(AttributionSource as, Uri uri, ContentValues[] values) {
        throw unsupported("bulkInsert");
    }

    @Override
    public int delete(AttributionSource as, Uri uri, Bundle extras) {
        throw unsupported("delete");
    }

    @Override
    public int update(AttributionSource as, Uri uri, ContentValues values, Bundle extras) {
        throw unsupported("update");
    }

    @Override
    public ContentProviderResult[] applyBatch(AttributionSource as, String authority,
            ArrayList<ContentProviderOperation> operations) {
        throw unsupported("applyBatch");
    }

    @Override
    public int checkUriPermission(AttributionSource as, Uri uri, int uid, int modeFlags) {
        return holds(uri, uid, modeFlags) ? PackageManager.PERMISSION_GRANTED
                : PackageManager.PERMISSION_DENIED;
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
