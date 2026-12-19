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
import android.os.UserHandle;
import android.system.ErrnoException;
import android.system.Os;
import android.system.OsConstants;
import android.telephony.PhoneNumberUtils;
import android.util.Slog;

import libcore.io.IoUtils;

import java.io.FileDescriptor;
import java.io.FileNotFoundException;
import java.io.IOException;
import java.util.ArrayList;
import java.util.Collection;
import java.util.Collections;
import java.util.List;
import java.util.Locale;
import java.util.Set;
import java.util.WeakHashMap;

/**
 * The contacts provider ({@code com.android.contacts} and the legacy
 * {@code contacts}, ADR 0231). It has no address book of its own: the
 * contacts are Windows', which only sysd reads, for an app the user
 * allowed. They are held in memory here, as the rows of Android's tables
 * ({@link ContactsBook}, {@link ContactsDatabase}), and never written to
 * disk nor logged.
 * <ul>
 * <li>a query of a known address needs {@code READ_CONTACTS} (or a grant
 * of the address); sysd checks the permission again and says whether what
 * is held is still what Windows has. No rows, with the table's columns
 * ({@link ContactsTables}), when Windows has no contacts or gives none, or
 * the user refused an app that targets an API level below 23;</li>
 * <li>an insert, update or delete needs {@code WRITE_CONTACTS}; nothing is
 * written into Windows' contacts: an insert returns null (a provider's
 * answer for an insert it did not make, which {@code applyBatch} turns into
 * OperationApplicationException), an update or delete changes no row;</li>
 * <li>a contact's photo opens; a vCard is not found
 * ({@code FileNotFoundException});</li>
 * <li>an address that is not the provider's is refused with
 * {@code IllegalArgumentException};</li>
 * <li>observers, and the cursors apps have open, are told when Windows'
 * contacts change.</li>
 * </ul>
 */
public final class ContactsProvider extends ContentProviderNative implements SystemProvider {
    private static final String PACKAGE = "com.android.providers.contacts";
    private static final String PROVIDER_CLASS = PACKAGE + ".ContactsProvider2";

    private static final String TAG = "AndrunaContacts";
    /** sysd may have to ask the user about an app below API 23 first. */
    private static final long ASK_TIMEOUT_MS = 11 * 60_000;
    /** The column of a photo's bytes (ContactsContract.CommonDataKinds.Photo.PHOTO). */
    private static final String PHOTO_BYTES = "data15";
    /** How many photos one query reads, and the largest it returns. */
    private static final int MAX_QUERY_PHOTOS = 100;
    private static final int MAX_QUERY_PHOTO_BYTES = 256 * 1024;

    private final ContentProviderHolder mHolder;
    private final Control mControl;
    private final ContentService mContent;
    private final UriGrants mGrants;
    /** The provider as a ContentProvider, for ContentProviderOperation.apply. */
    private final Local mLocal = new Local();

    /** The contacts as sysd last gave them, and their tables (null: not made yet). */
    private ContactsBook mBook = ContactsBook.EMPTY;
    private ContactsDatabase mTables;
    private Broker mNoticeSource;
    /** The cursors apps have. */
    private final Set<LiveCursor> mCursors = Collections.newSetFromMap(new WeakHashMap<>());

