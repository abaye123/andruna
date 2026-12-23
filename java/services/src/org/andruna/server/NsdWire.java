package org.andruna.server;

import java.io.ByteArrayOutputStream;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;

/**
 * The network service discovery messages between the system server and
 * sysd (ADR 0212), carried as bytes by the broker channel ({@code NSD},
 * {@code NSD_REPLY}, {@code NSD_EVENT}). The same format as andruna-nsd's
 * {@code wire} module; both are tested against
 * crates/andruna-nsd/tests/golden/v1-nsd.txt.
 *
 * <p>Little endian; a string is u16 length and UTF-8, bytes are u32 length
 * and data. A response is a status (0 or a negative errno) and, when 0,
 * the op's fields.
 */
public final class NsdWire {
    private NsdWire() {}

    public static final int OP_BROWSE = 1;
    public static final int OP_STOP_BROWSE = 2;
    public static final int OP_RESOLVE = 3;
    public static final int OP_STOP_RESOLVE = 4;
    public static final int OP_REGISTER = 5;
    public static final int OP_UNREGISTER = 6;

    public static final int EV_FOUND = 1;
    public static final int EV_LOST = 2;

    /** The app may not use the local network (ADR 0247). */
    public static final int EPERM = 1;
    public static final int ENOENT = 2;
    public static final int EIO = 5;
    public static final int EBUSY = 16;
    public static final int EINVAL = 22;
    public static final int ETIMEDOUT = 110;
    public static final int ECANCELED = 125;

    /** A malformed message. */
    public static final class MalformedException extends Exception {
        public MalformedException() {
            super("malformed NSD message");
        }
    }

    private static final class Writer {
        private final ByteArrayOutputStream mOut = new ByteArrayOutputStream();

        Writer u8(int v) {
            mOut.write(v & 0xff);
            return this;
        }

        Writer u16(int v) {
            return u8(v).u8(v >> 8);
        }

        Writer u32(long v) {
            return u16((int) v).u16((int) (v >> 16));
        }

        Writer str(String s) {
            byte[] b = s.getBytes(StandardCharsets.UTF_8);
            int n = Math.min(b.length, 0xffff);
            // Cut at a character boundary, as the Rust side does.
            while (n < b.length && n > 0 && (b[n] & 0xc0) == 0x80) {
                n--;
            }
            u16(n);
            mOut.write(b, 0, n);
            return this;
        }

        Writer bytes(byte[] b) {
            u32(b.length);
            mOut.write(b, 0, b.length);
            return this;
        }

        byte[] toByteArray() {
            return mOut.toByteArray();
        }
    }

    private static final class Reader {
        private final byte[] mB;
        private int mAt;

        Reader(byte[] b) {
            mB = b != null ? b : new byte[0];
        }

        private void need(long n) throws MalformedException {
            if (n < 0 || mAt + n > mB.length) {
                throw new MalformedException();
            }
        }

        int u8() throws MalformedException {
            need(1);
            return mB[mAt++] & 0xff;
        }

        int u16() throws MalformedException {
            return u8() | (u8() << 8);
        }

        long u32() throws MalformedException {
            return (u16() & 0xffffL) | ((long) u16() << 16);
        }

        int i32() throws MalformedException {
            return (int) u32();
        }

        String str() throws MalformedException {
            int n = u16();
            need(n);
            String s = new String(mB, mAt, n, StandardCharsets.UTF_8);
            mAt += n;
            return s;
        }

        byte[] bytes() throws MalformedException {
            long n = u32();
            need(n);
            byte[] out = new byte[(int) n];
            System.arraycopy(mB, mAt, out, 0, (int) n);
            mAt += (int) n;
            return out;
        }

        int count(int min) throws MalformedException {
            long n = u32();
            if (n * min > mB.length - mAt) {
                throw new MalformedException();
            }
            return (int) n;
        }

