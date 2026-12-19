package org.andruna.services;

import android.content.ContentProviderOperation;
import android.content.ContentResolver;
import android.content.ContentValues;
import android.database.Cursor;
import android.net.Uri;
import android.provider.ContactsContract;

import java.util.ArrayList;

/**
 * The contacts provider (ADR 0231), as apps that look up a phone number
 * or offer their own contact picker use it, without the permission: the app
 * requests READ_CONTACTS, which it does not hold until the user allows it,
 * and not WRITE_CONTACTS. What an allowed app gets is tests/contacts-app's.
 */
final class ContactsProbe {
    private final MainActivity mActivity;

    ContactsProbe(MainActivity a) {
        mActivity = a;
    }

    interface Call {
        Object run() throws Throwable;
    }

    private static String answer(Call c) {
        try {
            return String.valueOf(c.run());
        } catch (Throwable t) {
            return t.getClass().getSimpleName();
        }
    }

    /** "rows/has the column" of a query. */
    private String rows(Uri uri, String column) {
        try (Cursor c = mActivity.getContentResolver().query(uri, null, null, null, null)) {
            return c.getCount() + "/" + (c.getColumnIndex(column) >= 0);
        }
    }

    void run() {
        ContentResolver r = mActivity.getContentResolver();
        String contacts = answer(() -> rows(ContactsContract.Contacts.CONTENT_URI,
                ContactsContract.Contacts.DISPLAY_NAME));
        String contactables = answer(() -> rows(Uri.withAppendedPath(
                ContactsContract.CommonDataKinds.Contactables.CONTENT_FILTER_URI, "ann"),
                ContactsContract.Data.MIMETYPE));
        String lookup = answer(() -> rows(Uri.withAppendedPath(
                ContactsContract.PhoneLookup.CONTENT_FILTER_URI, Uri.encode("0541234567")),
                ContactsContract.PhoneLookup.NUMBER));
        String status = answer(() -> {
            try (Cursor c = r.query(ContactsContract.ProviderStatus.CONTENT_URI,
                    new String[] {ContactsContract.ProviderStatus.STATUS}, null, null, null)) {
                return c.moveToFirst() ? c.getInt(0) : -1;
            }
        });
        String type = answer(() -> r.getType(ContactsContract.CommonDataKinds.Phone.CONTENT_URI));
        String legacy = answer(() -> rows(Uri.parse("content://contacts/people"), "name"));
        String insert = answer(() -> r.insert(ContactsContract.RawContacts.CONTENT_URI,
                new ContentValues()));
        String batch = answer(() -> {
            ArrayList<ContentProviderOperation> ops = new ArrayList<>();
            ops.add(ContentProviderOperation.newInsert(ContactsContract.RawContacts.CONTENT_URI)
                    .build());
            return r.applyBatch(ContactsContract.AUTHORITY, ops).length;
        });
        String unknown = answer(() -> rows(Uri.withAppendedPath(
                ContactsContract.AUTHORITY_URI, "no_such_table"), "_id"));
        mActivity.report("contacts query=" + contacts + " contactables=" + contactables
                + " lookup=" + lookup + " status=" + status + " type=" + type + " legacy="
                + legacy + " insert=" + insert + " batch=" + batch + " unknown=" + unknown);
    }
}
