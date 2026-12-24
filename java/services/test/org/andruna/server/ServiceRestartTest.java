package org.andruna.server;

import java.util.ArrayList;
import java.util.List;
import java.util.Objects;

/**
 * Host test of {@link ServiceRestart}: what onStartCommand returned, the
 * clients and the reason of the process's end decide whether a service
 * comes back, when, and with which starts. Run by
 * {@code python java/services/build.py --test}; exits 1 on a failure.
 */
public final class ServiceRestartTest {
    private static int sFailures;

    private static void same(Object got, Object want, String what) {
        if (!Objects.equals(got, want)) {
            sFailures++;
            System.out.println("FAIL " + what + ": " + got + ", not " + want);
        }
    }

    /** The delivered starts as "intent id flags". */
    private static List<String> deliver(ServiceRestart<String> s) {
        List<String> out = new ArrayList<>();
        for (ServiceRestart.Start<String> x : s.deliver()) {
            out.add(x.intent + " " + x.id + " " + x.flags());
        }
        return out;
    }

    private static long end(ServiceRestart<String> s, ServiceRestart.Cause c, boolean bound,
            long now) {
        return s.died(c, bound, now);
    }

    public static void main(String[] args) {
        sticky();
        notSticky();
        redelivered();
        neverReported();
        bound();
        causes();
        delays();
        stops();
        if (sFailures > 0) {
            System.out.println(sFailures + " failures");
            System.exit(1);
        }
        System.out.println("ServiceRestartTest ok");
    }

    private static final ServiceRestart.Cause ENDED = ServiceRestart.Cause.ENDED;
    private static final long NEVER = ServiceRestart.NEVER;
    private static final long FIRST = ServiceRestart.FIRST_DELAY_MS;

    private static ServiceRestart<String> started(int result) {
        ServiceRestart<String> s = new ServiceRestart<>();
        s.start("a");
        same(deliver(s), List.of("a 1 0"), "the first start");
        s.done(1, result);
        return s;
    }

    private static void sticky() {
        ServiceRestart<String> s = started(ServiceRestart.START_STICKY);
        same(end(s, ENDED, false, 0), FIRST, "sticky comes back");
        same(deliver(s), List.of("null 2 0"), "with a start without an intent");
        same(deliver(s), List.of(), "once");
        s.restarted(FIRST);
        s.done(2, ServiceRestart.START_STICKY);
        s.start("b");
        same(deliver(s), List.of("b 3 0"), "later starts are ordinary");

        s = started(ServiceRestart.START_STICKY);
        end(s, ENDED, false, 0);
        s.start("b");
        same(deliver(s), List.of("b 2 0"), "a start that came meanwhile instead of none");

        s = started(ServiceRestart.START_STICKY_COMPATIBILITY);
        same(end(s, ENDED, false, 0), FIRST, "the compatible value comes back too");
        same(deliver(s), List.of(), "without a start");
    }

    private static void notSticky() {
        ServiceRestart<String> s = started(ServiceRestart.START_NOT_STICKY);
        same(end(s, ENDED, false, 0), NEVER, "not sticky stays away");
        same(s.started(), false, "and is stopped");
        s = started(ServiceRestart.START_NOT_STICKY);
        s.start("b");
        deliver(s);
        same(end(s, ENDED, false, 0), FIRST, "a start it had not done with");
        same(deliver(s), List.of("b 2 2"), "delivered again, as a retry");
    }

    private static void redelivered() {
        ServiceRestart<String> s = started(ServiceRestart.START_REDELIVER_INTENT);
        same(end(s, ENDED, false, 0), FIRST, "comes back");
        same(deliver(s), List.of("a 1 1"), "with its intent, marked as given again");
        s.done(1, ServiceRestart.START_REDELIVER_INTENT);
        same(s.stopSelf(1), true, "done with it");
        same(end(s, ENDED, false, 0), NEVER, "then nothing is left");
        s = started(ServiceRestart.START_REDELIVER_INTENT);
        for (int i = 1; i < 6; i++) {
            same(end(s, ENDED, false, 0) != NEVER, true, "again " + i);
            deliver(s);
            s.done(1, ServiceRestart.START_REDELIVER_INTENT);
        }
        same(end(s, ENDED, false, 0), NEVER, "not for ever");
    }

