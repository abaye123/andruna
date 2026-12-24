package org.andruna.server;

import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.CountDownLatch;

import org.andruna.server.ActivityLife.State;

/**
 * Host test of {@link ActivityLife}: nothing but the launch and the
 * destruction reaches an activity the app does not have, also when the
 * activity reports that it resumed after it finished, when reports come
 * late or twice, and when threads race. Run by
 * {@code python java/services/build.py --test}; exits 1 on a failure.
 */
public final class ActivityLifeTest {
    private static int sFailures;

    private static void check(boolean ok, String what) {
        if (!ok) {
            sFailures++;
            System.out.println("FAIL " + what);
        }
    }

    private static final long NEVER = ActivityLife.NEVER;

    private static ActivityLife resumed(List<String> sent) {
        ActivityLife a = new ActivityLife();
        a.launch(true, () -> sent.add("launch"));
        a.report(State.RESUMED, 1);
        return a;
    }

    public static void main(String[] args) throws Exception {
        List<String> sent = new ArrayList<>();
        ActivityLife a = new ActivityLife();
        check(!a.move(State.PAUSED, NEVER, () -> sent.add("early")), "nothing before the launch");
        check(a.fresh() && a.launch(true, () -> sent.add("launch")), "the launch");
        check(!a.fresh() && a.launched() && !a.settled() && a.resumes(), "it is under way");
        check(!a.move(State.PAUSED, NEVER, () -> sent.add("early")), "one transition at a time");
        check(!a.report(State.PAUSED, 5), "a report of another state ends nothing");
        check(a.report(State.RESUMED, 10) && a.state() == State.RESUMED && a.resumedAt() == 10,
                "the launch ends resumed");
        check(!a.report(State.RESUMED, 20) && a.resumedAt() == 10, "a second report is nothing");
        a.idle();
        check(a.wasIdle(), "idle after it resumed");
        check(a.move(State.PAUSED, 100, () -> sent.add("pause")) && !a.wasIdle()
                && a.deadline() == 100, "pausing");
        check(!a.expire(99) && a.state() == State.PAUSING, "still in time");
        check(a.expire(100) && a.state() == State.PAUSED && a.deadline() == NEVER,
                "the time limit counts as the report");
        check(!a.report(State.PAUSED, 120), "the late report is nothing");
        check(a.move(State.STOPPED, NEVER, () -> sent.add("stop"))
                && a.report(State.STOPPED, 130), "stopped");
        a.started();
        check(a.state() == State.PAUSED, "visible again without a resume");

        // finish() in onCreate: the launch's resume still reports.
        List<String> early = new ArrayList<>();
        ActivityLife b = new ActivityLife();
        b.launch(true, () -> early.add("launch"));
        check(b.finish() && !b.finish(), "finishes once");
        check(b.destroy(NEVER, () -> early.add("destroy")), "destroyed while it is created");
        check(!b.report(State.RESUMED, 1), "a late resume is not a resume");
        check(b.state() == State.FINISHING && !b.alive(), "still finishing");
        check(!b.expire(NEVER), "a destruction does not end by itself");
        check(!b.move(State.PAUSED, NEVER, () -> early.add("late"))
                && !b.destroy(NEVER, () -> early.add("again")),
                "nothing after the destruction was sent");
        b.destroyed();
        check(b.state() == State.DESTROYED && !b.report(State.RESUMED, 2), "destroyed is final");
        check(!b.finish() && b.state() == State.DESTROYED, "also when finished again");
        check(!b.launch(true, () -> early.add("gone")), "nothing for a destroyed activity");
        check(early.equals(List.of("launch", "destroy")), "sent: " + early);

        // Destroyed without finishing: a new instance can be launched.
        List<String> again = new ArrayList<>();
        ActivityLife released = resumed(again);
        released.destroy(NEVER, () -> again.add("destroy"));
        released.destroyed();
        check(released.alive() && released.state() == State.INITIALIZING && !released.fresh()
                && released.launch(false, () -> again.add("launch")), "launched again");
        check(released.report(State.PAUSED, 1), "and paused");

        // A relaunch: the reports of the old instance do not end it.
        ActivityLife re = resumed(new ArrayList<>());
        re.relaunching(true);
        check(!re.settled() && !re.report(State.RESUMED, 5), "before activityRelaunched");
        re.relaunched();
        check(re.report(State.RESUMED, 6) && re.settled(), "the new instance resumed");

        // Finished before the launch went out: nothing is ever sent.
        ActivityLife never = new ActivityLife();
        List<String> none = new ArrayList<>();
        never.finish();
        check(!never.destroy(NEVER, () -> none.add("destroy")), "the app does not have it");
        check(!never.launch(true, () -> none.add("launch")) && !never.launched(),
                "no launch either");
        check(none.isEmpty() && !never.alive(), "nothing was sent: " + none);

        // The process is gone: a launch that fails leaves an activity
        // nothing can be sent to.
        ActivityLife failed = new ActivityLife();
        check(!failed.launch(true, () -> false) && !failed.launched()
                && !failed.move(State.PAUSED, NEVER, () -> true), "a failed launch");

        // Transitions racing with the destruction.
        for (int i = 0; i < 2000; i++) {
            List<String> order = new ArrayList<>();
            ActivityLife r = resumed(order);
            CountDownLatch go = new CountDownLatch(1);
            Thread t = new Thread(() -> {
                try {
                    go.await();
                } catch (InterruptedException e) {
                    return;
                }
                for (int k = 0; k < 5; k++) {
                    r.move(State.PAUSED, NEVER, () -> order.add("pause"));
                    r.report(State.PAUSED, 1);
                }
            });
            t.start();
            go.countDown();
            r.finish();
            r.destroy(NEVER, () -> order.add("destroy"));
            t.join();
            if (!order.get(order.size() - 1).equals("destroy")) {
                check(false, "round " + i + ": " + order);
                break;
            }
        }

        startAgain();
        if (sFailures > 0) {
            System.exit(1);
        }
        System.out.println("ActivityLifeTest: ok");
    }

