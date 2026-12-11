package org.andruna.server;

import java.util.ArrayList;
import java.util.HashSet;
import java.util.List;
import java.util.Set;
import java.util.function.IntPredicate;

/**
 * Which processes use which content providers, as the app processes count
 * it (Android's ContentProviderConnection): a process whose provider is in
 * use has work, also when no service or broadcast runs in it.
 *
 * <p>Plain Java, so the host tests run it. The caller gives the object that
 * stands for a connection (a Binder the client process names it by).
 */
final class ProviderConnections {
    /** One client process's use of one provider. */
    static final class Use {
        final int client;
        final int host;
        final Object provider;
        final Object token;
        private int stable;
        private int unstable;
        private boolean dead;

        private Use(int client, int host, Object provider, Object token) {
            this.client = client;
            this.host = host;
            this.provider = provider;
            this.token = token;
        }
    }

    private final List<Use> mUses = new ArrayList<>();

    /**
     * The process {@code client} got {@code provider} of the process
     * {@code host}: one use more, of the same token while it has one.
     */
    synchronized Object acquire(int client, int host, Object provider, boolean stable,
            java.util.function.Supplier<Object> token) {
        Use u = null;
        for (Use x : mUses) {
            if (x.client == client && x.host == host && x.provider == provider) {
                u = x;
            }
        }
        if (u == null) {
            u = new Use(client, host, provider, token.get());
            mUses.add(u);
        }
        if (stable) {
            u.stable++;
        } else {
            u.unstable++;
        }
        return u.token;
    }

    /**
     * {@code client} changes how often it uses {@code token}'s provider;
     * false when that is no use of it any more (the provider's process
     * ended). 0 is a client that is not known: a one-way call does not tell
     * it, and only the client has the token.
     */
    synchronized boolean ref(int client, Object token, int stable, int unstable) {
        for (Use u : mUses) {
            if (u.token == token && (client == 0 || u.client == client)) {
                u.stable = Math.max(0, u.stable + stable);
                u.unstable = Math.max(0, u.unstable + unstable);
                if (u.stable + u.unstable == 0) {
                    mUses.remove(u);
                }
                return true;
            }
        }
        return false;
    }

    /** The process ended: what it used, and who used it. */
    synchronized void processDied(int pid) {
        mUses.removeIf(u -> u.client == pid || u.host == pid);
    }

    /**
     * Whether a process that has work of its own ({@code working}) uses a
     * provider of {@code host}, itself or through the provider of another
     * process. Two idle processes that use each other hold neither.
     */
    boolean inUse(int host, IntPredicate working) {
        List<Use> uses;
        synchronized (this) {
            uses = new ArrayList<>(mUses);
        }
        Set<Integer> seen = new HashSet<>();
        seen.add(host);
        List<Integer> next = new ArrayList<>(seen);
        while (!next.isEmpty()) {
            int h = next.remove(next.size() - 1);
            for (Use u : uses) {
                if (u.host == h && seen.add(u.client)) {
                    if (working.test(u.client)) {
                        return true;
                    }
                    next.add(u.client);
                }
            }
        }
        return false;
    }
}
