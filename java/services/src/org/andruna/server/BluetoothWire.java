package org.andruna.server;

import java.io.ByteArrayOutputStream;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import java.util.UUID;

/**
 * The Bluetooth messages between the system server and sysd (ADR 0135),
 * carried as bytes by the broker channel ({@code BLUETOOTH},
 * {@code BLUETOOTH_REPLY}, {@code BLUETOOTH_EVENT}). The same format as
 * andruna-bluetooth's {@code wire} module; both are tested against
 * crates/andruna-bluetooth/tests/golden/v1-bluetooth.txt.
 */
public final class BluetoothWire {
    private BluetoothWire() {}

    public static final int OP_INFO = 1;
    public static final int OP_BONDED = 2;
    public static final int OP_SCAN = 3;
    public static final int OP_CONNECT = 4;
    public static final int OP_DISCONNECT = 5;
    public static final int OP_DISCOVER = 6;
    public static final int OP_READ = 7;
    public static final int OP_WRITE = 8;
    public static final int OP_MTU = 9;
    public static final int OP_DISCOVERY = 10;
    public static final int OP_PAIR = 11;
    public static final int OP_UUIDS = 12;
    public static final int OP_SOCKET_CONNECT = 13;
    public static final int OP_SOCKET_LISTEN = 14;

    /** Bits of {@link Bonded#audio}. */
    public static final int A2DP = 1;
    public static final int A2DP_CONNECTED = 2;
    public static final int HEADSET = 4;
    public static final int HEADSET_CONNECTED = 8;

    public static final int ABSENT = 0;
    public static final int OFF = 1;
    public static final int ON = 2;

    public static final int EV_ADVERTISEMENT = 1;
    public static final int EV_CONNECTION = 2;
    public static final int EV_VALUE = 3;
    public static final int EV_ADAPTER = 4;
    public static final int EV_FOUND = 5;
    public static final int EV_DISCOVERY_DONE = 6;
    public static final int EV_BOND = 7;
    public static final int EV_UUIDS = 8;

    /** The most bytes of a service's name. */
    private static final int MAX_NAME = 255;

    /** A message being written. */
    public static final class Writer {
        private final ByteArrayOutputStream mOut = new ByteArrayOutputStream();

        public Writer u8(int v) {
            mOut.write(v & 0xff);
            return this;
        }

        public Writer bool(boolean v) {
            return u8(v ? 1 : 0);
        }

        public Writer u16(int v) {
            return u8(v).u8(v >> 8);
        }

        public Writer u32(long v) {
            return u16((int) v).u16((int) (v >> 16));
        }

        public Writer u64(long v) {
            return u32(v).u32(v >>> 32);
        }

        public Writer bytes(byte[] b) {
            u32(b.length);
            mOut.write(b, 0, b.length);
            return this;
        }

        /** Null is 0. */
        public Writer uuid(UUID u) {
            ByteBuffer b = ByteBuffer.allocate(16);
            if (u != null) {
                b.putLong(u.getMostSignificantBits()).putLong(u.getLeastSignificantBits());
            }
            mOut.write(b.array(), 0, 16);
            return this;
        }

        /** At most {@link #MAX_NAME} bytes of it, in whole characters. */
        public Writer str(String s) {
            byte[] b = s.getBytes(StandardCharsets.UTF_8);
            int n = Math.min(b.length, MAX_NAME);
            while (n > 0 && n < b.length && (b[n] & 0xc0) == 0x80) {
                n--;
            }
            u16(n);
            mOut.write(b, 0, n);
            return this;
        }

        public byte[] toByteArray() {
            return mOut.toByteArray();
        }
    }

    /** A malformed message. */
    public static final class MalformedException extends Exception {
        public MalformedException() {
            super("malformed Bluetooth message");
        }
    }

    /** A legacy advertisement and its scan response, 31 bytes each. */
    private static final int LEGACY_RECORD = 62;

    /**
     * The scan record apps get of {@code record}: Android's stack gives
     * legacy results 62 bytes, zeros after the data, and apps read at fixed
     * places in them (BluetoothLeScanner's default, and startLeScan).
     */
    public static byte[] scanRecord(byte[] record) {
        return record.length >= LEGACY_RECORD ? record
                : java.util.Arrays.copyOf(record, LEGACY_RECORD);
    }

    /** A message being read. */
    public static final class Reader {
        private final byte[] mB;
        private int mAt;

        public Reader(byte[] b) {
            mB = b;
        }

        private void need(int n) throws MalformedException {
            if (mB.length - mAt < n) {
                throw new MalformedException();
            }
        }

        public int u8() throws MalformedException {
            need(1);
            return mB[mAt++] & 0xff;
        }

        public boolean bool() throws MalformedException {
            return u8() != 0;
        }

        public int u16() throws MalformedException {
            return u8() | u8() << 8;
        }

        public short i16() throws MalformedException {
            return (short) u16();
        }

