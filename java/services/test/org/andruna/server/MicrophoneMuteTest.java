package org.andruna.server;

import java.util.HashMap;
import java.util.Map;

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
        Map<Integer, String> running = new HashMap<>(Map.of(1, "a", 2, "b"));
        MicrophoneMute m = new MicrophoneMute(running::get, running::containsValue);
        check(!m.muted(), "open at first");
        check(!m.set(1, false), "turned on while it is on");
        check(m.set(1, true) && m.muted(), "muted");
        check(!m.set(1, true), "muted again");
        running.remove(2);
        check(!m.ended() && m.muted(), "another app ended");
        running.remove(1);
        check(m.ended() && !m.muted(), "the app that muted it ended");
        check(!m.ended(), "told of its end twice");
        running.putAll(Map.of(1, "a", 2, "b"));

        // Two muted it: the first end leaves the mute of the other.
        m.set(1, true);
        check(!m.set(2, true), "muted by a second app");
        running.remove(1);
        check(!m.ended() && m.muted(), "the first of two ended");
        running.remove(2);
        check(m.ended() && !m.muted(), "both ended");
        running.putAll(Map.of(1, "a", 2, "b"));

        // An app of two processes: the mute of one stays while the other runs.
        running.put(3, "a");
        m.set(3, true);
        running.remove(3);
        check(!m.ended() && m.muted(), "the process that muted it ended, its app runs");
        running.put(4, "a");
        running.remove(1);
        check(!m.ended() && m.muted(), "a later process of the app runs");
        running.remove(4);
        check(m.ended() && !m.muted(), "the app's last process ended");
        running.put(1, "a");

        // Any app turns it on, for all.
        m.set(1, true);
        m.set(2, true);
        check(m.set(2, false) && !m.muted(), "turned on by one of two");
        running.remove(1);
        check(!m.ended(), "the end of the other changes nothing");

        // Its call is handled after its end.
        check(!m.set(1, true) && !m.muted(), "muted by a process that ended");
        System.out.println(sFailures == 0 ? "MicrophoneMuteTest: ok" : sFailures + " failures");
        System.exit(sFailures == 0 ? 0 : 1);
    }
}
