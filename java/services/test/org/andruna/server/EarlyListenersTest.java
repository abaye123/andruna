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
        check(!l.take(run("a", 1)), "nobody listens");

        l.listen("a", 1, true);
        check(!l.take(run("a", 2)), "another process of the app");
        check(l.take(run("a", 1)), "one listens");
        check(!l.take(run("a", 1)), "told once");

        // The last one counts.
        l.listen("a", 1, true);
        l.listen("a", 1, false);
        check(!l.take(run("a", 1)), "on, then off");
        l.listen("a", 1, false);
        l.listen("a", 1, true);
        l.listen("a", 1, true);
        check(l.take(run("a", 1)), "off, then on twice");

        // The process ended, and its id is another one's.
        l.listen("a", 1, true);
        l.listen("b", 2, true);
        l.ended(1);
        l.ended(9);
        check(!l.take(run("a", 1)), "it ended");
        check(l.take(run("b", 2)), "the other one did not");
        l.listen("a", 1, true);
        check(!l.take(run("b", 1)), "of another app");
        check(!l.take(run("a", 1)), "and then it is gone");

        // No more than the bound; one that listens again is the newest.
        l.listen("a", 1, true);
        l.listen("b", 2, true);
        l.listen("a", 1, true);
        l.listen("c", 3, true);
        check(!l.take(run("b", 2)), "the oldest made room");
        check(l.take(run("a", 1)) && l.take(run("c", 3)), "the others are kept");

        if (sFailures > 0) {
            System.exit(1);
        }
        System.out.println("EarlyListenersTest: ok");
    }
}
