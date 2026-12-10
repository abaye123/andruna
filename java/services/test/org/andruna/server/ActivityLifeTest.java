package org.andruna.server;

import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.CountDownLatch;

/**
 * Host test of {@link ActivityLife}: nothing but the launch and the
 * destruction reaches an activity the app does not have, also when the
 * activity reports that it resumed after it finished, and when threads
 * race. Run by {@code python java/services/build.py --test}; exits 1 on a
 * failure.
 */
public final class ActivityLifeTest {
    private static int sFailures;

    private static void check(boolean ok, String what) {
        if (!ok) {
            sFailures++;
            System.out.println("FAIL " + what);
        }
    }

    public static void main(String[] args) throws Exception {
        List<String> sent = new ArrayList<>();
        ActivityLife a = new ActivityLife();
        check(!a.send(() -> sent.add("early")), "nothing before the launch");
        a.launch(() -> sent.add("launch"));
        check(a.send(() -> sent.add("relaunch")), "after the launch");
        check(a.report("paused") && a.state().equals("paused"), "reports are kept");

        // finish() in onCreate: the launch's resume still reports.
        a.finish(() -> sent.add("destroy"));
        check(!a.report(ActivityLife.RESUMED), "a late resume is not a resume");
        check(a.state().equals(ActivityLife.FINISHING) && !a.alive(), "still finishing");
        check(!a.send(() -> sent.add("late")), "nothing after the destruction was sent");
        a.destroyed();
        check(!a.report(ActivityLife.RESUMED), "destroyed is final");
        a.finish(() -> { });
        check(a.state().equals(ActivityLife.DESTROYED), "also when finished again");
        check(!a.send(() -> sent.add("gone")), "nothing for a destroyed activity");
        check(sent.equals(List.of("launch", "relaunch", "destroy")), "sent: " + sent);

        // Finished before the launch went out: nothing is ever sent.
        ActivityLife never = new ActivityLife();
        List<String> none = new ArrayList<>();
        check(!never.finish(() -> none.add("destroy")), "the app does not have it");
        check(!never.launch(() -> none.add("launch")) && !never.launched(), "no launch either");
        check(none.isEmpty() && !never.alive(), "nothing was sent: " + none);

        // A failed launch leaves an activity nothing can be sent to.
        ActivityLife failed = new ActivityLife();
        boolean threw = false;
        try {
            failed.launch(() -> {
                throw new java.io.IOException("the process is gone");
            });
        } catch (java.io.IOException e) {
            threw = true;
        }
        check(threw && !failed.send(() -> { }), "a failed launch");

        // Configuration changes racing with the finish.
        for (int i = 0; i < 2000; i++) {
            ActivityLife r = new ActivityLife();
            List<String> order = new ArrayList<>();
            r.launch(() -> order.add("launch"));
            CountDownLatch go = new CountDownLatch(1);
            Thread t = new Thread(() -> {
                try {
                    go.await();
                } catch (InterruptedException e) {
                    return;
                }
                for (int k = 0; k < 5; k++) {
                    r.send(() -> order.add("relaunch"));
                    r.report(ActivityLife.RESUMED);
                }
            });
            t.start();
            go.countDown();
            r.finish(() -> order.add("destroy"));
            t.join();
            if (!order.get(order.size() - 1).equals("destroy")) {
                check(false, "round " + i + ": " + order);
                break;
            }
        }

        if (sFailures > 0) {
            System.exit(1);
        }
        System.out.println("ActivityLifeTest: ok");
    }
}
