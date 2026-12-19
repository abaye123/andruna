package org.andruna.server;

import android.Manifest;
import android.app.ContentProviderHolder;
import android.content.AttributionSource;
import android.content.ContentProvider;
import android.content.ContentProviderNative;
import android.content.ContentProviderOperation;
import android.content.ContentProviderResult;
import android.content.ContentResolver;
import android.content.ContentValues;
import android.content.Intent;
import android.content.OperationApplicationException;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageManager;
import android.content.pm.ProviderInfo;
import android.content.res.AssetFileDescriptor;
import android.database.Cursor;
import android.database.MatrixCursor;
import android.net.Uri;
import android.os.Binder;
import android.os.Bundle;
import android.os.CancellationSignal;
import android.os.ICancellationSignal;
import android.os.ParcelFileDescriptor;
import android.os.Process;
import android.os.RemoteCallback;

import java.io.FileNotFoundException;
import java.util.ArrayList;

/**
 * The contacts provider ({@code com.android.contacts} and the legacy
 * {@code contacts}, ADR 0231). Andruna keeps no contacts: the PC's address
 * book is not the app's to read, and there is no contacts app to add
 * any. So the provider answers as Android's does on a device without
 * contacts or accounts:
 * <ul>
 * <li>a query of a known address needs {@code READ_CONTACTS} (or a grant
 * of the address) and returns no rows, with the columns of the address's
 * table ({@link ContactsTables}); {@code provider_status} has its one row,
 * {@code STATUS_EMPTY};</li>
 * <li>an insert, update or delete needs {@code WRITE_CONTACTS}; an insert
 * returns null (a provider's answer for an insert it did not make, which
 * {@code applyBatch} turns into OperationApplicationException), an update
 * or delete changes no row;</li>
 * <li>a photo or vCard is not found ({@code FileNotFoundException});</li>
 * <li>an address that is not the provider's is refused with
 * IllegalArgumentException, as Android's provider refuses it.</li>
 * </ul>
 */
public final class ContactsProvider extends ContentProviderNative implements SystemProvider {
    private static final String PACKAGE = "com.android.providers.contacts";
    private static final String PROVIDER_CLASS = PACKAGE + ".ContactsProvider2";

    private final ContentProviderHolder mHolder;
    private final UriGrants mGrants;
    /** The provider as a ContentProvider, for ContentProviderOperation.apply. */
    private final Local mLocal = new Local();

    public ContactsProvider(UriGrants grants) {
        mGrants = grants;
        ApplicationInfo ai = new ApplicationInfo();
        ai.packageName = PACKAGE;
        ai.uid = Process.SYSTEM_UID;
        ai.processName = "system";
        ai.flags = ApplicationInfo.FLAG_SYSTEM;
        ProviderInfo pi = new ProviderInfo();
        pi.authority = ContactsTables.LEGACY_AUTHORITY + ";" + ContactsTables.AUTHORITY;
        pi.name = PROVIDER_CLASS;
        pi.packageName = PACKAGE;
        pi.applicationInfo = ai;
        pi.exported = true;
        pi.grantUriPermissions = true;
        pi.multiprocess = false;
        pi.readPermission = Manifest.permission.READ_CONTACTS;
        pi.writePermission = Manifest.permission.WRITE_CONTACTS;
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
        return ContactsTables.AUTHORITY;
    }

    @Override
    public String[] authorities() {
        return new String[] {ContactsTables.AUTHORITY, ContactsTables.LEGACY_AUTHORITY};
    }

    @Override
    public String getProviderName() {
        return ContactsTables.AUTHORITY;
    }

    /** No contacts: nothing an app holds by itself. */
    @Override
    public boolean holds(Uri uri, int uid, int modeFlags) {
        return false;
    }

    // --- addresses and permissions ---------------------------------------------------