        public long u32() throws MalformedException {
            return (u16() & 0xffffL) | ((long) u16()) << 16;
        }

        public int i32() throws MalformedException {
            return (int) u32();
        }

        public long u64() throws MalformedException {
            return u32() | u32() << 32;
        }

        public String str() throws MalformedException {
            int n = u16();
            need(n);
            String s = new String(mB, mAt, n, StandardCharsets.UTF_8);
            mAt += n;
            return s;
        }

        public List<UUID> uuids() throws MalformedException {
            int n = count(16);
            List<UUID> l = new ArrayList<>(n);
            for (int k = 0; k < n; k++) {
                ByteBuffer b = ByteBuffer.wrap(mB, mAt, 16);
                l.add(new UUID(b.getLong(), b.getLong()));
                mAt += 16;
            }
            return l;
        }

        public byte[] bytes() throws MalformedException {
            long n = u32();
            if (n > mB.length - mAt) {
                throw new MalformedException();
            }
            byte[] v = new byte[(int) n];
            System.arraycopy(mB, mAt, v, 0, v.length);
            mAt += v.length;
            return v;
        }

        public int count(int min) throws MalformedException {
            long n = u32();
            if (n > (mB.length - mAt) / Math.max(1, min)) {
                throw new MalformedException();
            }
            return (int) n;
        }

        public void end() throws MalformedException {
            if (mAt != mB.length) {
                throw new MalformedException();
            }
        }
    }

    // --- requests ------------------------------------------------------------

    public static byte[] info() {
        return new Writer().u8(OP_INFO).toByteArray();
    }

    public static byte[] bonded() {
        return new Writer().u8(OP_BONDED).toByteArray();
    }

    public static byte[] scan(boolean on) {
        return new Writer().u8(OP_SCAN).bool(on).toByteArray();
    }

    public static byte[] connect(int conn, long address, boolean random) {
        return new Writer().u8(OP_CONNECT).u32(conn).u64(address).bool(random).toByteArray();
    }

    public static byte[] disconnect(int conn) {
        return new Writer().u8(OP_DISCONNECT).u32(conn).toByteArray();
    }

    public static byte[] discover(int conn) {
        return new Writer().u8(OP_DISCOVER).u32(conn).toByteArray();
    }

    public static byte[] read(int conn, int handle) {
        return new Writer().u8(OP_READ).u32(conn).u16(handle).toByteArray();
    }

    public static byte[] write(int conn, int handle, boolean withResponse, byte[] value) {
        return new Writer().u8(OP_WRITE).u32(conn).u16(handle).bool(withResponse).bytes(value)
                .toByteArray();
    }

    public static byte[] mtu(int conn) {
        return new Writer().u8(OP_MTU).u32(conn).toByteArray();
    }

    public static byte[] discovery(boolean on) {
        return new Writer().u8(OP_DISCOVERY).bool(on).toByteArray();
    }

    public static byte[] pair(long address) {
        return new Writer().u8(OP_PAIR).u64(address).toByteArray();
    }

    public static byte[] uuids(long address, boolean fresh) {
        return new Writer().u8(OP_UUIDS).u64(address).bool(fresh).toByteArray();
    }

    public static byte[] socketConnect(long address, UUID service, int channel, boolean secure) {
        return new Writer().u8(OP_SOCKET_CONNECT).u64(address).uuid(service).u8(channel)
                .bool(secure).toByteArray();
    }

    public static byte[] socketListen(UUID service, int channel, boolean secure, String name) {
        return new Writer().u8(OP_SOCKET_LISTEN).uuid(service).u8(channel).bool(secure).str(name)
                .toByteArray();
    }

    // --- responses -----------------------------------------------------------

    /** The adapter (OP_INFO). */
    public static final class Info {
        public int state;
        public boolean lowEnergy;
        public boolean classic;
        public long maxAdvertisementLen;
        public String name;
    }

    public static final class Bonded {
        public long address;
        public String name;
        public boolean lowEnergy;
        public int classOfDevice;
        public boolean connected;
        /** Its audio profiles, {@link #A2DP} and the like. */
        public int audio;
    }

    public static final class Descriptor {
        public String uuid;
        public int handle;
    }

    public static final class Characteristic {
        public String uuid;
        public int handle;
        public int properties;
        public final List<Descriptor> descriptors = new ArrayList<>();
    }

    public static final class Service {
        public String uuid;
        public int handle;
        public final List<Characteristic> characteristics = new ArrayList<>();
    }

    /** A response: its status, and for status 0 the op's fields. */
    public static final class Response {
        public int status;
        public Info info;
        public List<Bonded> bonded;
        public List<Service> services;
        public int gattStatus;
        public byte[] value;
        public int mtu;
        public List<UUID> uuids;
        /** A socket's pipe end, a handle of this process. */
        public long handle;
    }

