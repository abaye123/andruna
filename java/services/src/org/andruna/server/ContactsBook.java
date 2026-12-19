package org.andruna.server;

import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.security.NoSuchAlgorithmException;
import java.text.Normalizer;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Set;
import java.util.function.UnaryOperator;

/**
 * Windows' contacts (ADR 0231) as the rows of Android's contacts provider:
 * a contact with one raw contact of the same id, on the device (no account),
 * and its data rows (name, phones, e-mail addresses, organizations, postal
 * addresses, photo). Also which rows the provider's filter and lookup
 * addresses find.
 *
 * <p>Ids and lookup keys are derived from Windows' id of the contact (and,
 * for a data row, from what it holds), so they are the same after Windows
 * is read again and after a restart, with nothing written down.
 *
 * <p>Free of framework classes, for the host tests.
 */
final class ContactsBook {
    static final String NAME = "vnd.android.cursor.item/name";
    static final String PHONE = "vnd.android.cursor.item/phone_v2";
    static final String EMAIL = "vnd.android.cursor.item/email_v2";
    static final String ORGANIZATION = "vnd.android.cursor.item/organization";
    static final String POSTAL = "vnd.android.cursor.item/postal-address_v2";
    static final String PHOTO = "vnd.android.cursor.item/photo";

    private static final String CONTACT_URI = "content://com.android.contacts/contacts/";

    // ContactsContract.DisplayNameSources.
    private static final int SOURCE_EMAIL = 10;
    private static final int SOURCE_PHONE = 20;
    private static final int SOURCE_ORGANIZATION = 30;
    private static final int SOURCE_STRUCTURED_NAME = 40;

    /** The digits two numbers written differently must share, as Android's lookup. */
    private static final int MIN_MATCH = 7;
    /** The longest country or area code one of them may have more. */
    private static final int MAX_PREFIX = 3;

    /** No contacts. */
    static final ContactsBook EMPTY = new ContactsBook(0, List.of(), s -> null, null, 0);

    /** sysd's version of these contacts (0: there are none to have). */
    final long version;
    /** The rows of the contacts, by the column names of ContactsContract.Contacts. */
    final List<Map<String, Object>> contacts = new ArrayList<>();
    /** The data rows, by the column names of ContactsContract.Data. */
    final List<Map<String, Object>> data = new ArrayList<>();

    private final Map<Long, ContactsWire.Contact> mById = new HashMap<>();
    private final Map<String, Long> mByLookup = new HashMap<>();
    /** When each contact was last seen to change, by Windows' id. */
    private final Map<String, long[]> mSeen = new HashMap<>();

    /**
     * @param e164 a number in E.164 form (+972541234567), null when it has none
     * @param before the contacts until now, whose unchanged ones keep their
     *         contact_last_updated_timestamp
     */
    ContactsBook(long version, List<ContactsWire.Contact> from, UnaryOperator<String> e164,
            ContactsBook before, long nowMs) {
        this.version = version;
        Set<Long> ids = new HashSet<>();
        Set<Long> dataIds = new HashSet<>();
        for (ContactsWire.Contact c : from) {
            long id = id(ids, "contact", c.id);
            String lookup = HEX.formatHex(hash("lookup", c.id), 0, 16);
            mById.put(id, c);
            mByLookup.put(lookup, id);
            int firstData = data.size();
            long photoId = data(c, id, dataIds, e164);
            int content = data.subList(firstData, data.size()).hashCode();
            long[] seen = before != null ? before.mSeen.get(c.id) : null;
            if (seen == null || seen[0] != content) {
                seen = new long[] {content, nowMs};
            }
            mSeen.put(c.id, seen);
            contacts.add(contact(c, id, lookup, photoId, seen[1]));
        }
    }

    // --- ids ---------------------------------------------------------------------------

    private static final java.util.HexFormat HEX = java.util.HexFormat.of();

    private static byte[] hash(String kind, String what) {
        try {
            return MessageDigest.getInstance("SHA-256")
                    .digest((kind + "\0" + what).getBytes(StandardCharsets.UTF_8));
        } catch (NoSuchAlgorithmException e) {
            throw new IllegalStateException(e);
        }
    }

