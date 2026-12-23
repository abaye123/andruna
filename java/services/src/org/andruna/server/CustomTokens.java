package org.andruna.server;

import java.util.Iterator;
import java.util.LinkedHashMap;
import java.util.Map;

/**
 * The tokens of authenticators that decide per app ({@code customTokens}),
 * until the time their authenticator gave them (ADR 0245). In memory only,
 * as on Android. Plain Java, for the host tests.
 */
final class CustomTokens {
    /** The most characters kept, of everything together. */
    static final int MAX_SIZE = 64 * 1024;

    /** A token kept; it is never in its {@code toString}. */
    static final class Token {
        final String token;
        final long expiresMs;

        Token(String token, long expiresMs) {
            this.token = token;
            this.expiresMs = expiresMs;
        }
    }

    /** The app is its uid: no other install ever has the same one. */
    private static final class Key {
        final AccountWire.Account account;
        final String tokenType;
        final int uid;

        Key(AccountWire.Account account, String tokenType, int uid) {
            this.account = account;
            this.tokenType = tokenType;
            this.uid = uid;
        }

        @Override
        public boolean equals(Object o) {
            return o instanceof Key k && k.uid == uid && k.account.equals(account)
                    && k.tokenType.equals(tokenType);
        }

        @Override
        public int hashCode() {
            return (account.hashCode() * 31 + tokenType.hashCode()) * 31 + uid;
        }
    }

    private final Map<Key, Token> mTokens = new LinkedHashMap<>(16, 0.75f, true);
    private int mSize;

    private static int size(Key k, Token t) {
        return k.account.name.length() + k.account.type.length() + k.tokenType.length()
                + t.token.length();
    }

    synchronized void put(AccountWire.Account account, String tokenType, int uid, String token,
            long expiresMs) {
        Key k = new Key(account, tokenType, uid);
        Token t = new Token(token, expiresMs);
        Token old = mTokens.remove(k);
        if (old != null) {
            mSize -= size(k, old);
        }
        if (size(k, t) > MAX_SIZE) {
            return;
        }
        mTokens.put(k, t);
        mSize += size(k, t);
        // The ones used longest ago go.
        for (Iterator<Map.Entry<Key, Token>> i = mTokens.entrySet().iterator();
                mSize > MAX_SIZE; ) {
            Map.Entry<Key, Token> e = i.next();
            mSize -= size(e.getKey(), e.getValue());
            i.remove();
        }
    }

    /** The token kept for {@code uid} that lasts at {@code nowMs}, or null. */
    synchronized Token get(AccountWire.Account account, String tokenType, int uid, long nowMs) {
        Key k = new Key(account, tokenType, uid);
        Token t = mTokens.get(k);
        if (t != null && t.expiresMs <= nowMs) {
            mTokens.remove(k);
            mSize -= size(k, t);
            return null;
        }
        return t;
    }

    /** Forgets {@code token} of the accounts of {@code type}. */
    synchronized void invalidate(String type, String token) {
        mTokens.entrySet().removeIf(e -> {
            boolean gone = e.getKey().account.type.equals(type)
                    && e.getValue().token.equals(token);
            if (gone) {
                mSize -= size(e.getKey(), e.getValue());
            }
            return gone;
        });
    }

    synchronized void clear() {
        mTokens.clear();
        mSize = 0;
    }
}
