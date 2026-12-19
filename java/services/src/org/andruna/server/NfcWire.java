package org.andruna.server;

import java.io.ByteArrayOutputStream;

/**
 * The NFC messages between the system server and sysd (ADR 0230), carried
 * as bytes by the broker channel ({@code NFC}, {@code NFC_REPLY},
 * {@code NFC_EVENT}). The same format as andruna-nfc's {@code wire}
 * module; both are tested against crates/andruna-nfc/tests/golden/v1-nfc.txt.
 *
 * <p>Little endian; bytes are u32 length and data. A response is a status
 * (0 or a negative errno) and, when 0, the op's fields.
 */
public final class NfcWire {
    private NfcWire() {}

    public static final int OP_INFO = 1;
    public static final int OP_POLL = 2;
    public static final int OP_TRANSCEIVE = 3;
    public static final int OP_RESET = 4;
    public static final int OP_PRESENT = 5;

    public static final int EV_READERS = 1;
    public static final int EV_TAG = 2;
    public static final int EV_REMOVED = 3;

    /** The card's type of ISO 14443. */
    public static final int KIND_UNKNOWN = 0;
    public static final int KIND_A = 1;
    public static final int KIND_B = 2;

    public static final int EIO = 5;
    /** The card is gone. */
    public static final int ENODEV = 19;

    /** A malformed message. */
    public static final class MalformedException extends Exception {
        public MalformedException() {
            super("malformed NFC message");
        }
    }

    private static final class Writer {
        private final ByteArrayOutputStream mOut = new ByteArrayOutputStream();

        Writer u8(int v) {
            mOut.write(v & 0xff);
            return this;
        }

        Writer u32(int v) {
            return u8(v).u8(v >> 8).u8(v >> 16).u8(v >> 24);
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

        private void need(int n) throws MalformedException {
            if (n < 0 || n > mB.length - mAt) {
                throw new MalformedException();
            }
        }

        int u8() throws MalformedException {
            need(1);
            return mB[mAt++] & 0xff;
        }

        boolean flag() throws MalformedException {
            int v = u8();
            if (v > 1) {
                throw new MalformedException();
            }
            return v == 1;
        }

        int i32() throws MalformedException {
            return u8() | u8() << 8 | u8() << 16 | u8() << 24;
        }

        byte[] bytes() throws MalformedException {
            int n = i32();
            need(n);
            byte[] out = new byte[n];
            System.arraycopy(mB, mAt, out, 0, n);
            mAt += n;
            return out;
        }

        void end() throws MalformedException {
            if (mAt != mB.length) {
                throw new MalformedException();
            }
        }
    }

    /** A response: its status, and the readers or the card's answer. */
    public static final class Response {
        public int status;
        public int readers;
        public byte[] data;
    }

    /** An event; {@link #tag} is the card's number for TAG and REMOVED. */
    public static final class Event {
        public int kind;
        public int readers;
        public int tag;
        public int cardKind;
        public boolean isoDep;
        public byte[] uid;
        public byte[] historical;
        public byte[] appData;
        public byte[] protInfo;
    }

    public static byte[] info() {
        return new Writer().u8(OP_INFO).toByteArray();
    }

    /** {@code again}: a card still there is announced again, as a new tag. */
    public static byte[] poll(boolean on, boolean again) {
        return new Writer().u8(OP_POLL).u8(on ? 1 : 0).u8(again ? 1 : 0).toByteArray();
    }

    public static byte[] transceive(int tag, int timeoutMs, byte[] data) {
        return new Writer().u8(OP_TRANSCEIVE).u32(tag).u32(timeoutMs).bytes(data).toByteArray();
    }

    public static byte[] reset(int tag) {
        return new Writer().u8(OP_RESET).u32(tag).toByteArray();
    }

    public static byte[] present(int tag) {
        return new Writer().u8(OP_PRESENT).u32(tag).toByteArray();
    }

    /** The response to a request of {@code op}. */
    public static Response decodeResponse(int op, byte[] b) throws MalformedException {
        Reader r = new Reader(b);
        Response out = new Response();
        out.status = r.i32();
        if (out.status == 0) {
            if (op == OP_INFO) {
                out.readers = r.i32();
            } else if (op == OP_TRANSCEIVE) {
                out.data = r.bytes();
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
            case EV_READERS -> e.readers = r.i32();
            case EV_TAG -> {
                e.tag = r.i32();
                e.cardKind = r.u8();
                e.isoDep = r.flag();
                e.uid = r.bytes();
                e.historical = r.bytes();
                e.appData = r.bytes();
                e.protInfo = r.bytes();
            }
            case EV_REMOVED -> e.tag = r.i32();
            default -> throw new MalformedException();
        }
        r.end();
        return e;
    }
}