    /** A positive 31-bit id (apps keep them in an int), not in {@code used} before. */
    private static long id(Set<Long> used, String kind, String what) {
        byte[] h = hash(kind, what);
        long id = ((h[0] & 0x7FL) << 24) | ((h[1] & 0xFFL) << 16) | ((h[2] & 0xFFL) << 8)
                | (h[3] & 0xFFL);
        while (id == 0 || !used.add(id)) {
            id = (id + 1) & 0x7FFFFFFFL;
        }
        return id;
    }

    // --- rows --------------------------------------------------------------------------

    private static String orNull(String s) {
        return s == null || s.isEmpty() ? null : s;
    }

    /** The non-empty ones of {@code parts}, joined; null when there are none. */
    private static String join(String separator, String... parts) {
        StringBuilder b = new StringBuilder();
        for (String p : parts) {
            if (p != null && !p.isEmpty()) {
                b.append(b.length() > 0 ? separator : "").append(p);
            }
        }
        return orNull(b.toString());
    }

    private static Map<String, Object> contact(ContactsWire.Contact c, long id, String lookup,
            long photoId, long updatedMs) {
        String name = orNull(c.display);
        if (name == null) {
            name = join(" ", c.prefix, c.given, c.middle, c.family, c.suffix);
        }
        int source = SOURCE_STRUCTURED_NAME;
        if (name == null && !c.organizations.isEmpty()) {
            name = join(", ", c.organizations.get(0).company, c.organizations.get(0).title);
            source = SOURCE_ORGANIZATION;
        }
        if (name == null && !c.phones.isEmpty()) {
            name = c.phones.get(0).value;
            source = SOURCE_PHONE;
        }
        if (name == null && !c.emails.isEmpty()) {
            name = c.emails.get(0).value;
            source = SOURCE_EMAIL;
        }
        String alt = c.given.isEmpty() || c.family.isEmpty() ? name
                : c.family + ", " + join(" ", c.given, c.middle);
        Map<String, Object> r = new LinkedHashMap<>();
        r.put("_id", id);
        r.put("display_name_source", name != null ? source : 0);
        r.put("display_name", name);
        r.put("display_name_alt", alt);
        r.put("phonetic_name_style", 0);
        r.put("phonetic_name", join(" ", c.phoneticFamily, c.phoneticGiven));
        r.put("sort_key", name);
        r.put("sort_key_alt", alt);
        r.put("name_raw_contact_id", id);
        if (c.photo) {
            r.put("photo_id", photoId);
            r.put("photo_uri", CONTACT_URI + id + "/display_photo");
            r.put("photo_thumb_uri", CONTACT_URI + id + "/photo");
        }
        r.put("in_default_directory", 1);
        r.put("in_visible_group", 1);
        r.put("is_user_profile", 0);
        r.put("has_phone_number", c.phones.isEmpty() ? 0 : 1);
        r.put("lookup", lookup);
        r.put("contact_last_updated_timestamp", updatedMs);
        for (String zero : new String[] {"times_contacted", "last_time_contacted", "starred",
                "pinned", "send_to_voicemail"}) {
            r.put(zero, 0);
        }
        return r;
    }