    /** The table of {@code uri}; IllegalArgumentException when it is not the provider's. */
    private static ContactsTables.Table table(Uri uri) {
        Uri u = uri != null ? ContentProvider.getUriWithoutUserId(uri) : null;
        ContactsTables.Table t = u != null
                ? ContactsTables.match(u.getAuthority(), u.getPathSegments()) : null;
        if (t == null) {
            throw new IllegalArgumentException("Unknown URI " + uri);
        }
        return t;
    }

    /**
     * The provider's read or write permission, or a grant of the address,
     * as Android's ContentProvider.Transport enforces them.
     */
    private void enforce(Uri uri, boolean write) {
        int uid = Binder.getCallingUid();
        String permission = write ? Manifest.permission.WRITE_CONTACTS
                : Manifest.permission.READ_CONTACTS;
        if (Permissions.check(permission, uid) == PackageManager.PERMISSION_GRANTED) {
            return;
        }
        int flag = write ? Intent.FLAG_GRANT_WRITE_URI_PERMISSION
                : Intent.FLAG_GRANT_READ_URI_PERMISSION;
        if (uri != null && mGrants != null && mGrants.check(uri, uid, flag)) {
            return;
        }
        throw new SecurityException("Permission Denial: " + (write ? "writing " : "reading ")
                + PROVIDER_CLASS + " uri " + uri + " from pid=" + Binder.getCallingPid()
                + ", uid=" + uid + " requires " + permission + ", or grantUriPermission()");
    }

    // --- the provider -------------------------------------------------------------------

    @Override
    public Cursor query(AttributionSource as, Uri uri, String[] projection, Bundle queryArgs,
            ICancellationSignal signal) {
        ContactsTables.Table t = table(uri);
        enforce(uri, false);
        return rows(t, projection);
    }

    private static Cursor rows(ContactsTables.Table t, String[] projection) {
        String[] cols = ContactsTables.columns(t, projection);
        MatrixCursor c = new MatrixCursor(cols);
        if (t.isProviderStatus()) {
            c.addRow(ContactsTables.providerStatusRow(cols));
        }
        return c;
    }

    @Override
    public Uri insert(AttributionSource as, Uri uri, ContentValues values, Bundle extras) {
        table(uri);
        enforce(uri, true);
        Missing.count(Binder.getCallingUid(), "contacts.insert");
        return null;
    }

    @Override
    public int bulkInsert(AttributionSource as, Uri uri, ContentValues[] values) {
        table(uri);
        enforce(uri, true);
        Missing.count(Binder.getCallingUid(), "contacts.insert");
        return 0;
    }

    @Override
    public int update(AttributionSource as, Uri uri, ContentValues values, Bundle extras) {
        table(uri);
        enforce(uri, true);
        return 0;
    }

    @Override
    public int delete(AttributionSource as, Uri uri, Bundle extras) {
        table(uri);
        enforce(uri, true);
        return 0;
    }

    /**
     * Each operation is checked as its own call would be, then applied as
     * Android applies it (ContentProviderOperation.apply): an insert fails
     * the batch, and so does an expected count other than 0, unless the
     * operation allows exceptions.
     */
    @Override
    public ContentProviderResult[] applyBatch(AttributionSource as, String authority,
            ArrayList<ContentProviderOperation> operations)
            throws OperationApplicationException {
        for (ContentProviderOperation op : operations) {
            if (op.isCall()) {
                continue;
            }
            table(op.getUri());
            if (op.isReadOperation()) {
                enforce(op.getUri(), false);
            }
            if (op.isWriteOperation()) {
                enforce(op.getUri(), true);
            }
        }
        ContentProviderResult[] out = new ContentProviderResult[operations.size()];
        for (int i = 0; i < out.length; i++) {
            out[i] = operations.get(i).apply(mLocal, out, i);
        }
        return out;
    }

