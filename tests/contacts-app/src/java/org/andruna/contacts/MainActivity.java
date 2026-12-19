package org.andruna.contacts;

import android.Manifest;
import android.app.Activity;
import android.content.ContentProviderOperation;
import android.content.ContentResolver;
import android.content.ContentValues;
import android.content.pm.PackageManager;
import android.database.ContentObserver;
import android.database.Cursor;
import android.net.Uri;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.SystemClock;
import android.provider.ContactsContract;
import android.provider.ContactsContract.CommonDataKinds.Contactables;
import android.provider.ContactsContract.CommonDataKinds.Email;
import android.provider.ContactsContract.CommonDataKinds.Organization;
import android.provider.ContactsContract.CommonDataKinds.Phone;
import android.provider.ContactsContract.CommonDataKinds.StructuredName;
import android.provider.ContactsContract.CommonDataKinds.StructuredPostal;
import android.provider.ContactsContract.Contacts;
import android.provider.ContactsContract.Data;
import android.provider.ContactsContract.PhoneLookup;
import android.provider.ContactsContract.RawContacts;
import android.util.Log;

import java.io.InputStream;
import java.util.ArrayList;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

/**
 * The contacts provider with Windows' contacts and its runtime permissions
 * (ADR 0231). On start it reports whether it holds the permissions and what
 * a query gives; without READ_CONTACTS it asks with
 * {@code requestPermissions}. With the result it queries as a messenger, a
 * dialer and a contact picker do, writes, and opens a photo. Then it waits
 * for an observer to be told of a change ("observing", "changed") and
 * queries again.
 *
 * <p>Each event is logged as a warning ("contacts-app: ..."), which sysd's
 * log keeps; crates/andruna-sysd/tests/contacts_app.rs gives made-up
 * contacts in place of Windows', answers the dialog and reads the events.
 */
public class MainActivity extends Activity {
    private static final String TAG = "ContactsApp";
    private static final int REQUEST = 9;
    private static final long CHANGE_WAIT_S = 20;
    private long mStart;
    private ContentResolver mResolver;

    private void report(String what) {
        Log.w(TAG, "contacts-app: " + what + " at " + (SystemClock.uptimeMillis() - mStart)
                + " ms");
    }

    private String held(String p) {
        return checkSelfPermission(p) == PackageManager.PERMISSION_GRANTED ? "granted" : "denied";
    }

    private interface Call {
        Object run() throws Throwable;
    }

    private void report(String name, Call c) {
        String s;
        try {
            s = String.valueOf(c.run());
        } catch (Throwable t) {
            s = "threw " + t.getClass().getSimpleName();
            Log.w(TAG, name, t);
        }
        report(name + " " + s);
    }

    /** The rows of a query, each "a|b", in the order they came. */
    private String rows(Uri uri, String[] projection, String selection, String[] args,
            String order) {
        try (Cursor c = mResolver.query(uri, projection, selection, args, order)) {
            StringBuilder b = new StringBuilder("[");
            while (c.moveToNext()) {
                b.append(b.length() > 1 ? ", " : "");
                for (int i = 0; i < projection.length; i++) {
                    String v = c.getString(i);
                    b.append(i > 0 ? "|" : "").append(v == null ? v : v.replace('\n', '/'));
                }
            }
            return b.append("]").toString();
        }
    }

    @Override
    protected void onCreate(Bundle b) {
        super.onCreate(b);
        mStart = SystemClock.uptimeMillis();
        mResolver = getContentResolver();
        String read = held(Manifest.permission.READ_CONTACTS);
        report("permission read=" + read + " write="
                + held(Manifest.permission.WRITE_CONTACTS));
        report("before", this::names);
        if (read.equals("granted")) {
            new Thread(this::use).start();
        } else {
            requestPermissions(new String[] {Manifest.permission.READ_CONTACTS,
                    Manifest.permission.WRITE_CONTACTS}, REQUEST);
        }
    }

    @Override
    public void onRequestPermissionsResult(int code, String[] permissions, int[] results) {
        StringBuilder s = new StringBuilder("result " + code);
        for (int i = 0; i < permissions.length; i++) {
            s.append(' ').append(permissions[i]).append('=').append(
                    results[i] == PackageManager.PERMISSION_GRANTED ? "granted" : "denied");
        }
        report(s.toString());
        new Thread(this::use).start();
    }

    private Object names() {
        return rows(Contacts.CONTENT_URI, new String[] {Contacts.DISPLAY_NAME}, null, null,
                Contacts.DISPLAY_NAME + " COLLATE LOCALIZED ASC");
    }

    private static Uri with(Uri uri, String text) {
        return Uri.withAppendedPath(uri, Uri.encode(text));
    }