    /** Adds the data rows of {@code c}; the id of its photo's row, 0 without one. */
    private long data(ContactsWire.Contact c, long contact, Set<Long> ids,
            UnaryOperator<String> e164) {
        if (join("", c.display, c.given, c.middle, c.family, c.prefix, c.suffix,
                c.phoneticGiven, c.phoneticFamily) != null) {
            String display = c.display.isEmpty()
                    ? join(" ", c.prefix, c.given, c.middle, c.family, c.suffix) : c.display;
            row(c, contact, ids, NAME, display, orNull(c.given), orNull(c.family),
                    orNull(c.prefix), orNull(c.middle), orNull(c.suffix),
                    orNull(c.phoneticGiven), null, orNull(c.phoneticFamily));
        }
        for (ContactsWire.Entry p : c.phones) {
            row(c, contact, ids, PHONE, p.value, p.type, label(p.type, p.label),
                    e164.apply(p.value));
        }
        for (ContactsWire.Entry e : c.emails) {
            row(c, contact, ids, EMAIL, e.value, e.type, label(e.type, e.label));
        }
        for (ContactsWire.Organization o : c.organizations) {
            // Organization.TYPE_WORK.
            row(c, contact, ids, ORGANIZATION, orNull(o.company), 1, null, orNull(o.title),
                    orNull(o.department), null, null, null, orNull(o.office));
        }
        for (ContactsWire.Address a : c.addresses) {
            String formatted = join("\n", a.street, join(" ", a.city, a.region, a.postcode),
                    a.country);
            row(c, contact, ids, POSTAL, formatted, a.type, label(a.type, a.label),
                    orNull(a.street), null, null, orNull(a.city), orNull(a.region),
                    orNull(a.postcode), orNull(a.country));
        }
        return c.photo ? row(c, contact, ids, PHOTO) : 0;
    }

    private static String label(int type, String label) {
        return type == 0 ? orNull(label) : null;
    }

    private long row(ContactsWire.Contact c, long contact, Set<Long> ids, String mimetype,
            Object... values) {
        long id = id(ids, "data", c.id + "\0" + mimetype + "\0"
                + java.util.Arrays.toString(values));
        Map<String, Object> r = new LinkedHashMap<>();
        r.put("_id", id);
        r.put("raw_contact_id", contact);
        r.put("mimetype", mimetype);
        r.put("is_primary", 0);
        r.put("is_super_primary", 0);
        r.put("is_read_only", 1);
        r.put("data_version", 0);
        for (int i = 0; i < values.length; i++) {
            if (values[i] != null) {
                r.put("data" + (i + 1), values[i].toString());
            }
        }
        data.add(r);
        return id;
    }

    // --- finding -----------------------------------------------------------------------

    /** The contact of {@code id}, or null. */
    ContactsWire.Contact byId(long id) {
        return mById.get(id);
    }

    /** The id of the contact with lookup key {@code lookup}, or -1. */
    long byLookup(String lookup) {
        Long id = mByLookup.get(lookup);
        return id != null ? id : -1;
    }

    /** Text as names are compared: without case and marks (accents, niqqud). */
    private static String folded(String s) {
        return Normalizer.normalize(s, Normalizer.Form.NFKD).replaceAll("\\p{M}+", "")
                .toLowerCase(Locale.ROOT);
    }

    private static List<String> words(String s) {
        List<String> out = new ArrayList<>();
        for (String w : folded(s).split("[^\\p{L}\\p{N}]+")) {
            if (!w.isEmpty()) {
                out.add(w);
            }
        }
        return out;
    }

    /** Whether each word of {@code text} starts a word of {@code name}. */
    private static boolean named(String name, List<String> text) {
        if (name == null || text.isEmpty()) {
            return false;
        }
        List<String> words = words(name);
        for (String t : text) {
            boolean found = false;
            for (String w : words) {
                found |= w.startsWith(t);
            }
            if (!found) {
                return false;
            }
        }
        return true;
    }

    /**
     * The contacts {@code contacts/filter/<text>} finds: by the words of
     * the name, the start of a phone number or of an e-mail address.
     */
    Set<Long> filterContacts(String text) {
        Set<Long> out = new HashSet<>();
        List<String> words = words(text);
        for (Map<String, Object> c : contacts) {
            if (named((String) c.get("display_name"), words)) {
                out.add((Long) c.get("_id"));
            }
        }
        for (Map<String, Object> d : data) {
            if (starts(d, text, true, true)) {
                out.add((Long) d.get("raw_contact_id"));
            }
        }
        return out;
    }

    /**
     * The data rows a filter of phones, e-mail addresses or both
     * ({@code data/contactables/filter/<text>}) finds: those whose value
     * starts with {@code text}, and those of the contacts it names.
     */
    Set<Long> filterData(String text, boolean phones, boolean emails) {
        Set<Long> named = new HashSet<>();
        List<String> words = words(text);
        for (Map<String, Object> c : contacts) {
            if (named((String) c.get("display_name"), words)) {
                named.add((Long) c.get("_id"));
            }
        }
        Set<Long> out = new HashSet<>();
        for (Map<String, Object> d : data) {
            Object type = d.get("mimetype");
            boolean wanted = (phones && PHONE.equals(type)) || (emails && EMAIL.equals(type));
            if (wanted && (named.contains((Long) d.get("raw_contact_id"))
                    || starts(d, text, phones, emails))) {
                out.add((Long) d.get("_id"));
            }
        }
        return out;
    }

