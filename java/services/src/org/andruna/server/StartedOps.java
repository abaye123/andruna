package org.andruna.server;

import java.util.ArrayList;
import java.util.HashMap;
import java.util.Iterator;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import java.util.TreeSet;
import java.util.function.IntPredicate;

/**
 * The app ops that are in progress ({@code AppOpsManager.startOp} without
 * its {@code finishOp} yet), as Android's AttributedOp keeps them: for each
 * client token the op, uid, package and attribution tag it was started for,
 * with the number of starts. Needs no framework: the tokens are the
 * clients' binders, whose death {@link AppOpsService} reports.
 *
 * <p>An entry also belongs to the uid that started it. Android goes by the
 * token alone, but apps see each other's tokens (every attribution source
 * carries one), and an app must not end what another process started for
 * it: the location indicator follows these entries (ADR 0145).
 *
 * @param <T> the type of the client tokens, compared by identity
 */
final class StartedOps<T> {
    /** What was started, for whom, and by whom. */
    static final class Key<T> {
        final int starterUid;
        final T token;
        final int op;
        final int uid;
        final String packageName;
        final String tag;

        Key(int starterUid, T token, int op, int uid, String packageName, String tag) {
            this.starterUid = starterUid;
            this.token = Objects.requireNonNull(token, "token");
            this.op = op;
            this.uid = uid;
            this.packageName = Objects.requireNonNull(packageName, "packageName");
            this.tag = tag;
        }

        boolean isFor(int op, int uid, String packageName) {
            return this.op == op && this.uid == uid && this.packageName.equals(packageName);
        }

        @Override
        public boolean equals(Object o) {
            return o instanceof Key<?> k && k.token == token && k.starterUid == starterUid
                    && isFor(k.op, k.uid, k.packageName) && Objects.equals(k.tag, tag);
        }

        @Override
        public int hashCode() {
            return Objects.hash(System.identityHashCode(token), op, uid, packageName, tag);
        }
    }

    /** The app that starts an op as the proxy of the one it is started for. */
    static final class Proxy {
        final int uid;
        final String packageName;
        final String tag;

        Proxy(int uid, String packageName, String tag) {
            this.uid = uid;
            this.packageName = packageName;
            this.tag = tag;
        }

        @Override
        public boolean equals(Object o) {
            return o instanceof Proxy p && p.uid == uid
                    && Objects.equals(p.packageName, packageName) && Objects.equals(p.tag, tag);
        }

        @Override
        public int hashCode() {
            return Objects.hash(uid, packageName, tag);
        }
    }

    private static final class Started {
        /** The starter may start ops for other uids. */
        final boolean trusted;
        final Proxy proxy;
        int count = 1;

        Started(boolean trusted, Proxy proxy) {
            this.trusted = trusted;
            this.proxy = proxy;
        }
    }

    private final Map<Key<T>, Started> mStarted = new HashMap<>();

    /** One more start; as on Android the first one says who the proxy is. */
    synchronized void start(Key<T> key, boolean trusted, Proxy proxy) {
        Started s = mStarted.get(key);
        if (s != null) {
            s.count++;
        } else {
            mStarted.put(key, new Started(trusted, proxy));
        }
    }

    /** One start less; false when the op was not started. */
    synchronized boolean finish(Key<T> key) {
        Started s = mStarted.get(key);
        if (s == null) {
            return false;
        }
        if (--s.count == 0) {
            mStarted.remove(key);
        }
        return true;
    }

    /** Whether anything started with {@code token} is in progress. */
    synchronized boolean uses(T token) {
        for (Key<T> k : mStarted.keySet()) {
            if (k.token == token) {
                return true;
            }
        }
        return false;
    }

    /**
     * The process of {@code token} died: what it started ends, however often
     * it was started. Returns how many ops ended.
     */
    synchronized int clientDied(T token) {
        int before = mStarted.size();
        mStarted.keySet().removeIf(k -> k.token == token);
        return before - mStarted.size();
    }

    /** What was started for a package ends; returns the tokens of each op. */
    synchronized List<T> forgetPackage(String packageName) {
        List<T> tokens = new ArrayList<>();
        for (Iterator<Key<T>> it = mStarted.keySet().iterator(); it.hasNext(); ) {
            Key<T> k = it.next();
            if (k.packageName.equals(packageName)) {
                tokens.add(k.token);
                it.remove();
            }
        }
        return tokens;
    }

    /** Whether {@code op} is in progress for the package. */
    synchronized boolean active(int op, int uid, String packageName) {
        for (Key<T> k : mStarted.keySet()) {
            if (k.isFor(op, uid, packageName)) {
                return true;
            }
        }
        return false;
    }

    /** Whether {@code proxy} has {@code op} in progress for the package. */
    synchronized boolean proxying(int op, Proxy proxy, int uid, String packageName) {
        for (Map.Entry<Key<T>, Started> e : mStarted.entrySet()) {
            if (e.getKey().isFor(op, uid, packageName) && proxy.equals(e.getValue().proxy)) {
                return true;
            }
        }
        return false;
    }

    /**
     * The packages for which another uid, one that may do so, has one of
     * {@code ops} in progress. What an app starts for itself, and what an
     * app without that right starts for another one as its proxy, is not
     * among them.
     */
    synchronized TreeSet<String> servedByOthers(IntPredicate ops) {
        TreeSet<String> out = new TreeSet<>();
        for (Map.Entry<Key<T>, Started> e : mStarted.entrySet()) {
            Key<T> k = e.getKey();
            if (e.getValue().trusted && k.starterUid != k.uid && ops.test(k.op)) {
                out.add(k.packageName);
            }
        }
        return out;
    }
}