    public ContactsProvider(Control control, ContentService content, UriGrants grants) {
        mControl = control;
        mContent = content;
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

    /** As any provider with permissions: an app that holds them may grant an address. */
    @Override
    public boolean holds(Uri uri, int uid, int modeFlags) {
        boolean read = (modeFlags & Intent.FLAG_GRANT_READ_URI_PERMISSION) != 0;
        boolean write = (modeFlags & Intent.FLAG_GRANT_WRITE_URI_PERMISSION) != 0;
        return (read || write) && (!read || reads(uid))
                && (!write || Permissions.check(Manifest.permission.WRITE_CONTACTS, uid)
                        == PackageManager.PERMISSION_GRANTED);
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

    // --- Windows' contacts -------------------------------------------------------------

    private static boolean reads(int uid) {
        return Permissions.check(Manifest.permission.READ_CONTACTS, uid)
                == PackageManager.PERMISSION_GRANTED;
    }

    /**
     * Who sysd is asked as: the app of the current call, or the one that
     * granted it {@code uri}, whose access it is then.
     */
    private BrokerCodec.Caller caller(AttributionSource as, Uri uri) {
        BrokerCodec.Caller own = Broker.caller(mControl, as != null ? as.getPackageName() : null);
        return reads(own.uid) || mGrants == null ? own
                : mGrants.via(own, uri, Intent.FLAG_GRANT_READ_URI_PERMISSION);
    }

    /**
     * sysd's answer to a contacts request, which checks the app's
     * permission itself; null when it cannot answer, or when the user
     * refused an app below API 23, which then finds no contacts (as Android
     * answers such an app) while its permission stands.
     */
    private ContactsWire.Response ask(BrokerCodec.Caller caller, byte[] request) {
        Broker b = Broker.get(Broker.CALL_TIMEOUT_MS);
        if (b == null) {
            Slog.w(TAG, "sysd is not reachable");
            return null;
        }
        synchronized (this) {
            if (mNoticeSource != b) {
                mNoticeSource = b;
                b.addNoticeListener(m -> {
                    if (m.kind == BrokerCodec.CONTACTS_CHANGED) {
                        changed();
                    }
                });
            }
        }
        BrokerCodec.Message call = BrokerCodec.call(BrokerCodec.CONTACTS, caller);
        call.data = request;
        try {
            BrokerCodec.Message reply = b.call(call, ASK_TIMEOUT_MS);
            if (reply.kind == BrokerCodec.CONTACTS_REPLY) {
                return ContactsWire.decode(reply.data);
            }
        } catch (SecurityException e) {
            if (!reads(caller.uid)) {
                throw e;
            }
        } catch (IOException | ContactsWire.DecodeException | RuntimeException e) {
            Slog.w(TAG, "no contacts from sysd: " + e.getMessage());
        }
        return null;
    }

    /** Asks sysd whether what is held is what Windows has, and takes what it has. */
    private void refresh(BrokerCodec.Caller caller) {
        long known;
        synchronized (this) {
            known = mBook.version;
        }
        ContactsWire.Response r = ask(caller, ContactsWire.list(known));
        if (r == null) {
            // Not for this app now; what is held is another's answer.
            throw new NoContactsException();
        }
        if (r.kind == ContactsWire.UNCHANGED) {
            return;
        }
        ContactsBook book = r.kind != ContactsWire.CONTACTS ? ContactsBook.EMPTY
                : new ContactsBook(r.version, r.contacts, ContactsProvider::e164,
                        snapshot(), System.currentTimeMillis());
        synchronized (this) {
            mBook = book;
            if (mTables != null) {
                mTables.close();
                mTables = null;
            }
        }
    }

    /** There are no contacts for this call: an empty table. */
    private static final class NoContactsException extends RuntimeException {
    }

    private synchronized ContactsBook snapshot() {
        return mBook;
    }

    /** {@code number} in E.164 form, read as one of the user's country; null when it is not one. */
    private static String e164(String number) {
        return PhoneNumberUtils.formatNumberToE164(number, Locale.getDefault().getCountry());
    }

    /** Windows' contacts changed: observers and open cursors are told. */
    private void changed() {
        List<LiveCursor> open;
        synchronized (mCursors) {
            open = new ArrayList<>(mCursors);
        }
        for (LiveCursor c : open) {
            c.changed();
        }
        try {
            mContent.notifyChange(new Uri[] {Uri.parse("content://" + ContactsTables.AUTHORITY),
                    Uri.parse("content://" + ContactsTables.LEGACY_AUTHORITY)}, null, true, 0,
                    UserHandle.USER_ALL, 0, PACKAGE);
        } catch (RuntimeException e) {
            Slog.w(TAG, "notifyChange: " + e);
        }
    }

    /** A cursor whose owner (through its binder) is told when the contacts change. */
    private static final class LiveCursor extends MatrixCursor {
        LiveCursor(String[] columns) {
            super(columns);
        }

        void changed() {
            onChange(false);
        }
    }

    // --- queries -----------------------------------------------------------------------

    /** Which rows of which view an address names; {@link #view} null: none. */
    private static final class Rows {
        String view;
        String[] columns;
        String where = "1";
        String sort;

        static Rows of(String view, String[] columns, String where) {
            Rows r = new Rows();
            r.view = view;
            r.columns = columns;
            r.where = where;
            return r;
        }
    }

    private static final Rows NONE = new Rows();
    private static final String BY_NAME = "sort_key COLLATE LOCALIZED ASC, _id";

    private static String in(String column, Collection<Long> ids) {
        StringBuilder b = new StringBuilder(column).append(" IN (");
        String comma = "";
        for (long id : ids) {
            b.append(comma).append(id);
            comma = ",";
        }
        return b.append(")").toString();
    }

    private static String mimetype(String... types) {
        return "mimetype IN ('" + String.join("','", types) + "')";
    }

    private static long number(String s) {
        try {
            return Long.parseLong(s);
        } catch (NumberFormatException e) {
            return -1;
        }
    }

    /** The contact a {@code contacts/#}, {@code contacts/lookup/*} or raw contact address names. */
    private static long contactOf(ContactsBook book, List<String> path) {
        if (path.size() < 2) {
            return -1;
        }
        if (path.get(0).equals("contacts") && path.get(1).equals("lookup")) {
            return path.size() > 2 ? book.byLookup(path.get(2)) : -1;
        }
        return path.get(0).equals("contacts") || path.get(0).equals("raw_contacts")
                ? number(path.get(1)) : -1;
    }

    /** What {@code uri}, an address of {@code t}, names among {@code book}. */
    private static Rows rowsOf(ContactsBook book, ContactsTables.Table t, Uri uri) {
        // Only the contacts of the device are here, no directory's.
        String directory = uri.getQueryParameter("directory");
        if (directory != null && !directory.equals("0")) {
            return NONE;
        }
        List<String> path = uri.getPathSegments();
        String last = path.get(path.size() - 1);
        long contact = contactOf(book, path);
        switch (t.pattern) {
            case "contacts", "contacts/enterprise":
                return Rows.of(ContactsDatabase.CONTACTS, ContactsTables.CONTACTS, "1");
            case "contacts/filter/*", "contacts/filter_enterprise/*": {
                Rows r = Rows.of(ContactsDatabase.CONTACTS, ContactsTables.CONTACTS,
                        in("_id", book.filterContacts(last)));
                r.sort = BY_NAME;
                return r;
            }
            case "contacts/#", "contacts/lookup/*", "contacts/lookup/*/#":
                return Rows.of(ContactsDatabase.CONTACTS, ContactsTables.CONTACTS,
                        "_id = " + contact);
            case "contacts/#/data", "contacts/lookup/*/data", "contacts/lookup/*/#/data",
                    "raw_contacts/#/data":
                return Rows.of(ContactsDatabase.DATA, ContactsTables.DATA_JOINED,
                        "raw_contact_id = " + contact);
            case "contacts/#/photo", "contacts/lookup/*/photo", "contacts/lookup/*/#/photo":
                return Rows.of(ContactsDatabase.DATA, ContactsTables.DATA_JOINED,
                        "raw_contact_id = " + contact + " AND "
                                + mimetype(ContactsBook.PHOTO));
            case "contacts/#/entities", "contacts/lookup/*/entities",
                    "contacts/lookup/*/#/entities", "raw_contacts/#/entity":
                return Rows.of(ContactsDatabase.ENTITIES, ContactsTables.ENTITIES,
                        "raw_contact_id = " + contact);
            case "raw_contact_entities":
                return Rows.of(ContactsDatabase.ENTITIES, ContactsTables.ENTITIES, "1");
            case "raw_contacts":
                return Rows.of(ContactsDatabase.RAW_CONTACTS, ContactsTables.RAW_CONTACTS, "1");
            case "raw_contacts/#":
                return Rows.of(ContactsDatabase.RAW_CONTACTS, ContactsTables.RAW_CONTACTS,
                        "_id = " + contact);
            case "data":
                return data("1");
            case "data/#":
                return data("_id = " + number(last));
            case "data/phones", "data_enterprise/phones", "data/callables",
                    "data/phones/filter", "data/phones/filter_enterprise",
                    "data/callables/filter", "data/callables/filter_enterprise":
                return data(mimetype(ContactsBook.PHONE));
            case "data/phones/#", "data/callables/#":
                return data(mimetype(ContactsBook.PHONE) + " AND _id = " + number(last));
            case "data/phones/filter/*", "data/phones/filter_enterprise/*",
                    "data/callables/filter/*", "data/callables/filter_enterprise/*":
                return filtered(book.filterData(last, true, false));
            case "data/emails", "data/emails/lookup", "data/emails/filter",
                    "data/emails/filter_enterprise":
                return data(mimetype(ContactsBook.EMAIL));
            case "data/emails/#":
                return data(mimetype(ContactsBook.EMAIL) + " AND _id = " + number(last));
            case "data/emails/lookup/*", "data/emails/lookup_enterprise/*":
                return data(in("_id", book.emailRows(last)));
            case "data/emails/filter/*", "data/emails/filter_enterprise/*":
                return filtered(book.filterData(last, false, true));
            case "data/postals":
                return data(mimetype(ContactsBook.POSTAL));
            case "data/postals/#":
                return data(mimetype(ContactsBook.POSTAL) + " AND _id = " + number(last));
            case "data/contactables", "data/contactables/filter":
                return data(mimetype(ContactsBook.PHONE, ContactsBook.EMAIL));
            case "data/contactables/filter/*":
                return filtered(book.filterData(last, true, true));
            case "phone_lookup/*", "phone_lookup_enterprise/*":
                if (uri.getBooleanQueryParameter("sip", false)) {
                    return NONE;
                }
                return Rows.of(ContactsDatabase.PHONE_LOOKUP, ContactsTables.PHONE_LOOKUPS,
                        in("data_id", book.phoneRows(last, ContactsProvider::e164)));
            default:
                // Groups, the profile, the API before Android 2.0 and so on:
                // Windows has nothing for them.
                return NONE;
        }
    }

    private static Rows data(String where) {
        return Rows.of(ContactsDatabase.DATA, ContactsTables.DATA_JOINED, where);
    }

    private static Rows filtered(Set<Long> ids) {
        Rows r = data(in("_id", ids));
        r.sort = BY_NAME;
        return r;
    }

    @Override
    public Cursor query(AttributionSource as, Uri uri, String[] projection, Bundle queryArgs,
            ICancellationSignal signal) {
        ContactsTables.Table t = table(uri);
        enforce(uri, false);
        return rows(caller(as, uri), t, ContentProvider.getUriWithoutUserId(uri), projection,
                queryArgs);
    }

    /** The answer to a query of {@code uri} by {@code caller}, who may read it. */
    private Cursor rows(BrokerCodec.Caller caller, ContactsTables.Table t, Uri uri,
            String[] projection, Bundle args) {
        try {
            refresh(caller);
        } catch (NoContactsException e) {
            return none(t, projection, ContactsTables.STATUS_EMPTY);
        }
        ContactsBook book = snapshot();
        if (t.isProviderStatus()) {
            return none(t, projection, book.contacts.isEmpty() ? ContactsTables.STATUS_EMPTY
                    : ContactsTables.STATUS_NORMAL);
        }
        Rows r = rowsOf(book, t, uri);
        if (r.view == null) {
            return none(t, projection, ContactsTables.STATUS_EMPTY);
        }
        boolean all = projection == null || projection.length == 0;
        String[] columns = all ? r.columns : projection;
        if (r.columns != ContactsTables.CONTACTS
                && (all ? t.file : List.of(projection).contains(PHOTO_BYTES))) {
            loadPhotos(caller, book, r.where);
        }
        String selection = args != null
                ? args.getString(ContentResolver.QUERY_ARG_SQL_SELECTION) : null;
        String[] selectionArgs = args != null
                ? args.getStringArray(ContentResolver.QUERY_ARG_SQL_SELECTION_ARGS) : null;
        String sort = args != null ? args.getString(ContentResolver.QUERY_ARG_SQL_SORT_ORDER)
                : null;
        if (sort == null && args != null
                && args.containsKey(ContentResolver.QUERY_ARG_SORT_COLUMNS)) {
            sort = ContentResolver.createSqlSortClause(args);
        }
        if (sort == null || sort.isBlank()) {
            sort = r.sort;
        }
        String limit = uri.getQueryParameter("limit");
        if (limit != null && number(limit) < 0) {
            limit = null;
        }
        String group = uri.getBooleanQueryParameter("remove_duplicate_entries", false)
                && r.view.equals(ContactsDatabase.DATA) ? "contact_id, data1" : null;
        synchronized (this) {
            return tables().query(r.view, r.columns, r.where, columns, selection, selectionArgs,
                    group, sort, limit, names -> {
                        LiveCursor c = new LiveCursor(names);
                        synchronized (mCursors) {
                            mCursors.add(c);
                        }
                        return c;
                    });
        }
    }

    /** The tables of the contacts held; made at the first query of them. */
    private synchronized ContactsDatabase tables() {
        if (mTables == null) {
            mTables = new ContactsDatabase(mBook);
        }
        return mTables;
    }

    /** No rows, or the one of {@code provider_status}. */
    private Cursor none(ContactsTables.Table t, String[] projection, int status) {
        String[] cols = ContactsTables.columns(t, projection);
        LiveCursor c = new LiveCursor(cols);
        if (t.isProviderStatus()) {
            c.addRow(ContactsTables.providerStatusRow(cols, status));
        }
        synchronized (mCursors) {
            mCursors.add(c);
        }
        return c;
    }

    // --- photos ------------------------------------------------------------------------

    /** The bytes of a contact's photo from Windows, or null. */
    private byte[] photo(BrokerCodec.Caller caller, ContactsBook book, long contact,
            boolean full) {
        ContactsWire.Contact c = book.byId(contact);
        if (c == null || !c.photo) {
            return null;
        }
        ContactsWire.Response r = ask(caller, ContactsWire.photo(c.id, full));
        return r != null && r.kind == ContactsWire.PHOTO_BYTES ? r.photo : null;
    }

    /**
     * Puts the small photos of the rows {@code where} names into the
     * tables, for an app that asks for their bytes in a query: as many as
     * a screen of contacts shows, each small enough for a cursor.
     */
    private void loadPhotos(BrokerCodec.Caller caller, ContactsBook book, String where) {
        List<Long> missing;
        synchronized (this) {
            if (mBook != book) {
                return;
            }
            missing = tables().withoutPhoto(where, MAX_QUERY_PHOTOS);
        }
        for (long contact : missing) {
            byte[] b = photo(caller, book, contact, false);
            synchronized (this) {
                if (mBook != book) {
                    return;
                }
                tables().setPhoto(contact,
                        b != null && b.length <= MAX_QUERY_PHOTO_BYTES ? b : new byte[0]);
            }
        }
    }

    /** Linux's fcntl F_ADD_SEALS and the seals of a memfd that is complete. */
    private static final int F_ADD_SEALS = 1033;
    private static final int SEALS = 0x2 | 0x4 | 0x8; // SHRINK, GROW, WRITE
    private static final int MFD_ALLOW_SEALING = 0x2;

    /**
     * {@code b} for an app to read: shared memory that nobody can write any
     * more. A pipe's end cannot be passed to another process here.
     */
    private static AssetFileDescriptor file(byte[] b) throws FileNotFoundException {
        FileDescriptor fd = null;
        try {
            fd = Os.memfd_create("contact-photo", MFD_ALLOW_SEALING);
            for (int n = 0; n < b.length; ) {
                n += Os.write(fd, b, n, b.length - n);
            }
            Os.lseek(fd, 0, OsConstants.SEEK_SET);
            Os.fcntlInt(fd, F_ADD_SEALS, SEALS);
            return new AssetFileDescriptor(ParcelFileDescriptor.dup(fd), 0, b.length);
        } catch (ErrnoException | IOException e) {
            throw new FileNotFoundException("the photo cannot be passed: " + e.getMessage());
        } finally {
            IoUtils.closeQuietly(fd);
        }
    }

    // --- the provider -------------------------------------------------------------------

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
    public AssetFileDescriptor openAssetFile(AttributionSource as, Uri uri, String mode,
            ICancellationSignal signal) throws FileNotFoundException {
        ContactsTables.Table t = table(uri);
        boolean write = mode != null && (mode.contains("w") || mode.contains("t"));
        enforce(uri, write);
        byte[] photo = null;
        if (!write && t.file && "image/jpeg".equals(t.type)) {
            BrokerCodec.Caller caller = caller(as, uri);
            List<String> path = uri.getPathSegments();
            try {
                refresh(caller);
                ContactsBook book = snapshot();
                photo = photo(caller, book, contactOf(book, path),
                        path.get(path.size() - 1).equals("display_photo"));
            } catch (NoContactsException e) {
                // Not found.
            }
        }
        if (photo == null) {
            throw new FileNotFoundException("No file at: " + uri);
        }
        return file(photo);
    }

    @Override
    public ParcelFileDescriptor openFile(AttributionSource as, Uri uri, String mode,
            ICancellationSignal signal) throws FileNotFoundException {
        return openAssetFile(as, uri, mode, signal).getParcelFileDescriptor();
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
    private final class Local extends ContentProvider {
        @Override
        public boolean onCreate() {
            return true;
        }

        @Override
        public Cursor query(Uri uri, String[] projection, String selection,
                String[] selectionArgs, String sortOrder) {
            return rows(caller(null, uri), table(uri), uri, projection,
                    ContentResolver.createSqlQueryBundle(selection, selectionArgs, sortOrder));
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
