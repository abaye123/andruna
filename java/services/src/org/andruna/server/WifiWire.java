package org.andruna.server;

import java.io.ByteArrayOutputStream;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;

/**
 * The Wi-Fi messages between the system server and sysd (ADR 0267), carried
 * as bytes by the broker channel ({@code WIFI}, {@code WIFI_REPLY},
 * {@code WIFI_EVENT}). The same format as andruna-wifi's {@code wire}
 * module; both are tested against
 * crates/andruna-wifi/tests/golden/v1-wifi.txt.
 *
 * <p>Little endian; a string is u16 length and UTF-8, bytes are u16 length
 * and data, a list is a u16 count and its items. A response is a status (0
 * or a negative errno) and, when 0, the op's fields.
 */
public final class WifiWire {
    private WifiWire() {}

    public static final int OP_STATE = 1;
    public static final int OP_CONNECTION = 2;
    public static final int OP_SCAN = 3;
    public static final int OP_RESULTS = 4;
    public static final int OP_JOIN = 5;
    public static final int OP_LEAVE = 6;

    public static final int EV_JOINED = 1;
    public static final int EV_UNAVAILABLE = 2;
    public static final int EV_LOST = 3;
    public static final int EV_SCANNED = 4;
    public static final int EV_CHANGED = 5;

    public static final int ABSENT = 0;
    public static final int OFF = 1;
    public static final int ON = 2;

    public static final int OPEN = 0;
    public static final int OWE = 1;
    public static final int WPA2 = 2;
    public static final int WPA3 = 3;
    public static final int OTHER = 255;

    /** Why a network was not joined. */
    public static final int NOT_FOUND = 3;
    public static final int REFUSED = 5;
    public static final int FAILED = 7;

    public static final int EIO = 5;
    /** Windows' location consent is missing. */
    public static final int EACCES = 13;
    public static final int ENODEV = 19;
    public static final int ENETDOWN = 100;
    public static final int EINVAL = 22;

    private static final int HIDDEN = 1;
    private static final int SHARED = 2;
    private static final int ONLY_IDLE = 4;

    /** A malformed message. */
    public static final class MalformedException extends Exception {
        public MalformedException() {
            super("malformed Wi-Fi message");
        }
    }

    /** A network's name and the access points that may be used (none: any). */
    public static final class Target {
        public final byte[] ssid;
        public final List<byte[]> bssids;

        public Target(byte[] ssid, List<byte[]> bssids) {
            this.ssid = ssid;
            this.bssids = bssids;
        }
    }

    /** What is to be joined. Never printed: it holds the password. */
    public static final class Join {
        public boolean hidden;
        public boolean shared;
        /** Only while the PC is on no Wi-Fi network. */
        public boolean onlyIdle;
        public int security;
        public String key = "";
        public List<Target> targets = new ArrayList<>();
    }

    /** The network the adapter is on. */
    public static final class Current {
        /** The join it comes from; 0 for the PC's own network. */
        public int joined;
        public byte[] ssid;
        public byte[] bssid;
        public int rssi;
        public int frequency;
        public int rxKbps;
        public int txKbps;
        public int security;
    }

    public static final class Heard {
        public byte[] ssid;
        public byte[] bssid;
        public int rssi;
        public int frequency;
        public int ageMs;
        public String capabilities;
        public byte[] elements;
    }

    public static final class Response {
        public int status;
        /** OP_STATE. */
        public int state;
        /** OP_CONNECTION; null for none. */
        public Current current;
        /** OP_RESULTS. */
        public List<Heard> heard = new ArrayList<>();
    }

    public static final class Event {
        public int kind;
        /** The join's number. */
        public int id;
        /** EV_UNAVAILABLE. */
        public int reason;
        /** EV_SCANNED. */
        public boolean ok;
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

        Writer u32(int v) {
            return u16(v).u16(v >> 16);
        }

