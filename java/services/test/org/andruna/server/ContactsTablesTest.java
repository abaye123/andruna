package org.andruna.server;

import java.util.Arrays;
import java.util.HashSet;
import java.util.List;
import java.util.Set;

/**
 * The addresses of the contacts provider and their columns (ADR 0231).
 * Run by {@code python java/services/build.py --test}.
 */
public final class ContactsTablesTest {
    private static void check(boolean ok, String what) {
        if (!ok) {
            throw new AssertionError(what);
        }
    }

    private static ContactsTables.Table match(String authority, String path) {
        List<String> segments = path.isEmpty() ? List.of() : Arrays.asList(path.split("/"));
        return ContactsTables.match(authority, segments);
    }

    private static ContactsTables.Table current(String path) {
        return match(ContactsTables.AUTHORITY, path);
    }

    private static boolean has(ContactsTables.Table t, String... columns) {
        Set<String> all = new HashSet<>(Arrays.asList(t.columns));
        return all.containsAll(Arrays.asList(columns));
    }

    private static void addresses() {
        // The addresses apps query for a picker or a lookup.
        for (String p : new String[] {"contacts", "contacts/12", "contacts/filter",
                "contacts/filter/ann", "contacts/lookup/0r1-2A/12", "contacts/12/data",
                "contacts/12/entities", "raw_contacts", "raw_contacts/3", "raw_contacts/3/data",
                "raw_contacts/3/entity", "raw_contact_entities", "data", "data/7",
                "data/phones", "data/phones/filter/054", "data/emails", "data/emails/lookup/a",
                "data/emails/filter/a", "data/postals", "data/callables/filter/a",
                "data/contactables", "data/contactables/filter",
                "data/contactables/filter/ann", "phone_lookup/0541234567", "groups",
                "groups/1", "groups_summary", "aggregation_exceptions", "settings",
                "status_updates", "deleted_contacts", "directories", "provider_status",
                "profile", "profile/data", "profile/raw_contacts", "contacts/12/photo",
                "contacts/as_vcard/0r1"}) {
            check(current(p) != null, p + " is an address of the provider");
        }
        // Not addresses: Android's provider refuses them.
        for (String p : new String[] {"", "contact", "contacts/x", "contacts/12/nothing",
                "data/phones/x", "data/contactables/filter/a/b", "raw_contacts/a",
                "phone_lookup", "something"}) {
            check(current(p) == null, p + " is not an address of the provider");
        }
        check(match("com.android.contacts.other", "contacts") == null, "another authority");
        check(match(null, "contacts") == null, "no authority");
    }

    private static void columns() {
        ContactsTables.Table contacts = current("contacts");
        check(has(contacts, "_id", "display_name", "lookup", "photo_uri", "has_phone_number",
                "starred", "contact_presence"), Arrays.toString(contacts.columns));
        ContactsTables.Table contactables = current("data/contactables/filter/ann");
        check(has(contactables, "_id", "contact_id", "raw_contact_id", "mimetype", "data1",
                "data2", "data3", "display_name", "lookup", "photo_thumb_uri", "is_primary",
                "account_type", "times_used"), Arrays.toString(contactables.columns));
        check(has(current("data/phones"), "data1", "display_name"), "phones");
        check(has(current("raw_contacts"), "_id", "contact_id", "account_name",
                "account_type", "deleted", "sourceid", "sync1"), "raw contacts");
        check(has(current("phone_lookup/1"), "_id", "number", "normalized_number",
                "display_name", "lookup"), "phone lookup");
        check(has(current("groups"), "_id", "title", "group_visible", "account_name"),
                "groups");
        check(has(current("raw_contact_entities"), "_id", "data_id", "data1",
                "contact_id"), "entities");
        // Each column once.
        for (String p : new String[] {"contacts", "data", "raw_contacts", "phone_lookup/1",
                "groups_summary", "raw_contact_entities"}) {
            String[] c = current(p).columns;
            check(new HashSet<>(Arrays.asList(c)).size() == c.length, p + " has a column twice");
        }
        // What an app asks for is what it gets.
        String[] asked = {"_id", "display_name"};
        check(ContactsTables.columns(contacts, asked) == asked, "projection");
        check(ContactsTables.columns(contacts, null) == contacts.columns, "no projection");
        check(ContactsTables.columns(contacts, new String[0]) == contacts.columns,
                "empty projection");
    }

    private static void types() {
        check("vnd.android.cursor.dir/contact".equals(current("contacts").type), "contacts");
        check("vnd.android.cursor.item/contact".equals(current("contacts/1").type),
                "contact");
        check("vnd.android.cursor.dir/phone_v2".equals(current("data/phones").type),
                "phones");
        check("vnd.android.cursor.dir/email_v2".equals(current("data/emails/filter/a").type),
                "emails");
        check("vnd.android.cursor.dir/raw_contact".equals(current("raw_contacts").type),
                "raw contacts");
        check(current("data/1").type == null, "a data row's type is its row's");
        check(current("contacts/1/photo").file, "a photo is a file");
        check(!current("contacts").file, "contacts are rows");
    }

    private static void providerStatus() {
        ContactsTables.Table t = current("provider_status");
        check(t.isProviderStatus(), "provider status");
        check(!current("contacts").isProviderStatus(), "contacts");
        Object[] row = ContactsTables.providerStatusRow(ContactsTables.columns(t, null),
                ContactsTables.STATUS_EMPTY);
        check(Integer.valueOf(ContactsTables.STATUS_EMPTY).equals(row[0]) && row[1] == null,
                Arrays.toString(row));
        Object[] only = ContactsTables.providerStatusRow(new String[] {"status"},
                ContactsTables.STATUS_NORMAL);
        check(only.length == 1 && Integer.valueOf(0).equals(only[0]), "status only");
    }

    private static void legacy() {
        String a = ContactsTables.LEGACY_AUTHORITY;
        for (String p : new String[] {"people", "people/1", "people/filter/ann", "phones",
                "phones/filter/054", "contact_methods", "contact_methods/email",
                "organizations", "groups", "groupmembership", "photos", "extensions",
                "settings", "presence", "people/1/phones"}) {
            check(match(a, p) != null, "legacy " + p);
        }
        check(match(a, "contacts") == null, "legacy contacts");
        check(match(a, "data/phones") == null, "legacy data");
        check(has(match(a, "people"), "_id", "name", "display_name", "number", "starred"),
                "people");
        check(has(match(a, "phones"), "_id", "person", "number", "type", "name"), "phones");
        check("vnd.android.cursor.dir/person".equals(match(a, "people").type), "people type");
    }

    public static void main(String[] args) {
        addresses();
        columns();
        types();
        providerStatus();
        legacy();
        System.out.println("ContactsTablesTest passed");
    }
}
