package org.andruna.server;

/** Host test of {@link EarlyListeners}; exits 1 on a failure. */
public final class EarlyListenersTest {
    private static int sFailures;

    private static void check(boolean ok, String what) {
        if (!ok) {
            sFailures++;
            System.out.println("FAIL " + what);
        }
    }

    private static ProcessRun run(String pkg, int pid) {
        return new ProcessRun(new ProcessKey(pkg, pkg), pid);
    }

    public static void main(String[] args) {
        EarlyListeners l = new EarlyListeners(2);
        check(l.take(run("a", 1)).isEmpty(), "nobody listens");

        l.listen("a", 1, 1, true);
        check(l.take(run("a", 2)).isEmpty(), "another process of the app");
        check(!l.take(run("a", 1)).isEmpty(), "one listens");
        check(l.take(run("a", 1)).isEmpty(), "told once");

        // The last one counts.
        l.listen("a", 1, 1, true);
        l.listen("a", 1, 1, false);
        check(l.take(run("a", 1)).isEmpty(), "on, then off");
        l.listen("a", 1, 1, false);
        l.listen("a", 1, 1, true);
        l.listen("a", 1, 1, true);
        check(!l.take(run("a", 1)).isEmpty(), "off, then on twice");

        // The process ended, and its id is another one's.
        l.listen("a", 1, 1, true);
        l.listen("b", 2, 1, true);
        l.ended(1);
        l.ended(9);
        check(l.take(run("a", 1)).isEmpty(), "it ended");
        check(!l.take(run("b", 2)).isEmpty(), "the other one did not");
        l.listen("a", 1, 1, true);
        check(l.take(run("b", 1)).isEmpty(), "of another app");
        check(l.take(run("a", 1)).isEmpty(), "and then it is gone");

        // No more than the bound; one that listens again is the newest.
        l.listen("a", 1, 1, true);
        l.listen("b", 2, 1, true);
        l.listen("a", 1, 1, true);
        l.listen("c", 3, 1, true);
        check(l.take(run("b", 2)).isEmpty(), "the oldest made room");
        check(!l.take(run("a", 1)).isEmpty() && !l.take(run("c", 3)).isEmpty(), "the others are kept");

        // Each window of a process for itself.
        l.listen("a", 1, 1, true);
        l.listen("a", 1, 2, true);
        l.listen("a", 1, 3, true);
        l.listen("a", 1, 1, false);
        l.closed(1, 3);
        l.closed(9, 1);
        check(l.take(run("a", 1)).equals(java.util.Set.of(2)), "one of three windows");
        l.listen("a", 1, 2, true);
        l.closed(1, 2);
        check(l.take(run("a", 1)).isEmpty(), "its only window closed");

        if (sFailures > 0) {
            System.exit(1);
        }
        System.out.println("EarlyListenersTest: ok");
    }
}