    private static void neverReported() {
        // It ends the process each time before onStartCommand returns.
        ServiceRestart<String> s = new ServiceRestart<>();
        s.start("a");
        same(deliver(s), List.of("a 1 0"), "first");
        same(end(s, ENDED, false, 0), FIRST, "second try");
        same(deliver(s), List.of("a 1 2"), "a retry");
        same(end(s, ENDED, false, 0), 2 * FIRST, "third try");
        deliver(s);
        same(end(s, ENDED, false, 0), NEVER, "given up");
    }

    private static void bound() {
        ServiceRestart<String> s = new ServiceRestart<>();
        same(end(s, ENDED, true, 0), FIRST, "a client brings it back");
        same(deliver(s), List.of(), "without a start");
        same(end(s, ENDED, false, 0), NEVER, "nobody does");
        s = started(ServiceRestart.START_NOT_STICKY);
        same(end(s, ENDED, true, 0), FIRST, "for the client alone");
        same(s.started(), false, "no longer started");
        same(deliver(s), List.of(), "no start");
    }

    private static void causes() {
        String[][] words = {{"crash", "CRASHED"}, {"crash-native", "CRASHED"}, {"exit", "ENDED"},
                {"signal", "ENDED"}, {"killed", "ENDED"}, {"replaced", "ENDED"},
                {"window-closed", "CLOSED"}, {"stopped", "STOPPED"}, {"data-cleared", "STOPPED"},
                {"requested", "STOPPED"}, {"start-failed", "STOPPED"}, {"shutdown", "STOPPED"}};
        for (String[] w : words) {
            same(ServiceRestart.Cause.of(w[0]).name(), w[1], w[0]);
        }
        for (String word : new String[] {"stopped", "data-cleared"}) {
            same(ServiceRestart.jobsGoOn(word), false, "jobs after " + word);
        }
        for (String word : new String[] {"permission-revoked", "microphone-blocked",
                "requested", "replaced", "window-closed", "crash", "killed", "shutdown"}) {
            same(ServiceRestart.jobsGoOn(word), true, "jobs after " + word);
        }
        same(end(started(ServiceRestart.START_STICKY), ServiceRestart.Cause.CLOSED, false, 0),
                NEVER, "the user closed the app");
        ServiceRestart<String> s = started(ServiceRestart.START_STICKY);
        same(end(s, ServiceRestart.Cause.CLOSED, true, 0), FIRST, "another app uses it");
        same(deliver(s), List.of(), "but nobody started it");
        same(end(started(ServiceRestart.START_STICKY), ServiceRestart.Cause.STOPPED, true, 0),
                NEVER, "stopped: not even for a client");
        ServiceRestart.Crashes c = new ServiceRestart.Crashes();
        same(c.again("a", 1_000), false, "the first crash");
        same(c.again("b", 2_000), false, "another package's");
        same(c.again("a", 60_999), true, "twice in a minute");
        same(c.again("a", 121_000), false, "a minute later");
    }

    private static void delays() {
        ServiceRestart<String> s = started(ServiceRestart.START_STICKY);
        long now = 0;
        for (long want : new long[] {1_000, 2_000, 4_000, 8_000}) {
            long d = end(s, ENDED, false, now);
            same(d, want, "twice the time after each end");
            now += d;
            s.restarted(now);
            deliver(s);
            now += 100;
        }
        now += ServiceRestart.RESET_MS;
        same(end(s, ENDED, false, now), FIRST, "from the start after a while");
    }

    private static void stops() {
        ServiceRestart<String> s = started(ServiceRestart.START_STICKY);
        s.start("b");
        deliver(s);
        same(s.stopSelf(1), false, "a later start keeps it");
        same(s.stopSelf(2), true, "its last start");
        same(s.stopSelf(2), false, "once");
        same(s.lastId(), 2, "ids go on");
        same(end(s, ENDED, false, 0), NEVER, "a stopped one stays away");
        s = started(ServiceRestart.START_STICKY);
        same(s.stopSelf(-1), true, "stopSelf()");
        s = started(ServiceRestart.START_STICKY);
        end(s, ENDED, false, 0);
        same(s.stop(), true, "stopped while it waits");
        same(deliver(s), List.of(), "no start then");
    }
}
