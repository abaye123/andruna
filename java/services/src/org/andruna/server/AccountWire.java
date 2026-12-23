package org.andruna.server;

import java.io.ByteArrayOutputStream;
import java.nio.charset.CharacterCodingException;
import java.nio.charset.CodingErrorAction;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;

/**
 * The account manager's requests to sysd (crates/andruna-ipc/src/account.rs,
 * ADR 0181), carried in {@link BrokerCodec#ACCOUNT} calls. Plain Java with
 * no framework types, so the host tests check it against the Rust golden
 * file (crates/andruna-ipc/tests/golden/v1-account.txt).
 *
 * <p>Integers are little-endian; strings and secrets a {@code u32} byte
 * length and the bytes; optional values a {@code u8} flag and the value.
 * Secrets (passwords, tokens) are byte arrays here: callers zero them when
 * they are done and never log them.
 */
public final class AccountWire {
    // Requests.
    public static final int LIST = 1;
    public static final int ADD = 2;
    public static final int REMOVE = 3;
    public static final int GET = 4;
    public static final int SET = 5;
    public static final int TOKEN = 6;
    public static final int SET_TOKEN = 7;
    public static final int INVALIDATE = 8;
    public static final int CHOOSE = 9;
    // Responses.
    public static final int DONE = 0x81;
    public static final int ACCOUNTS = 0x82;
    public static final int VALUE = 0x83;

    private AccountWire() {}

    /** A response that cannot be read. */
    public static final class DecodeException extends Exception {
        public DecodeException(String m) {
            super(m);
        }
    }

    /** An account: name and type. */
    public static final class Account {
        public final String name;
        public final String type;

        public Account(String name, String type) {
            this.name = name;
            this.type = type;
        }
    }

    /** A decoded response: {@link #kind} says which field is set. */
    public static final class Response {
        public int kind;
        public List<Account> accounts;
        /** VALUE: the secret, or null when there is none. */
        public byte[] value;
    }

    private static final class W {
        final ByteArrayOutputStream out = new ByteArrayOutputStream();

        W u8(int v) {
            out.write(v & 0xFF);
            return this;
        }

        W u32(long v) {
            for (int i = 0; i < 4; i++) {
                out.write((int) (v >> (8 * i)) & 0xFF);
            }
            return this;
        }

        W bytes(byte[] b) {
            u32(b.length);
            out.write(b, 0, b.length);
            return this;
        }

        W str(String s) {
            return bytes(s.getBytes(StandardCharsets.UTF_8));
        }

        W account(Account a) {
            return str(a.name).str(a.type);
        }

        W optBytes(byte[] b) {
            return b == null ? u8(0) : u8(1).bytes(b);
        }

        byte[] done() {
            return out.toByteArray();
        }
    }

    public static byte[] list() {
        return new W().u8(LIST).done();
    }

    /** Adds {@code account}; {@code keys} and {@code values} are its user data. */
    public static byte[] add(Account account, byte[] password, List<String> keys,
            List<byte[]> values) {
        W w = new W().u8(ADD).account(account).bytes(password).u32(keys.size());
        for (int i = 0; i < keys.size(); i++) {
            w.str(keys.get(i)).bytes(values.get(i));
        }
        return w.done();
    }

    public static byte[] remove(Account account) {
        return new W().u8(REMOVE).account(account).done();
    }

    /** A user data value, or the password when {@code key} is empty. */
    public static byte[] get(Account account, String key) {
        return new W().u8(GET).account(account).str(key).done();
    }

    /** Sets (or with null, removes) a user data value or the password. */
    public static byte[] set(Account account, String key, byte[] value) {
        return new W().u8(SET).account(account).str(key).optBytes(value).done();
    }

    /** The token of {@code tokenType} kept for {@code pkg}. */
    public static byte[] token(Account account, String tokenType, String pkg) {
        return new W().u8(TOKEN).account(account).str(tokenType).str(pkg).done();
    }

    /** Keeps (or with null, forgets) the token of {@code tokenType} for {@code pkg}. */
    public static byte[] setToken(Account account, String tokenType, String pkg, byte[] token) {
        return new W().u8(SET_TOKEN).account(account).str(tokenType).str(pkg).optBytes(token)
                .done();
    }

    public static byte[] invalidate(String accountType, byte[] token) {
        return new W().u8(INVALIDATE).str(accountType).bytes(token).done();
    }

    /**
     * The user chooses an account: one of {@code accounts} when
     * {@code onlyAccounts}, of one of {@code types} when {@code onlyTypes}.
     */
    public static byte[] choose(boolean onlyAccounts, List<Account> accounts, boolean onlyTypes,
            List<String> types) {
        W w = new W().u8(CHOOSE).u8(onlyAccounts ? 1 : 0);
        if (onlyAccounts) {
            w.u32(accounts.size());
            for (Account a : accounts) {
                w.account(a);
            }
        }
        w.u8(onlyTypes ? 1 : 0);
        if (onlyTypes) {
            w.u32(types.size());
            for (String t : types) {
                w.str(t);
            }
        }
        return w.done();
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

        String str() throws DecodeException {
            try {
                return StandardCharsets.UTF_8.newDecoder()
                        .onMalformedInput(CodingErrorAction.REPORT)
                        .onUnmappableCharacter(CodingErrorAction.REPORT)
                        .decode(java.nio.ByteBuffer.wrap(bytes())).toString();
            } catch (CharacterCodingException e) {
                throw new DecodeException("invalid UTF-8");
            }
        }
    }

    public static Response decodeResponse(byte[] b) throws DecodeException {
        R r = new R(b);
        Response out = new Response();
        out.kind = r.u8();
        switch (out.kind) {
            case DONE -> { }
            case ACCOUNTS -> {
                long n = r.u32();
                if (n > (b.length - r.pos) / 8) {
                    throw new DecodeException("truncated");
                }
                out.accounts = new ArrayList<>((int) n);
                for (int i = 0; i < n; i++) {
                    String name = r.str();
                    out.accounts.add(new Account(name, r.str()));
                }
            }
            case VALUE -> out.value = r.u8() != 0 ? r.bytes() : null;
            default -> throw new DecodeException("unknown response 0x"
                    + Integer.toHexString(out.kind));
        }
        if (r.pos != b.length) {
            throw new DecodeException("trailing bytes");
        }
        return out;
    }
}
