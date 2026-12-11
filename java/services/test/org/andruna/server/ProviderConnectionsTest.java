package org.andruna.server;

/** {@link ProviderConnections}: which processes the clients of providers hold. */
public final class ProviderConnectionsTest {
    private static void check(boolean ok, String what) {
        if (!ok) {
            throw new AssertionError(what);
        }
    }

    public static void main(String[] args) {
        ProviderConnections c = new ProviderConnections();
        Object files = new Object();
        Object other = new Object();
        check(!c.inUse(1, p -> true), "nobody uses it");

        // 2 uses the provider of 1 twice, through one connection.
        Object t = c.acquire(2, 1, files, true, Object::new);
        check(c.acquire(2, 1, files, false, Object::new) == t, "one connection");
        check(c.acquire(3, 1, files, false, Object::new) != t, "each process its own");
        check(c.inUse(1, p -> p == 2) && !c.inUse(1, p -> false), "held by a working client");
        check(c.ref(2, t, -1, 1), "stable to unstable");
        check(c.ref(2, t, 0, -1) && c.inUse(1, p -> p == 2), "one left");
        check(!c.ref(3, t, 0, -1), "another process's connection");
        check(c.ref(0, t, 0, -1) && !c.inUse(1, p -> p == 2), "released with a one-way call");
        check(!c.ref(2, t, 0, -1), "no use any more");
        check(c.acquire(2, 1, files, true, Object::new) != t, "a new connection");

        // 1 uses a provider of 4: 2 holds 4 through it.
        c.acquire(1, 4, other, true, Object::new);
        check(c.inUse(4, p -> p == 2), "through another process");
        // 4 uses 1 in turn: idle ones do not hold each other.
        c.acquire(4, 1, files, true, Object::new);
        check(!c.inUse(4, p -> false) && !c.inUse(1, p -> p == 1), "a circle holds nobody");

        c.processDied(2);
        check(!c.inUse(1, p -> p == 2), "the client ended");
        c.processDied(1);
        check(!c.inUse(4, p -> true) && !c.inUse(1, p -> true), "the provider's process ended");
        System.out.println("ProviderConnectionsTest: ok");
    }
}
