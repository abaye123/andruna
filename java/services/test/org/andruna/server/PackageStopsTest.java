package org.andruna.server;

import java.util.List;

/**
 * Host test of {@link PackageStops}: what is from before a stop and what is
 * not. Run by {@code python java/services/build.py --test}; exits 1 on a
 * failure.
 */
public final class PackageStopsTest {
    private static int sFailures;

    private static void same(String what, Object got, Object want) {
        if (!want.equals(got)) {
            sFailures++;
            System.out.println("FAIL " + what + ": " + got + " (want " + want + ")");
        }
    }

    public static void main(String[] args) {
        PackageStops s = new PackageStops();
        // A system server that starts late knows of no request before it.
        s.known(7);
        long first = s.now();
        same("the count goes on", first, 7L);
        same("never stopped", s.since("a", first), false);

        s.stopped("a", 8, true, List.of(10, 11));
        same("from before the stop", s.since("a", first), true);
        same("another package", s.since("b", first), false);
        long second = s.now();
        same("from after it", s.since("a", second), false);
        same("its processes", s.fromStopped(10) && s.fromStopped(11), true);
        same("not another one", s.fromStopped(12), false);

        // Another package's stop makes no request of this one old.
        s.stopped("b", 9, true, List.of(12));
        same("after b's", s.since("a", second), false);
        same("b", s.since("b", second), true);
        // Twice, and with nothing running.
        s.stopped("a", 10, true, List.of());
        same("the second stop", s.since("a", second), true);
        same("still", s.fromStopped(10), true);

        // A permission taken away stops the app, and its jobs go on.
        PackageStops p = new PackageStops();
        p.stopped("a", 1, false, List.of());
        same("a stop", p.since("a", 0), true);
        same("its jobs stay", p.jobsEndedSince("a", 0), false);
        p.stopped("a", 2, true, List.of());
        same("its jobs end", p.jobsEndedSince("a", 1), true);
        same("jobs asked for after it", p.jobsEndedSince("a", 2), false);
        p.stopped("a", 3, false, List.of());
        same("they ended before", p.jobsEndedSince("a", 1), true);
        same("not by the third", p.jobsEndedSince("a", 2), false);

        // Windows gives the id again.
        s.attached(10);
        same("a new process", s.fromStopped(10), false);
        same("the other one", s.fromStopped(11), true);
        for (int i = 0; i < PackageStops.MAX_PIDS; i++) {
            s.stopped("c", 11 + i, true, List.of(1000 + i));
        }
        same("bounded", s.fromStopped(11), false);
        same("the newest", s.fromStopped(1000), true);

        if (sFailures > 0) {
            System.exit(1);
        }
        System.out.println("PackageStopsTest ok");
    }
}
