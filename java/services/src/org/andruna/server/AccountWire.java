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
    public static final int AUTHENTICATORS = 10;
    public static final int BEGIN = 11;
    public static final int VISIBILITY = 12;
    public static final int SET_VISIBILITY = 13;
    public static final int PACKAGES = 14;
    public static final int ACCOUNTS_FOR = 15;
    public static final int ADD_VISIBLE = 16;
    public static final int RENAME = 17;
    public static final int PREVIOUS_NAME = 18;
    public static final int GRANT = 19;
    public static final int TAKE_REMOVED = 20;
    public static final int SYNC_STATE = 21;
    public static final int SET_SYNC_STATE = 22;
    public static final int SYNC_ADAPTERS = 23;
    // Responses.
    public static final int DONE = 0x81;
    public static final int ACCOUNTS = 0x82;
    public static final int VALUE = 0x83;
    public static final int AUTHENTICATOR_LIST = 0x84;
    public static final int SESSION = 0x85;
    public static final int NUMBER = 0x86;
    public static final int PACKAGE_LIST = 0x87;
    public static final int VISIBILITIES = 0x88;
    public static final int REMOVED = 0x89;
    public static final int STATE = 0x8a;
    public static final int SYNC_ADAPTER_LIST = 0x8b;

    // What an authenticator is asked for (BEGIN).
    public static final int ADD_ACCOUNT = 1;
    public static final int GET_AUTH_TOKEN = 2;
    public static final int CONFIRM_CREDENTIALS = 3;
    public static final int UPDATE_CREDENTIALS = 4;
    public static final int EDIT_PROPERTIES = 5;
    public static final int HAS_FEATURES = 6;
    public static final int REMOVE_ACCOUNT = 7;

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

        @Override
        public boolean equals(Object o) {
            return o instanceof Account a && a.name.equals(name) && a.type.equals(type);
        }

        @Override
        public int hashCode() {
            return name.hashCode() * 31 + type.hashCode();
        }
    }

    /** An installed authenticator; the numbers are resources of its package. */
    public static final class Authenticator {
        public String type;
        public String packageName;
        public int label;
        public int icon;
        public int smallIcon;
        public int preferences;
        public boolean customTokens;
    }

    /** The authenticator's service to bind. */
    public static final class Session {
        public String packageName;
        public int uid;
        public String service;
        public boolean customTokens;
        /** The caller gets the token without asking the user. */
        public boolean granted;
    }

    /** An installed sync adapter. */
    public static final class SyncAdapter {
        public String packageName;
        public int uid;
        public String service;
        public String type;
        public String authority;
        public boolean userVisible;
        public boolean supportsUploading;
        public boolean allowParallel;
        public boolean alwaysSyncable;
        /** Or null. */
        public String settingsActivity;
    }

    /** A decoded response: {@link #kind} says which field is set. */
    public static final class Response {
        public int kind;
        public List<Account> accounts;
        /** VALUE: the secret, or null when there is none; STATE: the bytes. */
        public byte[] value;
        public List<Authenticator> authenticators;
        public Session session;
        public int number;
        /** PACKAGE_LIST: in order, with {@link #numbers}; REMOVED: of {@link #accounts}. */
        public List<String> packages;
        /** The visibility of each of {@link #packages} or {@link #accounts}. */
        public List<Integer> numbers;
        public List<SyncAdapter> syncAdapters;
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

        W optStr(String s) {
            return s == null ? u8(0) : u8(1).str(s);
        }

        W add(Account account, byte[] password, List<String> keys, List<byte[]> values) {
            account(account).bytes(password).u32(keys.size());
            for (int i = 0; i < keys.size(); i++) {
                str(keys.get(i)).bytes(values.get(i));
            }
            return this;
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
        return new W().u8(ADD).add(account, password, keys, values).done();
    }

    /** {@link #add} with the visibility of {@code packages}. */
    public static byte[] addVisible(Account account, byte[] password, List<String> keys,
            List<byte[]> values, List<String> packages, List<Integer> visibility) {
        W w = new W().u8(ADD_VISIBLE).add(account, password, keys, values).u32(packages.size());
        for (int i = 0; i < packages.size(); i++) {
            w.str(packages.get(i)).u32(visibility.get(i));
        }
        return w.done();
    }

    /** A request without fields. */
    public static byte[] plain(int op) {
        return new W().u8(op).done();
    }

    /** A request about an account alone: PACKAGES, PREVIOUS_NAME. */
    public static byte[] about(int op, Account account) {
        return new W().u8(op).account(account).done();
    }

    /** Before the authenticator of {@code type} is asked for {@code action}. */
    public static byte[] begin(int action, String type, String name, String tokenType) {
        return new W().u8(BEGIN).u8(action).str(type).optStr(name).str(tokenType).done();
    }

    public static byte[] visibility(Account account, String pkg) {
        return new W().u8(VISIBILITY).account(account).str(pkg).done();
    }

    public static byte[] setVisibility(Account account, String pkg, int visibility) {
        return new W().u8(SET_VISIBILITY).account(account).str(pkg).u32(visibility).done();
    }

    /** The accounts of {@code type} (null: all) with what {@code pkg} has for them. */
    public static byte[] accountsFor(String pkg, String type) {
        return new W().u8(ACCOUNTS_FOR).str(pkg).optStr(type).done();
    }

    public static byte[] rename(Account account, String name) {
        return new W().u8(RENAME).account(account).str(name).done();
    }

    /** The user is asked whether the caller gets tokens of {@code tokenType}. */
    public static byte[] grant(Account account, String tokenType) {
        return new W().u8(GRANT).account(account).str(tokenType).done();
    }

    public static byte[] setSyncState(byte[] state) {
        return new W().u8(SET_SYNC_STATE).bytes(state).done();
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

        boolean bool() throws DecodeException {
            int v = u8();
            if (v > 1) {
                throw new DecodeException("not a boolean");
            }
            return v != 0;
        }

        String optStr() throws DecodeException {
            return bool() ? str() : null;
        }

        Account account() throws DecodeException {
            String name = str();
            return new Account(name, str());
        }

        /** A count of items of at least {@code min} bytes each. */
        int count(int min) throws DecodeException {
            long n = u32();
            if (n > (b.length - pos) / min) {
                throw new DecodeException("truncated");
            }
            return (int) n;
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
                out.accounts = new ArrayList<>();
                for (int n = r.count(8); n > 0; n--) {
                    out.accounts.add(r.account());
                }
            }
            case AUTHENTICATOR_LIST -> {
                out.authenticators = new ArrayList<>();
                for (int n = r.count(25); n > 0; n--) {
                    Authenticator a = new Authenticator();
                    a.type = r.str();
                    a.packageName = r.str();
                    a.label = (int) r.u32();
                    a.icon = (int) r.u32();
                    a.smallIcon = (int) r.u32();
                    a.preferences = (int) r.u32();
                    a.customTokens = r.bool();
                    out.authenticators.add(a);
                }
            }
            case SESSION -> {
                Session s = new Session();
                s.packageName = r.str();
                s.uid = (int) r.u32();
                s.service = r.str();
                s.customTokens = r.bool();
                s.granted = r.bool();
                out.session = s;
            }
            case NUMBER -> out.number = (int) r.u32();
            case PACKAGE_LIST -> {
                out.packages = new ArrayList<>();
                out.numbers = new ArrayList<>();
                for (int n = r.count(8); n > 0; n--) {
                    out.packages.add(r.str());
                    out.numbers.add((int) r.u32());
                }
            }
            case VISIBILITIES -> {
                out.accounts = new ArrayList<>();
                out.numbers = new ArrayList<>();
                for (int n = r.count(12); n > 0; n--) {
                    out.accounts.add(r.account());
                    out.numbers.add((int) r.u32());
                }
            }
            case REMOVED -> {
                out.accounts = new ArrayList<>();
                out.packages = new ArrayList<>();
                for (int n = r.count(12); n > 0; n--) {
                    out.accounts.add(r.account());
                    out.packages.add(r.str());
                }
            }
            case STATE -> out.value = r.bytes();
            case SYNC_ADAPTER_LIST -> {
                out.syncAdapters = new ArrayList<>();
                for (int n = r.count(25); n > 0; n--) {
                    SyncAdapter a = new SyncAdapter();
                    a.packageName = r.str();
                    a.uid = (int) r.u32();
                    a.service = r.str();
                    a.type = r.str();
                    a.authority = r.str();
                    a.userVisible = r.bool();
                    a.supportsUploading = r.bool();
                    a.allowParallel = r.bool();
                    a.alwaysSyncable = r.bool();
                    a.settingsActivity = r.optStr();
                    out.syncAdapters.add(a);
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
