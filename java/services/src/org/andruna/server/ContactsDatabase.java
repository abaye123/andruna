package org.andruna.server;

import android.database.Cursor;
import android.database.MatrixCursor;
import android.database.sqlite.SQLiteDatabase;
import android.database.sqlite.SQLiteQueryBuilder;
import android.database.sqlite.SQLiteStatement;

import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.function.Function;
import java.util.regex.Pattern;

/**
 * The rows of a {@link ContactsBook} in an SQLite database in memory (never
 * in a file), so that the selections and sort orders apps write mean what
 * they mean to Android's contacts provider, {@code COLLATE LOCALIZED}
 * included. Two tables (contacts, data) and a view for each shape of rows
 * {@link ContactsTables} names; a column Windows has nothing for is null or
 * the value a contact of the device has.
 */
final class ContactsDatabase {
    static final String CONTACTS = "view_contacts";
    static final String RAW_CONTACTS = "view_raw_contacts";
    static final String DATA = "view_data";
    static final String ENTITIES = "view_entities";
    static final String PHONE_LOOKUP = "view_phone_lookup";

    private static final Set<String> TEXT = Set.of("display_name", "display_name_alt",
            "phonetic_name", "sort_key", "sort_key_alt", "photo_uri", "photo_thumb_uri",
            "lookup", "mimetype", "custom_ringtone", "contact_status",
            "contact_status_res_package", "res_package", "hash_id");
    private static final Pattern DATA_TEXT = Pattern.compile("data(_sync)?[0-9]+");
    private static final Pattern IDENTIFIER = Pattern.compile("[A-Za-z_][A-Za-z0-9_]*");

    /** The raw contact's columns: one on the device, read only (ADR 0231). */
    private static final Map<String, Integer> RAW = Map.of("deleted", 0,
            "raw_contact_is_read_only", 1, "raw_contact_is_user_profile", 0,
            "aggregation_mode", 0, "version", 1, "dirty", 0, "metadata_dirty", 0,
            "times_used", 0, "last_time_used", 0);

    private final SQLiteDatabase mDb = SQLiteDatabase.create(null);

    ContactsDatabase(ContactsBook book) {
        List<String> data = new ArrayList<>(List.of("_id", "raw_contact_id"));
        for (String c : ContactsTables.DATA) {
            if (!data.contains(c)) {
                data.add(c);
            }
        }
        List<String> contacts = List.of(ContactsTables.CONTACTS);
        mDb.beginTransaction();
        try {
            table("contacts", contacts, book.contacts);
            table("data", data, book.data);
            mDb.execSQL("CREATE INDEX data_contact ON data (raw_contact_id)");
            view(CONTACTS, ContactsTables.CONTACTS, "contacts c", Map.of(), data, contacts);
            view(RAW_CONTACTS, ContactsTables.RAW_CONTACTS, "contacts c",
                    Map.of("contact_id", "c._id"), List.of(), contacts);
            String joined = "data d JOIN contacts c ON d.raw_contact_id = c._id";
            view(DATA, ContactsTables.DATA_JOINED, joined,
                    Map.of("_id", "d._id", "contact_id", "c._id"), data, contacts);
            view(ENTITIES, ContactsTables.ENTITIES,
                    "contacts c LEFT JOIN data d ON d.raw_contact_id = c._id",
                    Map.of("_id", "c._id", "raw_contact_id", "c._id", "contact_id", "c._id",
                            "data_id", "d._id"), data, contacts);
            view(PHONE_LOOKUP, ContactsTables.PHONE_LOOKUPS, joined,
                    Map.of("_id", "c._id", "contact_id", "c._id", "data_id", "d._id",
                            "number", "d.data1", "type", "d.data2", "label", "d.data3",
                            "normalized_number", "d.data4"), List.of(), contacts);
            mDb.setTransactionSuccessful();
        } finally {
            mDb.endTransaction();
        }
    }

