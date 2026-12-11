package org.andruna.server;

import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.function.IntPredicate;

/** {@link ProviderConnections}: which processes the clients of providers hold. */
public final class ProviderConnectionsTest {
    private static void check(boolean ok, String what) {
        if (!ok) {
            throw new AssertionError(what);
        }
    }

    /** The processes 1 to 5; those that {@code working} names run a service. */
    private static Map<Integer, ProcessRanking.Facts> facts(ProviderConnections c,
            IntPredicate working) {
        Map<Integer, ProcessRanking.Facts> facts = new HashMap<>();
        for (int pid = 1; pid <= 5; pid++) {
            ProcessRanking.Facts f = new ProcessRanking.Facts();
            f.service = working.test(pid);
            facts.put(pid, f);
        }
        c.addFacts(facts);
        return facts;
    }

    /** Whether {@code host} is needed while those of {@code working} have work. */
    private static boolean held(ProviderConnections c, int host, IntPredicate working) {
        return !ProcessRanking.cached(ProcessRanking.states(facts(c, working)).get(host));
    }

    /**
     * The limits of kept processes and the uses of providers together: a
     * process whose provider a working app uses is neither counted as kept
     * nor ended, whatever its age and however low memory is; it is kept,
     * from then on, once the app releases it or is idle itself.
     */
    private static void limits() {
        ProviderConnections c = new ProviderConnections();
        Object t = c.acquire(2, 1, new Object(), true, Object::new);
        ProcessRanking r = new ProcessRanking();
        long now = 0;
        // 3 to 5 are kept; 1 would be the oldest of them without its client.
        check(r.update(facts(c, p -> p == 2), now).isEmpty(), "nobody ends");
        check(r.state(1) == ProcessRanking.SERVICE, "as important as a service's client");
        check(r.lru(1) == 0, "not a kept process");
        now += ProcessRanking.MAX_CACHED_MS;
        List<ProcessRanking.End> ends = r.update(facts(c, p -> p == 2), now);
        check(ends.size() == 3 && ends.stream().noneMatch(e -> e.pid <= 2),
                "only those nobody uses are too old: " + ends);
        check(c.ref(2, t, -1, 0), "released");
        check(r.update(facts(c, p -> p == 2), now).isEmpty(), "kept, not ended at once");
        check(ProcessRanking.cached(r.state(1)), "kept once released");
        r.setLowMemory(true, now);
        now += ProcessRanking.LOW_MEMORY_STEP_MS;
        ends = r.update(facts(c, p -> p == 2), now);
        check(ends.size() == 1 && ends.get(0).pid == 1, "ended for memory first: " + ends);

        // A client that is only kept itself holds nobody.
        c.acquire(2, 1, new Object(), true, Object::new);
        check(!held(c, 1, p -> false), "an idle client");
    }

    public static void main(String[] args) {
        ProviderConnections c = new ProviderConnections();
        Object files = new Object();
        Object other = new Object();
        check(!held(c, 1, p -> p == 2), "nobody uses it");

        // 2 uses the provider of 1 twice, through one connection.
        Object t = c.acquire(2, 1, files, true, Object::new);
        check(c.acquire(2, 1, files, false, Object::new) == t, "one connection");
        check(c.acquire(3, 1, files, false, Object::new) != t, "each process its own");
        check(held(c, 1, p -> p == 2) && !held(c, 1, p -> false), "held by a working client");
        check(c.ref(2, t, -1, 1), "stable to unstable");
        check(c.ref(2, t, 0, -1) && held(c, 1, p -> p == 2), "one left");
        check(!c.ref(3, t, 0, -1), "another process's connection");
        check(c.ref(0, t, 0, -1) && !held(c, 1, p -> p == 2), "released with a one-way call");
        check(!c.ref(2, t, 0, -1), "no use any more");
        check(c.acquire(2, 1, files, true, Object::new) != t, "a new connection");

        // 1 uses a provider of 4: 2 holds 4 through it.
        c.acquire(1, 4, other, true, Object::new);
        check(held(c, 4, p -> p == 2), "through another process");
        // 4 uses 1 in turn: idle ones do not hold each other.
        c.acquire(4, 1, files, true, Object::new);
        check(!held(c, 4, p -> false) && !held(c, 1, p -> false), "a circle holds nobody");

        c.processDied(2);
        check(!held(c, 1, p -> p == 2), "the client ended");
        c.processDied(1);
        check(!held(c, 4, p -> p != 4) && !held(c, 1, p -> p != 1), "the provider's process ended");
        limits();
        System.out.println("ProviderConnectionsTest: ok");
    }
}