        void end() throws MalformedException {
            if (mAt != mB.length) {
                throw new MalformedException();
            }
        }
    }

    /** A TXT attribute: a value, or null for a key without one. */
    public static final class Attribute {
        public final String key;
        public final byte[] value;

        public Attribute(String key, byte[] value) {
            this.key = key;
            this.value = value;
        }
    }

    /** An address of a resolved host: 4 or 16 bytes and its scope. */
    public static final class Address {
        public byte[] bytes;
        public int scope;
    }

    /** A resolved service. */
    public static final class Info {
        public String name;
        public String serviceType;
        public String host;
        public int port;
        public final List<Address> addresses = new ArrayList<>();
        public final List<Attribute> attributes = new ArrayList<>();
        public int iface;
    }

    /** A response: its status and, for a resolve or registration, its fields. */
    public static final class Response {
        public int status;
        public Info info;
        public String name;
    }

    /** A browse's finding. */
    public static final class Event {
        public int kind;
        public int id;
        public String name;
        public String serviceType;
        public int iface;
    }

    public static byte[] browse(int id, String serviceType, int iface) {
        return new Writer().u8(OP_BROWSE).u32(id).str(serviceType).u32(iface).toByteArray();
    }

    public static byte[] stopBrowse(int id) {
        return new Writer().u8(OP_STOP_BROWSE).u32(id).toByteArray();
    }

    public static byte[] resolve(int id, String name, String serviceType, int iface) {
        return new Writer().u8(OP_RESOLVE).u32(id).str(name).str(serviceType).u32(iface)
                .toByteArray();
    }

    public static byte[] stopResolve(int id) {
        return new Writer().u8(OP_STOP_RESOLVE).u32(id).toByteArray();
    }

    public static byte[] register(int id, String name, String serviceType, int port,
            List<Attribute> attributes) {
        Writer w = new Writer().u8(OP_REGISTER).u32(id).str(name).str(serviceType).u16(port)
                .u32(attributes.size());
        for (Attribute a : attributes) {
            w.str(a.key);
            if (a.value != null) {
                w.u8(1).bytes(a.value);
            } else {
                w.u8(0);
            }
        }
        return w.toByteArray();
    }

    public static byte[] unregister(int id) {
        return new Writer().u8(OP_UNREGISTER).u32(id).toByteArray();
    }

    /** The response to a request of {@code op}. */
    public static Response decodeResponse(int op, byte[] b) throws MalformedException {
        Reader r = new Reader(b);
        Response out = new Response();
        out.status = r.i32();
        if (out.status == 0) {
            if (op == OP_RESOLVE) {
                Info i = new Info();
                i.name = r.str();
                i.serviceType = r.str();
                i.host = r.str();
                i.port = r.u16();
                int n = r.count(8);
                for (int k = 0; k < n; k++) {
                    Address a = new Address();
                    a.bytes = r.bytes();
                    if (a.bytes.length != 4 && a.bytes.length != 16) {
                        throw new MalformedException();
                    }
                    a.scope = r.i32();
                    i.addresses.add(a);
                }
                int m = r.count(3);
                for (int k = 0; k < m; k++) {
                    String key = r.str();
                    int has = r.u8();
                    if (has > 1) {
                        throw new MalformedException();
                    }
                    i.attributes.add(new Attribute(key, has == 1 ? r.bytes() : null));
                }
                i.iface = r.i32();
                out.info = i;
            } else if (op == OP_REGISTER) {
                out.name = r.str();
            }
        }
        r.end();
        return out;
    }

    public static Event decodeEvent(byte[] b) throws MalformedException {
        Reader r = new Reader(b);
        Event e = new Event();
        e.kind = r.u8();
        if (e.kind != EV_FOUND && e.kind != EV_LOST) {
            throw new MalformedException();
        }
        e.id = r.i32();
        e.name = r.str();
        e.serviceType = r.str();
        e.iface = r.i32();
        r.end();
        return e;
    }
}