    private void use() {
        report("names", this::names);
        report("status", () -> rows(ContactsContract.ProviderStatus.CONTENT_URI,
                new String[] {ContactsContract.ProviderStatus.STATUS}, null, null, null));
        String[] number = {Phone.DISPLAY_NAME, Phone.NUMBER, Phone.NORMALIZED_NUMBER, Phone.TYPE};
        report("phones", () -> rows(Phone.CONTENT_URI, number, Phone.TYPE + "=?",
                new String[] {String.valueOf(Phone.TYPE_MOBILE)}, Phone.NUMBER));
        report("with phone", () -> rows(Contacts.CONTENT_URI,
                new String[] {Contacts.DISPLAY_NAME}, Contacts.HAS_PHONE_NUMBER + " = ?",
                new String[] {"1"}, Contacts.DISPLAY_NAME));
        report("limit", () -> rows(Contacts.CONTENT_URI.buildUpon()
                .appendQueryParameter("limit", "1").build(),
                new String[] {Contacts.DISPLAY_NAME}, null, null, Contacts.DISPLAY_NAME));
        String[] who = {PhoneLookup.DISPLAY_NAME, PhoneLookup.NUMBER};
        report("lookup", () -> rows(with(PhoneLookup.CONTENT_FILTER_URI, "+972 54 000 0001"),
                who, null, null, null));
        report("lookup none", () -> rows(with(PhoneLookup.CONTENT_FILTER_URI, "0540000009"),
                who, null, null, null));
        report("filter", () -> rows(with(Contacts.CONTENT_FILTER_URI, "exa"),
                new String[] {Contacts.DISPLAY_NAME}, null, null, null));
        report("phone filter", () -> rows(with(Phone.CONTENT_FILTER_URI, "ben"),
                new String[] {Phone.NUMBER}, null, null, null));
        report("contactables", () -> rows(with(Contactables.CONTENT_FILTER_URI, "dana"),
                new String[] {Data.MIMETYPE, Data.DATA1}, null, null, Data.DATA1));
        report("email", () -> rows(with(Email.CONTENT_LOOKUP_URI, "DANA@example.org"),
                new String[] {Email.DISPLAY_NAME_PRIMARY, Email.ADDRESS}, null, null, null));
        report("details", () -> rows(Data.CONTENT_URI,
                new String[] {Data.DATA1, StructuredName.GIVEN_NAME},
                Data.MIMETYPE + " IN (?,?,?) AND " + Data.DISPLAY_NAME + " LIKE ?",
                new String[] {StructuredName.CONTENT_ITEM_TYPE, Organization.CONTENT_ITEM_TYPE,
                    StructuredPostal.CONTENT_ITEM_TYPE, "Dana%"}, Data.MIMETYPE));
        report("raw", () -> rows(RawContacts.CONTENT_URI,
                new String[] {RawContacts.ACCOUNT_NAME, RawContacts.DELETED}, null, null,
                null));
        report("same", this::same);
        report("photo", this::photo);
        report("unknown", () -> rows(Uri.withAppendedPath(ContactsContract.AUTHORITY_URI,
                "no_such_table"), new String[] {"_id"}, null, null, null));
        report("injected", () -> rows(Contacts.CONTENT_URI, new String[] {"_id"},
                "1=1) UNION SELECT name FROM sqlite_master --", null, null));
        report("insert", () -> mResolver.insert(RawContacts.CONTENT_URI, new ContentValues()));
        report("delete", () -> mResolver.delete(RawContacts.CONTENT_URI, null, null));
        report("batch", () -> {
            ArrayList<ContentProviderOperation> ops = new ArrayList<>();
            ops.add(ContentProviderOperation.newInsert(RawContacts.CONTENT_URI).build());
            return mResolver.applyBatch(ContactsContract.AUTHORITY, ops).length;
        });
        if (held(Manifest.permission.READ_CONTACTS).equals("granted")) {
            observe();
        }
        report("done");
    }

    /** A contact found again by its lookup key, and by the lookup address it resolves to. */
    private Object same() {
        try (Cursor c = mResolver.query(Contacts.CONTENT_URI,
                new String[] {Contacts._ID, Contacts.LOOKUP_KEY}, null, null, null)) {
            if (!c.moveToFirst()) {
                return "none";
            }
            Uri lookup = Contacts.getLookupUri(c.getLong(0), c.getString(1));
            Uri found = Contacts.lookupContact(mResolver, lookup);
            return Contacts.getLookupUri(mResolver, found).equals(lookup);
        }
    }

    /** The photo of the contact that has one: as a stream, and as bytes in a query. */
    private Object photo() throws Exception {
        try (Cursor c = mResolver.query(Contacts.CONTENT_URI, new String[] {Contacts._ID},
                Contacts.PHOTO_URI + " IS NOT NULL", null, null)) {
            if (!c.moveToFirst()) {
                return "none";
            }
            Uri contact = Uri.withAppendedPath(Contacts.CONTENT_URI, c.getString(0));
            int small;
            try (InputStream in = Contacts.openContactPhotoInputStream(mResolver, contact)) {
                small = in.readAllBytes().length;
            }
            int full;
            // Not openContactPhotoInputStream, which hides why it failed.
            try (InputStream in = mResolver.openInputStream(
                    Uri.withAppendedPath(contact, Contacts.Photo.DISPLAY_PHOTO))) {
                full = in.readAllBytes().length;
            }
            return "small=" + small + " full=" + full;
        }
    }

    private void observe() {
        CountDownLatch told = new CountDownLatch(1);
        ContentObserver o = new ContentObserver(new Handler(Looper.getMainLooper())) {
            @Override
            public void onChange(boolean self) {
                told.countDown();
            }
        };
        mResolver.registerContentObserver(Contacts.CONTENT_URI, true, o);
        report("observing");
        try {
            report(told.await(CHANGE_WAIT_S, TimeUnit.SECONDS) ? "changed" : "not changed");
        } catch (InterruptedException e) {
            report("interrupted");
        }
        mResolver.unregisterContentObserver(o);
        report("after", this::names);
    }
}