    /** Decodes the response to a request of {@code op}. */
    public static Response decodeResponse(int op, byte[] b) throws MalformedException {
        Reader r = new Reader(b);
        Response v = new Response();
        v.status = r.i32();
        if (v.status != 0) {
            r.end();
            return v;
        }
        switch (op) {
            case OP_INFO -> {
                Info i = new Info();
                i.state = r.u8();
                i.lowEnergy = r.bool();
                i.classic = r.bool();
                i.maxAdvertisementLen = r.u32();
                i.name = r.str();
                v.info = i;
            }
            case OP_BONDED -> {
                int n = r.count(17);
                v.bonded = new ArrayList<>(n);
                for (int k = 0; k < n; k++) {
                    Bonded d = new Bonded();
                    d.address = r.u64();
                    d.name = r.str();
                    d.lowEnergy = r.bool();
                    d.classOfDevice = r.i32();
                    d.connected = r.bool();
                    d.audio = r.u8();
                    v.bonded.add(d);
                }
            }
            case OP_DISCOVER -> {
                int n = r.count(8);
                v.services = new ArrayList<>(n);
                for (int k = 0; k < n; k++) {
                    Service s = new Service();
                    s.uuid = r.str();
                    s.handle = r.u16();
                    int nc = r.count(9);
                    for (int j = 0; j < nc; j++) {
                        Characteristic c = new Characteristic();
                        c.uuid = r.str();
                        c.handle = r.u16();
                        c.properties = r.u8();
                        int nd = r.count(4);
                        for (int i = 0; i < nd; i++) {
                            Descriptor d = new Descriptor();
                            d.uuid = r.str();
                            d.handle = r.u16();
                            c.descriptors.add(d);
                        }
                        s.characteristics.add(c);
                    }
                    v.services.add(s);
                }
            }
            case OP_READ -> {
                v.gattStatus = r.i32();
                v.value = r.bytes();
            }
            case OP_WRITE -> v.gattStatus = r.i32();
            case OP_MTU -> v.mtu = r.u16();
            case OP_UUIDS -> {
                // With `fresh` the answer is an event.
                if (r.mAt != b.length) {
                    v.uuids = r.uuids();
                }
            }
            case OP_SOCKET_CONNECT, OP_SOCKET_LISTEN -> v.handle = r.u64();
            default -> { }
        }
        r.end();
        return v;
    }

    // --- events --------------------------------------------------------------

    public static final class Event {
        public int kind;
        public long address;
        public boolean random;
        public int rssi;
        /** {@code Short.MIN_VALUE} when the device did not say. */
        public int txPower;
        public boolean connectable;
        public byte[] record;
        public int conn;
        public boolean connected;
        public int handle;
        public byte[] value;
        public int state;
        public String name;
        public int classOfDevice;
        public boolean bonded;
        public List<UUID> uuids;
    }

    public static Event decodeEvent(byte[] b) throws MalformedException {
        Reader r = new Reader(b);
        Event e = new Event();
        e.kind = r.u8();
        switch (e.kind) {
            case EV_ADVERTISEMENT -> {
                e.address = r.u64();
                e.random = r.bool();
                e.rssi = r.i16();
                e.txPower = r.i16();
                e.connectable = r.bool();
                e.record = r.bytes();
            }
            case EV_CONNECTION -> {
                e.conn = r.i32();
                e.connected = r.bool();
            }
            case EV_VALUE -> {
                e.conn = r.i32();
                e.handle = r.u16();
                e.value = r.bytes();
            }
            case EV_ADAPTER -> e.state = r.u8();
            case EV_FOUND -> {
                e.address = r.u64();
                e.name = r.str();
                e.classOfDevice = r.i32();
                e.rssi = r.i16();
            }
            case EV_DISCOVERY_DONE -> { }
            case EV_BOND -> {
                e.address = r.u64();
                e.bonded = r.bool();
            }
            case EV_UUIDS -> {
                e.address = r.u64();
                e.uuids = r.uuids();
            }
            default -> throw new MalformedException();
        }
        r.end();
        return e;
    }

    /** {@code AA:BB:CC:DD:EE:FF}. */
    public static String address(long a) {
        StringBuilder s = new StringBuilder(17);
        for (int i = 5; i >= 0; i--) {
            s.append(String.format("%02X", (a >> (8 * i)) & 0xff));
            if (i > 0) {
                s.append(':');
            }
        }
        return s.toString();
    }

    /** The 48-bit address of {@code AA:BB:CC:DD:EE:FF}, or -1. */
    public static long parseAddress(String s) {
        if (s == null || s.length() != 17) {
            return -1;
        }
        long v = 0;
        for (int i = 0; i < 6; i++) {
            try {
                v = v << 8 | Integer.parseInt(s.substring(i * 3, i * 3 + 2), 16);
            } catch (NumberFormatException e) {
                return -1;
            }
            if (i < 5 && s.charAt(i * 3 + 2) != ':') {
                return -1;
            }
        }
        return v;
    }
}
