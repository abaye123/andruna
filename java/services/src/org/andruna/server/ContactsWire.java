package org.andruna.server;

import java.io.ByteArrayOutputStream;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;

/**
 * The contacts provider's requests to sysd
 * (crates/andruna-ipc/src/contacts.rs, ADR 0231), carried in
 * {@link BrokerCodec#CONTACTS} calls. Plain Java with no framework types, so
 * the host tests check it against the Rust golden file
 * (crates/andruna-ipc/tests/golden/v1-contacts-broker.txt).
 */
final class ContactsWire {
    // Requests.
    private static final int LIST = 1;
    private static final int PHOTO = 2;
    // Responses.
    static final int CONTACTS = 0x81;
    static final int UNCHANGED = 0x82;
    /** Contacts are off in Windows' privacy settings. */
    static final int OFF = 0x83;
    static final int UNAVAILABLE = 0x84;
    static final int PHOTO_BYTES = 0x85;
    static final int NO_PHOTO = 0x86;

    private ContactsWire() {
    }

    /** A response that cannot be read. */
    static final class DecodeException extends Exception {
        DecodeException(String m) {
            super(m);
        }
    }

    /** A phone number or an e-mail address; type 0 has a label of its own. */
    static final class Entry {
        final int type;
        final String label;
        final String value;

        Entry(int type, String label, String value) {
            this.type = type;
            this.label = label;
            this.value = value;
        }
    }

    static final class Organization {
        String company = "";
        String title = "";
        String department = "";
        String office = "";
    }

    static final class Address {
        int type;
        String label = "";
        String street = "";
        String city = "";
        String region = "";
        String postcode = "";
        String country = "";
    }

    /** One contact as Windows has it; a text it lacks is empty. */
    static final class Contact {
        String id = "";
        boolean photo;
        String display = "";
        String given = "";
        String middle = "";
        String family = "";
        String prefix = "";
        String suffix = "";
        String phoneticGiven = "";
        String phoneticFamily = "";
        final List<Entry> phones = new ArrayList<>();
        final List<Entry> emails = new ArrayList<>();
        final List<Organization> organizations = new ArrayList<>();
        final List<Address> addresses = new ArrayList<>();
    }

    /** A decoded response: {@link #kind} says which fields are set. */
    static final class Response {
        int kind;
        long version;
        List<Contact> contacts;
        byte[] photo;
    }

    /** The contacts, unless they are still those of {@code known} (0: none). */
    static byte[] list(long known) {
        byte[] out = new byte[9];
        out[0] = LIST;
        for (int i = 0; i < 8; i++) {
            out[1 + i] = (byte) (known >>> (8 * i));
        }
        return out;
    }

    /** The picture of the contact with Windows' id {@code id}, small or full. */
    static byte[] photo(String id, boolean full) {
        byte[] b = id.getBytes(StandardCharsets.UTF_8);
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        out.write(PHOTO);
        for (int i = 0; i < 4; i++) {
            out.write(b.length >> (8 * i));
        }
        out.write(b, 0, b.length);
        out.write(full ? 1 : 0);
        return out.toByteArray();
    }

    private static final class R {
        final byte[] b;
        int pos;

        R(byte[] b) {
            this.b = b;
        }

        void need(long n) throws DecodeException {
            if (n < 0 || b.length - pos < n) {
                throw new DecodeException("truncated");
            }
        }

        int u8() throws DecodeException {
            need(1);
            return b[pos++] & 0xFF;
        }

        long u32() throws DecodeException {
            return u8() | (u8() << 8) | (u8() << 16) | ((long) u8() << 24);
        }

        long u64() throws DecodeException {
            return u32() | (u32() << 32);
        }

        int count(int min) throws DecodeException {
            long n = u32();
            if (n > (b.length - pos) / min) {
                throw new DecodeException("truncated");
            }
            return (int) n;
        }

        byte[] bytes() throws DecodeException {
            long n = u32();
            need(n);
            byte[] out = Arrays.copyOfRange(b, pos, pos + (int) n);
            pos += (int) n;
            return out;
        }

        String str() throws DecodeException {
            return new String(bytes(), StandardCharsets.UTF_8);
        }

        void entries(List<Entry> out) throws DecodeException {
            for (int n = count(9); n > 0; n--) {
                out.add(new Entry(u8(), str(), str()));
            }
        }

        Contact contact() throws DecodeException {
            Contact c = new Contact();
            c.id = str();
            c.photo = u8() != 0;
            c.display = str();
            c.given = str();
            c.middle = str();
            c.family = str();
            c.prefix = str();
            c.suffix = str();
            c.phoneticGiven = str();
            c.phoneticFamily = str();
            entries(c.phones);
            entries(c.emails);
            for (int n = count(16); n > 0; n--) {
                Organization o = new Organization();
                o.company = str();
                o.title = str();
                o.department = str();
                o.office = str();
                c.organizations.add(o);
            }
            for (int n = count(25); n > 0; n--) {
                Address a = new Address();
                a.type = u8();
                a.label = str();
                a.street = str();
                a.city = str();
                a.region = str();
                a.postcode = str();
                a.country = str();
                c.addresses.add(a);
            }
            return c;
        }
    }

    static Response decode(byte[] b) throws DecodeException {
        R r = new R(b);
        Response out = new Response();
        out.kind = r.u8();
        switch (out.kind) {
            case CONTACTS:
                out.version = r.u64();
                int n = r.count(53);
                out.contacts = new ArrayList<>(n);
                for (int i = 0; i < n; i++) {
                    out.contacts.add(r.contact());
                }
                break;
            case PHOTO_BYTES:
                out.photo = r.bytes();
                break;
            case UNCHANGED:
            case OFF:
            case UNAVAILABLE:
            case NO_PHOTO:
                break;
            default:
                throw new DecodeException("unknown response " + out.kind);
        }
        if (r.pos != b.length) {
            throw new DecodeException("trailing bytes");
        }
        return out;
    }
}
