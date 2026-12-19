package org.andruna.server;

import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.HashMap;
import java.util.HashSet;
import java.util.HexFormat;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.function.UnaryOperator;

/**
 * Host test of {@link ContactsWire} against andruna-ipc's golden bytes
 * (crates/andruna-ipc/tests/golden/v1-contacts-broker.txt) and of the rows
 * {@link ContactsBook} makes and finds (ADR 0231). The contacts are made
 * up. Run by {@code python java/services/build.py --test}.
 */
public final class ContactsBookTest {
    private static void check(boolean ok, String what) {
        if (!ok) {
            throw new AssertionError(what);
        }
    }

    /** Israeli numbers only; null for anything else. */
    private static final UnaryOperator<String> E164 = n -> {
        String d = ContactsBook.digits(n);
        if (d.startsWith("+")) {
            return d;
        }
        return d.startsWith("0") && d.length() == 10 ? "+972" + d.substring(1) : null;
    };

    private static ContactsWire.Contact contact(String id, String display, String... phones) {
        ContactsWire.Contact c = new ContactsWire.Contact();
        c.id = id;
        c.display = display;
        for (String p : phones) {
            c.phones.add(new ContactsWire.Entry(2, "", p));
        }
        return c;
    }

    private static ContactsBook book(ContactsBook before, long now, ContactsWire.Contact... c) {
        return new ContactsBook(1, List.of(c), E164, before, now);
    }

    private static void wire(Map<String, byte[]> g) throws Exception {
        check(Arrays.equals(g.get("request.list"), ContactsWire.list(0x0102_0304_0506_0708L)),
                "request.list");
        check(Arrays.equals(g.get("request.photo"), ContactsWire.photo("{made.up.1}", true)),
                "request.photo");
        ContactsWire.Response r = ContactsWire.decode(g.get("response.contacts"));
        check(r.kind == ContactsWire.CONTACTS && r.version == 0xF102_0304_0506_0708L
                && r.contacts.size() == 2, "response.contacts");
        ContactsWire.Contact c = r.contacts.get(0);
        check(c.photo && c.display.equals("\u05d3\u05e0\u05d4 Example") && c.prefix.equals("Dr")
                && c.phoneticFamily.equals("example") && c.phones.size() == 2
                && c.phones.get(1).type == 0 && c.phones.get(1).label.equals("Boat")
                && c.emails.get(0).value.equals("dana@example.org")
                && c.organizations.get(0).office.equals("3")
                && c.addresses.get(0).country.equals("Israel"), "the contact's fields");
        check(r.contacts.get(1).display.isEmpty() && !r.contacts.get(1).photo, "an empty one");
        check(ContactsWire.decode(g.get("response.unchanged")).kind == ContactsWire.UNCHANGED,
                "unchanged");
        check(ContactsWire.decode(g.get("response.off")).kind == ContactsWire.OFF, "off");
        check(ContactsWire.decode(g.get("response.unavailable")).kind
                == ContactsWire.UNAVAILABLE, "unavailable");
        check(ContactsWire.decode(g.get("response.photo")).photo.length == 4, "photo");
        check(ContactsWire.decode(g.get("response.no_photo")).kind == ContactsWire.NO_PHOTO,
                "no photo");
        byte[] b = g.get("response.contacts");
        for (int n = 0; n < b.length; n++) {
            try {
                ContactsWire.decode(Arrays.copyOf(b, n));
                throw new AssertionError(n + " bytes accepted");
            } catch (ContactsWire.DecodeException expected) {
                // Refused.
            }
        }

        // The rows of the first one.
        ContactsBook book = new ContactsBook(1, r.contacts, E164, null, 5);
        Map<String, Object> row = book.contacts.get(0);
        long id = (Long) row.get("_id");
        check(id > 0 && id <= Integer.MAX_VALUE && book.byId(id) == c, "id");
        check(book.byLookup((String) row.get("lookup")) == id && book.byLookup("x") == -1,
                "lookup");
        check(row.get("display_name_alt").equals("Example, \u05d3\u05e0\u05d4 M"), "alt name");
        check(row.get("has_phone_number").equals(1) && row.get("photo_id") != null
                && book.contacts.get(1).get("photo_id") == null, "phone and photo");
        List<Object> types = new ArrayList<>();
        Map<Object, Map<String, Object>> byType = new HashMap<>();
        for (Map<String, Object> d : book.data) {
            check(d.get("raw_contact_id").equals(id), "its contact");
            types.add(d.get("mimetype"));
            byType.putIfAbsent(d.get("mimetype"), d);
        }
        check(types.equals(List.of(ContactsBook.NAME, ContactsBook.PHONE, ContactsBook.PHONE,
                ContactsBook.EMAIL, ContactsBook.ORGANIZATION, ContactsBook.POSTAL,
                ContactsBook.PHOTO)), types.toString());
        Map<String, Object> name = byType.get(ContactsBook.NAME);
        check("Example".equals(name.get("data3")) && "M".equals(name.get("data5"))
                && "example".equals(name.get("data9")), "structured name");
        Map<String, Object> phone = byType.get(ContactsBook.PHONE);
        check("054-000-0001".equals(phone.get("data1")) && "2".equals(phone.get("data2"))
                && "+972540000001".equals(phone.get("data4")), "phone");
        check("R&D".equals(byType.get(ContactsBook.ORGANIZATION).get("data5")), "organization");
        Map<String, Object> postal = byType.get(ContactsBook.POSTAL);
        check("1 Example St\nHaifa North 0000000\nIsrael".equals(postal.get("data1"))
                && "Haifa".equals(postal.get("data7")), "postal address");
        check(row.get("photo_id").equals(byType.get(ContactsBook.PHOTO).get("_id")), "photo id");
    }

