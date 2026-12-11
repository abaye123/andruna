package org.andruna.server;

import java.util.Arrays;

/**
 * The {@code autofill} service's requests to sysd
 * (crates/andruna-ipc/src/passwords.rs, ADR 0208), carried in
 * {@link BrokerCodec#PASSWORDS} calls. Plain Java with no framework types,
 * so the host tests check it against the Rust golden file
 * (crates/andruna-ipc/tests/golden/v1-passwords-broker.txt).
 *
 * <p>Integers are little-endian; user names and passwords a {@code u32} byte
 * length and the bytes. They are byte arrays here: callers zero them when
 * they are done and never log them.
 */
public final class PasswordsWire {
    // Requests.
    public static final int STATE = 1;
    public static final int OFFER = 2;
    public static final int PLACE = 3;
    public static final int WITHDRAW = 4;
    public static final int SAVE = 5;
    // Responses.
    public static final int DONE = 0x81;
    public static final int STATE_REPLY = 0x82;
    public static final int FILLED = 0x83;
    public static final int CLOSED = 0x84;
    /** The withdrawn list was not seen: its app was not in front. */
    public static final int NOT_SHOWN = 0x85;

    private PasswordsWire() {}

    /** A response that cannot be read. */
    public static final class DecodeException extends Exception {
        public DecodeException(String m) {
            super(m);
        }
    }

    /** A decoded response: {@link #kind} says which fields are set. */
    public static final class Response {
        public int kind;
        /** STATE_REPLY: the user's switch, not "never for this app", how many. */
        public boolean enabled;
        public boolean maySave;
        public long count;
        /** FILLED. */
        public byte[] user;
        public byte[] password;
        /** CLOSED: the user closed the list or was not verified. */
        public boolean byUser;

        public void wipe() {
            if (user != null) {
                Arrays.fill(user, (byte) 0);
            }
            if (password != null) {
                Arrays.fill(password, (byte) 0);
            }
        }
    }

    /** Writes into an array of the exact size: no copy of a secret is left behind. */
    private static final class W {
        final byte[] b;
        int pos;

        W(int size) {
            b = new byte[size];
        }

        W u8(int v) {
            b[pos++] = (byte) v;
            return this;
        }

        W i32(int v) {
            for (int i = 0; i < 4; i++) {
                b[pos++] = (byte) (v >> (8 * i));
            }
            return this;
        }

        W bytes(byte[] v) {
            i32(v.length);
            System.arraycopy(v, 0, b, pos, v.length);
            pos += v.length;
            return this;
        }
    }

    public static byte[] state() {
        return new W(1).u8(STATE).b;
    }

    /** The list {@code request} at a place in the app's window, in its pixels. */
    public static byte[] offer(int request, int left, int top, int right, int bottom,
            boolean rtl) {
        return new W(22).u8(OFFER).i32(request).i32(left).i32(top).i32(right).i32(bottom)
                .u8(rtl ? 1 : 0).b;
    }

    public static byte[] place(int request, int left, int top, int right, int bottom) {
        return new W(21).u8(PLACE).i32(request).i32(left).i32(top).i32(right).i32(bottom).b;
    }

    public static byte[] withdraw(int request) {
        return new W(5).u8(WITHDRAW).i32(request).b;
    }

    public static byte[] save(byte[] user, byte[] password) {
        return new W(9 + user.length + password.length).u8(SAVE).bytes(user).bytes(password).b;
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

        boolean bool() throws DecodeException {
            int v = u8();
            if (v > 1) {
                throw new DecodeException("not a boolean");
            }
            return v == 1;
        }

        long u32() throws DecodeException {
            need(4);
            long v = 0;
            for (int i = 0; i < 4; i++) {
                v |= (b[pos++] & 0xFFL) << (8 * i);
            }
            return v;
        }

        byte[] bytes() throws DecodeException {
            long n = u32();
            need(n);
            byte[] out = Arrays.copyOfRange(b, pos, pos + (int) n);
            pos += (int) n;
            return out;
        }
    }

    public static Response decodeResponse(byte[] b) throws DecodeException {
        R r = new R(b);
        Response out = new Response();
        out.kind = r.u8();
        switch (out.kind) {
            case DONE, NOT_SHOWN -> { }
            case STATE_REPLY -> {
                out.enabled = r.bool();
                out.maySave = r.bool();
                out.count = r.u32();
            }
            case FILLED -> {
                out.user = r.bytes();
                out.password = r.bytes();
            }
            case CLOSED -> out.byUser = r.bool();
            default -> throw new DecodeException("unknown response 0x"
                    + Integer.toHexString(out.kind));
        }
        if (r.pos != b.length) {
            out.wipe();
            throw new DecodeException("trailing bytes");
        }
        return out;
    }
}