    @Override
    public Bundle call(AttributionSource as, String authority, String method, String arg,
            Bundle extras) {
        Uri uri = Uri.parse("content://" + ContactsTables.AUTHORITY);
        if ("queryDefaultAccount".equals(method)) {
            // No default account: new contacts would be the device's.
            enforce(uri, false);
            Bundle b = new Bundle();
            b.putParcelable("key_default_account", null);
            return b;
        }
        if ("querySimAccounts".equals(method)) {
            // No SIM.
            enforce(uri, false);
            Bundle b = new Bundle();
            b.putParcelableArrayList("key_sim_accounts", new ArrayList<>());
            return b;
        }
        // Android's provider answers null to a method it does not know.
        Missing.count(Binder.getCallingUid(), "contacts.call." + method);
        return null;
    }

    @Override
    public String getType(AttributionSource as, Uri uri) {
        return table(uri).type;
    }

    @Override
    public void getTypeAsync(AttributionSource as, Uri uri, RemoteCallback callback) {
        String type;
        try {
            type = getType(as, uri);
        } catch (IllegalArgumentException e) {
            type = null;
        }
        Bundle b = new Bundle();
        b.putString(ContentResolver.REMOTE_CALLBACK_RESULT, type);
        callback.sendResult(b);
    }

    @Override
    public void getTypeAnonymousAsync(Uri uri, RemoteCallback callback) {
        getTypeAsync(null, uri, callback);
    }

    @Override
    public String[] getStreamTypes(AttributionSource as, Uri uri, String mimeTypeFilter) {
        ContactsTables.Table t = table(uri);
        if (!t.file || t.type == null) {
            return null;
        }
        return mimeTypeFilter == null
                || android.content.ClipDescription.compareMimeTypes(t.type, mimeTypeFilter)
                ? new String[] {t.type} : null;
    }

    @Override
    public ParcelFileDescriptor openFile(AttributionSource as, Uri uri, String mode,
            ICancellationSignal signal) throws FileNotFoundException {
        table(uri);
        boolean write = mode != null && (mode.contains("w") || mode.contains("t"));
        enforce(uri, write);
        throw new FileNotFoundException("No file at: " + uri);
    }

    @Override
    public AssetFileDescriptor openAssetFile(AttributionSource as, Uri uri, String mode,
            ICancellationSignal signal) throws FileNotFoundException {
        openFile(as, uri, mode, signal);
        return null;
    }

    @Override
    public AssetFileDescriptor openTypedAssetFile(AttributionSource as, Uri uri,
            String mimeTypeFilter, Bundle opts, ICancellationSignal signal)
            throws FileNotFoundException {
        return openAssetFile(as, uri, "r", signal);
    }

    @Override
    public int checkUriPermission(AttributionSource as, Uri uri, int uid, int modeFlags) {
        return mGrants != null && mGrants.check(uri, uid, modeFlags)
                ? PackageManager.PERMISSION_GRANTED : PackageManager.PERMISSION_DENIED;
    }

    @Override
    public ICancellationSignal createCancellationSignal() {
        // Never null: ContentProviderNative sends its binder.
        return CancellationSignal.createTransport();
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
     * The same answers as a ContentProvider, for the operations of a batch;
     * the caller's permissions were checked before.
     */
    private static final class Local extends ContentProvider {
        @Override
        public boolean onCreate() {
            return true;
        }

        @Override
        public Cursor query(Uri uri, String[] projection, String selection,
                String[] selectionArgs, String sortOrder) {
            return rows(table(uri), projection);
        }

        @Override
        public String getType(Uri uri) {
            return table(uri).type;
        }

        @Override
        public Uri insert(Uri uri, ContentValues values) {
            table(uri);
            return null;
        }

        @Override
        public int delete(Uri uri, String selection, String[] selectionArgs) {
            table(uri);
            return 0;
        }

        @Override
        public int update(Uri uri, ContentValues values, String selection,
                String[] selectionArgs) {
            table(uri);
            return 0;
        }

        @Override
        public Bundle call(String authority, String method, String arg, Bundle extras) {
            return null;
        }
    }
}