    /** Its process ends while it is started. */
    private static void startAgain() {
        List<String> sent = new ArrayList<>();
        ActivityLife a = new ActivityLife();
        check(a.startAgain() && a.fresh(), "it waited for its launch");
        check(a.launch(true, () -> sent.add("one")) && a.startAgain(), "launched, no answer");
        check(a.fresh() && a.launch(true, () -> sent.add("two")), "a launch in the next process");
        check(sent.equals(List.of("one", "two")), "sent " + sent);

        ActivityLife ran = new ActivityLife();
        ran.launch(true, () -> true);
        ran.report(State.RESUMED, 1);
        check(!ran.startAgain(), "it was there: gone with its process");

        ActivityLife finished = new ActivityLife();
        finished.launch(true, () -> true);
        finished.finish();
        check(!finished.startAgain(), "it finishes");

        // Of a process, whichever of its activities it was.
        ActivityLife.Losses<String> l = new ActivityLife.Losses<>();
        check(l.again("p", 0) && l.again("p", 10), "two processes ended");
        check(!l.again("p", 20) && !l.again("p", 30), "the third one is the last");
        check(l.again("q", 20), "another process");
        check(l.again("p", 30 + ActivityLife.AGAIN_MS), "a minute later");
        for (int i = 0; i < 5; i++) {
            check(l.again("r", i), "one that comes up each time " + i);
            l.resumed("r");
        }
        check(!ActivityLife.startsAgain("crash") && !ActivityLife.startsAgain("crash-native")
                && !ActivityLife.startsAgain("killed") && !ActivityLife.startsAgain("stopped")
                && !ActivityLife.startsAgain("window-closed"), "not its own end");
        check(ActivityLife.startsAgain("exit") && ActivityLife.startsAgain("signal"), "its own");
    }
}
