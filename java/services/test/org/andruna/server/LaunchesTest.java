package org.andruna.server;

import java.util.concurrent.CompletableFuture;
import java.util.concurrent.TimeUnit;

/**
 * Host test of {@link Launches}: a process that attaches before the line of
 * its launch was applied gets it, and what is refused. Run by
 * {@code python java/services/build.py --test}; exits 1 on a failure.
 */
public final class LaunchesTest {
    private static final int UID = 10_001;
    private static final int OTHER = 10_002;
    private static final long LONG_MS = 60_000;
    private static int sFailures;

    private static void same(String what, Object got, Object want) {
        if (got == null ? want != null : !got.equals(want)) {
            sFailures++;
            System.out.println("FAIL " + what + ": " + got + " (want " + want + ")");
        }
    }

    public static void main(String[] args) throws Exception {
        Launches<String> l = new Launches<>();
        l.add(1, UID, "a");
        same("known", l.await(1, UID, LONG_MS), "a");
        same("each matches one attach", l.await(1, UID, 20), null);

        // The line comes after the process; another launch does not end the wait.
        CompletableFuture<String> early =
                CompletableFuture.supplyAsync(() -> l.await(3, UID, LONG_MS));
        Thread.sleep(50);
        l.add(2, OTHER, "b");
        Thread.sleep(50);
        same("still waits", early.isDone(), false);
        same("one waiting process per uid", l.await(9, UID, LONG_MS), null);
        l.add(3, UID, "c");
        same("late line", early.get(30, TimeUnit.SECONDS), "c");

        // Another uid's launch is refused at once, and stays its own.
        same("another uid", l.await(2, UID, LONG_MS), null);
        same("kept for its uid", l.await(2, OTHER, LONG_MS), "b");

        l.add(4, UID, "d");
        same("ended before it attached", l.drop(4) != null, true);
        same("attached before it ended", l.drop(3) != null, false);
        same("ended", l.await(4, UID, 20), null);
        l.add(5, UID, "e");
        l.add(6, UID, "f");
        l.dropIf("e"::equals);
        same("removed", l.await(5, UID, 20), null);
        same("not removed", l.await(6, UID, 20), "f");
        if (sFailures > 0) {
            System.exit(1);
        }
        System.out.println("LaunchesTest ok");
    }
}