        Writer bytes(byte[] b) {
            if (b.length > 0xffff) {
                throw new IllegalArgumentException("too long");
            }
            u16(b.length);
            mOut.write(b, 0, b.length);
            return this;
        }

        Writer mac(byte[] b) {
            if (b.length != 6) {
                throw new IllegalArgumentException("not an address");
            }
            mOut.write(b, 0, 6);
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

        byte[] take(int n) throws MalformedException {
            if (n > mB.length - mAt) {
                throw new MalformedException();
            }
            byte[] out = java.util.Arrays.copyOfRange(mB, mAt, mAt + n);
            mAt += n;
            return out;
        }

        int u8() throws MalformedException {
            return take(1)[0] & 0xff;
        }

        boolean bool() throws MalformedException {
            int v = u8();
            if (v > 1) {
                throw new MalformedException();
            }
            return v == 1;
        }

        int u16() throws MalformedException {
            return u8() | (u8() << 8);
        }

        int i32() throws MalformedException {
            return u16() | (u16() << 16);
        }

        byte[] bytes() throws MalformedException {
            return take(u16());
        }

        void end() throws MalformedException {
            if (mAt != mB.length) {
                throw new MalformedException();
            }
        }
    }

    /** A request without fields ({@link #OP_STATE} and the like). */
    public static byte[] plain(int op) {
        return new Writer().u8(op).toByteArray();
    }

    public static byte[] join(int id, Join j) {
        Writer w = new Writer().u8(OP_JOIN).u32(id)
                .u8((j.hidden ? HIDDEN : 0) | (j.shared ? SHARED : 0)
                        | (j.onlyIdle ? ONLY_IDLE : 0)).u8(j.security)
                .bytes(j.key.getBytes(StandardCharsets.UTF_8)).u16(j.targets.size());
        for (Target t : j.targets) {
            w.bytes(t.ssid).u16(t.bssids.size());
            for (byte[] b : t.bssids) {
                w.mac(b);
            }
        }
        return w.toByteArray();
    }

    public static byte[] leave(int id) {
        return new Writer().u8(OP_LEAVE).u32(id).toByteArray();
    }

    /** The response to a request with {@code op}. */
    public static Response decodeResponse(int op, byte[] b) throws MalformedException {
        Reader r = new Reader(b);
        Response out = new Response();
        out.status = r.i32();
        if (out.status == 0) {
            switch (op) {
                case OP_STATE:
                    out.state = r.u8();
                    break;
                case OP_CONNECTION:
                    if (r.bool()) {
                        Current c = new Current();
                        c.joined = r.i32();
                        c.ssid = r.bytes();
                        c.bssid = r.take(6);
                        c.rssi = r.i32();
                        c.frequency = r.i32();
                        c.rxKbps = r.i32();
                        c.txKbps = r.i32();
                        c.security = r.u8();
                        out.current = c;
                    }
                    break;
                case OP_RESULTS:
                    for (int n = r.u16(); n > 0; n--) {
                        Heard h = new Heard();
                        h.ssid = r.bytes();
                        h.bssid = r.take(6);
                        h.rssi = r.i32();
                        h.frequency = r.i32();
                        h.ageMs = r.i32();
                        h.capabilities = new String(r.bytes(), StandardCharsets.UTF_8);
                        h.elements = r.bytes();
                        out.heard.add(h);
                    }
                    break;
                default:
                    break;
            }
        }
        r.end();
        return out;
    }

    public static Event decodeEvent(byte[] b) throws MalformedException {
        Reader r = new Reader(b);
        Event e = new Event();
        e.kind = r.u8();
        switch (e.kind) {
            case EV_JOINED:
            case EV_LOST:
                e.id = r.i32();
                break;
            case EV_UNAVAILABLE:
                e.id = r.i32();
                e.reason = r.u8();
                break;
            case EV_SCANNED:
                e.ok = r.bool();
                break;
            case EV_CHANGED:
                break;
            default:
                throw new MalformedException();
        }
        r.end();
        return e;
    }
}