    private static boolean starts(Map<String, Object> d, String text, boolean phones,
            boolean emails) {
        String value = (String) d.get("data1");
        if (value == null) {
            return false;
        }
        if (phones && PHONE.equals(d.get("mimetype"))) {
            String typed = digits(text);
            if (typed.isEmpty() || !text.chars().noneMatch(Character::isLetter)) {
                return false;
            }
            String e164 = (String) d.get("data4");
            return digits(value).startsWith(typed)
                    || (e164 != null && e164.startsWith(typed));
        }
        return emails && EMAIL.equals(d.get("mimetype")) && !text.isBlank()
                && folded(value).startsWith(folded(text.trim()));
    }

    /** The phone rows of the number {@code number} (phone_lookup). */
    Set<Long> phoneRows(String number, UnaryOperator<String> e164) {
        Set<Long> out = new HashSet<>();
        String full = e164.apply(number);
        for (Map<String, Object> d : data) {
            if (PHONE.equals(d.get("mimetype")) && samePhone(number, full,
                    (String) d.get("data1"), (String) d.get("data4"))) {
                out.add((Long) d.get("_id"));
            }
        }
        return out;
    }

    /** The rows of the e-mail address {@code address}, also as {@code Name <address>}. */
    Set<Long> emailRows(String address) {
        int open = address.lastIndexOf('<');
        int close = address.lastIndexOf('>');
        String a = (open >= 0 && close > open ? address.substring(open + 1, close) : address)
                .trim();
        Set<Long> out = new HashSet<>();
        for (Map<String, Object> d : data) {
            if (EMAIL.equals(d.get("mimetype")) && a.equalsIgnoreCase((String) d.get("data1"))) {
                out.add((Long) d.get("_id"));
            }
        }
        return out;
    }

    /**
     * The digits of a phone number, after a plus sign when it starts with
     * one; what is dialed after a pause is not part of the number.
     */
    static String digits(String number) {
        StringBuilder b = new StringBuilder();
        for (int i = 0; i < number.length(); i++) {
            char c = number.charAt(i);
            int d = Character.digit(c, 10);
            if (d >= 0) {
                b.append(d);
            } else if (c == '+' && b.length() == 0) {
                b.append('+');
            } else if (c == ',' || c == ';') {
                break;
            }
        }
        return b.toString();
    }

    /**
     * Whether two numbers are the same line: the same digits; the same in
     * E.164 form when both have one; else one ends with the other, which is
     * long enough, and has at most a country code more (two numbers with a
     * country code, or two with the trunk prefix 0, are complete as they
     * are, so 04-1234567 is not 054-1234567).
     */
    static boolean samePhone(String a, String aFull, String b, String bFull) {
        String x = digits(a);
        String y = digits(b);
        if (x.isEmpty() || y.isEmpty()) {
            return false;
        }
        if (x.equals(y)) {
            return true;
        }
        if (aFull != null && bFull != null) {
            return aFull.equals(bFull);
        }
        boolean xFull = x.startsWith("+") || x.startsWith("00");
        boolean yFull = y.startsWith("+") || y.startsWith("00");
        boolean complete = (xFull && yFull)
                || (!xFull && !yFull && x.startsWith("0") && y.startsWith("0"));
        x = x.replaceFirst("^(\\+|00?)", "");
        y = y.replaceFirst("^(\\+|00?)", "");
        if (complete) {
            return x.equals(y);
        }
        String longer = x.length() >= y.length() ? x : y;
        String shorter = longer == x ? y : x;
        return shorter.length() >= MIN_MATCH && longer.endsWith(shorter)
                && longer.length() - shorter.length() <= MAX_PREFIX;
    }
}