    private static Object value(ContactsBook b, int i, String column) {
        return b.contacts.get(i).get(column);
    }

    private static void stable() {
        ContactsWire.Contact a = contact("a", "Ann", "0541234567");
        ContactsWire.Contact b = contact("b", "Ben", "0541234568");
        ContactsBook one = book(null, 10, a, b);
        // Another order, and one of them changed.
        ContactsBook two = book(one, 20, contact("b", "Ben Two", "0541234568"), a);
        check(value(one, 0, "_id").equals(value(two, 1, "_id"))
                && value(one, 1, "_id").equals(value(two, 0, "_id"))
                && value(one, 0, "lookup").equals(value(two, 1, "lookup")), "ids");
        Object phone = one.data.get(1).get("_id");
        check(phone.equals(two.data.get(3).get("_id")), "a data row's id");
        check(value(two, 1, "contact_last_updated_timestamp").equals(10L)
                && value(two, 0, "contact_last_updated_timestamp").equals(20L), "timestamps");
        // The same entry twice has two rows.
        ContactsBook twice = book(null, 0, contact("c", "", "1234567", "1234567"));
        check(!twice.data.get(0).get("_id").equals(twice.data.get(1).get("_id")), "twice");
        // Without a name it is called by its number.
        check("1234567".equals(value(twice, 0, "display_name"))
                && value(twice, 0, "display_name_source").equals(20), "named by the number");
    }

    private static void finding() {
        ContactsWire.Contact dana = contact("a", "\u05d3\u05e0\u05d4 \u05db\u05d4\u05df",
                "054-123 4567");
        dana.emails.add(new ContactsWire.Entry(1, "", "Dana@Example.org"));
        ContactsWire.Contact jose = contact("b", "Jos\u00e9 O'Neil", "+1 (555) 010-0199");
        ContactsBook b = book(null, 0, dana, jose);
        long d = (Long) value(b, 0, "_id");
        long j = (Long) value(b, 1, "_id");
        check(b.filterContacts("\u05db\u05d4").equals(Set.of(d)), "the second word's start");
        check(b.filterContacts("jose").equals(Set.of(j)), "without the accent");
        check(b.filterContacts("neil jos").equals(Set.of(j)), "two words");
        check(b.filterContacts("ose").isEmpty(), "the middle of a word");
        check(b.filterContacts("0541").equals(Set.of(d)), "a number's start");
        check(b.filterContacts("+97254").equals(Set.of(d)), "its full form");
        check(b.filterContacts("dana@").equals(Set.of(d)), "an address' start");
        check(b.filterContacts("").isEmpty() && b.filterContacts(" ").isEmpty(), "nothing");
        check(b.filterData("\u05d3\u05e0\u05d4", true, true).size() == 2, "both of hers");
        check(b.filterData("\u05d3\u05e0\u05d4", true, false).size() == 1, "her phone");
        check(b.filterData("dana", true, true).size() == 1, "the address only");
        check(b.emailRows("dana@example.ORG").size() == 1
                && b.emailRows("D <dana@example.org>").size() == 1
                && b.emailRows("dana").isEmpty(), "an address");
        check(b.phoneRows("+972541234567", E164).size() == 1, "the full number");
        check(b.phoneRows("0541234567", E164).size() == 1, "the local number");
        check(b.phoneRows("5550100199", E164).size() == 1, "without the country code");
        check(b.phoneRows("0541234568", E164).isEmpty(), "another number");
        check(b.phoneRows("", E164).isEmpty() && b.phoneRows("4567", E164).isEmpty(),
                "too little");
    }

    private static void phones() {
        UnaryOperator<String> none = n -> null;
        check(ContactsBook.samePhone("*100", null, "100", null), "short numbers as they are");
        check(!ContactsBook.samePhone("100", null, "5100", null), "short ones never by the end");
        check(ContactsBook.samePhone("00972541234567", null, "0541234567", null), "00");
        check(!ContactsBook.samePhone("+972541234567", null, "+1541234567", null),
                "two countries");
        check(!ContactsBook.samePhone("+972540000001", null, "04-000-0001", null),
                "another area, by the end");
        check(!ContactsBook.samePhone("054-000-0001", null, "04-000-0001", null),
                "two areas");
        check(ContactsBook.samePhone("+972540000001", null, "054-000-0001", null),
                "a number no plan knows");
        check(ContactsBook.digits("+972 (54) 1,,23").equals("+972541"), "pauses");
        check(new HashSet<>(List.of("1")).equals(new HashSet<>(List.of("1")))
                && none.apply("1") == null, "none");
    }

    public static void main(String[] args) throws Exception {
        Map<String, byte[]> golden = new HashMap<>();
        for (String line : Files.readAllLines(Path.of(args[0]), StandardCharsets.UTF_8)) {
            if (!line.isBlank() && !line.startsWith("#")) {
                String[] w = line.trim().split(" ");
                golden.put(w[0], HexFormat.of().parseHex(w[1]));
            }
        }
        wire(golden);
        stable();
        finding();
        phones();
        check(ContactsBook.EMPTY.contacts.isEmpty() && ContactsBook.EMPTY.version == 0, "empty");
        System.out.println("ContactsBookTest passed");
    }
}
