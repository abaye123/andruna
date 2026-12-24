package org.andruna.server;

import java.util.Set;

/** Host test of ServiceStops: a process stays until its services are destroyed. */
public final class ServiceStopsTest {
    private static void check(boolean ok, String what) {
        if (!ok) {
            throw new AssertionError(what);
        }
    }

    public static void main(String[] args) {
        ServiceStops s = new ServiceStops();
        Object a = new Object();
        Object b = new Object();
        Object c = new Object();
        check(s.pids(0).isEmpty(), "nothing stops");
        s.begin(a, 1, 10_001, 0);
        s.begin(b, 1, 10_001, 5);
        s.begin(c, 2, 10_002, 5);
        check(s.pids(10).equals(Set.of(1, 2)), "both processes");
        check(!s.done(a, 10_002), "another app says nothing about it");
        check(s.done(a, 10_001), "destroyed");
        check(!s.done(a, 10_001), "once");
        check(s.pids(10).equals(Set.of(1, 2)), "its other service still stops");
        check(s.done(b, 10_001), "the other one");
        check(s.pids(10).equals(Set.of(2)), "nothing left in the first process");
        s.ended(2);
        check(s.pids(10).isEmpty(), "the process ended");
        // One that never answers holds its process for a while only.
        s.begin(a, 3, 10_003, 100);
        check(s.pids(99 + ServiceStops.LIMIT_MS).equals(Set.of(3)), "within the limit");
        check(s.pids(100 + ServiceStops.LIMIT_MS).isEmpty(), "after it");
        System.out.println("ServiceStopsTest: ok");
    }
}
