package org.andruna.server;

import java.util.HashSet;
import java.util.List;
import java.util.Set;

/** Host test of {@link MicrophoneMute}; exits 1 on a failure. */
public final class MicrophoneMuteTest {
    private static int sFailures;

    private static void check(boolean ok, String what) {
        if (!ok) {
            sFailures++;
            System.out.println("FAILED: " + what);
        }
    }

    public static void main(String[] args) {
        Set<Integer> running = new HashSet<>(List.of(1, 2));
        MicrophoneMute m = new MicrophoneMute(running::contains);
        check(!m.muted(), "open at first");
        check(!m.set(1, false), "turned on while it is on");
        check(m.set(1, true) && m.muted(), "muted");
        check(!m.set(1, true), "muted again");
        check(!m.ended(2) && m.muted(), "another app ended");
        check(m.ended(1) && !m.muted(), "the app that muted it ended");
        check(!m.ended(1), "told of its end twice");

        // Two muted it: the first end leaves the mute of the other.
        m.set(1, true);
        check(!m.set(2, true), "muted by a second app");
        check(!m.ended(1) && m.muted(), "the first of two ended");
        check(m.ended(2) && !m.muted(), "both ended");

        // Any app turns it on, for all.
        m.set(1, true);
        m.set(2, true);
        check(m.set(2, false) && !m.muted(), "turned on by one of two");
        check(!m.ended(1), "the end of the other changes nothing");

        // Its call is handled after its end.
        running.remove(1);
        check(!m.set(1, true) && !m.muted(), "muted by a process that ended");
        System.out.println(sFailures == 0 ? "MicrophoneMuteTest: ok" : sFailures + " failures");
        System.exit(sFailures == 0 ? 0 : 1);
    }
}