    private void table(String name, List<String> columns, List<Map<String, Object>> rows) {
        StringBuilder b = new StringBuilder("CREATE TABLE " + name + " (");
        StringBuilder marks = new StringBuilder();
        for (String c : columns) {
            boolean text = TEXT.contains(c) || DATA_TEXT.matcher(c).matches();
            b.append(marks.length() > 0 ? ", " : "").append(c).append(
                    c.equals("_id") ? " INTEGER PRIMARY KEY" : text ? " TEXT" : " INTEGER");
            marks.append(marks.length() > 0 ? ", ?" : "?");
        }
        mDb.execSQL(b.append(")").toString());
        try (SQLiteStatement insert = mDb.compileStatement(
                "INSERT INTO " + name + " VALUES (" + marks + ")")) {
            for (Map<String, Object> r : rows) {
                insert.clearBindings();
                for (int i = 0; i < columns.size(); i++) {
                    Object v = r.get(columns.get(i));
                    if (v instanceof Number n) {
                        insert.bindLong(i + 1, n.longValue());
                    } else if (v != null) {
                        insert.bindString(i + 1, v.toString());
                    }
                }
                insert.executeInsert();
            }
        }
    }

    /** A view of {@code columns}, each from where it is first found. */
    private void view(String name, String[] columns, String from, Map<String, String> named,
            List<String> data, List<String> contacts) {
        StringBuilder b = new StringBuilder("CREATE VIEW " + name + " AS SELECT ");
        for (int i = 0; i < columns.length; i++) {
            String c = columns[i];
            String e = named.get(c);
            if (e == null && from.contains("data d") && data.contains(c)) {
                e = "d." + c;
            }
            if (e == null && contacts.contains(c)) {
                e = "c." + c;
            }
            if (e == null) {
                // The cast gives the column an affinity, so that an argument
                // bound as text compares with it as with a table's column.
                Integer raw = RAW.get(c);
                e = raw != null ? "CAST(" + raw + " AS INTEGER)" : "CAST(NULL AS TEXT)";
            }
            b.append(i > 0 ? ", " : "").append(e).append(" AS ").append(c);
        }
        mDb.execSQL(b.append(" FROM ").append(from).toString());
    }

    /**
     * The rows of {@code view} where {@code where} (the address's own
     * condition) and the app's selection hold. A column the provider does
     * not know is returned null. The rows are copied into what {@code cursor}
     * makes for the columns.
     */
    synchronized MatrixCursor query(String view, String[] columns, String where,
            String[] projection, String selection, String[] args, String groupBy,
            String sortOrder, String limit,
            Function<String[], MatrixCursor> cursor) {
        SQLiteQueryBuilder q = new SQLiteQueryBuilder();
        q.setTables(view);
        q.setStrict(true);
        Map<String, String> map = new HashMap<>();
        for (String c : columns) {
            map.put(c, c);
        }
        for (String c : projection) {
            if (!map.containsKey(c) && IDENTIFIER.matcher(c).matches()) {
                map.put(c, "NULL AS " + c);
            }
        }
        map.put("_count", "COUNT(*) AS _count");
        q.setProjectionMap(map);
        q.appendWhere(where);
        try (Cursor from = q.query(mDb, projection, selection, args, groupBy, null, sortOrder,
                limit)) {
            MatrixCursor out = cursor.apply(from.getColumnNames());
            int n = from.getColumnCount();
            while (from.moveToNext()) {
                Object[] row = new Object[n];
                for (int i = 0; i < n; i++) {
                    row[i] = switch (from.getType(i)) {
                        case Cursor.FIELD_TYPE_INTEGER -> from.getLong(i);
                        case Cursor.FIELD_TYPE_FLOAT -> from.getDouble(i);
                        case Cursor.FIELD_TYPE_STRING -> from.getString(i);
                        case Cursor.FIELD_TYPE_BLOB -> from.getBlob(i);
                        default -> null;
                    };
                }
                out.addRow(row);
            }
            return out;
        }
    }

    /**
     * The contacts of up to {@code max} photo rows of {@link #DATA} that
     * {@code where} names and whose bytes were not set yet.
     */
    synchronized List<Long> withoutPhoto(String where, int max) {
        List<Long> out = new ArrayList<>();
        try (Cursor c = mDb.rawQuery("SELECT raw_contact_id FROM " + DATA + " WHERE (" + where
                + ") AND mimetype = ? AND data15 IS NULL LIMIT " + max,
                new String[] {ContactsBook.PHOTO})) {
            while (c.moveToNext()) {
                out.add(c.getLong(0));
            }
        }
        return out;
    }

    /** The bytes of a contact's photo (none: empty, so it is not asked for again). */
    synchronized void setPhoto(long contact, byte[] bytes) {
        mDb.execSQL("UPDATE data SET data15 = ? WHERE raw_contact_id = ? AND mimetype = ?",
                new Object[] {bytes, contact, ContactsBook.PHOTO});
    }

    synchronized void close() {
        mDb.close();
    }
}
